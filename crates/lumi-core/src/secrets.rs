use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose, Engine as _};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use parking_lot::Mutex;
use rand::{rngs::OsRng, RngCore};
use serde::{de::IgnoredAny, Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{ErrorCode, LumiError, LumiResult};

const ENVELOPE_VERSION: u32 = 2;
const AAD_LABEL: &[u8] = b"lumi:secret-vault:v2:";
const KEY_INFO: &[u8] = b"lumi:secret-vault:v2:aead";
const MASTER_KEY_ENV: &str = "LUMI_VAULT_MASTER_KEY";
const MASTER_KEY_CREDENTIAL: &str = "lumi_vault_master_key";

type SecretMap = BTreeMap<String, SecretValue>;

struct SecretValue(Zeroizing<String>);

impl Serialize for SecretValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SecretValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|value| Self(Zeroizing::new(value)))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultEnvelopeV2 {
    version: u32,
    salt_b64: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

// Classify by presence, including invalid/null versions. Do not materialize a
// serde_json::Value that would copy all the legacy secrets into unprotected buffers.
#[derive(Deserialize)]
struct VersionProbe {
    #[serde(default, deserialize_with = "field_present")]
    version: bool,
}

fn field_present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(deserializer).map(|_| true)
}

#[derive(PartialEq, Eq)]
enum VaultFormat {
    Missing,
    Legacy,
    V2,
}

/// Stores API keys and sync credentials outside SQLite, event logs, and portable
/// backups. Existing plaintext vaults remain readable until the next write.
pub struct SecretVault {
    path: PathBuf,
    lock: Mutex<()>,
}

impl SecretVault {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn put(&self, key: &str, secret: &str) -> LumiResult<()> {
        let _guard = self.lock.lock();
        let (mut map, format) = self.read_map_unlocked()?;
        map.insert(
            key.to_owned(),
            SecretValue(Zeroizing::new(secret.to_owned())),
        );
        self.write_map_unlocked(&map, format != VaultFormat::V2)
    }

    pub fn get(&self, key: &str) -> LumiResult<Option<String>> {
        let _guard = self.lock.lock();
        let (map, _) = self.read_map_unlocked()?;
        Ok(map.get(key).map(|value| value.0.as_str().to_owned()))
    }

    pub fn has_key(&self, key: &str) -> LumiResult<bool> {
        let _guard = self.lock.lock();
        let (map, _) = self.read_map_unlocked()?;
        Ok(map.contains_key(key))
    }

    pub fn remove(&self, key: &str) -> LumiResult<bool> {
        let _guard = self.lock.lock();
        let (mut map, format) = self.read_map_unlocked()?;
        let existed = map.remove(key).is_some();
        self.write_map_unlocked(&map, format != VaultFormat::V2)?;
        Ok(existed)
    }

    pub fn remove_prefix(&self, prefix: &str) -> LumiResult<usize> {
        let _guard = self.lock.lock();
        let (mut map, format) = self.read_map_unlocked()?;
        if format == VaultFormat::Missing || prefix.is_empty() {
            return Ok(0);
        }
        let before = map.len();
        map.retain(|key, _| !key.starts_with(prefix));
        let removed = before.saturating_sub(map.len());
        if removed > 0 {
            self.write_map_unlocked(&map, format != VaultFormat::V2)?;
        }
        Ok(removed)
    }

    /// Returns true only for an authenticated v2 envelope, not merely a version tag.
    pub fn is_encrypted_v2(&self) -> LumiResult<bool> {
        let _guard = self.lock.lock();
        let (_, format) = self.read_map_unlocked()?;
        Ok(format == VaultFormat::V2)
    }

    /// Upgrades an existing plaintext vault. Does not create missing vaults.
    pub fn migrate_to_v2(&self) -> LumiResult<bool> {
        let _guard = self.lock.lock();
        let (map, format) = self.read_map_unlocked()?;
        if format != VaultFormat::Legacy {
            return Ok(false);
        }
        self.write_map_unlocked(&map, true)?;
        Ok(true)
    }

    fn read_map_unlocked(&self) -> LumiResult<(SecretMap, VaultFormat)> {
        let raw = match read_zeroizing(&self.path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok((SecretMap::new(), VaultFormat::Missing));
            }
            Err(err) => return Err(err.into()),
        };
        let raw = std::str::from_utf8(&raw).map_err(|_| authentication_failed())?;
        if raw.trim().is_empty() {
            return Ok((SecretMap::new(), VaultFormat::Legacy));
        }

        if !raw.trim_start().starts_with('{') {
            return Err(authentication_failed());
        }
        let probe: VersionProbe = serde_json::from_str(raw).map_err(|_| authentication_failed())?;
        if !probe.version {
            let map = serde_json::from_str(raw).map_err(|_| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Invalid legacy SecretVault data",
                )
            })?;
            return Ok((map, VaultFormat::Legacy));
        }

        let envelope: VaultEnvelopeV2 =
            serde_json::from_str(raw).map_err(|_| authentication_failed())?;
        if envelope.version != ENVELOPE_VERSION {
            return Err(authentication_failed());
        }
        let salt = decode_array::<32>(&envelope.salt_b64)?;
        let nonce = decode_array::<24>(&envelope.nonce_b64)?;
        let ciphertext = general_purpose::STANDARD
            .decode(&envelope.ciphertext_b64)
            .map_err(|_| authentication_failed())?;
        // Do not create or replace key material when opening an existing envelope.
        let cipher = self
            .cipher(&salt, false)
            .map_err(|_| authentication_failed())?;
        let aad = self.aad(&salt).map_err(|_| authentication_failed())?;
        let plaintext = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &ciphertext,
                        aad: &aad,
                    },
                )
                .map_err(|_| authentication_failed())?,
        );
        let map = serde_json::from_slice(&plaintext).map_err(|_| authentication_failed())?;
        Ok((map, VaultFormat::V2))
    }

    fn write_map_unlocked(&self, map: &SecretMap, may_create_master: bool) -> LumiResult<()> {
        fs::create_dir_all(parent_of(&self.path))?;
        let mut salt = [0; 32];
        let mut nonce = [0; 24];
        fill_random(&mut salt)?;
        fill_random(&mut nonce)?;
        let cipher = self.cipher(&salt, may_create_master)?;
        let aad = self.aad(&salt)?;
        let mut plaintext = Zeroizing::new(Vec::new());
        serde_json::to_writer(&mut *plaintext, map)?;
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| {
                LumiError::new(ErrorCode::CryptoFailed, "SecretVault encryption failed")
            })?;
        let envelope = VaultEnvelopeV2 {
            version: ENVELOPE_VERSION,
            salt_b64: general_purpose::STANDARD.encode(salt),
            nonce_b64: general_purpose::STANDARD.encode(nonce),
            ciphertext_b64: general_purpose::STANDARD.encode(ciphertext),
        };
        atomic_write_private(
            &self.path,
            &serde_json::to_vec(&envelope)?,
            Install::Replace,
        )
    }

    fn aad(&self, salt: &[u8; 32]) -> LumiResult<Vec<u8>> {
        // Resolve the parent so relative paths and aliases use the same scope. Bind
        // the two names, not the absolute path, so an intact tenant can be relocated.
        let parent = fs::canonicalize(parent_of(&self.path))?;
        let mut aad = AAD_LABEL.to_vec();
        aad.extend_from_slice(&ENVELOPE_VERSION.to_be_bytes());
        aad.extend_from_slice(salt);
        for name in [
            file_name(&self.path)?,
            parent.file_name().unwrap_or_else(|| OsStr::new("")),
        ] {
            let bytes = name.as_encoded_bytes();
            aad.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            aad.extend_from_slice(bytes);
        }
        Ok(aad)
    }

    fn cipher(&self, salt: &[u8; 32], may_create_master: bool) -> LumiResult<XChaCha20Poly1305> {
        let ikm = self.master_ikm(may_create_master)?;
        let hkdf = Hkdf::<Sha256>::new(Some(salt), &ikm[..]);
        let mut key = Zeroizing::new([0; 32]);
        hkdf.expand(KEY_INFO, &mut key[..]).map_err(|_| {
            LumiError::new(ErrorCode::CryptoFailed, "SecretVault key derivation failed")
        })?;
        Ok(XChaCha20Poly1305::new((&*key).into()))
    }

    fn master_ikm(&self, may_create: bool) -> LumiResult<Zeroizing<[u8; 32]>> {
        match std::env::var(MASTER_KEY_ENV) {
            Ok(encoded) => return decode_master_key(Zeroizing::new(encoded).as_bytes()),
            Err(std::env::VarError::NotPresent) => {}
            Err(std::env::VarError::NotUnicode(_)) => return Err(invalid_master_key()),
        }
        if let Some(dir) = std::env::var_os("CREDENTIALS_DIRECTORY") {
            match read_zeroizing(&PathBuf::from(dir).join(MASTER_KEY_CREDENTIAL)) {
                Ok(credential) => return decode_credential(&credential),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }

        let path = self.master_path()?;
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound && may_create => {
                let mut master = Zeroizing::new([0; 32]);
                fill_random(&mut master[..])?;
                // Never replace a master key installed by another opener. Opening
                // again below uses whichever full, synced key won creation.
                match atomic_write_private(&path, &master[..], Install::Create) {
                    Ok(()) => {}
                    Err(LumiError::Io(err)) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err),
                }
                #[cfg(unix)]
                File::open(parent_of(&path))?.sync_all()?;
                File::open(&path)?
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(invalid_master_key()),
            Err(err) => return Err(err.into()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(invalid_master_key());
            }
        }
        let mut bytes = Zeroizing::new(Vec::new());
        file.take(33).read_to_end(&mut bytes)?;
        let mut key = Zeroizing::new([0; 32]);
        if bytes.len() != key.len() {
            return Err(invalid_master_key());
        }
        key.copy_from_slice(&bytes);
        Ok(key)
    }

    fn master_path(&self) -> LumiResult<PathBuf> {
        let mut name = OsString::from(".");
        name.push(file_name(&self.path)?);
        name.push(".master.key");
        Ok(self.path.with_file_name(name))
    }
}

fn authentication_failed() -> LumiError {
    LumiError::new(
        ErrorCode::CryptoFailed,
        "SecretVault envelope authentication failed",
    )
}

fn invalid_master_key() -> LumiError {
    LumiError::new(
        ErrorCode::CryptoFailed,
        "SecretVault master key is missing or invalid",
    )
}

fn decode_array<const N: usize>(input: &str) -> LumiResult<[u8; N]> {
    general_purpose::STANDARD
        .decode(input)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(authentication_failed)
}

fn decode_master_key(encoded: &[u8]) -> LumiResult<Zeroizing<[u8; 32]>> {
    let input = std::str::from_utf8(encoded)
        .map_err(|_| invalid_master_key())?
        .trim();
    let mut key = Zeroizing::new([0; 32]);
    if input.len() == 64 && input.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode_to_slice(input, &mut key[..]).map_err(|_| invalid_master_key())?;
        return Ok(key);
    }
    let mut decoded = Zeroizing::new(vec![0; input.len()]);
    let len = general_purpose::STANDARD
        .decode_slice(input, &mut decoded)
        .or_else(|_| general_purpose::STANDARD_NO_PAD.decode_slice(input, &mut decoded))
        .map_err(|_| invalid_master_key())?;
    match len {
        0..32 => Err(invalid_master_key()),
        32 => {
            key.copy_from_slice(&decoded[..len]);
            Ok(key)
        }
        _ => Ok(Zeroizing::new(Sha256::digest(&decoded[..len]).into())),
    }
}

fn decode_credential(raw: &[u8]) -> LumiResult<Zeroizing<[u8; 32]>> {
    // A systemd credential can be a binary key, unlike an environment variable.
    if let Ok(key) = <[u8; 32]>::try_from(raw) {
        return Ok(Zeroizing::new(key));
    }
    decode_master_key(raw)
}

fn read_zeroizing(path: &Path) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut raw = Zeroizing::new(Vec::new());
    File::open(path)?.read_to_end(&mut raw)?;
    Ok(raw)
}

fn fill_random(bytes: &mut [u8]) -> LumiResult<()> {
    OsRng.try_fill_bytes(bytes).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "SecretVault randomness unavailable",
        )
    })
}

fn file_name(path: &Path) -> LumiResult<&OsStr> {
    path.file_name().ok_or_else(|| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "SecretVault path needs a filename",
        )
    })
}

fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

enum Install {
    Replace,
    Create,
}

fn atomic_write_private(path: &Path, bytes: &[u8], install: Install) -> LumiResult<()> {
    let mut random = [0; 16];
    fill_random(&mut random)?;
    let mut name = OsString::from(".lumi-vault-");
    name.push(hex::encode(random));
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| match install {
        Install::Replace => fs::rename(&tmp, path),
        // A same-directory hard link publishes the complete file without clobbering
        // an existing key, including when two processes initialize simultaneously.
        Install::Create => fs::hard_link(&tmp, path),
    });
    let _ = fs::remove_file(&tmp);
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_vault_on_write_or_explicit_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let vault = SecretVault::new(&path);
        assert_eq!(vault.path(), path);
        assert!(!vault.migrate_to_v2().unwrap());
        assert!(!vault.is_encrypted_v2().unwrap());
        assert!(!path.exists());

        let legacy = r#"{"translate":"old secret","sync":"sync secret"}"#;
        fs::write(&path, legacy).unwrap();
        assert_eq!(
            vault.get("translate").unwrap().as_deref(),
            Some("old secret")
        );
        assert!(vault.has_key("sync").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
        assert!(!vault.is_encrypted_v2().unwrap());
        assert!(vault.remove("sync").unwrap());
        assert!(vault.is_encrypted_v2().unwrap());
        assert!(!vault.has_key("sync").unwrap());
        assert!(!fs::read_to_string(&path).unwrap().contains("old secret"));
        assert!(!vault.migrate_to_v2().unwrap());
        assert_eq!(
            SecretVault::new(&path).get("translate").unwrap().as_deref(),
            Some("old secret")
        );

        fs::write(&path, legacy).unwrap();
        assert!(vault.migrate_to_v2().unwrap());
        assert!(vault.is_encrypted_v2().unwrap());
        assert_eq!(vault.get("sync").unwrap().as_deref(), Some("sync secret"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for private in [&path, &vault.master_path().unwrap()] {
                if private.exists() {
                    assert_eq!(
                        fs::metadata(private).unwrap().permissions().mode() & 0o777,
                        0o600
                    );
                }
            }
        }
    }

    #[test]
    fn each_write_uses_a_fresh_24_byte_nonce() {
        let dir = tempfile::tempdir().unwrap();
        let vault = SecretVault::new(dir.path().join("secrets.json"));
        let envelope = || -> VaultEnvelopeV2 {
            serde_json::from_slice(&fs::read(vault.path()).unwrap()).unwrap()
        };
        vault.put("key", "secret").unwrap();
        let first = envelope();
        vault.put("key", "secret").unwrap();
        let second = envelope();
        assert!(!vault.remove("missing").unwrap());
        let third = envelope();
        for env in [&first, &second, &third] {
            assert_eq!(env.version, 2);
            assert!(decode_array::<32>(&env.salt_b64).is_ok());
            assert!(decode_array::<24>(&env.nonce_b64).is_ok());
        }
        assert_ne!(first.nonce_b64, second.nonce_b64);
        assert_ne!(second.nonce_b64, third.nonce_b64);
    }

    #[test]
    fn rejects_tampering_and_does_not_rewrite_the_failed_vault() {
        let dir = tempfile::tempdir().unwrap();
        let vault = SecretVault::new(dir.path().join("secrets.json"));
        vault.put("key", "secret").unwrap();
        let mut envelope: VaultEnvelopeV2 =
            serde_json::from_slice(&fs::read(vault.path()).unwrap()).unwrap();
        let mut ciphertext = general_purpose::STANDARD
            .decode(&envelope.ciphertext_b64)
            .unwrap();
        ciphertext[0] ^= 1;
        envelope.ciphertext_b64 = general_purpose::STANDARD.encode(ciphertext);
        let tampered = serde_json::to_vec(&envelope).unwrap();
        fs::write(vault.path(), &tampered).unwrap();

        for err in [
            vault.get("key").unwrap_err(),
            vault.has_key("key").unwrap_err(),
            vault.put("key", "new").unwrap_err(),
            vault.remove("key").unwrap_err(),
            vault.is_encrypted_v2().unwrap_err(),
            vault.migrate_to_v2().unwrap_err(),
        ] {
            assert_eq!(err.code(), ErrorCode::CryptoFailed);
            assert_eq!(
                err.to_string(),
                "SecretVault envelope authentication failed"
            );
        }
        assert_eq!(fs::read(vault.path()).unwrap(), tampered);
    }

    #[test]
    fn a_version_field_never_falls_back_to_legacy_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let vault = SecretVault::new(dir.path().join("secrets.json"));
        for input in [
            r#"{"version":"2","key":"secret"}"#,
            r#"{"version":null}"#,
            r#"{"version":2,"version":2}"#,
            r#"{"version":1,"salt_b64":"","nonce_b64":"","ciphertext_b64":""}"#,
            r#"{"version":2,"salt_b64":"","nonce_b64":"","ciphertext_b64":"","extra":0}"#,
        ] {
            fs::write(vault.path(), input).unwrap();
            assert_eq!(
                vault.get("key").unwrap_err().code(),
                ErrorCode::CryptoFailed
            );
            assert_eq!(fs::read_to_string(vault.path()).unwrap(), input);
        }
    }

    #[test]
    fn rejects_tenant_directory_swap_even_with_the_same_master_key() {
        let dir = tempfile::tempdir().unwrap();
        let a = SecretVault::new(dir.path().join("tenant-a/secrets.json"));
        let b = SecretVault::new(dir.path().join("tenant-b/secrets.json"));
        a.put("key", "a-secret").unwrap();
        fs::create_dir_all(b.path().parent().unwrap()).unwrap();
        let master = a.master_path().unwrap();
        if master.exists() {
            fs::copy(master, b.master_path().unwrap()).unwrap();
        }
        fs::copy(a.path(), b.path()).unwrap();
        assert_eq!(b.get("key").unwrap_err().code(), ErrorCode::CryptoFailed);
        assert_eq!(a.get("key").unwrap().as_deref(), Some("a-secret"));
    }

    #[test]
    fn normalizes_configured_hex_and_base64_keys() {
        let ikm = [0x5a; 32];
        assert_eq!(*decode_credential(&ikm).unwrap(), ikm);
        for encoded in [
            hex::encode(ikm),
            general_purpose::STANDARD.encode(ikm),
            general_purpose::STANDARD_NO_PAD.encode(ikm),
        ] {
            assert_eq!(*decode_master_key(encoded.as_bytes()).unwrap(), ikm);
        }
        let long_key = [0x5a; 48];
        let digest: [u8; 32] = Sha256::digest(long_key).into();
        let encoded = general_purpose::STANDARD.encode(long_key);
        assert_eq!(*decode_master_key(encoded.as_bytes()).unwrap(), digest);
        let encoded = general_purpose::STANDARD.encode([0x5a; 31]);
        assert!(decode_master_key(encoded.as_bytes()).is_err());
    }

    #[test]
    fn remove_prefix_erases_only_matching_keys_and_skips_missing_vault() {
        let dir = tempfile::tempdir().unwrap();
        let vault = SecretVault::new(dir.path().join("secrets.json"));
        assert_eq!(vault.remove_prefix("plugin/demo/secret/").unwrap(), 0);
        assert!(!vault.path().exists());

        vault.put("plugin/demo/secret/a", "s1").unwrap();
        vault.put("plugin/demo/secret/b", "s2").unwrap();
        vault.put("plugin/other/secret/a", "s3").unwrap();
        vault.put("ai.provider.openai", "s4").unwrap();

        assert_eq!(vault.remove_prefix("").unwrap(), 0);
        assert_eq!(vault.remove_prefix("plugin/demo/secret/").unwrap(), 2);
        assert!(!vault.has_key("plugin/demo/secret/a").unwrap());
        assert!(!vault.has_key("plugin/demo/secret/b").unwrap());
        assert_eq!(
            vault.get("plugin/other/secret/a").unwrap().as_deref(),
            Some("s3")
        );
        assert_eq!(
            vault.get("ai.provider.openai").unwrap().as_deref(),
            Some("s4")
        );
        assert_eq!(vault.remove_prefix("plugin/demo/secret/").unwrap(), 0);
    }
}
