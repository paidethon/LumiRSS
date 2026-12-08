//! Ed25519 signing of exact package bytes and freshness-bound registry metadata.

use std::collections::HashSet;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    PluginManifestV1, PluginPackageV1, PluginRegistryEntryV1, PluginRegistryIndexV1, PluginRuntime,
    PluginSignatureEnvelopeV1, PluginTrustRoot,
};
use crate::net::SsrfGuard;

use super::manifest::{
    is_sha256_hex, validate_entry_digest, validate_plugin_id, validate_plugin_manifest,
    PLUGIN_MANIFEST_MAX_BYTES,
};
use super::wasm_host::{validate_wasm_module_bytes, MAX_WASM_BYTES};

const FORMAT_V1: u32 = 1;
const SIGNATURE_ALG: &str = "ed25519";
const PKG_DOMAIN: &[u8] = b"lumi:plugin-pkg:v1\0";
const REGISTRY_DOMAIN: &[u8] = b"lumi:plugin-registry:v1\0";
const MAX_WASM_BASE64_BYTES: usize = MAX_WASM_BYTES.div_ceil(3) * 4 + 64;

pub struct GeneratedPluginKeypair {
    pub key_id: String,
    pub secret_key_hex: Zeroizing<String>,
    pub pubkey_hex: String,
    pub fingerprint_sha256: String,
}

pub fn generate_plugin_keypair(key_id: &str) -> LumiResult<GeneratedPluginKeypair> {
    validate_key_id(key_id)?;
    let mut seed = Zeroizing::new([0; 32]);
    OsRng.try_fill_bytes(&mut seed[..]).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "Publisher key randomness unavailable",
        )
    })?;
    let signing_key = SigningKey::from_bytes(&seed);
    let public_key = signing_key.verifying_key().to_bytes();
    Ok(GeneratedPluginKeypair {
        key_id: key_id.to_owned(),
        secret_key_hex: Zeroizing::new(hex::encode(signing_key.as_bytes())),
        pubkey_hex: hex::encode(public_key),
        fingerprint_sha256: sha256_hex(&public_key),
    })
}

pub fn canonical_pubkey_and_fingerprint(pubkey_hex: &str) -> LumiResult<(String, String)> {
    let public_key = parse_public_key(pubkey_hex)?.to_bytes();
    Ok((hex::encode(public_key), sha256_hex(&public_key)))
}

pub fn sign_plugin_package(
    manifest_raw_json: &str,
    wasm_bytes: Option<&[u8]>,
    key_id: &str,
    secret_key_hex: &str,
    signed_at: i64,
    ssrf_guard: &SsrfGuard,
) -> LumiResult<PluginPackageV1> {
    let manifest = parse_manifest(manifest_raw_json, ssrf_guard)?;
    validate_module_entry(&manifest, wasm_bytes)?;
    let signing_key = parse_signing_key(key_id, secret_key_hex)?;
    let mut signature = signature_envelope(key_id, &signing_key, signed_at);
    let mut package = PluginPackageV1 {
        package_version: FORMAT_V1,
        manifest_raw_json: manifest_raw_json.to_owned(),
        manifest_sha256: sha256_hex(manifest_raw_json.as_bytes()),
        wasm_base64: wasm_bytes.map(|bytes| STANDARD.encode(bytes)),
        signature: None,
    };
    let preimage = package_preimage(&package, &manifest, &signature);
    signature.signature_hex = hex::encode(signing_key.sign(&preimage).to_bytes());
    package.signature = Some(signature);
    Ok(package)
}

pub fn verify_plugin_package_against_roots(
    package: &PluginPackageV1,
    trusted_roots: &[PluginTrustRoot],
    ssrf_guard: &SsrfGuard,
) -> LumiResult<(PluginManifestV1, Option<Vec<u8>>, PluginTrustRoot)> {
    let signature = package.signature.as_ref().ok_or_else(|| {
        LumiError::new(ErrorCode::Forbidden, "A signed plugin package is required")
    })?;
    let manifest = parse_package_manifest(package, ssrf_guard)?;
    let preimage = package_preimage(package, &manifest, signature);
    let root = verify_envelope(signature, &preimage, trusted_roots)?;
    // Authenticate metadata before decoding/compiling an untrusted binary.
    let wasm = decode_module_entry(&manifest, package.wasm_base64.as_deref())?;
    Ok((manifest, wasm, root))
}

pub(super) fn validate_unsigned_package(
    package: &PluginPackageV1,
    ssrf_guard: &SsrfGuard,
) -> LumiResult<(PluginManifestV1, Option<Vec<u8>>)> {
    let manifest = parse_package_manifest(package, ssrf_guard)?;
    let wasm = decode_module_entry(&manifest, package.wasm_base64.as_deref())?;
    Ok((manifest, wasm))
}

#[allow(clippy::too_many_arguments)]
pub fn sign_plugin_registry_index(
    registry_name: &str,
    sequence: u64,
    issued_at: i64,
    expires_at: i64,
    plugins: Vec<PluginRegistryEntryV1>,
    key_id: &str,
    secret_key_hex: &str,
    signed_at: i64,
) -> LumiResult<PluginRegistryIndexV1> {
    let signing_key = parse_signing_key(key_id, secret_key_hex)?;
    let mut index = PluginRegistryIndexV1 {
        registry_version: FORMAT_V1,
        registry_name: registry_name.to_owned(),
        sequence,
        issued_at,
        expires_at,
        plugins,
        signature: signature_envelope(key_id, &signing_key, signed_at),
    };
    validate_registry_fields(&index)?;
    index.signature.signature_hex =
        hex::encode(signing_key.sign(&registry_preimage(&index)).to_bytes());
    Ok(index)
}

pub fn verify_plugin_registry_index(
    index: &PluginRegistryIndexV1,
    trusted_roots: &[PluginTrustRoot],
    now_ms: i64,
) -> LumiResult<PluginTrustRoot> {
    validate_registry_fields(index)?;
    if now_ms > index.expires_at {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "The signed plugin registry index has expired",
        ));
    }
    verify_envelope(&index.signature, &registry_preimage(index), trusted_roots)
}

fn validate_registry_fields(index: &PluginRegistryIndexV1) -> LumiResult<()> {
    if index.registry_version != FORMAT_V1
        || index.registry_name.trim().is_empty()
        || index.sequence == 0
        || index.issued_at > index.expires_at
    {
        return Err(invalid(
            "Invalid plugin registry version, name, or freshness metadata",
        ));
    }
    let mut ids = HashSet::new();
    for entry in &index.plugins {
        validate_plugin_id(&entry.id)?;
        validate_key_id(&entry.publisher_key_id)?;
        if !ids.insert(&entry.id)
            || semver::Version::parse(&entry.version).is_err()
            || !is_sha256_hex(&entry.manifest_sha256)
            || entry.package_url.trim().is_empty()
        {
            return Err(invalid("Invalid or duplicate plugin registry entry"));
        }
        validate_entry_digest(entry.runtime, entry.entry_sha256.as_deref())?;
    }
    Ok(())
}

fn parse_manifest(raw_json: &str, ssrf_guard: &SsrfGuard) -> LumiResult<PluginManifestV1> {
    if raw_json.len() > PLUGIN_MANIFEST_MAX_BYTES {
        return Err(invalid("Plugin manifest exceeds the 64 KiB raw JSON limit"));
    }
    let manifest = serde_json::from_str(raw_json)?;
    validate_plugin_manifest(&manifest, ssrf_guard)?;
    Ok(manifest)
}

fn parse_package_manifest(
    package: &PluginPackageV1,
    ssrf_guard: &SsrfGuard,
) -> LumiResult<PluginManifestV1> {
    if package.package_version != FORMAT_V1 {
        return Err(invalid("Unsupported plugin package version"));
    }
    let manifest = parse_manifest(&package.manifest_raw_json, ssrf_guard)?;
    if sha256_hex(package.manifest_raw_json.as_bytes()) != package.manifest_sha256 {
        return Err(invalid(
            "Plugin manifest SHA-256 does not match the raw JSON",
        ));
    }
    Ok(manifest)
}

fn decode_module_entry(
    manifest: &PluginManifestV1,
    wasm_base64: Option<&str>,
) -> LumiResult<Option<Vec<u8>>> {
    let bytes = match (manifest.runtime, wasm_base64) {
        (PluginRuntime::Declarative, None) => None,
        (PluginRuntime::Wasm32, Some(encoded)) if encoded.len() <= MAX_WASM_BASE64_BYTES => Some(
            STANDARD
                .decode(encoded)
                .map_err(|_| invalid("Invalid plugin WASM Base64"))?,
        ),
        _ => {
            return Err(invalid(
                "Missing, unexpected, or oversized plugin WASM entry",
            ))
        }
    };
    validate_module_entry(manifest, bytes.as_deref())?;
    Ok(bytes)
}

fn validate_module_entry(manifest: &PluginManifestV1, bytes: Option<&[u8]>) -> LumiResult<()> {
    match (manifest.runtime, bytes) {
        (PluginRuntime::Declarative, None) => Ok(()),
        (PluginRuntime::Wasm32, Some(bytes)) if (8..=MAX_WASM_BYTES).contains(&bytes.len()) => {
            if manifest.entry_sha256.as_deref() != Some(sha256_hex(bytes).as_str()) {
                return Err(invalid(
                    "Plugin WASM entry SHA-256 does not match the bytecode",
                ));
            }
            validate_wasm_module_bytes(bytes)
        }
        _ => Err(invalid(
            "Missing, unexpected, or oversized plugin WASM entry",
        )),
    }
}

// Domain prefixes are literal bytes. All integers and length prefixes use big endian;
// strings use exact UTF-8 bytes, lists carry a count, and options have an explicit tag.
fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn optional_field(out: &mut Vec<u8>, value: Option<&str>) {
    out.push(u8::from(value.is_some()));
    if let Some(value) = value {
        field(out, value.as_bytes());
    }
}

fn envelope_fields(out: &mut Vec<u8>, signature: &PluginSignatureEnvelopeV1) {
    field(out, signature.alg.as_bytes());
    field(out, signature.publisher_key_id.as_bytes());
    field(out, signature.pubkey_hex.as_bytes());
    out.extend_from_slice(&signature.signed_at.to_be_bytes());
}

fn package_preimage(
    package: &PluginPackageV1,
    manifest: &PluginManifestV1,
    signature: &PluginSignatureEnvelopeV1,
) -> Vec<u8> {
    let mut out = PKG_DOMAIN.to_vec();
    out.extend_from_slice(&package.package_version.to_be_bytes());
    field(&mut out, package.manifest_raw_json.as_bytes());
    field(&mut out, package.manifest_sha256.as_bytes());
    optional_field(&mut out, manifest.entry_sha256.as_deref());
    envelope_fields(&mut out, signature);
    out
}

fn registry_preimage(index: &PluginRegistryIndexV1) -> Vec<u8> {
    let mut out = REGISTRY_DOMAIN.to_vec();
    out.extend_from_slice(&index.sequence.to_be_bytes());
    out.extend_from_slice(&index.issued_at.to_be_bytes());
    out.extend_from_slice(&index.expires_at.to_be_bytes());
    out.extend_from_slice(&index.registry_version.to_be_bytes());
    field(&mut out, index.registry_name.as_bytes());
    out.extend_from_slice(&(index.plugins.len() as u64).to_be_bytes());
    for entry in &index.plugins {
        for value in [
            entry.id.as_str(),
            entry.name.as_str(),
            entry.version.as_str(),
            entry.description.as_str(),
            entry.runtime.as_str(),
            entry.package_url.as_str(),
            entry.manifest_sha256.as_str(),
        ] {
            field(&mut out, value.as_bytes());
        }
        optional_field(&mut out, entry.entry_sha256.as_deref());
        field(&mut out, entry.publisher_key_id.as_bytes());
        out.extend_from_slice(&entry.min_core_version.to_be_bytes());
    }
    envelope_fields(&mut out, &index.signature);
    out
}

fn signature_envelope(
    key_id: &str,
    signing_key: &SigningKey,
    signed_at: i64,
) -> PluginSignatureEnvelopeV1 {
    PluginSignatureEnvelopeV1 {
        alg: SIGNATURE_ALG.to_owned(),
        publisher_key_id: key_id.to_owned(),
        pubkey_hex: hex::encode(signing_key.verifying_key().to_bytes()),
        signature_hex: String::new(),
        signed_at,
    }
}

fn verify_envelope(
    envelope: &PluginSignatureEnvelopeV1,
    preimage: &[u8],
    trusted_roots: &[PluginTrustRoot],
) -> LumiResult<PluginTrustRoot> {
    let forbidden = || {
        LumiError::new(
            ErrorCode::Forbidden,
            "Untrusted or invalid plugin signature",
        )
    };
    if envelope.alg != SIGNATURE_ALG {
        return Err(forbidden());
    }
    validate_key_id(&envelope.publisher_key_id).map_err(|_| forbidden())?;
    let key = parse_public_key(&envelope.pubkey_hex).map_err(|_| forbidden())?;
    let bytes = key.to_bytes();
    let canonical_hex = hex::encode(bytes);
    let fingerprint = sha256_hex(&bytes);
    if envelope.pubkey_hex != canonical_hex {
        return Err(forbidden());
    }
    let root = trusted_roots
        .iter()
        .find(|root| {
            root.revoked_at.is_none()
                && root.key_id == envelope.publisher_key_id
                && root.pubkey_hex == canonical_hex
                && root.fingerprint_sha256 == fingerprint
        })
        .ok_or_else(forbidden)?;
    let signature =
        Signature::from_bytes(&decode_hex(&envelope.signature_hex).ok_or_else(forbidden)?);
    key.verify_strict(preimage, &signature)
        .map_err(|_| forbidden())?;
    Ok(root.clone())
}

fn validate_key_id(key_id: &str) -> LumiResult<()> {
    if key_id.is_empty()
        || key_id.len() > 64
        || !key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    {
        return Err(invalid("Invalid plugin publisher key id"));
    }
    Ok(())
}

fn parse_signing_key(key_id: &str, secret_key_hex: &str) -> LumiResult<SigningKey> {
    validate_key_id(key_id)?;
    let mut seed = Zeroizing::new([0; 32]);
    hex::decode_to_slice(secret_key_hex, &mut seed[..])
        .map_err(|_| invalid("Ed25519 secret key must be a 32-byte hex seed"))?;
    Ok(SigningKey::from_bytes(&seed))
}

fn parse_public_key(pubkey_hex: &str) -> LumiResult<VerifyingKey> {
    let raw_bytes = decode_hex(pubkey_hex)
        .ok_or_else(|| invalid("Ed25519 public key must be 32 bytes of hex"))?;
    let key =
        VerifyingKey::from_bytes(&raw_bytes).map_err(|_| invalid("Invalid Ed25519 public key"))?;
    // Dalek preserves the supplied compressed encoding. Also enforce y < 2^255 - 19
    // so equivalent encodings cannot acquire different trust-root fingerprints.
    let mut modulus = [0xff; 32];
    modulus[0] = 0xed;
    modulus[31] = 0x7f;
    let mut y = raw_bytes;
    y[31] &= 0x7f;
    if key.is_weak()
        || key.to_bytes() != raw_bytes
        || !y.iter().rev().cmp(modulus.iter().rev()).is_lt()
    {
        return Err(invalid("Weak or non-canonical Ed25519 public key"));
    }
    Ok(key)
}

fn decode_hex<const N: usize>(encoded: &str) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    hex::decode_to_slice(encoded, &mut bytes).ok()?;
    Some(bytes)
}

fn invalid(message: &str) -> LumiError {
    LumiError::new(ErrorCode::ValidationFailed, message)
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"{"schema_version":1,"id":"helper","name":"Helper","version":"1.0.0","min_core_version":1}"#;

    fn key_and_root() -> (GeneratedPluginKeypair, PluginTrustRoot) {
        let key = generate_plugin_keypair("publisher-1").unwrap();
        let root = PluginTrustRoot {
            key_id: key.key_id.clone(),
            label: "Publisher".into(),
            pubkey_hex: key.pubkey_hex.clone(),
            fingerprint_sha256: key.fingerprint_sha256.clone(),
            added_at: 1,
            revoked_at: None,
        };
        (key, root)
    }

    #[test]
    fn package_binds_raw_manifest_and_active_pinned_key() {
        let (key, mut root) = key_and_root();
        let guard = SsrfGuard::default();
        let package =
            sign_plugin_package(MANIFEST, None, &key.key_id, &key.secret_key_hex, 1, &guard)
                .unwrap();
        let roots = std::slice::from_ref(&root);
        assert!(verify_plugin_package_against_roots(&package, roots, &guard).is_ok());
        let mut changed = package.clone();
        changed.manifest_raw_json.push(' ');
        changed.manifest_sha256 = sha256_hex(changed.manifest_raw_json.as_bytes());
        assert_eq!(
            verify_plugin_package_against_roots(&changed, roots, &guard)
                .unwrap_err()
                .code(),
            ErrorCode::Forbidden
        );
        root.revoked_at = Some(2);
        assert_eq!(
            verify_plugin_package_against_roots(&package, &[root], &guard)
                .unwrap_err()
                .code(),
            ErrorCode::Forbidden
        );
    }

    #[test]
    fn canonical_keys_reject_weak_points() {
        let (key, _) = key_and_root();
        assert_eq!(
            canonical_pubkey_and_fingerprint(&key.pubkey_hex.to_ascii_uppercase()).unwrap(),
            (key.pubkey_hex, key.fingerprint_sha256)
        );
        assert!(canonical_pubkey_and_fingerprint(&"00".repeat(32)).is_err());
    }

    #[test]
    fn registry_signature_binds_entries_and_expiration() {
        let (key, root) = key_and_root();
        let roots = &[root];
        let entry = PluginRegistryEntryV1 {
            id: "helper".into(),
            name: "Helper".into(),
            version: "1.0.0".into(),
            description: "Reads fenced text".into(),
            runtime: PluginRuntime::Declarative,
            package_url: "https://registry.example.com/helper.json".into(),
            manifest_sha256: sha256_hex(MANIFEST.as_bytes()),
            entry_sha256: None,
            publisher_key_id: key.key_id.clone(),
            min_core_version: 1,
        };
        let mut index = sign_plugin_registry_index(
            "Stable",
            1,
            1,
            2,
            vec![entry],
            &key.key_id,
            &key.secret_key_hex,
            1,
        )
        .unwrap();
        assert!(verify_plugin_registry_index(&index, roots, 2).is_ok());
        assert!(verify_plugin_registry_index(&index, roots, 3).is_err());
        index.plugins[0].description.push('!');
        assert!(verify_plugin_registry_index(&index, roots, 2).is_err());
    }
}
