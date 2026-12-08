//! Lumi E2EE v3 zero-knowledge lock-free sync and cryptography engine.
//!
//! Security & convergence guarantees (Milestone M3 + Gate 1):
//! - **Argon2id downgrade defense**: `vault.json` (`VaultManifestV3`, `deny_unknown_fields`) is
//!   strictly checked against exact parameters (`version = 3`, `kdf = "argon2id"`, `m_kib = 65536`,
//!   `t_cost = 3`, `p_cost = 4`, 32-byte salt, 24-byte `XNonce`, `wrap_generation >= 1`) before any
//!   KDF work runs, and all parameters are bound in `canonical_vault_aad` (M3).
//! - **Four domain-separated HKDF subkeys only** (C2): `k_pack_aead`, `k_blob_aead`,
//!   `k_path_hmac`, `k_head_mac`. Unwrapped `K_master` is cached exclusively in `SecretVault` v2
//!   (`e2ee.master_key.<vault_id_hex>`) — no circular `K_local_wrap`.
//! - **Write-ahead immutable outbox** (C3): `e2ee_outbox` stores `sealed_bytes BLOB NOT NULL` and
//!   retries re-upload those exact bytes verbatim; every new seal mints a fresh CSPRNG 16-byte
//!   `pack_id` so `(k_pack_aead, nonce)` is never reused.
//! - **Plaintext hash opacity** (H4): `LBLOB1` 84-byte headers store `blob_path_hmac` instead of
//!   raw `plaintext_sha256`, while `plaintext_sha256` remains authenticated inside the 77-byte
//!   per-frame AAD and checked against decrypted stream SHA-256.
//! - **Forked peer resilience** (H5): `e2ee_processed_packs` keys by `(peer_hmac_hex, pack_seq,
//!   pack_id_hex)` and `local_peer_id` rotates automatically when `store_epoch` changes.
//! - **Origin-bound credentials & SSRF guard** (H7): storage secrets in `SecretVault` are pinned
//!   to canonical endpoint origin; changing origin requires re-entering credentials, and
//!   `allow_private_endpoint` requires `UserRole::Admin` or `RuntimeHabitat::DesktopLocal`.
//! - **Historical generation window & rotation safety** (M1, M4): pack/blob open accepts
//!   `1 <= header.wrap_generation <= current_vault.wrap_generation`; passphrase rotation writes
//!   immutable `vault.<gen>.json` via `put_object_if_absent` before updating and read-verifying
//!   `vault.json` and monotonically bumping `min_wrap_generation`.
//! - **Echo suppression** (M12): outgoing packs read from `pull_e2ee_local_events` (excluding
//!   `origin_peer` prefixed with `"e2ee:"`), while remote packs apply under `"e2ee:<peer_id_hex>"`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use parking_lot::Mutex as SyncMutex;
use rand::{rngs::OsRng, RngCore};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::blobs::CasBlobStore;
use crate::db::now_ms;
use crate::db::user::UserStore;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    ConfigureE2eeRequest, DomainEvent, E2eeBackendKind, E2eeStatusSnapshot, E2eeSyncReport,
    RotateE2eePassphraseRequest, RuntimeHabitat, UnlockE2eeRequest, UserRole,
};
use crate::net::{normalize_host_str, SsrfGuard};
use crate::object_store::{
    build_object_store_backend, ObjectStoreBackend, ObjectStoreCredentials, RemoteObjectEntry,
};
use crate::secrets::SecretVault;

type HmacSha256 = Hmac<Sha256>;

// ==================== KDF & Vault Constants ====================

pub const VAULT_MANIFEST_VERSION: u32 = 3;
pub const VAULT_KDF_NAME: &str = "argon2id";
pub const VAULT_KDF_ALG_ID_ARGON2ID: u8 = 1;
pub const ARGON2_M_KIB: u32 = 65_536;
pub const ARGON2_T_COST: u32 = 3;
pub const ARGON2_P_COST: u32 = 4;
pub const ARGON2_OUT_LEN: u32 = 32;
pub const VAULT_SALT_LEN: usize = 32;

pub const MASTER_KEY_LEN: usize = 32;
pub const VAULT_ID_LEN: usize = 16;
pub const PEER_ID_LEN: usize = 16;
pub const PACK_ID_LEN: usize = 16;
pub const XNONCE_LEN: usize = 24;
pub const AEAD_TAG_LEN: usize = 16;
pub const SHA256_LEN: usize = 32;
pub const HMAC_LEN: usize = 32;

pub const MIN_PASSPHRASE_CHARS: usize = 10;
pub const MAX_PASSPHRASE_BYTES: usize = 4_096;

const VAULT_AAD_PREFIX: &[u8; 14] = b"lumi:vault:v3\0";
pub const VAULT_AAD_LEN: usize = 87;

const HKDF_INFO_PACK_AEAD: &[u8] = b"lumi:e2ee:v3:pack-aead";
const HKDF_INFO_BLOB_AEAD: &[u8] = b"lumi:e2ee:v3:blob-aead";
const HKDF_INFO_PATH_HMAC: &[u8] = b"lumi:e2ee:v3:path-hmac";
const HKDF_INFO_HEAD_MAC: &[u8] = b"lumi:e2ee:v3:head-mac";
const HEAD_MAC_PREFIX: &[u8] = b"lumi:head:v3";

const MAX_MANIFEST_JSON_BYTES: usize = 64 * 1024;
const VAULT_MANIFEST_KEY: &str = "vault.json";
const E2EE_CREDENTIALS_VAULT_KEY: &str = "e2ee.credentials";
const MASTER_KEY_VAULT_PREFIX: &str = "e2ee.master_key.";

// ==================== LPK1 Wire Constants ====================

pub const LPK1_MAGIC: [u8; 4] = *b"LPK1";
pub const LPK1_FLAG_DEFLATE: u8 = 0x01;
pub const LPK1_HEADER_LEN: usize = 72;
pub const LPK1_AAD_PREFIX: &[u8; 8] = b"LPK1-AAD";
pub const LPK1_AAD_LEN: usize = 78;
pub const LPK1_CHUNK_PLAINTEXT_LEN: usize = 65_536;
pub const LPK1_MAX_CHUNK_CIPHER_LEN: usize = LPK1_CHUNK_PLAINTEXT_LEN + AEAD_TAG_LEN;
pub const LPK1_MAX_TOTAL_CHUNKS: u32 = 4_096;
pub const LPK1_MAX_UNCOMPRESSED_BYTES: usize = 8 * 1024 * 1024;
pub const LPK1_MAX_COMPRESSED_BYTES: usize = LPK1_MAX_UNCOMPRESSED_BYTES + 65_536;
const LPK1_MAX_SEALED_BYTES: usize = LPK1_HEADER_LEN
    + LPK1_MAX_COMPRESSED_BYTES
    + (LPK1_MAX_TOTAL_CHUNKS as usize) * (4 + AEAD_TAG_LEN);

// ==================== LBLOB1 Wire Constants ====================

pub const LBLOB1_MAGIC: [u8; 4] = *b"LBL1";
pub const LBLOB1_HEADER_LEN: usize = 84;
pub const LBLOB1_AAD_PREFIX: &[u8; 8] = b"LBL1-AAD";
pub const LBLOB1_AAD_LEN: usize = 77;
pub const LBLOB1_FRAME_PLAINTEXT_LEN: usize = 262_144;
pub const LBLOB1_MAX_FRAME_CIPHER_LEN: usize = LBLOB1_FRAME_PLAINTEXT_LEN + AEAD_TAG_LEN;
pub const LBLOB1_MAX_PLAINTEXT_BYTES: u64 = 200 * 1024 * 1024;

// ==================== Sync Batching & Safety Limits ====================

const E2EE_PACK_EVENT_LIMIT: usize = 200;
const E2EE_PACK_TARGET_BYTES: usize = 2 * 1024 * 1024;
const MAX_OUTBOX_PACKS_PER_SYNC: usize = 64;
const MAX_EMPTY_SCAN_PAGES_PER_SYNC: usize = 256;
const MAX_REMOTE_PEERS_PER_SYNC: usize = 256;
const MAX_PACKS_PER_PEER_PER_SYNC: usize = 1_024;
const MAX_BLOBS_PER_SYNC: usize = 256;
const OFFLOAD_BLOB_CRYPTO_THRESHOLD: usize = 1024 * 1024;
const MAX_LAST_ERROR_CHARS: usize = 240;

const REJECTED_MANIFEST_MSG: &str = "Rejected invalid or downgraded E2EE vault manifest";

// ==================== Public Types ====================

/// Returns `true` when the caller is authorized to enable `allow_private_endpoint`
/// for E2EE WebDAV/S3 sync (Gate 1 H7).
pub fn can_allow_private_endpoint(habitat: RuntimeHabitat, role: UserRole) -> bool {
    habitat == RuntimeHabitat::DesktopLocal || role == UserRole::Admin
}

/// Root manifest persisted at `vault.json` (and versioned `vault.<gen>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultManifestV3 {
    pub version: u32,
    pub kdf: String,
    pub m_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub vault_id_hex: String,
    pub wrap_generation: u32,
    pub salt_b64: String,
    pub wrap_nonce_b64: String,
    pub wrapped_master_key_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedVaultManifest {
    pub vault_id: [u8; VAULT_ID_LEN],
    pub vault_id_hex: String,
    pub wrap_generation: u32,
    pub salt: [u8; VAULT_SALT_LEN],
    pub wrap_nonce: [u8; XNONCE_LEN],
    pub wrapped_master_key: [u8; MASTER_KEY_LEN + AEAD_TAG_LEN],
}

impl VaultManifestV3 {
    /// Parses `vault.json` bytes with an upfront byte limit and enforces the strict
    /// Argon2id parameter whitelist before any KDF invocation.
    pub fn parse_and_validate(raw_bytes: &[u8]) -> LumiResult<(Self, ValidatedVaultManifest)> {
        if raw_bytes.len() > MAX_MANIFEST_JSON_BYTES {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                REJECTED_MANIFEST_MSG,
            ));
        }
        let manifest: Self = serde_json::from_slice(raw_bytes)
            .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, REJECTED_MANIFEST_MSG))?;
        let decoded = manifest.validate_strict()?;
        Ok((manifest, decoded))
    }

    /// Strict Argon2id downgrade & structural validation executed BEFORE Argon2 runs.
    pub fn validate_strict(&self) -> LumiResult<ValidatedVaultManifest> {
        if self.version != VAULT_MANIFEST_VERSION
            || self.kdf != VAULT_KDF_NAME
            || self.m_kib != ARGON2_M_KIB
            || self.t_cost != ARGON2_T_COST
            || self.p_cost != ARGON2_P_COST
            || self.wrap_generation == 0
        {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                REJECTED_MANIFEST_MSG,
            ));
        }

        let vault_id = decode_lowercase_hex_array::<VAULT_ID_LEN>(&self.vault_id_hex)
            .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, REJECTED_MANIFEST_MSG))?;

        let salt = decode_base64_exact::<VAULT_SALT_LEN>(&self.salt_b64)
            .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, REJECTED_MANIFEST_MSG))?;

        let wrap_nonce = decode_base64_exact::<XNONCE_LEN>(&self.wrap_nonce_b64)
            .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, REJECTED_MANIFEST_MSG))?;

        let wrapped_master_key =
            decode_base64_exact::<{ MASTER_KEY_LEN + AEAD_TAG_LEN }>(&self.wrapped_master_key_b64)
                .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, REJECTED_MANIFEST_MSG))?;

        Ok(ValidatedVaultManifest {
            vault_id,
            vault_id_hex: self.vault_id_hex.clone(),
            wrap_generation: self.wrap_generation,
            salt,
            wrap_nonce,
            wrapped_master_key,
        })
    }
}

/// The 4 domain-separated HKDF-SHA256 subkeys derived from `K_master` (Gate 1 C2).
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct E2eeVaultKeys {
    vault_id: [u8; VAULT_ID_LEN],
    k_pack_aead: Zeroizing<[u8; 32]>,
    k_blob_aead: Zeroizing<[u8; 32]>,
    k_path_hmac: Zeroizing<[u8; 32]>,
    k_head_mac: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for E2eeVaultKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("E2eeVaultKeys")
            .field("vault_id_hex", &hex::encode(self.vault_id))
            .field("subkeys", &"[REDACTED]")
            .finish()
    }
}

impl E2eeVaultKeys {
    /// Derives the 4 domain-separated E2EE v3 subkeys via `HKDF-SHA256(salt = vault_id, ikm = k_master)`.
    pub fn derive(
        vault_id: [u8; VAULT_ID_LEN],
        k_master: &[u8; MASTER_KEY_LEN],
    ) -> LumiResult<Self> {
        let hk = Hkdf::<Sha256>::new(Some(&vault_id), k_master);
        let k_pack_aead = hkdf_expand_32(&hk, HKDF_INFO_PACK_AEAD)?;
        let k_blob_aead = hkdf_expand_32(&hk, HKDF_INFO_BLOB_AEAD)?;
        let k_path_hmac = hkdf_expand_32(&hk, HKDF_INFO_PATH_HMAC)?;
        let k_head_mac = hkdf_expand_32(&hk, HKDF_INFO_HEAD_MAC)?;
        Ok(Self {
            vault_id,
            k_pack_aead,
            k_blob_aead,
            k_path_hmac,
            k_head_mac,
        })
    }

    pub fn vault_id(&self) -> &[u8; VAULT_ID_LEN] {
        &self.vault_id
    }

    pub fn vault_id_hex(&self) -> String {
        hex::encode(self.vault_id)
    }
}

/// Plaintext JSON payload serialized and deflate-compressed inside an `LPK1` pack.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct E2eePackPayload {
    pub events: Vec<DomainEvent>,
    #[serde(default)]
    pub raw_commands: BTreeMap<String, String>,
}

/// Parsed 72-byte `LPK1` event pack header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lpk1Header {
    pub flags: u8,
    pub vault_id: [u8; VAULT_ID_LEN],
    pub peer_id: [u8; PEER_ID_LEN],
    pub pack_id: [u8; PACK_ID_LEN],
    pub pack_seq: u64,
    pub wrap_generation: u32,
    pub total_chunks: u32,
}

/// Result of sealing an immutable `LPK1` event pack with a freshly minted `pack_id`.
#[derive(Debug, Clone)]
pub struct SealedLpk1Pack {
    pub pack_id: [u8; PACK_ID_LEN],
    pub pack_id_hex: String,
    pub pack_seq: u64,
    pub wrap_generation: u32,
    pub total_chunks: u32,
    pub filename: String,
    pub bytes: Vec<u8>,
}

/// Verified & decrypted `LPK1` event pack.
#[derive(Debug, Clone)]
pub struct OpenedLpk1Pack {
    pub header: Lpk1Header,
    pub peer_id_hex: String,
    pub pack_id_hex: String,
    pub payload: E2eePackPayload,
}

/// Parsed 84-byte `LBLOB1` framed encrypted blob header (Gate 1 H4 opaque `blob_path_hmac`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lblob1Header {
    pub vault_id: [u8; VAULT_ID_LEN],
    pub blob_path_hmac: [u8; HMAC_LEN],
    pub nonce_seed: [u8; 16],
    pub plaintext_len: u64,
    pub total_frames: u32,
    pub wrap_generation: u32,
}

/// Result of encrypting a CAS blob into the 256 KiB framed `LBLOB1` wire format.
#[derive(Debug, Clone)]
pub struct EncryptedLblob1 {
    pub plaintext_sha256: [u8; SHA256_LEN],
    pub plaintext_sha256_hex: String,
    pub blob_path_hmac: [u8; HMAC_LEN],
    pub blob_path_hmac_hex: String,
    pub total_frames: u32,
    pub wrap_generation: u32,
    pub bytes: Vec<u8>,
}

/// Signed per-peer head hint stored at `peers/<peer_hmac>/head.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerHeadManifest {
    pub vault_id_hex: String,
    pub peer_id_hex: String,
    pub latest_pack_seq: u64,
    pub latest_pack_id_hex: String,
    pub updated_at: i64,
    pub mac_hex: String,
}

// ==================== Key Derivation & Vault Manifest Crypto ====================

/// Builds the fixed 87-byte canonical binary AAD for `vault.json` master-key wrapping (Gate 1 M3):
/// `b"lumi:vault:v3\0" (14B) || version_be (4B=3) || alg_id (1B=1) || m_kib_be (4B) ||
///  t_cost_be (4B) || p_cost_be (4B) || out_len_be (4B=32) || vault_id (16B) ||
///  wrap_generation_be (4B) || vault_salt (32B)`.
pub fn canonical_vault_aad(
    vault_id: &[u8; VAULT_ID_LEN],
    wrap_generation: u32,
    vault_salt: &[u8; VAULT_SALT_LEN],
) -> [u8; VAULT_AAD_LEN] {
    let mut aad = [0u8; VAULT_AAD_LEN];
    aad[0..14].copy_from_slice(VAULT_AAD_PREFIX);
    aad[14..18].copy_from_slice(&VAULT_MANIFEST_VERSION.to_be_bytes());
    aad[18] = VAULT_KDF_ALG_ID_ARGON2ID;
    aad[19..23].copy_from_slice(&ARGON2_M_KIB.to_be_bytes());
    aad[23..27].copy_from_slice(&ARGON2_T_COST.to_be_bytes());
    aad[27..31].copy_from_slice(&ARGON2_P_COST.to_be_bytes());
    aad[31..35].copy_from_slice(&ARGON2_OUT_LEN.to_be_bytes());
    aad[35..51].copy_from_slice(vault_id);
    aad[51..55].copy_from_slice(&wrap_generation.to_be_bytes());
    aad[55..87].copy_from_slice(vault_salt);
    aad
}

/// Optional login-password reuse predicate passed by multi-tenant shells (`lumid`).
pub type PasswordReuseChecker<'a> = &'a dyn Fn(&str) -> LumiResult<bool>;

/// Thread-safe login-password reuse predicate evaluated only after old-passphrase authentication
/// succeeds during passphrase rotation (Gate 2 Low 2).
pub type SharedPasswordReuseChecker = Arc<dyn Fn(&str) -> LumiResult<bool> + Send + Sync>;

/// Validates passphrase length (>= 10 Unicode scalar chars, <= 4096 UTF-8 bytes, non-blank)
/// and runs the optional login-password reuse predicate.
pub fn validate_new_passphrase(
    passphrase: &str,
    password_reuse_checker: Option<PasswordReuseChecker<'_>>,
) -> LumiResult<()> {
    if passphrase.len() > MAX_PASSPHRASE_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "E2EE passphrase exceeds maximum allowed length",
        ));
    }
    if passphrase.trim().is_empty() || passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!("E2EE passphrase must be at least {MIN_PASSPHRASE_CHARS} characters long"),
        ));
    }
    if let Some(check_reuse) = password_reuse_checker {
        if check_reuse(passphrase)? {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "E2EE passphrase must differ from your account login password",
            ));
        }
    }
    Ok(())
}

fn validate_unlock_passphrase_bounds(passphrase: &str) -> LumiResult<()> {
    if passphrase.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "E2EE passphrase is required",
        ));
    }
    if passphrase.len() > MAX_PASSPHRASE_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "E2EE passphrase exceeds maximum allowed length",
        ));
    }
    Ok(())
}

/// Derives the 32-byte wrapping key `K_wrap` via Argon2id using exact mandatory parameters.
pub fn derive_wrap_key(
    passphrase: &str,
    salt: &[u8; VAULT_SALT_LEN],
) -> LumiResult<Zeroizing<[u8; MASTER_KEY_LEN]>> {
    let params = Params::new(
        ARGON2_M_KIB,
        ARGON2_T_COST,
        ARGON2_P_COST,
        Some(MASTER_KEY_LEN),
    )
    .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Invalid Argon2id parameters"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; MASTER_KEY_LEN]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, out.as_mut())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Argon2id key derivation failed"))?;
    Ok(out)
}

/// Wraps `k_master` with a freshly generated 32-byte salt and 24-byte `XNonce` into a `VaultManifestV3`.
pub fn wrap_vault_manifest(
    vault_id: [u8; VAULT_ID_LEN],
    wrap_generation: u32,
    k_master: &[u8; MASTER_KEY_LEN],
    passphrase: &str,
) -> LumiResult<VaultManifestV3> {
    if wrap_generation == 0 {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "E2EE wrap_generation must be at least 1",
        ));
    }
    let mut salt = [0u8; VAULT_SALT_LEN];
    let mut wrap_nonce = [0u8; XNONCE_LEN];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut wrap_nonce);

    let k_wrap = derive_wrap_key(passphrase, &salt)?;
    let cipher = XChaCha20Poly1305::new_from_slice(k_wrap.as_slice())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Failed to initialize AEAD cipher"))?;
    let aad = canonical_vault_aad(&vault_id, wrap_generation, &salt);
    let wrapped = cipher
        .encrypt(
            XNonce::from_slice(&wrap_nonce),
            Payload {
                msg: k_master.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Failed to wrap E2EE master key"))?;

    Ok(VaultManifestV3 {
        version: VAULT_MANIFEST_VERSION,
        kdf: VAULT_KDF_NAME.to_owned(),
        m_kib: ARGON2_M_KIB,
        t_cost: ARGON2_T_COST,
        p_cost: ARGON2_P_COST,
        vault_id_hex: hex::encode(vault_id),
        wrap_generation,
        salt_b64: STANDARD.encode(salt),
        wrap_nonce_b64: STANDARD.encode(wrap_nonce),
        wrapped_master_key_b64: STANDARD.encode(wrapped),
    })
}

/// Validates a `VaultManifestV3` strictly (rejecting any parameter downgrade before running Argon2id)
/// and unwraps the 32-byte `K_master`.
pub fn unwrap_vault_manifest(
    manifest: &VaultManifestV3,
    passphrase: &str,
) -> LumiResult<(ValidatedVaultManifest, Zeroizing<[u8; MASTER_KEY_LEN]>)> {
    let decoded = manifest.validate_strict()?;
    let k_wrap = derive_wrap_key(passphrase, &decoded.salt)?;
    let cipher = XChaCha20Poly1305::new_from_slice(k_wrap.as_slice())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Failed to initialize AEAD cipher"))?;
    let aad = canonical_vault_aad(&decoded.vault_id, decoded.wrap_generation, &decoded.salt);
    let plain = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&decoded.wrap_nonce),
                Payload {
                    msg: decoded.wrapped_master_key.as_slice(),
                    aad: &aad,
                },
            )
            .map_err(|_| {
                LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Invalid E2EE passphrase or vault manifest authentication failed",
                )
            })?,
    );
    if plain.len() != MASTER_KEY_LEN {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Unwrapped E2EE master key has invalid length",
        ));
    }
    let mut k_master = Zeroizing::new([0u8; MASTER_KEY_LEN]);
    k_master.copy_from_slice(&plain);
    Ok((decoded, k_master))
}

/// Enforces pinned `vault_id` identity and monotonic `wrap_generation` rollback defense.
pub fn verify_remote_vault_pin(
    remote: &ValidatedVaultManifest,
    pinned_vault_id_hex: Option<&str>,
    min_wrap_generation: u32,
) -> LumiResult<()> {
    if pinned_vault_id_hex.is_some_and(|expected_vid| remote.vault_id_hex != expected_vid) {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Remote E2EE vault_id does not match local pinned vault",
        ));
    }
    if remote.wrap_generation < min_wrap_generation {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Rejected E2EE vault manifest rollback to older wrap_generation",
        ));
    }
    Ok(())
}

// ==================== Path HMACs & Object Key Helpers ====================

/// Computes the full 32-byte opaque peer HMAC: `HMAC-SHA256(k_path_hmac, b"peer:" || peer_id)`.
pub fn compute_peer_hmac_bytes(
    keys: &E2eeVaultKeys,
    peer_id: &[u8; PEER_ID_LEN],
) -> [u8; HMAC_LEN] {
    let mut mac = new_hmac_sha256(keys.k_path_hmac.as_slice());
    mac.update(b"peer:");
    mac.update(peer_id);
    mac.finalize().into_bytes().into()
}

/// Computes the full 64 lowercase hex character peer HMAC (Gate 1 M2).
pub fn compute_peer_hmac(keys: &E2eeVaultKeys, peer_id: &[u8; PEER_ID_LEN]) -> String {
    hex::encode(compute_peer_hmac_bytes(keys, peer_id))
}

fn verify_peer_hmac_ct(
    keys: &E2eeVaultKeys,
    peer_id: &[u8; PEER_ID_LEN],
    expected_peer_hmac_hex: &str,
) -> LumiResult<()> {
    let expected =
        decode_lowercase_hex_array::<HMAC_LEN>(expected_peer_hmac_hex).ok_or_else(|| {
            LumiError::new(
                ErrorCode::CryptoFailed,
                "Invalid E2EE peer HMAC identifier format",
            )
        })?;
    let mut mac = new_hmac_sha256(keys.k_path_hmac.as_slice());
    mac.update(b"peer:");
    mac.update(peer_id);
    mac.verify_slice(&expected).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "E2EE peer HMAC mismatch (possible cross-peer transplant)",
        )
    })
}

/// Computes the opaque 32-byte blob path HMAC:
/// `HMAC-SHA256(k_path_hmac, b"blob:" || plaintext_sha256_bytes)` (Gate 1 H4).
pub fn blob_path_hmac_bytes(
    keys: &E2eeVaultKeys,
    plaintext_sha256_bytes: &[u8; SHA256_LEN],
) -> [u8; HMAC_LEN] {
    let mut mac = new_hmac_sha256(keys.k_path_hmac.as_slice());
    mac.update(b"blob:");
    mac.update(plaintext_sha256_bytes);
    mac.finalize().into_bytes().into()
}

pub fn blob_path_hmac_hex(
    keys: &E2eeVaultKeys,
    plaintext_sha256_bytes: &[u8; SHA256_LEN],
) -> String {
    hex::encode(blob_path_hmac_bytes(keys, plaintext_sha256_bytes))
}

fn verify_blob_path_hmac_ct(
    keys: &E2eeVaultKeys,
    plaintext_sha256_bytes: &[u8; SHA256_LEN],
    header_hmac: &[u8; HMAC_LEN],
) -> LumiResult<()> {
    let mut mac = new_hmac_sha256(keys.k_path_hmac.as_slice());
    mac.update(b"blob:");
    mac.update(plaintext_sha256_bytes);
    mac.verify_slice(header_hmac).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 header blob_path_hmac mismatch",
        )
    })
}

pub fn format_pack_filename(pack_seq: u64, pack_id: &[u8; PACK_ID_LEN]) -> String {
    format!("{pack_seq:016x}_{}.lpk", hex::encode(pack_id))
}

pub fn format_pack_object_key(
    peer_hmac_hex: &str,
    pack_seq: u64,
    pack_id: &[u8; PACK_ID_LEN],
) -> String {
    format!(
        "peers/{peer_hmac_hex}/packs/{}",
        format_pack_filename(pack_seq, pack_id)
    )
}

pub fn format_peer_head_key(peer_hmac_hex: &str) -> String {
    format!("peers/{peer_hmac_hex}/head.json")
}

pub fn format_blob_object_key(blob_hmac_hex: &str) -> String {
    format!("blobs/{blob_hmac_hex}.lblob")
}

pub fn format_versioned_vault_key(wrap_generation: u32) -> String {
    format!("vault.{wrap_generation}.json")
}

/// Strictly parses canonical `<pack_seq_016x>_<pack_id_hex>.lpk` basenames (lowercase hex only).
pub fn parse_pack_filename(filename: &str) -> Option<(u64, [u8; PACK_ID_LEN], String)> {
    if filename.contains('/') || filename.contains('\\') {
        return None;
    }
    let stem = filename.strip_suffix(".lpk")?;
    let (seq_hex, id_hex) = stem.split_once('_')?;
    if !is_lowercase_hex(seq_hex, 16) {
        return None;
    }
    let pack_seq = u64::from_str_radix(seq_hex, 16).ok()?;
    let pack_id = decode_lowercase_hex_array::<PACK_ID_LEN>(id_hex)?;
    Some((pack_seq, pack_id, id_hex.to_owned()))
}

// ==================== LPK1 (72-Byte Header) Event Pack Codec ====================

fn build_lpk1_nonce(pack_id: &[u8; PACK_ID_LEN], chunk_index: u32) -> [u8; XNONCE_LEN] {
    let mut nonce = [0u8; XNONCE_LEN];
    nonce[0..16].copy_from_slice(pack_id);
    nonce[16..24].copy_from_slice(&u64::from(chunk_index).to_be_bytes());
    nonce
}

fn build_lpk1_aad(header: &Lpk1Header, chunk_index: u32, is_final: u8) -> [u8; LPK1_AAD_LEN] {
    let mut aad = [0u8; LPK1_AAD_LEN];
    aad[0..8].copy_from_slice(LPK1_AAD_PREFIX);
    aad[8..24].copy_from_slice(&header.vault_id);
    aad[24..40].copy_from_slice(&header.peer_id);
    aad[40..56].copy_from_slice(&header.pack_id);
    aad[56..64].copy_from_slice(&header.pack_seq.to_be_bytes());
    aad[64..68].copy_from_slice(&header.wrap_generation.to_be_bytes());
    aad[68..72].copy_from_slice(&header.total_chunks.to_be_bytes());
    aad[72..76].copy_from_slice(&chunk_index.to_be_bytes());
    aad[76] = is_final;
    aad[77] = header.flags;
    aad
}

fn encode_lpk1_header(header: &Lpk1Header) -> [u8; LPK1_HEADER_LEN] {
    let mut buf = [0u8; LPK1_HEADER_LEN];
    buf[0..4].copy_from_slice(&LPK1_MAGIC);
    buf[4] = header.flags;
    buf[5..8].copy_from_slice(&[0u8; 3]);
    buf[8..24].copy_from_slice(&header.vault_id);
    buf[24..40].copy_from_slice(&header.peer_id);
    buf[40..56].copy_from_slice(&header.pack_id);
    buf[56..64].copy_from_slice(&header.pack_seq.to_be_bytes());
    buf[64..68].copy_from_slice(&header.wrap_generation.to_be_bytes());
    buf[68..72].copy_from_slice(&header.total_chunks.to_be_bytes());
    buf
}

/// Parses and structurally validates a 72-byte `LPK1` header prefix.
pub fn parse_lpk1_header(bytes: &[u8]) -> LumiResult<Lpk1Header> {
    if bytes.len() < LPK1_HEADER_LEN {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Truncated LPK1 header",
        ));
    }
    if bytes[0..4] != LPK1_MAGIC {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Invalid LPK1 magic bytes",
        ));
    }
    let flags = bytes[4];
    if flags != LPK1_FLAG_DEFLATE || bytes[5..8] != [0u8; 3] {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Unsupported LPK1 header flags or reserved bytes",
        ));
    }
    let mut vault_id = [0u8; VAULT_ID_LEN];
    let mut peer_id = [0u8; PEER_ID_LEN];
    let mut pack_id = [0u8; PACK_ID_LEN];
    vault_id.copy_from_slice(&bytes[8..24]);
    peer_id.copy_from_slice(&bytes[24..40]);
    pack_id.copy_from_slice(&bytes[40..56]);
    let pack_seq = read_be_u64(&bytes[56..64]);
    let wrap_generation = read_be_u32(&bytes[64..68]);
    let total_chunks = read_be_u32(&bytes[68..72]);

    if total_chunks == 0 || total_chunks > LPK1_MAX_TOTAL_CHUNKS {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 total_chunks out of allowed range",
        ));
    }

    Ok(Lpk1Header {
        flags,
        vault_id,
        peer_id,
        pack_id,
        pack_seq,
        wrap_generation,
        total_chunks,
    })
}

/// Seals an `E2eePackPayload` into the 72-byte-header `LPK1` wire format.
/// Always mints a fresh 16-byte CSPRNG `pack_id` internally so a `pack_id` can never be reused (Gate 1 C3).
pub fn seal_lpk1_pack(
    keys: &E2eeVaultKeys,
    peer_id: &[u8; PEER_ID_LEN],
    pack_seq: u64,
    wrap_generation: u32,
    payload: &E2eePackPayload,
) -> LumiResult<SealedLpk1Pack> {
    if wrap_generation == 0 {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 wrap_generation must be at least 1",
        ));
    }
    let json_bytes = Zeroizing::new(serde_json::to_vec(payload)?);
    if json_bytes.len() > LPK1_MAX_UNCOMPRESSED_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "LPK1 JSON payload exceeds 8 MiB limit",
        ));
    }
    seal_lpk1_raw_plaintext(keys, peer_id, pack_seq, wrap_generation, &json_bytes)
}

fn seal_lpk1_raw_plaintext(
    keys: &E2eeVaultKeys,
    peer_id: &[u8; PEER_ID_LEN],
    pack_seq: u64,
    wrap_generation: u32,
    plaintext: &[u8],
) -> LumiResult<SealedLpk1Pack> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(plaintext)?;
    let compressed = Zeroizing::new(encoder.finish()?);
    if compressed.len() > LPK1_MAX_COMPRESSED_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "LPK1 compressed payload exceeds maximum size",
        ));
    }

    let chunk_count_usize = if compressed.is_empty() {
        1
    } else {
        compressed.len().div_ceil(LPK1_CHUNK_PLAINTEXT_LEN)
    };
    let total_chunks = u32::try_from(chunk_count_usize).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "LPK1 pack chunk count overflow",
        )
    })?;
    if total_chunks == 0 || total_chunks > LPK1_MAX_TOTAL_CHUNKS {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "LPK1 pack exceeds maximum chunk count",
        ));
    }

    let mut pack_id = [0u8; PACK_ID_LEN];
    OsRng.fill_bytes(&mut pack_id);

    let header = Lpk1Header {
        flags: LPK1_FLAG_DEFLATE,
        vault_id: keys.vault_id,
        peer_id: *peer_id,
        pack_id,
        pack_seq,
        wrap_generation,
        total_chunks,
    };

    let cipher = XChaCha20Poly1305::new_from_slice(keys.k_pack_aead.as_slice())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Failed to initialize pack AEAD"))?;

    let estimated_len = LPK1_HEADER_LEN + compressed.len() + chunk_count_usize * (4 + AEAD_TAG_LEN);
    let mut out = Vec::with_capacity(estimated_len);
    out.extend_from_slice(&encode_lpk1_header(&header));

    if compressed.is_empty() {
        let nonce = build_lpk1_nonce(&pack_id, 0);
        let aad = build_lpk1_aad(&header, 0, 1);
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &[],
                    aad: &aad,
                },
            )
            .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LPK1 encryption failed"))?;
        let ct_len = u32::try_from(ct.len())
            .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LPK1 chunk length overflow"))?;
        out.extend_from_slice(&ct_len.to_be_bytes());
        out.extend_from_slice(&ct);
    } else {
        for (idx, chunk) in compressed.chunks(LPK1_CHUNK_PLAINTEXT_LEN).enumerate() {
            let chunk_index = u32::try_from(idx).map_err(|_| {
                LumiError::new(ErrorCode::CryptoFailed, "LPK1 chunk index overflow")
            })?;
            let is_final = if chunk_index + 1 == total_chunks {
                1u8
            } else {
                0u8
            };
            let nonce = build_lpk1_nonce(&pack_id, chunk_index);
            let aad = build_lpk1_aad(&header, chunk_index, is_final);
            let ct = cipher
                .encrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: chunk,
                        aad: &aad,
                    },
                )
                .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LPK1 encryption failed"))?;
            let ct_len = u32::try_from(ct.len()).map_err(|_| {
                LumiError::new(ErrorCode::CryptoFailed, "LPK1 chunk length overflow")
            })?;
            out.extend_from_slice(&ct_len.to_be_bytes());
            out.extend_from_slice(&ct);
        }
    }

    let pack_id_hex = hex::encode(pack_id);
    let filename = format_pack_filename(pack_seq, &pack_id);
    Ok(SealedLpk1Pack {
        pack_id,
        pack_id_hex,
        pack_seq,
        wrap_generation,
        total_chunks,
        filename,
        bytes: out,
    })
}

/// Strictly verifies header, filename `(pack_seq, pack_id)` match, full 64-hex `peer_hmac`,
/// `wrap_generation` window (`1..=current_vault_wrap_generation`), every chunk's Poly1305 tag
/// and canonical 78-byte AAD, zero trailing bytes, and bounded deflate inflation (`<= 8 MiB`).
pub fn open_lpk1_pack(
    keys: &E2eeVaultKeys,
    expected_vault_id: &[u8; VAULT_ID_LEN],
    current_vault_wrap_generation: u32,
    expected_peer_hmac_hex: &str,
    expected_filename: &str,
    sealed_bytes: &[u8],
) -> LumiResult<OpenedLpk1Pack> {
    if keys.vault_id != *expected_vault_id {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Vault key identity mismatch",
        ));
    }
    if current_vault_wrap_generation == 0 {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Invalid current vault wrap_generation",
        ));
    }
    if sealed_bytes.len() > LPK1_MAX_SEALED_BYTES {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 pack exceeds maximum allowed wire size",
        ));
    }

    let (file_pack_seq, file_pack_id, file_pack_id_hex) = parse_pack_filename(expected_filename)
        .ok_or_else(|| {
            LumiError::new(ErrorCode::CryptoFailed, "Invalid LPK1 pack filename format")
        })?;

    let header = parse_lpk1_header(sealed_bytes)?;
    if header.vault_id != *expected_vault_id {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 vault_id mismatch",
        ));
    }
    if header.wrap_generation == 0 || header.wrap_generation > current_vault_wrap_generation {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 wrap_generation outside valid vault generation window",
        ));
    }
    if header.pack_seq != file_pack_seq || header.pack_id != file_pack_id {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 header does not match pack filename",
        ));
    }
    verify_peer_hmac_ct(keys, &header.peer_id, expected_peer_hmac_hex)?;

    let cipher = XChaCha20Poly1305::new_from_slice(keys.k_pack_aead.as_slice())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Failed to initialize pack AEAD"))?;

    let mut offset = LPK1_HEADER_LEN;
    let mut compressed = Zeroizing::new(Vec::with_capacity(
        sealed_bytes
            .len()
            .saturating_sub(LPK1_HEADER_LEN)
            .min(LPK1_MAX_COMPRESSED_BYTES),
    ));
    let mut saw_final = false;

    for chunk_index in 0..header.total_chunks {
        let len_end = offset
            .checked_add(4)
            .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, "LPK1 frame offset overflow"))?;
        if len_end > sealed_bytes.len() {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "Truncated LPK1 chunk length frame",
            ));
        }
        let cipher_len = read_be_u32(&sealed_bytes[offset..len_end]) as usize;
        offset = len_end;

        if !(AEAD_TAG_LEN..=LPK1_MAX_CHUNK_CIPHER_LEN).contains(&cipher_len) {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "LPK1 chunk ciphertext length out of bounds",
            ));
        }
        let ct_end = offset
            .checked_add(cipher_len)
            .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, "LPK1 chunk offset overflow"))?;
        if ct_end > sealed_bytes.len() {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "Truncated LPK1 chunk ciphertext",
            ));
        }

        let is_final = if chunk_index + 1 == header.total_chunks {
            1u8
        } else {
            0u8
        };
        let nonce = build_lpk1_nonce(&header.pack_id, chunk_index);
        let aad = build_lpk1_aad(&header, chunk_index, is_final);
        let chunk_plain = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &sealed_bytes[offset..ct_end],
                        aad: &aad,
                    },
                )
                .map_err(|_| {
                    LumiError::new(ErrorCode::CryptoFailed, "LPK1 chunk authentication failed")
                })?,
        );
        let Some(next_compressed_len) = compressed.len().checked_add(chunk_plain.len()) else {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "LPK1 compressed stream exceeds maximum allowed size",
            ));
        };
        if next_compressed_len > LPK1_MAX_COMPRESSED_BYTES {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "LPK1 compressed stream exceeds maximum allowed size",
            ));
        }
        compressed.extend_from_slice(&chunk_plain);
        offset = ct_end;
        if is_final == 1 {
            saw_final = true;
        }
    }

    if offset != sealed_bytes.len() || !saw_final {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 pack contains trailing bytes or missing final chunk",
        ));
    }

    let mut decoder =
        DeflateDecoder::new(compressed.as_slice()).take((LPK1_MAX_UNCOMPRESSED_BYTES + 1) as u64);
    let mut decompressed = Zeroizing::new(Vec::new());
    decoder.read_to_end(&mut decompressed).map_err(|_| {
        LumiError::new(ErrorCode::CryptoFailed, "LPK1 deflate decompression failed")
    })?;
    if decompressed.len() > LPK1_MAX_UNCOMPRESSED_BYTES {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 decompressed payload exceeds 8 MiB limit",
        ));
    }

    let payload: E2eePackPayload = serde_json::from_slice(&decompressed).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "LPK1 decrypted payload is not valid JSON",
        )
    })?;

    Ok(OpenedLpk1Pack {
        peer_id_hex: hex::encode(header.peer_id),
        pack_id_hex: file_pack_id_hex,
        header,
        payload,
    })
}

// ==================== LBLOB1 (84-Byte Header) Framed Blob Codec ====================

fn expected_lblob1_frame_count(plaintext_len: u64) -> LumiResult<u32> {
    if plaintext_len > LBLOB1_MAX_PLAINTEXT_BYTES {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "LBLOB1 plaintext exceeds 200 MiB limit",
        ));
    }
    let frames = if plaintext_len == 0 {
        1u64
    } else {
        plaintext_len.div_ceil(LBLOB1_FRAME_PLAINTEXT_LEN as u64)
    };
    u32::try_from(frames)
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 frame count overflow"))
}

fn build_lblob1_nonce(nonce_seed: &[u8; 16], frame_index: u32) -> [u8; XNONCE_LEN] {
    let mut nonce = [0u8; XNONCE_LEN];
    nonce[0..16].copy_from_slice(nonce_seed);
    nonce[16..24].copy_from_slice(&u64::from(frame_index).to_be_bytes());
    nonce
}

fn build_lblob1_aad(
    header: &Lblob1Header,
    plaintext_sha256: &[u8; SHA256_LEN],
    frame_index: u32,
    is_final: u8,
) -> [u8; LBLOB1_AAD_LEN] {
    let mut aad = [0u8; LBLOB1_AAD_LEN];
    aad[0..8].copy_from_slice(LBLOB1_AAD_PREFIX);
    aad[8..24].copy_from_slice(&header.vault_id);
    aad[24..56].copy_from_slice(plaintext_sha256);
    aad[56..64].copy_from_slice(&header.plaintext_len.to_be_bytes());
    aad[64..68].copy_from_slice(&header.total_frames.to_be_bytes());
    aad[68..72].copy_from_slice(&frame_index.to_be_bytes());
    aad[72..76].copy_from_slice(&header.wrap_generation.to_be_bytes());
    aad[76] = is_final;
    aad
}

fn encode_lblob1_header(header: &Lblob1Header) -> [u8; LBLOB1_HEADER_LEN] {
    let mut buf = [0u8; LBLOB1_HEADER_LEN];
    buf[0..4].copy_from_slice(&LBLOB1_MAGIC);
    buf[4..20].copy_from_slice(&header.vault_id);
    buf[20..52].copy_from_slice(&header.blob_path_hmac);
    buf[52..68].copy_from_slice(&header.nonce_seed);
    buf[68..76].copy_from_slice(&header.plaintext_len.to_be_bytes());
    buf[76..80].copy_from_slice(&header.total_frames.to_be_bytes());
    buf[80..84].copy_from_slice(&header.wrap_generation.to_be_bytes());
    buf
}

/// Parses an 84-byte `LBLOB1` header prefix.
pub fn parse_lblob1_header(bytes: &[u8]) -> LumiResult<Lblob1Header> {
    if bytes.len() < LBLOB1_HEADER_LEN {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Truncated LBLOB1 header",
        ));
    }
    if bytes[0..4] != LBLOB1_MAGIC {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Invalid LBLOB1 magic bytes",
        ));
    }
    let mut vault_id = [0u8; VAULT_ID_LEN];
    let mut blob_path_hmac = [0u8; HMAC_LEN];
    let mut nonce_seed = [0u8; 16];
    vault_id.copy_from_slice(&bytes[4..20]);
    blob_path_hmac.copy_from_slice(&bytes[20..52]);
    nonce_seed.copy_from_slice(&bytes[52..68]);
    let plaintext_len = read_be_u64(&bytes[68..76]);
    let total_frames = read_be_u32(&bytes[76..80]);
    let wrap_generation = read_be_u32(&bytes[80..84]);

    if plaintext_len > LBLOB1_MAX_PLAINTEXT_BYTES {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 plaintext_len exceeds 200 MiB limit",
        ));
    }

    Ok(Lblob1Header {
        vault_id,
        blob_path_hmac,
        nonce_seed,
        plaintext_len,
        total_frames,
        wrap_generation,
    })
}

/// Encrypts a blob in 256 KiB authenticated frames (`LBLOB1`, 84-byte opaque header).
pub fn encrypt_lblob1(
    keys: &E2eeVaultKeys,
    wrap_generation: u32,
    plaintext: &[u8],
) -> LumiResult<EncryptedLblob1> {
    if wrap_generation == 0 {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 wrap_generation must be at least 1",
        ));
    }
    let plaintext_len = plaintext.len() as u64;
    let total_frames = expected_lblob1_frame_count(plaintext_len)?;

    let plaintext_sha256: [u8; SHA256_LEN] = Sha256::digest(plaintext).into();
    let blob_path_hmac = blob_path_hmac_bytes(keys, &plaintext_sha256);

    let mut nonce_seed = [0u8; 16];
    OsRng.fill_bytes(&mut nonce_seed);

    let header = Lblob1Header {
        vault_id: keys.vault_id,
        blob_path_hmac,
        nonce_seed,
        plaintext_len,
        total_frames,
        wrap_generation,
    };

    let cipher = XChaCha20Poly1305::new_from_slice(keys.k_blob_aead.as_slice())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Failed to initialize blob AEAD"))?;

    let frame_overhead = (total_frames as usize)
        .checked_mul(4 + AEAD_TAG_LEN)
        .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 size overflow"))?;
    let total_wire_len = LBLOB1_HEADER_LEN
        .checked_add(plaintext.len())
        .and_then(|v| v.checked_add(frame_overhead))
        .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 size overflow"))?;
    let mut out = Vec::with_capacity(total_wire_len);
    out.extend_from_slice(&encode_lblob1_header(&header));

    if plaintext.is_empty() {
        let nonce = build_lblob1_nonce(&nonce_seed, 0);
        let aad = build_lblob1_aad(&header, &plaintext_sha256, 0, 1);
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &[],
                    aad: &aad,
                },
            )
            .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 encryption failed"))?;
        let ct_len = u32::try_from(ct.len())
            .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 frame length overflow"))?;
        out.extend_from_slice(&ct_len.to_be_bytes());
        out.extend_from_slice(&ct);
    } else {
        for (idx, chunk) in plaintext.chunks(LBLOB1_FRAME_PLAINTEXT_LEN).enumerate() {
            let frame_index = u32::try_from(idx).map_err(|_| {
                LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 frame index overflow")
            })?;
            let is_final = if frame_index + 1 == total_frames {
                1u8
            } else {
                0u8
            };
            let nonce = build_lblob1_nonce(&nonce_seed, frame_index);
            let aad = build_lblob1_aad(&header, &plaintext_sha256, frame_index, is_final);
            let ct = cipher
                .encrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: chunk,
                        aad: &aad,
                    },
                )
                .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 encryption failed"))?;
            let ct_len = u32::try_from(ct.len()).map_err(|_| {
                LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 frame length overflow")
            })?;
            out.extend_from_slice(&ct_len.to_be_bytes());
            out.extend_from_slice(&ct);
        }
    }

    Ok(EncryptedLblob1 {
        plaintext_sha256,
        plaintext_sha256_hex: hex::encode(plaintext_sha256),
        blob_path_hmac,
        blob_path_hmac_hex: hex::encode(blob_path_hmac),
        total_frames,
        wrap_generation,
        bytes: out,
    })
}

/// Strictly verifies header, `blob_path_hmac`, exact wire size (defeating fake-length OOM),
/// `wrap_generation` window (`1..=current_wrap_gen`), every 256 KiB frame's Poly1305 tag and
/// 77-byte AAD bound to `expected_plaintext_sha256`, zero trailing bytes, exact `plaintext_len`,
/// and final `Sha256(plaintext) == expected_plaintext_sha256`.
pub fn decrypt_lblob1(
    keys: &E2eeVaultKeys,
    expected_vault_id: &[u8; VAULT_ID_LEN],
    current_wrap_gen: u32,
    expected_plaintext_sha256: &[u8; SHA256_LEN],
    encrypted_bytes: &[u8],
) -> LumiResult<Vec<u8>> {
    if keys.vault_id != *expected_vault_id {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Vault key identity mismatch",
        ));
    }
    if current_wrap_gen == 0 {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Invalid current vault wrap_generation",
        ));
    }

    let header = parse_lblob1_header(encrypted_bytes)?;
    if header.vault_id != *expected_vault_id {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 vault_id mismatch",
        ));
    }
    if header.wrap_generation == 0 || header.wrap_generation > current_wrap_gen {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 wrap_generation outside valid vault generation window",
        ));
    }
    verify_blob_path_hmac_ct(keys, expected_plaintext_sha256, &header.blob_path_hmac)?;

    let expected_frames = expected_lblob1_frame_count(header.plaintext_len)
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 plaintext_len invalid"))?;
    if header.total_frames != expected_frames {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 total_frames does not match plaintext_len",
        ));
    }

    // Exact wire-length guard before allocating plaintext output buffer (prevents OOM from
    // attacker-inflated header.plaintext_len on small truncated payloads).
    let expected_wire_len_u64 = (LBLOB1_HEADER_LEN as u64)
        .checked_add(header.plaintext_len)
        .and_then(|v| v.checked_add(u64::from(header.total_frames) * (4 + AEAD_TAG_LEN as u64)))
        .ok_or_else(|| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 wire length overflow"))?;
    if encrypted_bytes.len() as u64 != expected_wire_len_u64 {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 payload length mismatch (truncated or trailing bytes)",
        ));
    }

    let cipher = XChaCha20Poly1305::new_from_slice(keys.k_blob_aead.as_slice())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Failed to initialize blob AEAD"))?;

    let plaintext_cap = usize::try_from(header.plaintext_len)
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 length overflow"))?;
    let mut plaintext = Vec::with_capacity(plaintext_cap);
    let mut hasher = Sha256::new();
    let mut offset = LBLOB1_HEADER_LEN;
    let mut saw_final = false;

    for frame_index in 0..header.total_frames {
        let len_end = offset.checked_add(4).ok_or_else(|| {
            LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 frame offset overflow")
        })?;
        if len_end > encrypted_bytes.len() {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "Truncated LBLOB1 frame length prefix",
            ));
        }
        let cipher_len = read_be_u32(&encrypted_bytes[offset..len_end]) as usize;
        offset = len_end;

        if !(AEAD_TAG_LEN..=LBLOB1_MAX_FRAME_CIPHER_LEN).contains(&cipher_len) {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "LBLOB1 frame ciphertext length out of bounds",
            ));
        }
        let ct_end = offset.checked_add(cipher_len).ok_or_else(|| {
            LumiError::new(ErrorCode::CryptoFailed, "LBLOB1 frame offset overflow")
        })?;
        if ct_end > encrypted_bytes.len() {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "Truncated LBLOB1 frame ciphertext",
            ));
        }

        let is_final = if frame_index + 1 == header.total_frames {
            1u8
        } else {
            0u8
        };
        let nonce = build_lblob1_nonce(&header.nonce_seed, frame_index);
        let aad = build_lblob1_aad(&header, expected_plaintext_sha256, frame_index, is_final);
        let frame_plain = cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &encrypted_bytes[offset..ct_end],
                    aad: &aad,
                },
            )
            .map_err(|_| {
                LumiError::new(
                    ErrorCode::CryptoFailed,
                    "LBLOB1 frame authentication failed",
                )
            })?;

        if is_final == 0 && frame_plain.len() != LBLOB1_FRAME_PLAINTEXT_LEN {
            return Err(LumiError::new(
                ErrorCode::CryptoFailed,
                "Non-final LBLOB1 frame has unexpected plaintext size",
            ));
        }

        hasher.update(&frame_plain);
        plaintext.extend_from_slice(&frame_plain);
        offset = ct_end;
        if is_final == 1 {
            saw_final = true;
        }
    }

    if offset != encrypted_bytes.len()
        || !saw_final
        || plaintext.len() as u64 != header.plaintext_len
    {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 decrypted byte count or framing mismatch",
        ));
    }

    let actual_sha256: [u8; SHA256_LEN] = hasher.finalize().into();
    if !constant_time_eq_32(&actual_sha256, expected_plaintext_sha256) {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "LBLOB1 decrypted SHA-256 verification failed",
        ));
    }

    Ok(plaintext)
}

// ==================== Signed Peer Head Manifest ====================

fn compute_peer_head_mac(
    keys: &E2eeVaultKeys,
    vault_id: &[u8; VAULT_ID_LEN],
    peer_id: &[u8; PEER_ID_LEN],
    latest_pack_seq: u64,
    latest_pack_id: &[u8; PACK_ID_LEN],
    updated_at: i64,
) -> HmacSha256 {
    let mut mac = new_hmac_sha256(keys.k_head_mac.as_slice());
    mac.update(HEAD_MAC_PREFIX);
    mac.update(vault_id);
    mac.update(peer_id);
    mac.update(&latest_pack_seq.to_be_bytes());
    mac.update(latest_pack_id);
    mac.update(&updated_at.to_be_bytes());
    mac
}

pub fn build_peer_head_manifest(
    keys: &E2eeVaultKeys,
    peer_id: &[u8; PEER_ID_LEN],
    latest_pack_seq: u64,
    latest_pack_id: &[u8; PACK_ID_LEN],
    updated_at: i64,
) -> PeerHeadManifest {
    let mac_bytes: [u8; HMAC_LEN] = compute_peer_head_mac(
        keys,
        &keys.vault_id,
        peer_id,
        latest_pack_seq,
        latest_pack_id,
        updated_at,
    )
    .finalize()
    .into_bytes()
    .into();
    PeerHeadManifest {
        vault_id_hex: hex::encode(keys.vault_id),
        peer_id_hex: hex::encode(peer_id),
        latest_pack_seq,
        latest_pack_id_hex: hex::encode(latest_pack_id),
        updated_at,
        mac_hex: hex::encode(mac_bytes),
    }
}

/// Parses and verifies `peers/<peer_hmac>/head.json` using constant-time HMAC-SHA256 verification.
pub fn verify_peer_head_manifest(
    keys: &E2eeVaultKeys,
    expected_vault_id: &[u8; VAULT_ID_LEN],
    expected_peer_hmac_hex: &str,
    raw_bytes: &[u8],
) -> LumiResult<PeerHeadManifest> {
    if keys.vault_id != *expected_vault_id {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Vault key identity mismatch",
        ));
    }
    if raw_bytes.len() > MAX_MANIFEST_JSON_BYTES {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Remote peer head manifest exceeds size limit",
        ));
    }
    let head: PeerHeadManifest = serde_json::from_slice(raw_bytes).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "Malformed remote peer head manifest",
        )
    })?;

    let vault_id =
        decode_lowercase_hex_array::<VAULT_ID_LEN>(&head.vault_id_hex).ok_or_else(|| {
            LumiError::new(
                ErrorCode::CryptoFailed,
                "Invalid vault_id in remote peer head manifest",
            )
        })?;
    if vault_id != *expected_vault_id {
        return Err(LumiError::new(
            ErrorCode::CryptoFailed,
            "Remote peer head manifest vault_id mismatch",
        ));
    }

    let peer_id =
        decode_lowercase_hex_array::<PEER_ID_LEN>(&head.peer_id_hex).ok_or_else(|| {
            LumiError::new(
                ErrorCode::CryptoFailed,
                "Invalid peer_id in remote peer head manifest",
            )
        })?;
    verify_peer_hmac_ct(keys, &peer_id, expected_peer_hmac_hex)?;

    let latest_pack_id = decode_lowercase_hex_array::<PACK_ID_LEN>(&head.latest_pack_id_hex)
        .ok_or_else(|| {
            LumiError::new(
                ErrorCode::CryptoFailed,
                "Invalid latest_pack_id in remote peer head manifest",
            )
        })?;
    let expected_mac = decode_lowercase_hex_array::<HMAC_LEN>(&head.mac_hex).ok_or_else(|| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "Invalid MAC format in remote peer head manifest",
        )
    })?;

    let mac = compute_peer_head_mac(
        keys,
        &vault_id,
        &peer_id,
        head.latest_pack_seq,
        &latest_pack_id,
        head.updated_at,
    );
    mac.verify_slice(&expected_mac).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "Remote peer head manifest HMAC verification failed",
        )
    })?;

    Ok(head)
}

// ==================== Origin-Bound Credentials & SecretVault ====================

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct StoredE2eeCredentials {
    origin: String,
    access_key_or_user: Option<String>,
    secret_key_or_password: Option<String>,
}

impl std::fmt::Debug for StoredE2eeCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredE2eeCredentials")
            .field("origin", &self.origin)
            .field("has_secret", &self.has_any_secret())
            .finish()
    }
}

impl StoredE2eeCredentials {
    fn has_any_secret(&self) -> bool {
        self.access_key_or_user
            .as_deref()
            .is_some_and(|v| !v.is_empty())
            || self
                .secret_key_or_password
                .as_deref()
                .is_some_and(|v| !v.is_empty())
    }

    fn to_object_store_creds(&self) -> ObjectStoreCredentials {
        ObjectStoreCredentials {
            access_key_or_user: self.access_key_or_user.clone(),
            secret_key_or_password: self.secret_key_or_password.clone(),
        }
    }
}

pub fn master_key_vault_entry_name(vault_id_hex: &str) -> String {
    format!("{MASTER_KEY_VAULT_PREFIX}{vault_id_hex}")
}

fn cache_master_key(
    vault: &SecretVault,
    vault_id_hex: &str,
    k_master: &[u8; MASTER_KEY_LEN],
) -> LumiResult<()> {
    let encoded = Zeroizing::new(hex::encode(k_master));
    vault.put(&master_key_vault_entry_name(vault_id_hex), &encoded)
}

fn load_cached_master_key(
    vault: &SecretVault,
    vault_id_hex: &str,
) -> LumiResult<Option<Zeroizing<[u8; MASTER_KEY_LEN]>>> {
    let Some(raw) = vault.get(&master_key_vault_entry_name(vault_id_hex))? else {
        return Ok(None);
    };
    let raw = Zeroizing::new(raw);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let bytes = decode_lowercase_hex_array::<MASTER_KEY_LEN>(trimmed).ok_or_else(|| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "Cached E2EE master key in SecretVault is corrupted",
        )
    })?;
    Ok(Some(Zeroizing::new(bytes)))
}

fn read_stored_credentials(vault: &SecretVault) -> LumiResult<Option<StoredE2eeCredentials>> {
    let Some(raw) = vault.get(E2EE_CREDENTIALS_VAULT_KEY)? else {
        return Ok(None);
    };
    let raw = Zeroizing::new(raw);
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let parsed: StoredE2eeCredentials = serde_json::from_str(&raw).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "Stored E2EE credentials entry in SecretVault is corrupted",
        )
    })?;
    Ok(Some(parsed))
}

fn write_stored_credentials(
    vault: &SecretVault,
    creds: Option<&StoredE2eeCredentials>,
) -> LumiResult<()> {
    match creds {
        Some(entry) if entry.has_any_secret() => {
            let serialized = Zeroizing::new(serde_json::to_string(entry)?);
            vault.put(E2EE_CREDENTIALS_VAULT_KEY, &serialized)
        }
        _ => {
            let _ = vault.remove(E2EE_CREDENTIALS_VAULT_KEY)?;
            Ok(())
        }
    }
}

fn load_credentials_for_origin(
    vault: &SecretVault,
    expected_origin: &str,
) -> LumiResult<ObjectStoreCredentials> {
    let Some(stored) = read_stored_credentials(vault)? else {
        return Ok(ObjectStoreCredentials::default());
    };
    if !stored.has_any_secret() {
        return Ok(ObjectStoreCredentials::default());
    }
    if stored.origin != expected_origin {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Stored E2EE credentials do not match configured endpoint origin; re-enter credentials",
        ));
    }
    Ok(stored.to_object_store_creds())
}

fn resolve_credentials_for_configure(
    existing: Option<StoredE2eeCredentials>,
    previous_config_origin: Option<&str>,
    new_origin: &str,
    req: &ConfigureE2eeRequest,
) -> LumiResult<Option<StoredE2eeCredentials>> {
    let existing_has_secret = existing
        .as_ref()
        .is_some_and(StoredE2eeCredentials::has_any_secret);
    let stored_origin_differs = existing
        .as_ref()
        .is_some_and(|e| e.has_any_secret() && e.origin != new_origin);
    let config_origin_differs = previous_config_origin.is_some_and(|prev| prev != new_origin);
    let origin_changed = stored_origin_differs || (existing_has_secret && config_origin_differs);

    let req_user = normalize_optional_credential(req.access_key_or_user.as_deref());
    let req_secret = normalize_optional_credential(req.secret_key_or_password.as_deref());

    if origin_changed {
        if let Some(Some(secret)) = req_secret {
            return Ok(Some(StoredE2eeCredentials {
                origin: new_origin.to_owned(),
                access_key_or_user: req_user.flatten(),
                secret_key_or_password: Some(secret),
            }));
        }
        if req.enabled {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Changing the E2EE endpoint origin requires re-entering storage credentials",
            ));
        }
        return Ok(None);
    }

    let prev_user = existing.as_ref().and_then(|e| e.access_key_or_user.clone());
    let prev_secret = existing
        .as_ref()
        .and_then(|e| e.secret_key_or_password.clone());

    let final_user = req_user.unwrap_or(prev_user);
    let final_secret = req_secret.unwrap_or(prev_secret);

    let candidate = StoredE2eeCredentials {
        origin: new_origin.to_owned(),
        access_key_or_user: final_user,
        secret_key_or_password: final_secret,
    };
    if candidate.has_any_secret() {
        Ok(Some(candidate))
    } else {
        Ok(None)
    }
}

/// Returns `None` when field was omitted, `Some(None)` when explicitly cleared to empty,
/// and `Some(Some(value))` when a non-empty value was provided.
fn normalize_optional_credential(raw: Option<&str>) -> Option<Option<String>> {
    raw.map(|v| {
        if v.is_empty() {
            None
        } else {
            Some(v.to_owned())
        }
    })
}

/// Computes the canonical endpoint origin string used to bind stored credentials (Gate 1 H7).
pub fn canonical_endpoint_origin(
    backend: E2eeBackendKind,
    endpoint_url: &str,
    bucket_or_root: &str,
) -> LumiResult<String> {
    let trimmed = endpoint_url.trim();
    if backend == E2eeBackendKind::Memory {
        return Ok(format!("memory://{trimmed}/{}", bucket_or_root.trim()));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| LumiError::new(ErrorCode::ValidationFailed, "Invalid E2EE endpoint URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(LumiError::new(
            ErrorCode::SsrfBlocked,
            "E2EE endpoint URL must use http or https",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(LumiError::new(
            ErrorCode::SsrfBlocked,
            "Credentials in E2EE endpoint URL are forbidden",
        ));
    }
    let raw_host = parsed.host_str().ok_or_else(|| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "E2EE endpoint URL is missing host",
        )
    })?;
    let host = normalize_host_str(raw_host);
    if host.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "E2EE endpoint URL host cannot be empty",
        ));
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    if host.contains(':') {
        Ok(format!("{}://[{host}]:{port}", parsed.scheme()))
    } else {
        Ok(format!("{}://{host}:{port}", parsed.scheme()))
    }
}

/// Validates S3 bucket names per Gate 1 H7: `^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$` without `..`.
pub fn is_valid_s3_bucket_name(bucket: &str) -> bool {
    let bytes = bucket.as_bytes();
    if !(3..=63).contains(&bytes.len()) {
        return false;
    }
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    if bucket.contains("..") {
        return false;
    }
    bytes.iter().all(|&b| is_alnum(b) || b == b'.' || b == b'-')
}

fn is_valid_s3_region(region: &str) -> bool {
    let bytes = region.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_valid_webdav_root(root: &str) -> bool {
    !root.contains("..") && !root.contains('\\') && !root.chars().any(char::is_control)
}

fn is_cloud_metadata_host_or_ip(host: &str) -> bool {
    if matches!(
        host,
        "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "metadata.azure.com"
            | "169.254.169.254"
            | "169.254.170.2"
            | "100.100.100.200"
    ) {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_cloud_metadata_ip(ip);
    }
    false
}

fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
    let is_meta_v4 = |v4: Ipv4Addr| v4.is_link_local() || v4 == Ipv4Addr::new(100, 100, 100, 200);
    match ip {
        IpAddr::V4(v4) => is_meta_v4(v4),
        IpAddr::V6(v6) => {
            if v6.is_unicast_link_local()
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
            {
                return true;
            }
            if v6.to_ipv4_mapped().is_some_and(is_meta_v4) {
                return true;
            }
            let segs = v6.segments();
            let nat64 = (segs[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0])
                || (segs[0..3] == [0x0064, 0xff9b, 0x0001]);
            if nat64 {
                let [a, b] = segs[6].to_be_bytes();
                let [c, d] = segs[7].to_be_bytes();
                if is_meta_v4(Ipv4Addr::new(a, b, c, d)) {
                    return true;
                }
            }
            if segs[0] == 0x2002 {
                let [a, b] = segs[1].to_be_bytes();
                let [c, d] = segs[2].to_be_bytes();
                if is_meta_v4(Ipv4Addr::new(a, b, c, d)) {
                    return true;
                }
            }
            false
        }
    }
}

fn validate_endpoint_and_bucket(
    guard: &SsrfGuard,
    backend: E2eeBackendKind,
    endpoint_url: &str,
    bucket_or_root: &str,
    region: Option<&str>,
    allow_private_endpoint: bool,
) -> LumiResult<()> {
    match backend {
        E2eeBackendKind::Memory => {
            if !is_valid_webdav_root(bucket_or_root) {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Invalid memory E2EE namespace",
                ));
            }
            Ok(())
        }
        E2eeBackendKind::WebDav | E2eeBackendKind::S3 => {
            let parsed = Url::parse(endpoint_url).map_err(|_| {
                LumiError::new(ErrorCode::ValidationFailed, "Invalid E2EE endpoint URL")
            })?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(LumiError::new(
                    ErrorCode::SsrfBlocked,
                    "E2EE endpoint URL must use http or https",
                ));
            }
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(LumiError::new(
                    ErrorCode::SsrfBlocked,
                    "Credentials in E2EE endpoint URL are forbidden",
                ));
            }
            let host = normalize_host_str(parsed.host_str().unwrap_or(""));
            if host.is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "E2EE endpoint URL host cannot be empty",
                ));
            }
            let port = parsed.port_or_known_default().unwrap_or(80);
            if !guard.is_allowlisted(&host, port) {
                if is_cloud_metadata_host_or_ip(&host) {
                    return Err(LumiError::new(
                        ErrorCode::SsrfBlocked,
                        "Cloud metadata endpoints are blocked by SSRF policy",
                    ));
                }
                if !allow_private_endpoint {
                    let _ = guard.validate_url_syntax(endpoint_url)?;
                }
            }

            if backend == E2eeBackendKind::S3 {
                if !is_valid_s3_bucket_name(bucket_or_root) {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Invalid S3 bucket name",
                    ));
                }
                if region.is_some_and(|reg| !is_valid_s3_region(reg)) {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Invalid S3 region name",
                    ));
                }
            } else if !is_valid_webdav_root(bucket_or_root) {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Invalid WebDAV root path",
                ));
            }
            Ok(())
        }
    }
}

// ==================== Operational SQLite Helpers ====================

#[derive(Debug, Clone)]
struct E2eeConfigRow {
    enabled: bool,
    backend: E2eeBackendKind,
    endpoint_url: String,
    bucket_or_root: String,
    region: Option<String>,
    allow_private_endpoint: bool,
    store_epoch: Option<String>,
    vault_id_hex: Option<String>,
    local_peer_id_hex: Option<String>,
    min_wrap_generation: u32,
    last_pushed_local_seq: i64,
    last_synced_at: Option<i64>,
    last_error: Option<String>,
}

impl Default for E2eeConfigRow {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: E2eeBackendKind::WebDav,
            endpoint_url: String::new(),
            bucket_or_root: String::new(),
            region: None,
            allow_private_endpoint: false,
            store_epoch: None,
            vault_id_hex: None,
            local_peer_id_hex: None,
            min_wrap_generation: 0,
            last_pushed_local_seq: 0,
            last_synced_at: None,
            last_error: None,
        }
    }
}

struct PendingOutboxRow {
    pack_seq: u64,
    pack_id: [u8; PACK_ID_LEN],
    max_local_seq: i64,
    sealed_bytes: Vec<u8>,
}

fn read_e2ee_config(store: &UserStore) -> LumiResult<E2eeConfigRow> {
    store.with_connection(|conn| {
        let row = conn
            .query_row(
                "SELECT enabled, backend, endpoint_url, bucket_or_root, region,
                        allow_private_endpoint, store_epoch, vault_id_hex, local_peer_id_hex,
                        min_wrap_generation, last_pushed_local_seq, last_synced_at, last_error
                 FROM e2ee_config
                 WHERE singleton_id = 1",
                [],
                |r| {
                    let enabled: i64 = r.get(0)?;
                    let backend_raw: String = r.get(1)?;
                    let endpoint_url: String = r.get(2)?;
                    let bucket_or_root: String = r.get(3)?;
                    let region: Option<String> = r.get(4)?;
                    let allow_private: i64 = r.get(5)?;
                    let store_epoch: Option<String> = r.get(6)?;
                    let vault_id_hex: Option<String> = r.get(7)?;
                    let local_peer_id_hex: Option<String> = r.get(8)?;
                    let min_wrap_gen: i64 = r.get(9)?;
                    let last_pushed_local_seq: i64 = r.get(10)?;
                    let last_synced_at: Option<i64> = r.get(11)?;
                    let last_error: Option<String> = r.get(12)?;
                    Ok((
                        enabled != 0,
                        E2eeBackendKind::parse(&backend_raw),
                        endpoint_url,
                        bucket_or_root,
                        region,
                        allow_private != 0,
                        store_epoch,
                        vault_id_hex,
                        local_peer_id_hex,
                        min_wrap_gen,
                        last_pushed_local_seq,
                        last_synced_at,
                        last_error,
                    ))
                },
            )
            .optional()?;

        match row {
            None => Ok(E2eeConfigRow::default()),
            Some((
                enabled,
                backend,
                endpoint_url,
                bucket_or_root,
                region,
                allow_private_endpoint,
                store_epoch,
                vault_id_hex,
                local_peer_id_hex,
                min_wrap_gen_raw,
                last_pushed_local_seq,
                last_synced_at,
                last_error,
            )) => {
                let min_wrap_generation = u32::try_from(min_wrap_gen_raw).map_err(|_| {
                    LumiError::new(
                        ErrorCode::CryptoFailed,
                        "Corrupted min_wrap_generation in local e2ee_config",
                    )
                })?;
                Ok(E2eeConfigRow {
                    enabled,
                    backend,
                    endpoint_url,
                    bucket_or_root,
                    region,
                    allow_private_endpoint,
                    store_epoch,
                    vault_id_hex,
                    local_peer_id_hex,
                    min_wrap_generation,
                    last_pushed_local_seq,
                    last_synced_at,
                    last_error,
                })
            }
        }
    })
}

fn upsert_e2ee_config(store: &UserStore, cfg: &E2eeConfigRow) -> LumiResult<()> {
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT INTO e2ee_config (
                singleton_id, enabled, backend, endpoint_url, bucket_or_root, region,
                allow_private_endpoint, store_epoch, vault_id_hex, local_peer_id_hex,
                min_wrap_generation, last_pushed_local_seq, last_synced_at, last_error
             ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(singleton_id) DO UPDATE SET
                enabled = excluded.enabled,
                backend = excluded.backend,
                endpoint_url = excluded.endpoint_url,
                bucket_or_root = excluded.bucket_or_root,
                region = excluded.region,
                allow_private_endpoint = excluded.allow_private_endpoint,
                store_epoch = excluded.store_epoch,
                vault_id_hex = excluded.vault_id_hex,
                local_peer_id_hex = excluded.local_peer_id_hex,
                min_wrap_generation = MAX(e2ee_config.min_wrap_generation, excluded.min_wrap_generation),
                last_pushed_local_seq = excluded.last_pushed_local_seq,
                last_synced_at = excluded.last_synced_at,
                last_error = excluded.last_error",
            params![
                i64::from(cfg.enabled),
                cfg.backend.as_str(),
                cfg.endpoint_url,
                cfg.bucket_or_root,
                cfg.region,
                i64::from(cfg.allow_private_endpoint),
                cfg.store_epoch,
                cfg.vault_id_hex,
                cfg.local_peer_id_hex,
                i64::from(cfg.min_wrap_generation),
                cfg.last_pushed_local_seq,
                cfg.last_synced_at,
                cfg.last_error,
            ],
        )?;
        Ok(())
    })
}

fn record_sync_error(store: &UserStore, err: &LumiError) {
    let message = sanitize_error_message(err);
    let _ = store.with_immediate_tx(|tx| {
        tx.execute(
            "UPDATE e2ee_config SET last_error = ?1 WHERE singleton_id = 1",
            params![message],
        )?;
        Ok(())
    });
}

fn ensure_epoch_and_local_peer(
    store: &UserStore,
    current_epoch: &str,
) -> LumiResult<([u8; PEER_ID_LEN], i64)> {
    store.with_immediate_tx(|tx| {
        let (stored_epoch, stored_peer_hex, stored_pushed_seq): (
            Option<String>,
            Option<String>,
            i64,
        ) = tx.query_row(
            "SELECT store_epoch, local_peer_id_hex, last_pushed_local_seq
             FROM e2ee_config WHERE singleton_id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;

        let existing_peer = stored_peer_hex
            .as_deref()
            .and_then(decode_lowercase_hex_array::<PEER_ID_LEN>);
        let epoch_matches = stored_epoch.as_deref() == Some(current_epoch);

        if let Some(peer_id) = existing_peer {
            if epoch_matches {
                return Ok((peer_id, stored_pushed_seq));
            }
            if stored_epoch.is_none() && stored_pushed_seq == 0 {
                tx.execute(
                    "UPDATE e2ee_config SET store_epoch = ?1 WHERE singleton_id = 1",
                    params![current_epoch],
                )?;
                return Ok((peer_id, 0));
            }
        }

        // Gate 1 H5: rotate local_peer_id, reset last_pushed_local_seq, and clear prior epoch's
        // outbox so a backup-restored / forked store never collides on (peer_id, pack_seq).
        let new_peer_id = random_bytes_16();
        let new_peer_hex = hex::encode(new_peer_id);
        tx.execute("DELETE FROM e2ee_outbox", [])?;
        tx.execute(
            "UPDATE e2ee_config
             SET store_epoch = ?1, local_peer_id_hex = ?2, last_pushed_local_seq = 0
             WHERE singleton_id = 1",
            params![current_epoch, new_peer_hex],
        )?;
        tracing::info!(
            rotated = existing_peer.is_some(),
            "Initialized/rotated local E2EE peer identity for store_epoch"
        );
        Ok((new_peer_id, 0))
    })
}

fn load_pending_outbox_rows(store: &UserStore) -> LumiResult<Vec<PendingOutboxRow>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT pack_seq, pack_id_hex, max_local_seq, sealed_bytes
             FROM e2ee_outbox
             WHERE uploaded = 0
             ORDER BY pack_seq ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        let mut pending = Vec::new();
        for item in rows {
            let (seq_raw, id_hex, max_local_seq, sealed_bytes) = item?;
            let pack_seq = u64::try_from(seq_raw).map_err(|_| {
                LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Corrupted negative pack_seq in e2ee_outbox",
                )
            })?;
            let pack_id = decode_lowercase_hex_array::<PACK_ID_LEN>(&id_hex).ok_or_else(|| {
                LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Corrupted pack_id_hex in e2ee_outbox",
                )
            })?;
            let header = parse_lpk1_header(&sealed_bytes)?;
            if header.pack_seq != pack_seq || header.pack_id != pack_id {
                return Err(LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Stored e2ee_outbox sealed_bytes header mismatch",
                ));
            }
            pending.push(PendingOutboxRow {
                pack_seq,
                pack_id,
                max_local_seq,
                sealed_bytes,
            });
        }
        Ok(pending)
    })
}

fn next_outbox_pack_seq(
    store: &UserStore,
    my_peer_hmac_hex: &str,
    max_remote_own_seq: u64,
) -> LumiResult<u64> {
    store.with_connection(|conn| {
        let max_outbox: Option<i64> =
            conn.query_row("SELECT MAX(pack_seq) FROM e2ee_outbox", [], |r| r.get(0))?;
        let max_recovered: Option<i64> = conn.query_row(
            "SELECT MAX(pack_seq) FROM e2ee_processed_packs WHERE peer_hmac_hex = ?1",
            params![my_peer_hmac_hex],
            |r| r.get(0),
        )?;
        let outbox_seq = u64::try_from(max_outbox.unwrap_or(0))
            .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "Invalid E2EE outbox pack_seq"))?;
        let recovered_seq = u64::try_from(max_recovered.unwrap_or(0)).map_err(|_| {
            LumiError::new(ErrorCode::CryptoFailed, "Invalid E2EE processed pack_seq")
        })?;
        let max_seq = outbox_seq.max(recovered_seq).max(max_remote_own_seq);
        let next = max_seq.checked_add(1).ok_or_else(|| {
            LumiError::new(ErrorCode::CryptoFailed, "E2EE pack_seq integer overflow")
        })?;
        i64::try_from(next).map_err(|_| {
            LumiError::new(
                ErrorCode::CryptoFailed,
                "E2EE pack_seq exceeds SQLite range",
            )
        })?;
        Ok(next)
    })
}

fn prune_covered_outbox_rows(
    store: &UserStore,
    my_peer_hmac_hex: &str,
    covered_verified_head_seq: u64,
) -> LumiResult<usize> {
    if covered_verified_head_seq <= 1 {
        return Ok(0);
    }
    let covered_i64 = i64::try_from(covered_verified_head_seq).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "E2EE pack_seq exceeds SQLite range",
        )
    })?;
    let ts = now_ms();
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT OR IGNORE INTO e2ee_processed_packs (
                peer_hmac_hex, pack_seq, pack_id_hex, processed_at
             )
             SELECT ?1, pack_seq, pack_id_hex, ?2
             FROM e2ee_outbox
             WHERE uploaded = 1 AND pack_seq < ?3",
            params![my_peer_hmac_hex, ts, covered_i64],
        )?;
        let deleted = tx.execute(
            "DELETE FROM e2ee_outbox WHERE uploaded = 1 AND pack_seq < ?1",
            params![covered_i64],
        )?;
        Ok(deleted)
    })
}

fn load_own_outbox_pack_ids(store: &UserStore) -> LumiResult<BTreeSet<String>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare("SELECT pack_id_hex FROM e2ee_outbox")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut set = BTreeSet::new();
        for item in rows {
            set.insert(item?);
        }
        Ok(set)
    })
}

fn record_own_recovered_pack(
    store: &UserStore,
    peer_hmac_hex: &str,
    pack_seq: i64,
    pack_id_hex: &str,
) -> LumiResult<()> {
    let ts = now_ms();
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT OR IGNORE INTO e2ee_processed_packs (
                peer_hmac_hex, pack_seq, pack_id_hex, processed_at
             ) VALUES (?1, ?2, ?3, ?4)",
            params![peer_hmac_hex, pack_seq, pack_id_hex, ts],
        )?;
        Ok(())
    })
}

fn insert_outbox_row_strict(
    store: &UserStore,
    sealed: &SealedLpk1Pack,
    min_local_seq: i64,
    max_local_seq: i64,
) -> LumiResult<()> {
    let pack_seq_i64 = i64::try_from(sealed.pack_seq).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "E2EE pack_seq exceeds SQLite range",
        )
    })?;
    let created_at = now_ms();
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT INTO e2ee_outbox (
                pack_seq, pack_id_hex, min_local_seq, max_local_seq, sealed_bytes, uploaded, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![
                pack_seq_i64,
                sealed.pack_id_hex,
                min_local_seq,
                max_local_seq,
                sealed.bytes,
                created_at,
            ],
        )?;
        Ok(())
    })
}

fn mark_outbox_uploaded(store: &UserStore, pack_seq: u64, max_local_seq: i64) -> LumiResult<()> {
    let pack_seq_i64 = i64::try_from(pack_seq).map_err(|_| {
        LumiError::new(
            ErrorCode::CryptoFailed,
            "E2EE pack_seq exceeds SQLite range",
        )
    })?;
    store.with_immediate_tx(|tx| {
        tx.execute(
            "UPDATE e2ee_outbox SET uploaded = 1, sealed_bytes = X'' WHERE pack_seq = ?1",
            params![pack_seq_i64],
        )?;
        tx.execute(
            "UPDATE e2ee_config
             SET last_pushed_local_seq = MAX(last_pushed_local_seq, ?1)
             WHERE singleton_id = 1",
            params![max_local_seq],
        )?;
        Ok(())
    })
}

fn advance_pushed_seq(store: &UserStore, next_seq: i64) -> LumiResult<()> {
    store.with_immediate_tx(|tx| {
        tx.execute(
            "UPDATE e2ee_config
             SET last_pushed_local_seq = MAX(last_pushed_local_seq, ?1)
             WHERE singleton_id = 1",
            params![next_seq],
        )?;
        Ok(())
    })
}

fn load_synced_blob_set(store: &UserStore) -> LumiResult<BTreeSet<String>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare("SELECT blob_sha256 FROM e2ee_synced_blobs")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut set = BTreeSet::new();
        for item in rows {
            set.insert(item?);
        }
        Ok(set)
    })
}

fn record_synced_blob(
    store: &UserStore,
    blob_sha256: &str,
    remote_hmac_hex: &str,
    byte_length: i64,
) -> LumiResult<()> {
    let synced_at = now_ms();
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT INTO e2ee_synced_blobs (blob_sha256, remote_hmac_hex, byte_length, synced_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(blob_sha256) DO UPDATE SET
                remote_hmac_hex = excluded.remote_hmac_hex,
                byte_length = excluded.byte_length,
                synced_at = excluded.synced_at",
            params![blob_sha256, remote_hmac_hex, byte_length, synced_at],
        )?;
        Ok(())
    })
}

fn local_ready_blob_byte_length(store: &UserStore, sha256_hex: &str) -> LumiResult<Option<i64>> {
    store.with_connection(|conn| {
        conn.query_row(
            "SELECT byte_length FROM blob_objects WHERE sha256 = ?1 AND state = 'ready'",
            params![sha256_hex],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(LumiError::from)
    })
}

fn load_processed_packs_for_peer(
    store: &UserStore,
    peer_hmac_hex: &str,
) -> LumiResult<BTreeSet<(i64, String)>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT pack_seq, pack_id_hex
             FROM e2ee_processed_packs
             WHERE peer_hmac_hex = ?1",
        )?;
        let rows = stmt.query_map(params![peer_hmac_hex], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut set = BTreeSet::new();
        for item in rows {
            set.insert(item?);
        }
        Ok(set)
    })
}

fn record_processed_pack(
    store: &UserStore,
    peer_hmac_hex: &str,
    peer_id_hex: &str,
    pack_seq: i64,
    pack_id_hex: &str,
) -> LumiResult<()> {
    let ts = now_ms();
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT OR IGNORE INTO e2ee_processed_packs (
                peer_hmac_hex, pack_seq, pack_id_hex, processed_at
             ) VALUES (?1, ?2, ?3, ?4)",
            params![peer_hmac_hex, pack_seq, pack_id_hex, ts],
        )?;
        tx.execute(
            "INSERT INTO e2ee_peers (peer_hmac_hex, peer_id_hex, last_pack_seq, last_seen_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(peer_hmac_hex) DO UPDATE SET
                peer_id_hex = excluded.peer_id_hex,
                last_pack_seq = MAX(e2ee_peers.last_pack_seq, excluded.last_pack_seq),
                last_seen_at = excluded.last_seen_at",
            params![peer_hmac_hex, peer_id_hex, pack_seq, ts],
        )?;
        Ok(())
    })
}

fn touch_known_peer(store: &UserStore, peer_hmac_hex: &str, peer_id_hex: &str) -> LumiResult<()> {
    let ts = now_ms();
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT INTO e2ee_peers (peer_hmac_hex, peer_id_hex, last_pack_seq, last_seen_at)
             VALUES (?1, ?2, 0, ?3)
             ON CONFLICT(peer_hmac_hex) DO UPDATE SET
                peer_id_hex = excluded.peer_id_hex,
                last_seen_at = excluded.last_seen_at",
            params![peer_hmac_hex, peer_id_hex, ts],
        )?;
        Ok(())
    })
}

// ==================== Directory Listing Parsers ====================

fn extract_peer_hmacs_from_entries(entries: &[RemoteObjectEntry]) -> BTreeSet<String> {
    let mut peers = BTreeSet::new();
    for entry in entries {
        let trimmed = entry.key.trim_start_matches('/');
        let Some(rest) = trimmed.strip_prefix("peers/") else {
            continue;
        };
        let segment = rest.split('/').next().unwrap_or("");
        if segment.is_empty() {
            continue;
        }
        if is_lowercase_hex(segment, HMAC_LEN * 2) {
            peers.insert(segment.to_owned());
        } else {
            tracing::warn!("Ignoring non-canonical entry under remote E2EE peers/ prefix");
        }
    }
    peers
}

fn extract_pack_entries_for_peer(
    peer_hmac_hex: &str,
    entries: &[RemoteObjectEntry],
) -> LumiResult<BTreeSet<(u64, String)>> {
    let prefix = format!("peers/{peer_hmac_hex}/packs/");
    let mut packs = BTreeSet::new();
    for entry in entries {
        let trimmed = entry.key.trim_start_matches('/');
        let Some(rest) = trimmed.strip_prefix(&prefix) else {
            continue;
        };
        if rest.is_empty() || rest.ends_with('/') {
            continue;
        }
        if rest.ends_with(".lpk") {
            let (pack_seq, _pack_id, pack_id_hex) = parse_pack_filename(rest).ok_or_else(|| {
                LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Malformed remote LPK1 pack filename",
                )
            })?;
            packs.insert((pack_seq, pack_id_hex));
        }
    }
    Ok(packs)
}

fn split_payload_if_oversized(
    events: Vec<DomainEvent>,
    raw_commands: &BTreeMap<String, String>,
    trailing_next_seq: i64,
    out: &mut Vec<(E2eePackPayload, i64, i64)>,
) -> LumiResult<()> {
    if events.is_empty() {
        return Ok(());
    }
    let subset_raw = filter_raw_commands(&events, raw_commands);
    let candidate = E2eePackPayload {
        events,
        raw_commands: subset_raw,
    };
    let encoded_len = serde_json::to_vec(&candidate)?.len();
    if encoded_len <= LPK1_MAX_UNCOMPRESSED_BYTES {
        let min_seq = candidate
            .events
            .first()
            .map(|e| e.seq)
            .unwrap_or(trailing_next_seq);
        let max_seq = candidate
            .events
            .iter()
            .map(|e| e.seq)
            .max()
            .unwrap_or(trailing_next_seq)
            .max(trailing_next_seq);
        out.push((candidate, min_seq, max_seq));
        return Ok(());
    }
    if candidate.events.len() <= 1 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Single domain event exceeds 8 MiB LPK1 pack limit",
        ));
    }
    let mut left = candidate.events;
    let mid = left.len() / 2;
    let right = left.split_off(mid);
    let left_max = left.iter().map(|e| e.seq).max().unwrap_or(0);
    split_payload_if_oversized(left, raw_commands, left_max, out)?;
    split_payload_if_oversized(right, raw_commands, trailing_next_seq, out)?;
    Ok(())
}

fn filter_raw_commands(
    events: &[DomainEvent],
    raw_commands: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    if raw_commands.is_empty() {
        return BTreeMap::new();
    }
    let mut out = BTreeMap::new();
    for ev in events {
        if let Some(raw) = raw_commands.get(&ev.event_id) {
            out.insert(ev.event_id.clone(), raw.clone());
        }
    }
    out
}

// ==================== Async CPU-Offload Helpers ====================

async fn wrap_vault_manifest_async(
    vault_id: [u8; VAULT_ID_LEN],
    wrap_generation: u32,
    k_master: Zeroizing<[u8; MASTER_KEY_LEN]>,
    passphrase: Zeroizing<String>,
) -> LumiResult<VaultManifestV3> {
    tokio::task::spawn_blocking(move || {
        wrap_vault_manifest(vault_id, wrap_generation, &k_master, &passphrase)
    })
    .await
    .map_err(|_| LumiError::new(ErrorCode::Internal, "E2EE wrap task aborted"))?
}

async fn unwrap_vault_manifest_async(
    manifest: VaultManifestV3,
    passphrase: Zeroizing<String>,
) -> LumiResult<(ValidatedVaultManifest, Zeroizing<[u8; MASTER_KEY_LEN]>)> {
    tokio::task::spawn_blocking(move || unwrap_vault_manifest(&manifest, &passphrase))
        .await
        .map_err(|_| LumiError::new(ErrorCode::Internal, "E2EE unwrap task aborted"))?
}

async fn encrypt_lblob1_maybe_offload(
    keys: &Arc<E2eeVaultKeys>,
    wrap_generation: u32,
    plaintext: Vec<u8>,
) -> LumiResult<EncryptedLblob1> {
    if plaintext.len() < OFFLOAD_BLOB_CRYPTO_THRESHOLD {
        return encrypt_lblob1(keys, wrap_generation, &plaintext);
    }
    let keys = Arc::clone(keys);
    tokio::task::spawn_blocking(move || encrypt_lblob1(&keys, wrap_generation, &plaintext))
        .await
        .map_err(|_| LumiError::new(ErrorCode::Internal, "E2EE blob encrypt task aborted"))?
}

async fn decrypt_lblob1_maybe_offload(
    keys: &Arc<E2eeVaultKeys>,
    vault_id: [u8; VAULT_ID_LEN],
    current_wrap_gen: u32,
    expected_sha256: [u8; SHA256_LEN],
    encrypted: Vec<u8>,
) -> LumiResult<Vec<u8>> {
    if encrypted.len() < OFFLOAD_BLOB_CRYPTO_THRESHOLD {
        return decrypt_lblob1(
            keys,
            &vault_id,
            current_wrap_gen,
            &expected_sha256,
            &encrypted,
        );
    }
    let keys = Arc::clone(keys);
    tokio::task::spawn_blocking(move || {
        decrypt_lblob1(
            &keys,
            &vault_id,
            current_wrap_gen,
            &expected_sha256,
            &encrypted,
        )
    })
    .await
    .map_err(|_| LumiError::new(ErrorCode::Internal, "E2EE blob decrypt task aborted"))?
}

// ==================== E2eeSyncCoordinator ====================

/// Lock-free zero-knowledge E2EE sync coordinator shared by `lumid`, `apps/desktop`, and `lumi-cli`.
///
/// Serializes operations per `SecretVault` path using weak-referenced Tokio mutexes so distinct
/// `lumid` tenants never block each other and idle tenants retain zero memory.
#[derive(Clone, Default)]
pub struct E2eeSyncCoordinator {
    ssrf_guard: SsrfGuard,
    backend_override: Option<Arc<dyn ObjectStoreBackend>>,
    locks: Arc<SyncMutex<BTreeMap<PathBuf, Weak<AsyncMutex<()>>>>>,
}

impl E2eeSyncCoordinator {
    pub fn new(ssrf_guard: SsrfGuard) -> Self {
        Self {
            ssrf_guard,
            backend_override: None,
            locks: Arc::new(SyncMutex::new(BTreeMap::new())),
        }
    }

    /// Creates a coordinator backed by a caller-supplied transport (primarily for testing
    /// multi-peer sync, fault injection, or remote tampering).
    pub fn with_backend_override(
        ssrf_guard: SsrfGuard,
        backend: Arc<dyn ObjectStoreBackend>,
    ) -> Self {
        Self {
            ssrf_guard,
            backend_override: Some(backend),
            locks: Arc::new(SyncMutex::new(BTreeMap::new())),
        }
    }

    fn acquire_tenant_mutex(&self, vault: &SecretVault) -> Arc<AsyncMutex<()>> {
        let mut table = self.locks.lock();
        if table.len() > 64 {
            table.retain(|_, weak| weak.strong_count() > 0);
        }
        let key = vault.path().to_path_buf();
        if let Some(existing) = table.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let created = Arc::new(AsyncMutex::new(()));
        table.insert(key, Arc::downgrade(&created));
        created
    }

    fn build_backend(
        &self,
        backend: E2eeBackendKind,
        endpoint_url: &str,
        bucket_or_root: &str,
        region: Option<&str>,
        creds: ObjectStoreCredentials,
        allow_private_endpoint: bool,
    ) -> LumiResult<Arc<dyn ObjectStoreBackend>> {
        if let Some(ref override_backend) = self.backend_override {
            return Ok(Arc::clone(override_backend));
        }
        build_object_store_backend(
            backend,
            endpoint_url,
            bucket_or_root,
            region,
            creds,
            &self.ssrf_guard,
            allow_private_endpoint,
        )
    }

    fn authorize_backend_policy(
        &self,
        backend: E2eeBackendKind,
        allow_private_endpoint: bool,
        allow_private_endpoint_permitted: bool,
    ) -> LumiResult<()> {
        if !allow_private_endpoint_permitted && self.backend_override.is_none() {
            if backend == E2eeBackendKind::Memory {
                return Err(LumiError::new(
                    ErrorCode::Forbidden,
                    "In-memory E2EE backend requires administrator privileges or local desktop mode",
                ));
            }
            if allow_private_endpoint {
                return Err(LumiError::new(
                    ErrorCode::Forbidden,
                    "Private E2EE endpoints require administrator privileges or local desktop mode",
                ));
            }
        }
        Ok(())
    }

    fn build_configured_backend(
        &self,
        cfg: &E2eeConfigRow,
        vault: &SecretVault,
        allow_private_endpoint_permitted: bool,
    ) -> LumiResult<Arc<dyn ObjectStoreBackend>> {
        self.authorize_backend_policy(
            cfg.backend,
            cfg.allow_private_endpoint,
            allow_private_endpoint_permitted,
        )?;
        if cfg.backend != E2eeBackendKind::Memory && cfg.endpoint_url.trim().is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "E2EE sync endpoint is not configured",
            ));
        }
        validate_endpoint_and_bucket(
            &self.ssrf_guard,
            cfg.backend,
            &cfg.endpoint_url,
            &cfg.bucket_or_root,
            cfg.region.as_deref(),
            cfg.allow_private_endpoint,
        )?;
        let origin =
            canonical_endpoint_origin(cfg.backend, &cfg.endpoint_url, &cfg.bucket_or_root)?;
        let creds = load_credentials_for_origin(vault, &origin)?;
        self.build_backend(
            cfg.backend,
            &cfg.endpoint_url,
            &cfg.bucket_or_root,
            cfg.region.as_deref(),
            creds,
            cfg.allow_private_endpoint,
        )
    }

    /// Reads the current E2EE configuration, lock state, and peer/blob sync counters.
    pub fn status(&self, store: &UserStore, vault: &SecretVault) -> LumiResult<E2eeStatusSnapshot> {
        let cfg = read_e2ee_config(store)?;
        let (peers_known, blobs_synced) = store.with_connection(|conn| {
            let peers: i64 = conn.query_row("SELECT COUNT(*) FROM e2ee_peers", [], |r| r.get(0))?;
            let blobs: i64 =
                conn.query_row("SELECT COUNT(*) FROM e2ee_synced_blobs", [], |r| r.get(0))?;
            Ok((
                usize::try_from(peers).unwrap_or(0),
                usize::try_from(blobs).unwrap_or(0),
            ))
        })?;

        let unlocked = match cfg.vault_id_hex.as_deref() {
            Some(vid) => load_cached_master_key(vault, vid)?.is_some(),
            None => false,
        };

        let has_credentials = if cfg.backend == E2eeBackendKind::Memory
            || !cfg.endpoint_url.trim().is_empty()
        {
            match canonical_endpoint_origin(cfg.backend, &cfg.endpoint_url, &cfg.bucket_or_root) {
                Ok(expected_origin) => read_stored_credentials(vault)?
                    .is_some_and(|c| c.has_any_secret() && c.origin == expected_origin),
                Err(_) => false,
            }
        } else {
            false
        };

        Ok(E2eeStatusSnapshot {
            enabled: cfg.enabled,
            initialized: cfg.vault_id_hex.is_some(),
            unlocked,
            backend: cfg.backend,
            endpoint_url: non_empty_string(&cfg.endpoint_url),
            bucket_or_root: non_empty_string(&cfg.bucket_or_root),
            region: cfg.region.and_then(|r| non_empty_string(&r)),
            allow_private_endpoint: cfg.allow_private_endpoint,
            vault_id: cfg.vault_id_hex,
            local_peer_id: cfg.local_peer_id_hex,
            wrap_generation: cfg.min_wrap_generation,
            has_credentials,
            last_pushed_local_seq: cfg.last_pushed_local_seq,
            peers_known,
            blobs_synced,
            last_synced_at: cfg.last_synced_at,
            last_error: cfg.last_error,
        })
    }

    /// Removes the cached `K_master` from `SecretVault`, returning the vault to locked state.
    pub fn lock(&self, store: &UserStore, vault: &SecretVault) -> LumiResult<E2eeStatusSnapshot> {
        let cfg = read_e2ee_config(store)?;
        if let Some(vid) = cfg.vault_id_hex.as_deref() {
            let _ = vault.remove(&master_key_vault_entry_name(vid))?;
        }
        self.status(store, vault)
    }

    /// Configures E2EE sync, enforcing:
    /// - `allow_private_endpoint` caller authorization (Gate 1 H7)
    /// - endpoint/bucket SSRF & syntax validation
    /// - origin-bound credentials in `SecretVault`
    /// - passphrase strength + optional login-password reuse rejection
    /// - initializing remote `vault.json` via `put_object_if_absent` or unlocking an existing
    ///   remote `vault.json` while verifying `vault_id` pinning and `wrap_generation >= min_wrap_generation`.
    pub fn configure<'a>(
        &'a self,
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        req: ConfigureE2eeRequest,
        allow_private_endpoint_permitted: bool,
        password_reuse_checker: Option<PasswordReuseChecker<'_>>,
    ) -> impl Future<Output = LumiResult<E2eeStatusSnapshot>> + Send + 'a {
        // Evaluate optional non-Sync predicate synchronously before entering the `Send` future.
        let passphrase_precheck = match req.passphrase.as_deref() {
            Some(pass) if !pass.is_empty() => validate_new_passphrase(pass, password_reuse_checker),
            _ => Ok(()),
        };

        async move {
            passphrase_precheck?;
            self.authorize_backend_policy(
                req.backend,
                req.allow_private_endpoint,
                allow_private_endpoint_permitted,
            )?;

            let mutex = self.acquire_tenant_mutex(&vault);
            let _guard = mutex.lock_owned().await;

            let existing_cfg = read_e2ee_config(&store)?;
            let endpoint_url = req.endpoint_url.trim().trim_end_matches('/').to_owned();
            let bucket_or_root = req.bucket_or_root.trim().to_owned();
            let region = req
                .region
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);

            let previous_origin = if existing_cfg.backend == E2eeBackendKind::Memory
                || !existing_cfg.endpoint_url.trim().is_empty()
            {
                canonical_endpoint_origin(
                    existing_cfg.backend,
                    &existing_cfg.endpoint_url,
                    &existing_cfg.bucket_or_root,
                )
                .ok()
            } else {
                None
            };

            if !req.enabled {
                let stored_creds = read_stored_credentials(&vault)?;
                let resolved_creds =
                    if req.backend == E2eeBackendKind::Memory || !endpoint_url.is_empty() {
                        validate_endpoint_and_bucket(
                            &self.ssrf_guard,
                            req.backend,
                            &endpoint_url,
                            &bucket_or_root,
                            region.as_deref(),
                            req.allow_private_endpoint,
                        )?;
                        let new_origin =
                            canonical_endpoint_origin(req.backend, &endpoint_url, &bucket_or_root)?;
                        resolve_credentials_for_configure(
                            stored_creds,
                            previous_origin.as_deref(),
                            &new_origin,
                            &req,
                        )?
                    } else {
                        None
                    };

                write_stored_credentials(&vault, resolved_creds.as_ref())?;
                let updated = E2eeConfigRow {
                    enabled: false,
                    backend: req.backend,
                    endpoint_url,
                    bucket_or_root,
                    region,
                    allow_private_endpoint: req.allow_private_endpoint,
                    last_error: None,
                    ..existing_cfg
                };
                upsert_e2ee_config(&store, &updated)?;
                return self.status(&store, &vault);
            }

            if req.backend != E2eeBackendKind::Memory && endpoint_url.is_empty() {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "E2EE endpoint URL is required",
                ));
            }
            validate_endpoint_and_bucket(
                &self.ssrf_guard,
                req.backend,
                &endpoint_url,
                &bucket_or_root,
                region.as_deref(),
                req.allow_private_endpoint,
            )?;

            let new_origin =
                canonical_endpoint_origin(req.backend, &endpoint_url, &bucket_or_root)?;
            let existing_creds = read_stored_credentials(&vault)?;
            let resolved_creds = resolve_credentials_for_configure(
                existing_creds,
                previous_origin.as_deref(),
                &new_origin,
                &req,
            )?;

            let runtime_creds = resolved_creds
                .as_ref()
                .map(StoredE2eeCredentials::to_object_store_creds)
                .unwrap_or_default();
            let backend = self.build_backend(
                req.backend,
                &endpoint_url,
                &bucket_or_root,
                region.as_deref(),
                runtime_creds,
                req.allow_private_endpoint,
            )?;

            let passphrase_opt = req.passphrase.filter(|s| !s.is_empty()).map(Zeroizing::new);

            let current_epoch = store.store_epoch()?;
            let next_vault_id_hex: Option<String>;
            let mut next_min_wrap_gen = existing_cfg.min_wrap_generation;
            let mut cached_key_to_store: Option<(String, Zeroizing<[u8; MASTER_KEY_LEN]>)> = None;

            match backend.get_object(VAULT_MANIFEST_KEY).await? {
                Some(raw_manifest) => {
                    let (manifest, decoded) = VaultManifestV3::parse_and_validate(&raw_manifest)?;
                    verify_remote_vault_pin(
                        &decoded,
                        existing_cfg.vault_id_hex.as_deref(),
                        existing_cfg.min_wrap_generation,
                    )?;

                    if let Some(pass) = passphrase_opt {
                        let (_, k_master) = unwrap_vault_manifest_async(manifest, pass).await?;
                        cached_key_to_store = Some((decoded.vault_id_hex.clone(), k_master));
                    } else if existing_cfg.vault_id_hex.is_none()
                        && load_cached_master_key(&vault, &decoded.vault_id_hex)?.is_none()
                    {
                        return Err(LumiError::new(
                            ErrorCode::ValidationFailed,
                            "Passphrase is required to unlock the existing remote E2EE vault",
                        ));
                    }

                    next_vault_id_hex = Some(decoded.vault_id_hex);
                    next_min_wrap_gen = next_min_wrap_gen.max(decoded.wrap_generation);
                }
                None => {
                    if existing_cfg.vault_id_hex.is_some() && existing_cfg.min_wrap_generation > 0 {
                        return Err(LumiError::new(
                            ErrorCode::CryptoFailed,
                            "Remote E2EE vault.json is missing for pinned local vault",
                        ));
                    }
                    let pass = passphrase_opt.ok_or_else(|| {
                        LumiError::new(
                            ErrorCode::ValidationFailed,
                            "Passphrase is required to initialize a new E2EE vault",
                        )
                    })?;

                    let vault_id = random_bytes_16();
                    let k_master = random_master_key();
                    let manifest =
                        wrap_vault_manifest_async(vault_id, 1, k_master.clone(), pass.clone())
                            .await?;
                    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;

                    let created = backend
                        .put_object_if_absent(
                            VAULT_MANIFEST_KEY,
                            manifest_bytes.clone(),
                            "application/json",
                        )
                        .await?;

                    if created {
                        let _ = backend
                            .put_object_if_absent(
                                &format_versioned_vault_key(1),
                                manifest_bytes,
                                "application/json",
                            )
                            .await?;
                        next_vault_id_hex = Some(manifest.vault_id_hex.clone());
                        next_min_wrap_gen = 1;
                        cached_key_to_store = Some((manifest.vault_id_hex, k_master));
                    } else {
                        // Another peer initialized vault.json concurrently; verify & attempt unlock.
                        let raced_raw =
                            backend
                                .get_object(VAULT_MANIFEST_KEY)
                                .await?
                                .ok_or_else(|| {
                                    LumiError::new(
                                    ErrorCode::Conflict,
                                    "Concurrent E2EE vault initialization detected; please retry",
                                )
                                })?;
                        let (raced_manifest, raced_decoded) =
                            VaultManifestV3::parse_and_validate(&raced_raw)?;
                        verify_remote_vault_pin(
                            &raced_decoded,
                            existing_cfg.vault_id_hex.as_deref(),
                            existing_cfg.min_wrap_generation,
                        )?;
                        let (_, raced_master) = unwrap_vault_manifest_async(raced_manifest, pass)
                            .await
                            .map_err(|_| {
                                LumiError::new(
                                    ErrorCode::Conflict,
                                    "Remote E2EE vault was initialized concurrently with a different passphrase",
                                )
                            })?;
                        next_vault_id_hex = Some(raced_decoded.vault_id_hex.clone());
                        next_min_wrap_gen = next_min_wrap_gen.max(raced_decoded.wrap_generation);
                        cached_key_to_store = Some((raced_decoded.vault_id_hex, raced_master));
                    }
                }
            }

            // Persist secrets & config only after remote validation succeeded.
            write_stored_credentials(&vault, resolved_creds.as_ref())?;
            if let Some((vid, k_master)) = cached_key_to_store {
                cache_master_key(&vault, &vid, &k_master)?;
            }

            let local_peer_id_hex = existing_cfg
                .local_peer_id_hex
                .filter(|hex_id| is_lowercase_hex(hex_id, PEER_ID_LEN * 2))
                .unwrap_or_else(|| hex::encode(random_bytes_16()));
            let store_epoch = existing_cfg.store_epoch.or(Some(current_epoch));

            let updated = E2eeConfigRow {
                enabled: true,
                backend: req.backend,
                endpoint_url,
                bucket_or_root,
                region,
                allow_private_endpoint: req.allow_private_endpoint,
                store_epoch,
                vault_id_hex: next_vault_id_hex,
                local_peer_id_hex: Some(local_peer_id_hex),
                min_wrap_generation: next_min_wrap_gen,
                last_pushed_local_seq: existing_cfg.last_pushed_local_seq,
                last_synced_at: existing_cfg.last_synced_at,
                last_error: None,
            };
            upsert_e2ee_config(&store, &updated)?;
            self.status(&store, &vault)
        }
    }

    /// Unlocks the configured remote `vault.json` with `passphrase`, caching unwrapped `K_master`
    /// inside `SecretVault` v2 (`e2ee.master_key.<vault_id_hex>`).
    pub async fn unlock(
        &self,
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        req: UnlockE2eeRequest,
    ) -> LumiResult<E2eeStatusSnapshot> {
        self.unlock_with_policy(store, vault, req, true).await
    }

    /// Unlocks the configured remote `vault.json` while re-verifying caller privilege against the
    /// persisted `e2ee_config` backend & private-endpoint policy (Gate 2 H-A & Low 1).
    pub async fn unlock_with_policy(
        &self,
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        req: UnlockE2eeRequest,
        allow_private_endpoint_permitted: bool,
    ) -> LumiResult<E2eeStatusSnapshot> {
        validate_unlock_passphrase_bounds(&req.passphrase)?;
        let passphrase = Zeroizing::new(req.passphrase);

        let mutex = self.acquire_tenant_mutex(&vault);
        let _guard = mutex.lock_owned().await;

        let cfg = read_e2ee_config(&store)?;
        let backend =
            self.build_configured_backend(&cfg, &vault, allow_private_endpoint_permitted)?;

        let raw_manifest = backend
            .get_object(VAULT_MANIFEST_KEY)
            .await?
            .ok_or_else(|| {
                LumiError::new(
                    ErrorCode::NotFound,
                    "Remote E2EE vault manifest was not found",
                )
            })?;
        let (manifest, decoded) = VaultManifestV3::parse_and_validate(&raw_manifest)?;
        verify_remote_vault_pin(
            &decoded,
            cfg.vault_id_hex.as_deref(),
            cfg.min_wrap_generation,
        )?;

        let (_, k_master) = unwrap_vault_manifest_async(manifest, passphrase).await?;
        cache_master_key(&vault, &decoded.vault_id_hex, &k_master)?;

        let current_epoch = store.store_epoch()?;
        let local_peer_id_hex = cfg
            .local_peer_id_hex
            .filter(|hex_id| is_lowercase_hex(hex_id, PEER_ID_LEN * 2))
            .unwrap_or_else(|| hex::encode(random_bytes_16()));
        let updated = E2eeConfigRow {
            store_epoch: cfg.store_epoch.or(Some(current_epoch)),
            vault_id_hex: Some(decoded.vault_id_hex),
            local_peer_id_hex: Some(local_peer_id_hex),
            min_wrap_generation: cfg.min_wrap_generation.max(decoded.wrap_generation),
            last_error: None,
            ..cfg
        };
        upsert_e2ee_config(&store, &updated)?;
        self.status(&store, &vault)
    }

    /// Rotates the E2EE passphrase without re-encrypting existing packs or blobs (Gate 1 M4):
    /// 1. Validates `new_passphrase` (length, non-blank, differs from old, reuse checker).
    /// 2. Verifies `old_passphrase` unwraps the current remote `vault.json`.
    /// 3. Re-wraps `K_master` at `wrap_generation = current + 1` with fresh salt & nonce.
    /// 4. Writes immutable `vault.<gen>.json` via `put_object_if_absent` (`ErrorCode::Conflict` on race).
    /// 5. Updates `vault.json`, performs read-after-write equality verification, and bumps
    ///    `e2ee_config.min_wrap_generation`.
    pub fn rotate_passphrase<'a>(
        &'a self,
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        req: RotateE2eePassphraseRequest,
        password_reuse_checker: Option<PasswordReuseChecker<'_>>,
    ) -> impl Future<Output = LumiResult<E2eeStatusSnapshot>> + Send + 'a {
        let precheck = (|| -> LumiResult<()> {
            validate_unlock_passphrase_bounds(&req.old_passphrase)?;
            validate_new_passphrase(&req.new_passphrase, password_reuse_checker)?;
            if req.old_passphrase == req.new_passphrase {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "New E2EE passphrase must differ from current passphrase",
                ));
            }
            Ok(())
        })();

        async move {
            precheck?;
            self.rotate_passphrase_with_policy(store, vault, req, true, None)
                .await
        }
    }

    /// Policy-enforced passphrase rotation that evaluates `post_auth_reuse_checker` strictly
    /// AFTER `old_passphrase` unwraps the current remote `vault.json` (Gate 2 H-A, Low 1, Low 2).
    pub async fn rotate_passphrase_with_policy(
        &self,
        store: Arc<UserStore>,
        vault: Arc<SecretVault>,
        req: RotateE2eePassphraseRequest,
        allow_private_endpoint_permitted: bool,
        post_auth_reuse_checker: Option<SharedPasswordReuseChecker>,
    ) -> LumiResult<E2eeStatusSnapshot> {
        validate_unlock_passphrase_bounds(&req.old_passphrase)?;
        validate_new_passphrase(&req.new_passphrase, None)?;
        if req.old_passphrase == req.new_passphrase {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "New E2EE passphrase must differ from current passphrase",
            ));
        }

        let old_pass = Zeroizing::new(req.old_passphrase);
        let new_pass = Zeroizing::new(req.new_passphrase);

        let mutex = self.acquire_tenant_mutex(&vault);
        let _guard = mutex.lock_owned().await;

        let cfg = read_e2ee_config(&store)?;
        let local_vid = cfg.vault_id_hex.clone().ok_or_else(|| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                "E2EE vault must be initialized before rotating passphrase",
            )
        })?;
        let backend =
            self.build_configured_backend(&cfg, &vault, allow_private_endpoint_permitted)?;

        let raw_current = backend
            .get_object(VAULT_MANIFEST_KEY)
            .await?
            .ok_or_else(|| {
                LumiError::new(
                    ErrorCode::NotFound,
                    "Remote E2EE vault manifest was not found",
                )
            })?;
        let (current_manifest, current_decoded) =
            VaultManifestV3::parse_and_validate(&raw_current)?;
        verify_remote_vault_pin(&current_decoded, Some(&local_vid), cfg.min_wrap_generation)?;

        let next_generation = current_decoded
            .wrap_generation
            .checked_add(1)
            .ok_or_else(|| {
                LumiError::new(ErrorCode::CryptoFailed, "E2EE wrap_generation overflow")
            })?;

        let (_, k_master) = unwrap_vault_manifest_async(current_manifest, old_pass).await?;

        if let Some(checker) = post_auth_reuse_checker {
            let candidate = Zeroizing::new((*new_pass).clone());
            let reused = tokio::task::spawn_blocking(move || checker(&candidate))
                .await
                .map_err(|_| {
                    LumiError::new(ErrorCode::Internal, "Password reuse check task aborted")
                })??;
            if reused {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "E2EE passphrase must differ from your account login password",
                ));
            }
        }

        let new_manifest = wrap_vault_manifest_async(
            current_decoded.vault_id,
            next_generation,
            k_master.clone(),
            new_pass,
        )
        .await?;
        let new_manifest_bytes = serde_json::to_vec_pretty(&new_manifest)?;

        let versioned_key = format_versioned_vault_key(next_generation);
        let reserved = backend
            .put_object_if_absent(
                &versioned_key,
                new_manifest_bytes.clone(),
                "application/json",
            )
            .await?;
        if !reserved {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                format!(
                    "Concurrent E2EE passphrase rotation detected for generation {next_generation}; retry"
                ),
            ));
        }

        backend
            .put_object(VAULT_MANIFEST_KEY, new_manifest_bytes, "application/json")
            .await?;

        // Read-after-write verification (Gate 1 M4).
        let verified_raw = backend
            .get_object(VAULT_MANIFEST_KEY)
            .await?
            .ok_or_else(|| {
                LumiError::retryable(
                    ErrorCode::FetchFailed,
                    "Read-after-write verification of remote vault.json failed",
                )
            })?;
        let (verified_manifest, _) = VaultManifestV3::parse_and_validate(&verified_raw)?;
        if verified_manifest != new_manifest {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                "Remote vault.json changed concurrently during passphrase rotation",
            ));
        }

        cache_master_key(&vault, &current_decoded.vault_id_hex, &k_master)?;
        let updated = E2eeConfigRow {
            min_wrap_generation: cfg.min_wrap_generation.max(next_generation),
            last_error: None,
            ..cfg
        };
        upsert_e2ee_config(&store, &updated)?;
        self.status(&store, &vault)
    }

    /// Executes a complete lock-free E2EE sync cycle:
    /// 1. Validates remote `vault.json` (Argon2id whitelist, pinned `vault_id`, monotonic `wrap_generation`).
    /// 2. Detects `store_epoch` change and rotates `local_peer_id` + resets `last_pushed_local_seq` (Gate 1 H5).
    /// 3. Re-uploads any pending `e2ee_outbox` rows verbatim without re-sealing (Gate 1 C3) and
    ///    recovers any post-backup own packs missing after a file-level SQLite restore (Gate 2 M-A).
    /// 4. Seals and uploads new non-echo local events (`pull_e2ee_local_events`, Gate 1 M12) and updates signed `head.json`.
    /// 5. Uploads local referenced ready CAS blobs (checking `head_object` first for ciphertext dedup).
    /// 6. Enumerates remote peers, verifies signed `head.json` when present, enumerates `packs/` as source of truth,
    ///    and decrypts/applies every unseen `(peer_hmac, pack_seq, pack_id)` triple.
    /// 7. Downloads and verifies any referenced blobs missing from local `CasBlobStore`.
    pub async fn sync_now(
        &self,
        store: Arc<UserStore>,
        cas: Arc<CasBlobStore>,
        vault: Arc<SecretVault>,
    ) -> LumiResult<E2eeSyncReport> {
        self.sync_now_with_policy(store, cas, vault, true).await
    }

    /// Policy-enforced E2EE sync cycle that re-verifies caller privilege against persisted
    /// `e2ee_config` (Gate 2 H-A & Low 1).
    pub async fn sync_now_with_policy(
        &self,
        store: Arc<UserStore>,
        cas: Arc<CasBlobStore>,
        vault: Arc<SecretVault>,
        allow_private_endpoint_permitted: bool,
    ) -> LumiResult<E2eeSyncReport> {
        let mutex = self.acquire_tenant_mutex(&vault);
        let _guard = mutex.lock_owned().await;

        let cfg = read_e2ee_config(&store)?;
        if !cfg.enabled {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "E2EE sync is disabled",
            ));
        }

        let result = self
            .sync_now_inner(&store, &cas, &vault, cfg, allow_private_endpoint_permitted)
            .await;
        if let Err(ref err) = result {
            record_sync_error(&store, err);
        }
        result
    }

    async fn sync_now_inner(
        &self,
        store: &Arc<UserStore>,
        cas: &Arc<CasBlobStore>,
        vault: &Arc<SecretVault>,
        cfg: E2eeConfigRow,
        allow_private_endpoint_permitted: bool,
    ) -> LumiResult<E2eeSyncReport> {
        let vault_id_hex = cfg.vault_id_hex.clone().ok_or_else(|| {
            LumiError::new(ErrorCode::ValidationFailed, "E2EE vault is not initialized")
        })?;
        let vault_id =
            decode_lowercase_hex_array::<VAULT_ID_LEN>(&vault_id_hex).ok_or_else(|| {
                LumiError::new(ErrorCode::CryptoFailed, "Corrupted local E2EE vault_id_hex")
            })?;

        let k_master = load_cached_master_key(vault, &vault_id_hex)?.ok_or_else(|| {
            LumiError::new(
                ErrorCode::CryptoFailed,
                "E2EE vault is locked; unlock with your passphrase before syncing",
            )
        })?;
        let keys = Arc::new(E2eeVaultKeys::derive(vault_id, &k_master)?);
        drop(k_master);

        let backend =
            self.build_configured_backend(&cfg, vault, allow_private_endpoint_permitted)?;

        // 1. Verify remote vault.json (downgrade, substitution, rollback defense).
        let raw_vault = backend
            .get_object(VAULT_MANIFEST_KEY)
            .await?
            .ok_or_else(|| {
                LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Remote E2EE vault manifest is missing",
                )
            })?;
        let (_, remote_vault) = VaultManifestV3::parse_and_validate(&raw_vault)?;
        verify_remote_vault_pin(&remote_vault, Some(&vault_id_hex), cfg.min_wrap_generation)?;
        let current_wrap_gen = remote_vault.wrap_generation;
        if current_wrap_gen > cfg.min_wrap_generation {
            store.with_immediate_tx(|tx| {
                tx.execute(
                    "UPDATE e2ee_config
                     SET min_wrap_generation = MAX(min_wrap_generation, ?1)
                     WHERE singleton_id = 1",
                    params![i64::from(current_wrap_gen)],
                )?;
                Ok(())
            })?;
        }

        // 2. Detect store_epoch change -> rotate local_peer_id & reset cursor (Gate 1 H5).
        let current_epoch = store.store_epoch()?;
        let (local_peer_id, mut pushed_cursor) =
            ensure_epoch_and_local_peer(store, &current_epoch)?;
        let my_peer_hmac = compute_peer_hmac(&keys, &local_peer_id);

        let mut report = E2eeSyncReport {
            wrap_generation: current_wrap_gen,
            ..E2eeSyncReport::default()
        };
        let mut latest_uploaded_head: Option<(u64, [u8; PACK_ID_LEN])> = None;

        // 3. Re-upload pending un-uploaded e2ee_outbox rows verbatim (Gate 1 C3).
        let pending_rows = load_pending_outbox_rows(store)?;
        for row in pending_rows {
            let key = format_pack_object_key(&my_peer_hmac, row.pack_seq, &row.pack_id);
            let _ = backend
                .put_object_if_absent(&key, row.sealed_bytes, "application/octet-stream")
                .await?;
            mark_outbox_uploaded(store, row.pack_seq, row.max_local_seq)?;
            pushed_cursor = pushed_cursor.max(row.max_local_seq);
            latest_uploaded_head = Some((row.pack_seq, row.pack_id));
            report.pushed_packs += 1;
        }

        // 3b. Recover own post-backup remote packs missing from local e2ee_outbox after a
        //     file-level SQLite backup restore (Gate 2 M-A). Runs before Step 4 so new post-restore
        //     local events seal at max(outbox, recovered, max_remote_own_seq) + 1 without pack_seq
        //     collision even when remote history exceeds MAX_PACKS_PER_PEER_PER_SYNC (1,024).
        let mut max_remote_own_seq: u64 = 0;
        let mut covered_verified_head_seq: u64 = 0;
        {
            let own_verified_head = match backend
                .get_object(&format_peer_head_key(&my_peer_hmac))
                .await?
            {
                Some(head_raw) => Some(verify_peer_head_manifest(
                    &keys,
                    &vault_id,
                    &my_peer_hmac,
                    &head_raw,
                )?),
                None => None,
            };
            let own_packs_prefix = format!("peers/{my_peer_hmac}/packs/");
            let own_listed_packs = backend.list_prefix(&own_packs_prefix).await?;
            let mut own_candidates =
                extract_pack_entries_for_peer(&my_peer_hmac, &own_listed_packs)?;
            if let Some(head) = own_verified_head.as_ref().filter(|h| h.latest_pack_seq > 0) {
                max_remote_own_seq = max_remote_own_seq.max(head.latest_pack_seq);
                covered_verified_head_seq = covered_verified_head_seq.max(head.latest_pack_seq);
                own_candidates.insert((head.latest_pack_seq, head.latest_pack_id_hex.clone()));
            }
            // Pre-scan highest remote own pack_seq across the entire BTreeSet BEFORE the
            // per-sync MAX_PACKS_PER_PEER_PER_SYNC (1,024) recovery loop cap.
            if let Some((highest_seq, _)) = own_candidates.last() {
                max_remote_own_seq = max_remote_own_seq.max(*highest_seq);
            }
            if !own_candidates.is_empty() {
                let own_outbox_ids = load_own_outbox_pack_ids(store)?;
                let own_processed = load_processed_packs_for_peer(store, &my_peer_hmac)?;
                let mut recovered_own = 0usize;
                for (pack_seq, pack_id_hex) in own_candidates {
                    max_remote_own_seq = max_remote_own_seq.max(pack_seq);
                    if recovered_own >= MAX_PACKS_PER_PEER_PER_SYNC {
                        break;
                    }
                    let pack_seq_i64 = i64::try_from(pack_seq).map_err(|_| {
                        LumiError::new(
                            ErrorCode::CryptoFailed,
                            "Remote LPK1 pack_seq exceeds supported range",
                        )
                    })?;
                    if own_outbox_ids.contains(&pack_id_hex)
                        || own_processed.contains(&(pack_seq_i64, pack_id_hex.clone()))
                    {
                        continue;
                    }

                    let filename = format!("{pack_seq:016x}_{pack_id_hex}.lpk");
                    let key = format!("peers/{my_peer_hmac}/packs/{filename}");
                    let sealed_bytes = backend.get_object(&key).await?.ok_or_else(|| {
                        LumiError::retryable(
                            ErrorCode::FetchFailed,
                            "Listed remote E2EE pack is missing from object store",
                        )
                    })?;
                    let opened = open_lpk1_pack(
                        &keys,
                        &vault_id,
                        current_wrap_gen,
                        &my_peer_hmac,
                        &filename,
                        &sealed_bytes,
                    )?;
                    let origin_peer = format!("e2ee:{}", opened.peer_id_hex);
                    let push_resp = store.apply_remote_events_from_peer_with_raw(
                        Some(&origin_peer),
                        &opened.payload.events,
                        Some(&opened.payload.raw_commands),
                    )?;
                    record_own_recovered_pack(
                        store,
                        &my_peer_hmac,
                        pack_seq_i64,
                        &opened.pack_id_hex,
                    )?;
                    report.pulled_packs += 1;
                    report.pulled_events_accepted += push_resp.accepted;
                    recovered_own += 1;
                }
            }
        }

        // 4. Seal & upload new local non-echo events (Gate 1 M12).
        let mut empty_scan_pages = 0usize;
        let mut sealed_packs_this_cycle = 0usize;
        let local_head_before_push = store.head_seq()?;
        while sealed_packs_this_cycle < MAX_OUTBOX_PACKS_PER_SYNC {
            let (events, raw_commands, next_seq) = store.pull_e2ee_local_events(
                pushed_cursor,
                E2EE_PACK_EVENT_LIMIT,
                E2EE_PACK_TARGET_BYTES,
            )?;

            if events.is_empty() {
                if next_seq > pushed_cursor {
                    advance_pushed_seq(store, next_seq)?;
                    pushed_cursor = next_seq;
                    empty_scan_pages += 1;
                    if pushed_cursor >= local_head_before_push
                        || empty_scan_pages >= MAX_EMPTY_SCAN_PAGES_PER_SYNC
                    {
                        break;
                    }
                    continue;
                }
                break;
            }

            let mut batches = Vec::new();
            split_payload_if_oversized(events, &raw_commands, next_seq, &mut batches)?;

            for (batch_payload, min_local_seq, max_local_seq) in batches {
                let event_count = batch_payload.events.len();
                let pack_seq = next_outbox_pack_seq(store, &my_peer_hmac, max_remote_own_seq)?;
                let sealed = seal_lpk1_pack(
                    &keys,
                    &local_peer_id,
                    pack_seq,
                    current_wrap_gen,
                    &batch_payload,
                )?;
                insert_outbox_row_strict(store, &sealed, min_local_seq, max_local_seq)?;

                let key = format_pack_object_key(&my_peer_hmac, sealed.pack_seq, &sealed.pack_id);
                let _ = backend
                    .put_object_if_absent(&key, sealed.bytes, "application/octet-stream")
                    .await?;
                mark_outbox_uploaded(store, sealed.pack_seq, max_local_seq)?;

                pushed_cursor = pushed_cursor.max(max_local_seq);
                latest_uploaded_head = Some((sealed.pack_seq, sealed.pack_id));
                report.pushed_packs += 1;
                report.pushed_events += event_count;
                sealed_packs_this_cycle += 1;
            }
        }

        if let Some((latest_seq, latest_id)) =
            latest_uploaded_head.filter(|(seq, _)| *seq >= max_remote_own_seq)
        {
            let head =
                build_peer_head_manifest(&keys, &local_peer_id, latest_seq, &latest_id, now_ms());
            let head_bytes = serde_json::to_vec_pretty(&head)?;
            backend
                .put_object(
                    &format_peer_head_key(&my_peer_hmac),
                    head_bytes,
                    "application/json",
                )
                .await?;
            covered_verified_head_seq = covered_verified_head_seq.max(latest_seq);
        }

        if covered_verified_head_seq > 1 {
            let _ = prune_covered_outbox_rows(store, &my_peer_hmac, covered_verified_head_seq)?;
        }

        // 5. Upload local referenced ready CAS blobs (ciphertext dedup via head_object).
        let referenced_before = deduplicate_valid_blobs(store.list_referenced_blob_sha256s()?);
        let mut synced_blobs = load_synced_blob_set(store)?;
        let mut uploaded_budget = 0usize;
        for sha256_hex in referenced_before.keys() {
            if uploaded_budget >= MAX_BLOBS_PER_SYNC {
                break;
            }
            if synced_blobs.contains(sha256_hex) {
                continue;
            }
            let Some(local_byte_len) = local_ready_blob_byte_length(store, sha256_hex)? else {
                continue;
            };
            let Some(sha256_bytes) = decode_lowercase_hex_array::<SHA256_LEN>(sha256_hex) else {
                continue;
            };
            let remote_hmac_hex = blob_path_hmac_hex(&keys, &sha256_bytes);
            let key = format_blob_object_key(&remote_hmac_hex);

            if backend.head_object(&key).await?.is_some() {
                record_synced_blob(store, sha256_hex, &remote_hmac_hex, local_byte_len)?;
                synced_blobs.insert(sha256_hex.clone());
                continue;
            }

            let local_bytes = match cas.read_local_blob_bytes(store.as_ref(), sha256_hex) {
                Ok(bytes) => bytes,
                Err(err) if err.code() == ErrorCode::BlobMissing => continue,
                Err(err) => return Err(err),
            };
            let actual_sha256: [u8; SHA256_LEN] = Sha256::digest(&local_bytes).into();
            if !constant_time_eq_32(&actual_sha256, &sha256_bytes) {
                return Err(LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Local CAS blob failed SHA-256 verification before E2EE upload",
                ));
            }
            let byte_len_i64 = i64::try_from(local_bytes.len()).map_err(|_| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Blob size exceeds supported range",
                )
            })?;
            let encrypted =
                encrypt_lblob1_maybe_offload(&keys, current_wrap_gen, local_bytes).await?;
            let created = backend
                .put_object_if_absent(&key, encrypted.bytes, "application/octet-stream")
                .await?;
            if created {
                report.uploaded_blobs += 1;
            }
            record_synced_blob(store, sha256_hex, &remote_hmac_hex, byte_len_i64)?;
            synced_blobs.insert(sha256_hex.clone());
            uploaded_budget += 1;
        }

        // 6. Enumerate all remote peers, verify head.json MAC, enumerate packs/ as source of truth.
        let peer_entries = backend.list_prefix("peers/").await?;
        let remote_peers = extract_peer_hmacs_from_entries(&peer_entries);
        for peer_hmac in remote_peers.into_iter().take(MAX_REMOTE_PEERS_PER_SYNC) {
            if peer_hmac == my_peer_hmac {
                continue;
            }

            let verified_head = match backend
                .get_object(&format_peer_head_key(&peer_hmac))
                .await?
            {
                Some(head_raw) => {
                    let head = verify_peer_head_manifest(&keys, &vault_id, &peer_hmac, &head_raw)?;
                    touch_known_peer(store, &peer_hmac, &head.peer_id_hex)?;
                    Some(head)
                }
                None => None,
            };

            let packs_prefix = format!("peers/{peer_hmac}/packs/");
            let listed_packs = backend.list_prefix(&packs_prefix).await?;
            let mut candidate_packs = extract_pack_entries_for_peer(&peer_hmac, &listed_packs)?;

            if let Some(head) = verified_head.as_ref().filter(|h| h.latest_pack_seq > 0) {
                candidate_packs.insert((head.latest_pack_seq, head.latest_pack_id_hex.clone()));
            }

            let processed = load_processed_packs_for_peer(store, &peer_hmac)?;
            let mut pulled_for_peer = 0usize;
            for (pack_seq, pack_id_hex) in candidate_packs {
                if pulled_for_peer >= MAX_PACKS_PER_PEER_PER_SYNC {
                    break;
                }
                let pack_seq_i64 = i64::try_from(pack_seq).map_err(|_| {
                    LumiError::new(
                        ErrorCode::CryptoFailed,
                        "Remote LPK1 pack_seq exceeds supported range",
                    )
                })?;
                if processed.contains(&(pack_seq_i64, pack_id_hex.clone())) {
                    continue;
                }

                let filename = format!("{pack_seq:016x}_{pack_id_hex}.lpk");
                let key = format!("peers/{peer_hmac}/packs/{filename}");
                let sealed_bytes = backend.get_object(&key).await?.ok_or_else(|| {
                    LumiError::retryable(
                        ErrorCode::FetchFailed,
                        "Listed remote E2EE pack is missing from object store",
                    )
                })?;

                let opened = open_lpk1_pack(
                    &keys,
                    &vault_id,
                    current_wrap_gen,
                    &peer_hmac,
                    &filename,
                    &sealed_bytes,
                )?;

                let origin_peer = format!("e2ee:{}", opened.peer_id_hex);
                let push_resp = store.apply_remote_events_from_peer_with_raw(
                    Some(&origin_peer),
                    &opened.payload.events,
                    Some(&opened.payload.raw_commands),
                )?;
                if !push_resp.rejected.is_empty() {
                    tracing::warn!(
                        pack_seq,
                        rejected = push_resp.rejected.len(),
                        "Some remote E2EE events were rejected during replay"
                    );
                }

                record_processed_pack(
                    store,
                    &peer_hmac,
                    &opened.peer_id_hex,
                    pack_seq_i64,
                    &opened.pack_id_hex,
                )?;
                report.pulled_packs += 1;
                report.pulled_events_accepted += push_resp.accepted;
                pulled_for_peer += 1;
            }
        }

        // 7. Download & decrypt any referenced blobs missing from local CasBlobStore.
        let referenced_after = deduplicate_valid_blobs(store.list_referenced_blob_sha256s()?);
        let mut downloaded_budget = 0usize;
        for (sha256_hex, mime) in referenced_after {
            if downloaded_budget >= MAX_BLOBS_PER_SYNC {
                break;
            }
            if local_ready_blob_byte_length(store, &sha256_hex)?.is_some() {
                continue;
            }
            let Some(sha256_bytes) = decode_lowercase_hex_array::<SHA256_LEN>(&sha256_hex) else {
                continue;
            };
            let remote_hmac_hex = blob_path_hmac_hex(&keys, &sha256_bytes);
            let key = format_blob_object_key(&remote_hmac_hex);

            let Some(encrypted_bytes) = backend.get_object(&key).await? else {
                // Eventual consistency: remote peer may still be uploading this blob.
                continue;
            };

            let plaintext = decrypt_lblob1_maybe_offload(
                &keys,
                vault_id,
                current_wrap_gen,
                sha256_bytes,
                encrypted_bytes,
            )
            .await?;

            if plaintext.is_empty() {
                return Err(LumiError::new(
                    ErrorCode::CryptoFailed,
                    "Remote LBLOB1 payload is unexpectedly empty",
                ));
            }
            let byte_len_i64 = i64::try_from(plaintext.len()).map_err(|_| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Blob size exceeds supported range",
                )
            })?;
            let effective_mime = sanitize_blob_mime(&mime);
            let _ = cas.put_verified_bytes(store.as_ref(), &plaintext, effective_mime)?;
            record_synced_blob(store, &sha256_hex, &remote_hmac_hex, byte_len_i64)?;
            report.downloaded_blobs += 1;
            downloaded_budget += 1;
        }

        let synced_at = now_ms();
        store.with_immediate_tx(|tx| {
            tx.execute(
                "UPDATE e2ee_config SET last_synced_at = ?1, last_error = NULL WHERE singleton_id = 1",
                params![synced_at],
            )?;
            Ok(())
        })?;

        report.head_seq = store.head_seq()?;
        report.wrap_generation = current_wrap_gen;
        Ok(report)
    }
}

// ==================== Low-Level Utilities ====================

fn hkdf_expand_32(hk: &Hkdf<Sha256>, info: &[u8]) -> LumiResult<Zeroizing<[u8; 32]>> {
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(info, out.as_mut())
        .map_err(|_| LumiError::new(ErrorCode::CryptoFailed, "HKDF-SHA256 key expansion failed"))?;
    Ok(out)
}

fn new_hmac_sha256(key: &[u8]) -> HmacSha256 {
    // HMAC-SHA256 accepts keys of any length; this cannot fail.
    #[allow(clippy::expect_used)]
    <HmacSha256 as hmac::Mac>::new_from_slice(key)
        .expect("HMAC-SHA256 accepts arbitrary key lengths")
}

fn random_bytes_16() -> [u8; 16] {
    let mut buf = [0u8; 16];
    OsRng.fill_bytes(&mut buf);
    buf
}

fn random_master_key() -> Zeroizing<[u8; MASTER_KEY_LEN]> {
    let mut buf = Zeroizing::new([0u8; MASTER_KEY_LEN]);
    OsRng.fill_bytes(buf.as_mut());
    buf
}

fn is_lowercase_hex(raw: &str, expected_len: usize) -> bool {
    raw.len() == expected_len && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn decode_lowercase_hex_array<const N: usize>(raw: &str) -> Option<[u8; N]> {
    if !is_lowercase_hex(raw, N * 2) {
        return None;
    }
    let mut out = [0u8; N];
    hex::decode_to_slice(raw, &mut out).ok()?;
    Some(out)
}

fn decode_base64_exact<const N: usize>(raw: &str) -> Option<[u8; N]> {
    let decoded = STANDARD.decode(raw).ok()?;
    if decoded.len() != N {
        return None;
    }
    let mut out = [0u8; N];
    out.copy_from_slice(&decoded);
    Some(out)
}

fn read_be_u32(slice: &[u8]) -> u32 {
    let mut arr = [0u8; 4];
    arr.copy_from_slice(slice);
    u32::from_be_bytes(arr)
}

fn read_be_u64(slice: &[u8]) -> u64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(slice);
    u64::from_be_bytes(arr)
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn sanitize_blob_mime(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        "application/octet-stream"
    } else {
        trimmed
    }
}

fn non_empty_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn deduplicate_valid_blobs(items: Vec<(String, String)>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (sha, mime) in items {
        if is_lowercase_hex(&sha, SHA256_LEN * 2) {
            map.entry(sha).or_insert(mime);
        }
    }
    map
}

fn sanitize_error_message(err: &LumiError) -> String {
    let payload = err.to_payload();
    let cleaned: String = payload
        .message
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(MAX_LAST_ERROR_CHARS)
        .collect();
    cleaned.trim().to_owned()
}

// ==================== Self-Contained Unit Tests ====================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DocumentKind, DomainCommand, EventActor};

    fn test_keys() -> ([u8; VAULT_ID_LEN], E2eeVaultKeys) {
        let vault_id = [0x11u8; VAULT_ID_LEN];
        let k_master = [0x42u8; MASTER_KEY_LEN];
        let keys = E2eeVaultKeys::derive(vault_id, &k_master).expect("derive keys");
        (vault_id, keys)
    }

    fn sample_event(seq: i64, id: &str, body: String) -> DomainEvent {
        DomainEvent {
            seq,
            event_id: id.to_owned(),
            hlc_ts: 1_735_000_000_000 + seq,
            actor: EventActor::User,
            command: DomainCommand::IngestDocument {
                id: format!("doc-{id}"),
                source_id: None,
                kind: DocumentKind::StreamItem,
                canonical_url: Some(format!("https://example.com/{id}")),
                title: format!("Title {id}"),
                author: Some("Author".to_owned()),
                summary: "Summary".to_owned(),
                content_html: format!("<p>{body}</p>"),
                plain_text: body,
                published_at: 1_735_000_000_000,
                published_at_estimated: None,
                attachments: None,
                thread_parent_id: None,
            },
        }
    }

    /// Deterministic incompressible bytes (xorshift64*) so deflate output exceeds 64 KiB
    /// and spans multiple `LPK1` chunks reliably.
    fn pseudo_random_hex(byte_count: usize, seed: u64) -> String {
        let mut x = seed.max(1);
        let mut raw = Vec::with_capacity(byte_count);
        while raw.len() < byte_count {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            let val = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
            raw.extend_from_slice(&val.to_le_bytes());
        }
        raw.truncate(byte_count);
        hex::encode(raw)
    }

    fn multi_chunk_payload() -> E2eePackPayload {
        // 160 KiB of pseudo-random hex stays well above 130 KiB after deflate (>= 3 chunks of 64 KiB).
        let big = pseudo_random_hex(110_000, 0xCAFE_BABE_1234_5678);
        let mut raw_commands = BTreeMap::new();
        raw_commands.insert("ev-1".to_owned(), "{\"op\":\"ingest_document\"}".to_owned());
        E2eePackPayload {
            events: vec![sample_event(1, "ev-1", big)],
            raw_commands,
        }
    }

    fn split_lpk1_frames(sealed: &[u8]) -> Vec<Vec<u8>> {
        let header = parse_lpk1_header(sealed).expect("valid header");
        let mut offset = LPK1_HEADER_LEN;
        let mut frames = Vec::with_capacity(header.total_chunks as usize);
        for _ in 0..header.total_chunks {
            let len = read_be_u32(&sealed[offset..offset + 4]) as usize;
            let end = offset + 4 + len;
            frames.push(sealed[offset..end].to_vec());
            offset = end;
        }
        assert_eq!(offset, sealed.len());
        frames
    }

    #[test]
    fn subkeys_are_distinct_and_debug_is_redacted() {
        let (_, keys) = test_keys();
        assert_ne!(&*keys.k_pack_aead, &*keys.k_blob_aead);
        assert_ne!(&*keys.k_pack_aead, &*keys.k_path_hmac);
        assert_ne!(&*keys.k_pack_aead, &*keys.k_head_mac);
        assert_ne!(&*keys.k_blob_aead, &*keys.k_path_hmac);
        assert_ne!(&*keys.k_blob_aead, &*keys.k_head_mac);
        assert_ne!(&*keys.k_path_hmac, &*keys.k_head_mac);

        let dbg = format!("{keys:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains(&hex::encode(*keys.k_pack_aead)));
    }

    #[test]
    fn canonical_vault_aad_exact_87_byte_encoding() {
        let vault_id = [0xAAu8; VAULT_ID_LEN];
        let salt = [0xBBu8; VAULT_SALT_LEN];
        let aad = canonical_vault_aad(&vault_id, 7, &salt);
        assert_eq!(aad.len(), 87);
        assert_eq!(&aad[0..14], b"lumi:vault:v3\0");
        assert_eq!(&aad[14..18], &3u32.to_be_bytes());
        assert_eq!(aad[18], 1u8);
        assert_eq!(&aad[19..23], &65_536u32.to_be_bytes());
        assert_eq!(&aad[23..27], &3u32.to_be_bytes());
        assert_eq!(&aad[27..31], &4u32.to_be_bytes());
        assert_eq!(&aad[31..35], &32u32.to_be_bytes());
        assert_eq!(&aad[35..51], &vault_id);
        assert_eq!(&aad[51..55], &7u32.to_be_bytes());
        assert_eq!(&aad[55..87], &salt);
    }

    #[test]
    fn lpk1_seal_open_roundtrip_and_fresh_pack_ids() {
        let (vault_id, keys) = test_keys();
        let peer_id = [0x22u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys, &peer_id);
        assert_eq!(peer_hmac.len(), 64);

        let payload = multi_chunk_payload();
        let sealed_a = seal_lpk1_pack(&keys, &peer_id, 42, 1, &payload).expect("seal a");
        let sealed_b = seal_lpk1_pack(&keys, &peer_id, 42, 1, &payload).expect("seal b");
        assert_ne!(
            sealed_a.pack_id, sealed_b.pack_id,
            "Gate 1 C3 fresh pack_id"
        );
        assert!(sealed_a.total_chunks >= 2, "expected multi-chunk pack");
        assert_eq!(&sealed_a.bytes[0..4], b"LPK1");
        assert_eq!(sealed_a.bytes[4], LPK1_FLAG_DEFLATE);
        assert_eq!(&sealed_a.bytes[5..8], &[0, 0, 0]);

        let opened = open_lpk1_pack(
            &keys,
            &vault_id,
            1,
            &peer_hmac,
            &sealed_a.filename,
            &sealed_a.bytes,
        )
        .expect("open");
        assert_eq!(opened.header.pack_seq, 42);
        assert_eq!(opened.header.pack_id, sealed_a.pack_id);
        assert_eq!(opened.header.wrap_generation, 1);
        assert_eq!(opened.payload.events.len(), 1);
        assert_eq!(opened.payload.events[0].event_id, "ev-1");
        assert_eq!(
            opened.payload.raw_commands.get("ev-1").map(String::as_str),
            Some("{\"op\":\"ingest_document\"}")
        );
    }

    #[test]
    fn lpk1_chunk_reorder_tamper_rejected() {
        let (vault_id, keys) = test_keys();
        let peer_id = [0x23u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys, &peer_id);
        let sealed = seal_lpk1_pack(&keys, &peer_id, 1, 1, &multi_chunk_payload()).expect("seal");
        assert!(sealed.total_chunks >= 2);

        let mut frames = split_lpk1_frames(&sealed.bytes);
        frames.swap(0, 1);
        let mut tampered = sealed.bytes[..LPK1_HEADER_LEN].to_vec();
        for f in frames {
            tampered.extend_from_slice(&f);
        }

        let err = open_lpk1_pack(&keys, &vault_id, 1, &peer_hmac, &sealed.filename, &tampered)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::CryptoFailed);
    }

    #[test]
    fn lpk1_tail_truncation_and_header_count_tamper_rejected() {
        let (vault_id, keys) = test_keys();
        let peer_id = [0x24u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys, &peer_id);
        let sealed = seal_lpk1_pack(&keys, &peer_id, 1, 1, &multi_chunk_payload()).expect("seal");
        assert!(sealed.total_chunks >= 2);

        // Drop last byte.
        let truncated_byte = &sealed.bytes[..sealed.bytes.len() - 1];
        assert_eq!(
            open_lpk1_pack(
                &keys,
                &vault_id,
                1,
                &peer_hmac,
                &sealed.filename,
                truncated_byte,
            )
            .unwrap_err()
            .code(),
            ErrorCode::CryptoFailed
        );

        // Drop final chunk AND rewrite header total_chunks to total_chunks - 1.
        let mut frames = split_lpk1_frames(&sealed.bytes);
        frames.pop();
        let mut rewritten = sealed.bytes[..LPK1_HEADER_LEN].to_vec();
        rewritten[68..72].copy_from_slice(&(frames.len() as u32).to_be_bytes());
        for f in frames {
            rewritten.extend_from_slice(&f);
        }
        assert_eq!(
            open_lpk1_pack(
                &keys,
                &vault_id,
                1,
                &peer_hmac,
                &sealed.filename,
                &rewritten
            )
            .unwrap_err()
            .code(),
            ErrorCode::CryptoFailed
        );
    }

    #[test]
    fn lpk1_trailing_byte_injection_rejected() {
        let (vault_id, keys) = test_keys();
        let peer_id = [0x25u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys, &peer_id);
        let payload = E2eePackPayload {
            events: vec![sample_event(1, "ev-small", "hello world".to_owned())],
            raw_commands: BTreeMap::new(),
        };
        let sealed = seal_lpk1_pack(&keys, &peer_id, 5, 1, &payload).expect("seal");

        let mut injected = sealed.bytes.clone();
        injected.push(0x00);
        let err = open_lpk1_pack(&keys, &vault_id, 1, &peer_hmac, &sealed.filename, &injected)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::CryptoFailed);
    }

    #[test]
    fn lpk1_cross_peer_hmac_transplant_rejected() {
        let (vault_id, keys) = test_keys();
        let peer_a = [0x31u8; PEER_ID_LEN];
        let peer_b = [0x32u8; PEER_ID_LEN];
        let hmac_b = compute_peer_hmac(&keys, &peer_b);
        let payload = E2eePackPayload {
            events: vec![sample_event(1, "ev-a", "peer A event".to_owned())],
            raw_commands: BTreeMap::new(),
        };
        let sealed = seal_lpk1_pack(&keys, &peer_a, 1, 1, &payload).expect("seal");

        let err = open_lpk1_pack(
            &keys,
            &vault_id,
            1,
            &hmac_b,
            &sealed.filename,
            &sealed.bytes,
        )
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::CryptoFailed);
    }

    #[test]
    fn lpk1_filename_pack_seq_and_pack_id_rename_rejected() {
        let (vault_id, keys) = test_keys();
        let peer_id = [0x33u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys, &peer_id);
        let payload = E2eePackPayload {
            events: vec![sample_event(1, "ev-1", "rename test".to_owned())],
            raw_commands: BTreeMap::new(),
        };
        let sealed = seal_lpk1_pack(&keys, &peer_id, 7, 1, &payload).expect("seal");

        let wrong_seq_name = format_pack_filename(8, &sealed.pack_id);
        assert_eq!(
            open_lpk1_pack(
                &keys,
                &vault_id,
                1,
                &peer_hmac,
                &wrong_seq_name,
                &sealed.bytes,
            )
            .unwrap_err()
            .code(),
            ErrorCode::CryptoFailed
        );

        let mut other_id = sealed.pack_id;
        other_id[0] ^= 0xFF;
        let wrong_id_name = format_pack_filename(7, &other_id);
        assert_eq!(
            open_lpk1_pack(
                &keys,
                &vault_id,
                1,
                &peer_hmac,
                &wrong_id_name,
                &sealed.bytes
            )
            .unwrap_err()
            .code(),
            ErrorCode::CryptoFailed
        );

        assert!(
            parse_pack_filename("000000000000000A_0123456789abcdef0123456789abcdef.lpk").is_none()
        );
        assert!(
            parse_pack_filename("000000000000000a_0123456789ABCDEF0123456789abcdef.lpk").is_none()
        );
        assert!(
            parse_pack_filename("000000000000000a_0123456789abcdef0123456789abcdef.lpk").is_some()
        );
    }

    #[test]
    fn lpk1_decompression_bomb_inside_valid_pack_rejected() {
        let (vault_id, keys) = test_keys();
        let peer_id = [0x34u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys, &peer_id);
        // 9 MiB of zeros compresses into ~9 KiB (1 valid chunk), exceeding the 8 MiB inflation cap.
        let bomb = vec![b'A'; LPK1_MAX_UNCOMPRESSED_BYTES + 1024 * 1024];
        let sealed = seal_lpk1_raw_plaintext(&keys, &peer_id, 1, 1, &bomb).expect("seal bomb");
        assert_eq!(sealed.total_chunks, 1);

        let err = open_lpk1_pack(
            &keys,
            &vault_id,
            1,
            &peer_hmac,
            &sealed.filename,
            &sealed.bytes,
        )
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::CryptoFailed);
    }

    #[test]
    fn lblob1_600kib_multiframe_roundtrip_opacity_and_tamper() {
        let (vault_id, keys) = test_keys();
        let mut plaintext = vec![0u8; 600 * 1024];
        for (i, byte) in plaintext.iter_mut().enumerate() {
            *byte = ((i.wrapping_mul(31) ^ (i >> 8)) & 0xFF) as u8;
        }

        let enc = encrypt_lblob1(&keys, 1, &plaintext).expect("encrypt 600 KiB blob");
        assert_eq!(enc.total_frames, 3); // 256 + 256 + 88 KiB
        assert_eq!(&enc.bytes[0..4], b"LBL1");
        // Gate 1 H4: header stores opaque blob_path_hmac, NEVER raw plaintext_sha256.
        assert_eq!(&enc.bytes[20..52], &enc.blob_path_hmac);
        assert_ne!(&enc.bytes[20..52], &enc.plaintext_sha256);
        assert!(
            !enc.bytes[..LBLOB1_HEADER_LEN]
                .windows(SHA256_LEN)
                .any(|w| w == enc.plaintext_sha256),
            "raw plaintext SHA-256 leaked into LBLOB1 header"
        );

        let dec = decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &enc.bytes)
            .expect("decrypt 600 KiB blob");
        assert_eq!(dec, plaintext);

        // Wrong expected SHA-256 rejected.
        let mut bad_sha = enc.plaintext_sha256;
        bad_sha[0] ^= 0x01;
        assert_eq!(
            decrypt_lblob1(&keys, &vault_id, 1, &bad_sha, &enc.bytes)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );

        // Swap frame 0 and frame 1 (both 256 KiB + 16B tag) -> rejected by nonce/AAD frame_index.
        let frame_wire_len = 4 + LBLOB1_FRAME_PLAINTEXT_LEN + AEAD_TAG_LEN;
        let mut reordered = enc.bytes.clone();
        let f0 = reordered[LBLOB1_HEADER_LEN..LBLOB1_HEADER_LEN + frame_wire_len].to_vec();
        let f1 = reordered
            [LBLOB1_HEADER_LEN + frame_wire_len..LBLOB1_HEADER_LEN + 2 * frame_wire_len]
            .to_vec();
        reordered[LBLOB1_HEADER_LEN..LBLOB1_HEADER_LEN + frame_wire_len].copy_from_slice(&f1);
        reordered[LBLOB1_HEADER_LEN + frame_wire_len..LBLOB1_HEADER_LEN + 2 * frame_wire_len]
            .copy_from_slice(&f0);
        assert_eq!(
            decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &reordered)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );

        // Trailing byte injection rejected.
        let mut trailing = enc.bytes.clone();
        trailing.push(0x99);
        assert_eq!(
            decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &trailing)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );

        // Tail truncation rejected.
        assert_eq!(
            decrypt_lblob1(
                &keys,
                &vault_id,
                1,
                &enc.plaintext_sha256,
                &enc.bytes[..enc.bytes.len() - 5],
            )
            .unwrap_err()
            .code(),
            ErrorCode::CryptoFailed
        );

        // Fake inflated plaintext_len (200 MiB) on small header rejected immediately without OOM.
        let mut fake_len = enc.bytes[..LBLOB1_HEADER_LEN + 20].to_vec();
        fake_len[68..76].copy_from_slice(&LBLOB1_MAX_PLAINTEXT_BYTES.to_be_bytes());
        fake_len[76..80].copy_from_slice(&800u32.to_be_bytes());
        assert_eq!(
            decrypt_lblob1(&keys, &vault_id, 1, &enc.plaintext_sha256, &fake_len)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );

        // Zero-byte LBLOB1 edge case uses 1 empty authenticated frame.
        let empty_enc = encrypt_lblob1(&keys, 1, &[]).expect("encrypt empty blob");
        assert_eq!(empty_enc.total_frames, 1);
        let empty_dec = decrypt_lblob1(
            &keys,
            &vault_id,
            1,
            &empty_enc.plaintext_sha256,
            &empty_enc.bytes,
        )
        .expect("decrypt empty blob");
        assert!(empty_dec.is_empty());
    }

    #[test]
    fn directory_listing_enumerates_forked_peer_same_pack_seq_entries() {
        let peer_hmac = "a".repeat(64);
        let peer_entries = vec![
            RemoteObjectEntry {
                key: format!("peers/{peer_hmac}/head.json"),
                byte_length: Some(128),
                etag: None,
            },
            RemoteObjectEntry {
                key: "peers/not-a-valid-hmac/".to_owned(),
                byte_length: None,
                etag: None,
            },
        ];
        let peers = extract_peer_hmacs_from_entries(&peer_entries);
        assert_eq!(peers.len(), 1);
        assert!(peers.contains(&peer_hmac));

        let id_a = "1".repeat(32);
        let id_b = "2".repeat(32);
        let pack_entries = vec![
            RemoteObjectEntry {
                key: format!("peers/{peer_hmac}/packs/0000000000000001_{id_a}.lpk"),
                byte_length: Some(256),
                etag: None,
            },
            RemoteObjectEntry {
                key: format!("peers/{peer_hmac}/packs/0000000000000001_{id_b}.lpk"),
                byte_length: Some(256),
                etag: None,
            },
        ];
        let parsed = extract_pack_entries_for_peer(&peer_hmac, &pack_entries).expect("parse packs");
        assert_eq!(parsed.len(), 2, "Gate 1 H5 forked peer packs preserved");
        assert!(parsed.contains(&(1, id_a)));
        assert!(parsed.contains(&(1, id_b)));
    }

    #[test]
    fn argon2id_parameter_downgrade_rejected_before_kdf() {
        let base = VaultManifestV3 {
            version: 3,
            kdf: "argon2id".to_owned(),
            m_kib: 65_536,
            t_cost: 3,
            p_cost: 4,
            vault_id_hex: hex::encode([0x55u8; VAULT_ID_LEN]),
            wrap_generation: 1,
            salt_b64: STANDARD.encode([0x66u8; VAULT_SALT_LEN]),
            wrap_nonce_b64: STANDARD.encode([0x77u8; XNONCE_LEN]),
            wrapped_master_key_b64: STANDARD.encode([0x88u8; MASTER_KEY_LEN + AEAD_TAG_LEN]),
        };
        assert!(base.validate_strict().is_ok());

        let mut cases = Vec::new();
        let mut m = base.clone();
        m.m_kib = 8;
        cases.push(m);
        let mut m = base.clone();
        m.t_cost = 1;
        cases.push(m);
        let mut m = base.clone();
        m.p_cost = 1;
        cases.push(m);
        let mut m = base.clone();
        m.kdf = "argon2i".to_owned();
        cases.push(m);
        let mut m = base.clone();
        m.version = 2;
        cases.push(m);
        let mut m = base.clone();
        m.wrap_generation = 0;
        cases.push(m);
        let mut m = base.clone();
        m.salt_b64 = STANDARD.encode([0x66u8; 16]);
        cases.push(m);
        let mut m = base.clone();
        m.wrap_nonce_b64 = STANDARD.encode([0x77u8; 12]);
        cases.push(m);
        let mut m = base.clone();
        m.vault_id_hex = m.vault_id_hex.to_ascii_uppercase();
        cases.push(m);

        for invalid in cases {
            let err = unwrap_vault_manifest(&invalid, "any-long-passphrase").unwrap_err();
            assert_eq!(err.code(), ErrorCode::CryptoFailed);
        }

        // Unknown fields must also be rejected (`deny_unknown_fields`).
        let mut json_val = serde_json::to_value(&base).expect("to value");
        json_val
            .as_object_mut()
            .expect("obj")
            .insert("extra_field".to_owned(), serde_json::json!(true));
        let raw = serde_json::to_vec(&json_val).expect("to vec");
        assert_eq!(
            VaultManifestV3::parse_and_validate(&raw)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
    }

    #[test]
    fn wrap_generation_rollback_and_future_generation_rejected() {
        let (vault_id, keys) = test_keys();
        let vid_hex = hex::encode(vault_id);
        let manifest_gen1 = ValidatedVaultManifest {
            vault_id,
            vault_id_hex: vid_hex.clone(),
            wrap_generation: 1,
            salt: [1u8; VAULT_SALT_LEN],
            wrap_nonce: [2u8; XNONCE_LEN],
            wrapped_master_key: [3u8; MASTER_KEY_LEN + AEAD_TAG_LEN],
        };
        assert_eq!(
            verify_remote_vault_pin(&manifest_gen1, Some(&vid_hex), 2)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
        let other_vid = hex::encode([0x99u8; VAULT_ID_LEN]);
        assert_eq!(
            verify_remote_vault_pin(&manifest_gen1, Some(&other_vid), 1)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
        assert!(verify_remote_vault_pin(&manifest_gen1, Some(&vid_hex), 1).is_ok());

        // Future pack & blob generations (> current_vault_wrap_generation) must be rejected.
        let peer_id = [0x44u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys, &peer_id);
        let payload = E2eePackPayload {
            events: vec![sample_event(1, "ev-future", "future".to_owned())],
            raw_commands: BTreeMap::new(),
        };
        let sealed_gen3 = seal_lpk1_pack(&keys, &peer_id, 1, 3, &payload).expect("seal gen3");
        assert_eq!(
            open_lpk1_pack(
                &keys,
                &vault_id,
                2,
                &peer_hmac,
                &sealed_gen3.filename,
                &sealed_gen3.bytes,
            )
            .unwrap_err()
            .code(),
            ErrorCode::CryptoFailed
        );

        let blob_gen3 = encrypt_lblob1(&keys, 3, b"future blob bytes").expect("encrypt gen3");
        assert_eq!(
            decrypt_lblob1(
                &keys,
                &vault_id,
                2,
                &blob_gen3.plaintext_sha256,
                &blob_gen3.bytes
            )
            .unwrap_err()
            .code(),
            ErrorCode::CryptoFailed
        );
    }

    #[test]
    fn passphrase_rotation_preserves_master_key_and_historical_pack_and_blob_decrypt() {
        let vault_id = [0x7Au8; VAULT_ID_LEN];
        let k_master = Zeroizing::new([0xC3u8; MASTER_KEY_LEN]);
        let old_pass = "correct-horse-battery-staple-1";
        let new_pass = "rotated-correct-horse-staple-2";

        let manifest_v1 =
            wrap_vault_manifest(vault_id, 1, &k_master, old_pass).expect("wrap gen 1");
        let (decoded_v1, unwrapped_v1) =
            unwrap_vault_manifest(&manifest_v1, old_pass).expect("unwrap gen 1");
        assert_eq!(decoded_v1.wrap_generation, 1);
        assert_eq!(&*unwrapped_v1, &*k_master);

        let keys_v1 = E2eeVaultKeys::derive(vault_id, &unwrapped_v1).expect("derive v1");
        let peer_id = [0x51u8; PEER_ID_LEN];
        let peer_hmac = compute_peer_hmac(&keys_v1, &peer_id);
        let old_payload = E2eePackPayload {
            events: vec![sample_event(1, "ev-hist", "written at gen 1".to_owned())],
            raw_commands: BTreeMap::new(),
        };
        let hist_pack = seal_lpk1_pack(&keys_v1, &peer_id, 1, 1, &old_payload).expect("seal v1");
        let hist_blob = encrypt_lblob1(&keys_v1, 1, b"historical gen-1 blob").expect("blob v1");

        // Rotate passphrase -> wrap_generation = 2, fresh salt/nonce, same K_master.
        let manifest_v2 =
            wrap_vault_manifest(vault_id, 2, &unwrapped_v1, new_pass).expect("wrap gen 2");
        assert_ne!(manifest_v1.salt_b64, manifest_v2.salt_b64);
        assert_ne!(manifest_v1.wrap_nonce_b64, manifest_v2.wrap_nonce_b64);

        // Old passphrase cannot unwrap generation 2 manifest.
        assert_eq!(
            unwrap_vault_manifest(&manifest_v2, old_pass)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );

        // New passphrase unwraps the exact same K_master.
        let (decoded_v2, unwrapped_v2) =
            unwrap_vault_manifest(&manifest_v2, new_pass).expect("unwrap gen 2");
        assert_eq!(decoded_v2.wrap_generation, 2);
        assert_eq!(&*unwrapped_v2, &*k_master);

        // Tampering wrap_generation in manifest fails canonical_vault_aad authentication.
        let mut tampered_v2 = manifest_v2.clone();
        tampered_v2.wrap_generation = 3;
        assert_eq!(
            unwrap_vault_manifest(&tampered_v2, new_pass)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );

        // Historical generation 1 pack & blob still decrypt under generation 2 vault window (Gate 1 M1).
        let keys_v2 = E2eeVaultKeys::derive(vault_id, &unwrapped_v2).expect("derive v2");
        let opened_hist = open_lpk1_pack(
            &keys_v2,
            &vault_id,
            2,
            &peer_hmac,
            &hist_pack.filename,
            &hist_pack.bytes,
        )
        .expect("decrypt historical gen-1 pack at gen 2");
        assert_eq!(opened_hist.header.wrap_generation, 1);
        assert_eq!(opened_hist.payload.events[0].event_id, "ev-hist");

        let decrypted_hist_blob = decrypt_lblob1(
            &keys_v2,
            &vault_id,
            2,
            &hist_blob.plaintext_sha256,
            &hist_blob.bytes,
        )
        .expect("decrypt historical gen-1 blob at gen 2");
        assert_eq!(decrypted_hist_blob, b"historical gen-1 blob");
    }

    #[test]
    fn peer_head_manifest_hmac_verification_and_tamper() {
        let (vault_id, keys) = test_keys();
        let peer_a = [0x61u8; PEER_ID_LEN];
        let peer_b = [0x62u8; PEER_ID_LEN];
        let hmac_a = compute_peer_hmac(&keys, &peer_a);
        let hmac_b = compute_peer_hmac(&keys, &peer_b);
        let pack_id = [0x9Au8; PACK_ID_LEN];

        let head = build_peer_head_manifest(&keys, &peer_a, 12, &pack_id, 1_735_000_000_000);
        let raw = serde_json::to_vec(&head).expect("serialize head");

        let verified =
            verify_peer_head_manifest(&keys, &vault_id, &hmac_a, &raw).expect("verify head");
        assert_eq!(verified, head);

        // Cross-peer transplant rejected.
        assert_eq!(
            verify_peer_head_manifest(&keys, &vault_id, &hmac_b, &raw)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );

        // Tampered seq rejected.
        let mut tampered = head.clone();
        tampered.latest_pack_seq = 11;
        let tampered_raw = serde_json::to_vec(&tampered).expect("serialize");
        assert_eq!(
            verify_peer_head_manifest(&keys, &vault_id, &hmac_a, &tampered_raw)
                .unwrap_err()
                .code(),
            ErrorCode::CryptoFailed
        );
    }

    #[test]
    fn passphrase_policy_origin_binding_and_bucket_validation() {
        assert_eq!(
            validate_new_passphrase("short9chr", None)
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );
        assert_eq!(
            validate_new_passphrase("          ", None)
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );
        // 10 Unicode scalar values accepted.
        assert!(validate_new_passphrase("零知识端到端加密同步", None).is_ok());

        // Login password reuse rejected.
        let reuse_err =
            validate_new_passphrase("same-as-login-pw", Some(&|pw| Ok(pw == "same-as-login-pw")))
                .unwrap_err();
        assert_eq!(reuse_err.code(), ErrorCode::ValidationFailed);

        // S3 bucket rules (Gate 1 H7).
        assert!(is_valid_s3_bucket_name("lumi-e2ee.sync-01"));
        assert!(!is_valid_s3_bucket_name("ab"));
        assert!(!is_valid_s3_bucket_name("UpperCase"));
        assert!(!is_valid_s3_bucket_name("bad..bucket"));
        assert!(!is_valid_s3_bucket_name("-leading-dash"));

        // Private endpoint authorization (Gate 1 H7).
        assert!(!can_allow_private_endpoint(
            RuntimeHabitat::Server,
            UserRole::Member
        ));
        assert!(can_allow_private_endpoint(
            RuntimeHabitat::Server,
            UserRole::Admin
        ));
        assert!(can_allow_private_endpoint(
            RuntimeHabitat::DesktopLocal,
            UserRole::Member
        ));

        // Origin canonicalization and credential re-entry enforcement on origin change.
        let o1 = canonical_endpoint_origin(
            E2eeBackendKind::WebDav,
            "https://DAV.Example.com/remote.php/dav",
            "lumi",
        )
        .expect("o1");
        let o2 = canonical_endpoint_origin(
            E2eeBackendKind::WebDav,
            "https://dav.example.com:443/other",
            "lumi",
        )
        .expect("o2");
        assert_eq!(o1, o2);

        let existing = Some(StoredE2eeCredentials {
            origin: o1.clone(),
            access_key_or_user: Some("alice".to_owned()),
            secret_key_or_password: Some("super-secret".to_owned()),
        });
        let evil_req = ConfigureE2eeRequest {
            enabled: true,
            backend: E2eeBackendKind::WebDav,
            endpoint_url: "https://evil.example.com/dav".to_owned(),
            bucket_or_root: "lumi".to_owned(),
            region: None,
            access_key_or_user: None,
            secret_key_or_password: None,
            passphrase: None,
            allow_private_endpoint: false,
        };
        assert_eq!(
            resolve_credentials_for_configure(
                existing,
                Some(&o1),
                "https://evil.example.com:443",
                &evil_req,
            )
            .unwrap_err()
            .code(),
            ErrorCode::ValidationFailed
        );
    }

    struct CountingPackBackend {
        inner: Arc<crate::object_store::MemoryObjectStore>,
        pack_get_count: std::sync::atomic::AtomicUsize,
    }

    impl CountingPackBackend {
        fn new() -> Self {
            Self {
                inner: Arc::new(crate::object_store::MemoryObjectStore::new()),
                pack_get_count: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn reset_pack_gets(&self) {
            self.pack_get_count
                .store(0, std::sync::atomic::Ordering::SeqCst);
        }

        fn pack_gets(&self) -> usize {
            self.pack_get_count
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl ObjectStoreBackend for CountingPackBackend {
        fn kind(&self) -> E2eeBackendKind {
            self.inner.kind()
        }

        fn get_object<'a>(
            &'a self,
            key: &'a str,
        ) -> crate::object_store::BoxFuture<'a, LumiResult<Option<Vec<u8>>>> {
            if key.contains("/packs/") {
                self.pack_get_count
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            self.inner.get_object(key)
        }

        fn put_object<'a>(
            &'a self,
            key: &'a str,
            bytes: Vec<u8>,
            content_type: &'a str,
        ) -> crate::object_store::BoxFuture<'a, LumiResult<()>> {
            self.inner.put_object(key, bytes, content_type)
        }

        fn put_object_if_absent<'a>(
            &'a self,
            key: &'a str,
            bytes: Vec<u8>,
            content_type: &'a str,
        ) -> crate::object_store::BoxFuture<'a, LumiResult<bool>> {
            self.inner.put_object_if_absent(key, bytes, content_type)
        }

        fn head_object<'a>(
            &'a self,
            key: &'a str,
        ) -> crate::object_store::BoxFuture<'a, LumiResult<Option<RemoteObjectEntry>>> {
            self.inner.head_object(key)
        }

        fn list_prefix<'a>(
            &'a self,
            prefix: &'a str,
        ) -> crate::object_store::BoxFuture<'a, LumiResult<Vec<RemoteObjectEntry>>> {
            self.inner.list_prefix(prefix)
        }
    }

    async fn seed_fast_e2ee_fixture(
        dir: &std::path::Path,
        backend: Arc<dyn ObjectStoreBackend>,
        peer_id: [u8; PEER_ID_LEN],
    ) -> (
        Arc<UserStore>,
        Arc<CasBlobStore>,
        Arc<SecretVault>,
        [u8; VAULT_ID_LEN],
        E2eeVaultKeys,
        String,
        E2eeSyncCoordinator,
    ) {
        let store = Arc::new(UserStore::open(dir.join("lumi.sqlite")).expect("open store"));
        let cas = Arc::new(CasBlobStore::new(dir.join("blobs")).expect("open cas"));
        let vault = Arc::new(SecretVault::new(dir.join("secrets.json")));
        let vault_id = [0x33u8; VAULT_ID_LEN];
        let vault_id_hex = hex::encode(vault_id);
        let k_master = [0x66u8; MASTER_KEY_LEN];
        let keys = E2eeVaultKeys::derive(vault_id, &k_master).expect("derive keys");
        let manifest = VaultManifestV3 {
            version: 3,
            kdf: "argon2id".to_owned(),
            m_kib: 65_536,
            t_cost: 3,
            p_cost: 4,
            vault_id_hex: vault_id_hex.clone(),
            wrap_generation: 1,
            salt_b64: STANDARD.encode([0x11u8; VAULT_SALT_LEN]),
            wrap_nonce_b64: STANDARD.encode([0x22u8; XNONCE_LEN]),
            wrapped_master_key_b64: STANDARD.encode([0x44u8; MASTER_KEY_LEN + AEAD_TAG_LEN]),
        };
        backend
            .put_object(
                VAULT_MANIFEST_KEY,
                serde_json::to_vec(&manifest).expect("serialize vault manifest"),
                "application/json",
            )
            .await
            .expect("upload vault manifest");
        cache_master_key(&vault, &vault_id_hex, &k_master).expect("cache master key");

        let epoch = store.store_epoch().expect("store epoch");
        upsert_e2ee_config(
            &store,
            &E2eeConfigRow {
                enabled: true,
                backend: E2eeBackendKind::Memory,
                endpoint_url: "memory://test".to_owned(),
                bucket_or_root: "unit".to_owned(),
                region: None,
                allow_private_endpoint: true,
                store_epoch: Some(epoch),
                vault_id_hex: Some(vault_id_hex),
                local_peer_id_hex: Some(hex::encode(peer_id)),
                min_wrap_generation: 1,
                last_pushed_local_seq: 0,
                last_synced_at: None,
                last_error: None,
            },
        )
        .expect("upsert e2ee config");

        let my_peer_hmac = compute_peer_hmac(&keys, &peer_id);
        let coordinator = E2eeSyncCoordinator::with_backend_override(SsrfGuard::default(), backend);
        (store, cas, vault, vault_id, keys, my_peer_hmac, coordinator)
    }

    #[tokio::test]
    async fn deep_history_restore_over_1024_remote_own_packs_seals_at_1051_without_collision() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = Arc::new(crate::object_store::MemoryObjectStore::new());
        let peer_id = [0x71u8; PEER_ID_LEN];
        let (store, cas, vault, vault_id, keys, my_peer_hmac, coordinator) =
            seed_fast_e2ee_fixture(dir.path(), backend.clone(), peer_id).await;

        // Seed 1,050 remote own packs with NO head.json to verify the full BTreeSet
        // pre-scan runs before the MAX_PACKS_PER_PEER_PER_SYNC (1,024) recovery cap.
        let total_remote: u64 = 1_050;
        for seq in 1..=total_remote {
            let ev = sample_event(seq as i64, &format!("ev-r-{seq}"), format!("b{seq}"));
            let payload = E2eePackPayload {
                events: vec![ev],
                raw_commands: BTreeMap::new(),
            };
            let sealed = seal_lpk1_pack(&keys, &peer_id, seq, 1, &payload).expect("seal pack");
            let key = format_pack_object_key(&my_peer_hmac, sealed.pack_seq, &sealed.pack_id);
            backend
                .put_object(&key, sealed.bytes, "application/octet-stream")
                .await
                .expect("put remote pack");
        }

        // Write a post-restore local event before syncing.
        let local_cmd = sample_event(1, "ev-post-restore", "fresh local write".to_owned()).command;
        store
            .commit_events(EventActor::User, &[local_cmd])
            .expect("commit post-restore local event");

        let report = coordinator
            .sync_now(Arc::clone(&store), Arc::clone(&cas), Arc::clone(&vault))
            .await
            .expect("sync after restore");
        assert_eq!(report.pulled_packs, MAX_PACKS_PER_PEER_PER_SYNC);
        assert_eq!(report.pushed_packs, 1);

        let listed = backend
            .list_prefix(&format!("peers/{my_peer_hmac}/packs/"))
            .await
            .expect("list packs");
        let parsed = extract_pack_entries_for_peer(&my_peer_hmac, &listed).expect("parse packs");
        assert_eq!(parsed.len(), (total_remote + 1) as usize);
        let unique_seqs: BTreeSet<u64> = parsed.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(
            unique_seqs.len(),
            (total_remote + 1) as usize,
            "pack_seq collision detected across 1..=1051"
        );
        assert_eq!(unique_seqs.last().copied(), Some(1_051));

        let head_raw = backend
            .get_object(&format_peer_head_key(&my_peer_hmac))
            .await
            .expect("get head")
            .expect("head uploaded");
        let head =
            verify_peer_head_manifest(&keys, &vault_id, &my_peer_hmac, &head_raw).expect("head");
        assert_eq!(head.latest_pack_seq, 1_051);

        let outbox_seqs: Vec<i64> = store
            .with_connection(|conn| {
                let mut stmt =
                    conn.prepare("SELECT pack_seq FROM e2ee_outbox ORDER BY pack_seq ASC")?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            })
            .expect("read outbox");
        assert_eq!(outbox_seqs, vec![1_051]);
    }

    #[tokio::test]
    async fn head_covered_outbox_pruning_avoids_redundant_step3b_redownloads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = Arc::new(CountingPackBackend::new());
        let peer_id = [0x82u8; PEER_ID_LEN];
        let (store, cas, vault, _vault_id, _keys, my_peer_hmac, coordinator) =
            seed_fast_e2ee_fixture(dir.path(), backend.clone(), peer_id).await;

        for i in 1..=4 {
            let cmd = sample_event(i, &format!("ev-prune-{i}"), format!("body-{i}")).command;
            store
                .commit_events(EventActor::User, &[cmd])
                .expect("commit local event");
            let report = coordinator
                .sync_now(Arc::clone(&store), Arc::clone(&cas), Arc::clone(&vault))
                .await
                .expect("sync pack");
            assert_eq!(report.pushed_packs, 1);
        }

        // Packs 1..=3 are strictly below covered head.json seq=4 and must have been moved to
        // e2ee_processed_packs and pruned from e2ee_outbox; pack 4 stays in e2ee_outbox.
        let outbox_seqs: Vec<i64> = store
            .with_connection(|conn| {
                let mut stmt =
                    conn.prepare("SELECT pack_seq FROM e2ee_outbox ORDER BY pack_seq ASC")?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            })
            .expect("query outbox");
        assert_eq!(outbox_seqs, vec![4]);

        let processed_seqs: Vec<i64> = store
            .with_connection(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT pack_seq FROM e2ee_processed_packs
                     WHERE peer_hmac_hex = ?1
                     ORDER BY pack_seq ASC",
                )?;
                let rows = stmt.query_map(params![&my_peer_hmac], |r| r.get::<_, i64>(0))?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
            })
            .expect("query processed");
        assert_eq!(processed_seqs, vec![1, 2, 3]);

        // Un-uploaded rows (uploaded = 0) below covered_seq must NEVER be pruned.
        store
            .with_immediate_tx(|tx| {
                tx.execute(
                    "INSERT INTO e2ee_outbox (
                        pack_seq, pack_id_hex, min_local_seq, max_local_seq, sealed_bytes, uploaded, created_at
                     ) VALUES (2, ?1, 2, 2, X'01', 0, 1)",
                    params!["a".repeat(32)],
                )?;
                Ok(())
            })
            .expect("insert pending row");
        assert_eq!(
            prune_covered_outbox_rows(&store, &my_peer_hmac, 4).expect("prune with pending"),
            0
        );
        store
            .with_immediate_tx(|tx| {
                tx.execute(
                    "DELETE FROM e2ee_outbox WHERE pack_seq = 2 AND uploaded = 0",
                    [],
                )?;
                Ok(())
            })
            .expect("cleanup pending row");

        // Next sync_now must perform ZERO Step 3b pack GETs for pruned own packs 1..=3.
        backend.reset_pack_gets();
        let next_report = coordinator
            .sync_now(Arc::clone(&store), Arc::clone(&cas), Arc::clone(&vault))
            .await
            .expect("idle sync after pruning");
        assert_eq!(next_report.pulled_packs, 0);
        assert_eq!(next_report.pushed_packs, 0);
        assert_eq!(
            backend.pack_gets(),
            0,
            "pruned own packs must not trigger redundant Step 3b re-downloads"
        );
    }
}
