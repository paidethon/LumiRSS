use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use parking_lot::{Mutex, RwLock, RwLockReadGuard};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::now_ms;
use crate::db::user::UserStore;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{BlobObjectMeta, BlobObjectState, BlobUploadInitRequest, BlobUploadSession};

/// Hard maximum size for a single content-addressed blob (200 MiB).
pub const MAX_BLOB_BYTES: u64 = 200 * 1024 * 1024;

/// Maximum number of concurrent unfinished upload sessions permitted per tenant store.
pub const MAX_ACTIVE_UPLOADS_PER_STORE: usize = 32;

/// Default TTL (24 hours) after which inactive upload sessions and orphan `.part` files are
/// eligible for automatic garbage collection (Gate 2 M-B).
pub const DEFAULT_ORPHAN_STAGING_TTL_MS: i64 = 24 * 60 * 60 * 1000;

const MAX_MIME_LEN: usize = 128;
const HASH_BUFFER_BYTES: usize = 64 * 1024;
const INCOMING_DIR_NAME: &str = ".incoming";
const READY_PREFIX: &str = "ready_";
const READY_PREFIX_HEX_LEN: usize = 16;
const MAX_RECENT_COMPLETED: usize = 256;

/// Validates that `raw` (after trimming surrounding whitespace) is an exact 64-character
/// lowercase ASCII hexadecimal SHA-256 digest (`^[0-9a-f]{64}$`).
pub fn validate_sha256_hex(raw: &str) -> LumiResult<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && is_lowercase_hex(trimmed) {
        Ok(trimmed.to_string())
    } else {
        Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid SHA-256 digest: expected exactly 64 lowercase ASCII hex characters",
        ))
    }
}

/// Validates that `raw` is a safe upload session identifier matching `^[A-Za-z0-9_-]{8,64}$`
/// with no path traversal sequences, slashes, or NUL bytes.
pub fn validate_upload_id(raw: &str) -> LumiResult<&str> {
    if (8..=64).contains(&raw.len())
        && !raw.contains("..")
        && !raw.contains('/')
        && !raw.contains('\\')
        && !raw.contains('\0')
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Ok(raw)
    } else {
        Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid upload_id: expected 8 to 64 characters matching [A-Za-z0-9_-]",
        ))
    }
}

/// Byte slice read from an authorized tenant-referenced CAS blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRangeRead {
    pub sha256: String,
    pub total_bytes: u64,
    pub start: u64,
    pub end_inclusive: u64,
    pub is_partial: bool,
    pub bytes: Vec<u8>,
}

/// Authorized file handle positioned at `start` for streaming range delivery without buffering
/// full 200 MiB blobs in RAM (Gate 2 M-C).
#[derive(Debug)]
pub struct AuthorizedBlobFile {
    pub sha256: String,
    pub file: File,
    pub total_bytes: u64,
    pub start: u64,
    pub end_inclusive: u64,
    pub is_partial: bool,
}

impl AuthorizedBlobFile {
    pub fn content_length(&self) -> u64 {
        (self.end_inclusive - self.start) + 1
    }
}

/// Per-tenant Content-Addressed Storage (CAS) blob repository.
///
/// Layout under `blobs_root`:
/// - Finalized blobs: `{blobs_root}/{sha256[0..2]}/{sha256}` (`0600` on Unix)
/// - Chunk staging:   `{blobs_root}/.incoming/{upload_id}.part` (`0600` on Unix)
///
/// Gate 1 C1 requires a dedicated physical `blobs_root` per tenant backed by that tenant's
/// isolated `UserStore` (`blob_objects` and `blob_upload_sessions`).
pub struct CasBlobStore {
    root: PathBuf,
    incoming_dir: PathBuf,
    active_writers: Mutex<HashSet<String>>,
    recent_completed: Mutex<VecDeque<(String, String)>>,
    gc_lock: RwLock<()>,
}

impl fmt::Debug for CasBlobStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CasBlobStore")
            .field("root", &self.root)
            .field("incoming_dir", &self.incoming_dir)
            .finish()
    }
}

struct UploadWriteGuard<'a> {
    active_writers: &'a Mutex<HashSet<String>>,
    upload_id: String,
}

impl Drop for UploadWriteGuard<'_> {
    fn drop(&mut self) {
        self.active_writers.lock().remove(&self.upload_id);
    }
}

struct UploadSessionRow {
    sha256: String,
    byte_length: u64,
    mime: String,
    received_bytes: u64,
}

impl CasBlobStore {
    /// Opens or initializes a CAS blob store at `blobs_root`, ensuring `.incoming/` exists.
    pub fn new(blobs_root: impl Into<PathBuf>) -> LumiResult<Self> {
        let root = blobs_root.into();
        let incoming_dir = root.join(INCOMING_DIR_NAME);
        fs::create_dir_all(&incoming_dir)?;
        Ok(Self {
            root,
            incoming_dir,
            active_writers: Mutex::new(HashSet::new()),
            recent_completed: Mutex::new(VecDeque::new()),
            gc_lock: RwLock::new(()),
        })
    }

    /// Acquires a shared lock preventing concurrent blob garbage collection during online backups.
    pub fn gc_shared_guard(&self) -> RwLockReadGuard<'_, ()> {
        self.gc_lock.read()
    }

    /// Returns the root directory of this CAS blob store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the sharded filesystem path `{blobs_root}/{sha256[0..2]}/{sha256}` after strict
    /// lowercase SHA-256 hex validation.
    pub fn blob_path(&self, sha256: &str) -> LumiResult<PathBuf> {
        let valid = validate_sha256_hex(sha256)?;
        Ok(self.root.join(&valid[..2]).join(&valid))
    }

    /// Starts a resumable chunked upload session for a tenant, or returns an immediately ready
    /// session if the verified blob is already present in THIS tenant's `blob_objects` and on disk.
    pub fn init_upload(
        &self,
        store: &UserStore,
        req: &BlobUploadInitRequest,
    ) -> LumiResult<BlobUploadSession> {
        let sha256 = validate_sha256_hex(&req.sha256)?;
        validate_blob_size(req.byte_length)?;
        let mime = validate_mime(&req.mime)?;
        let byte_length_i64 = u64_to_i64(req.byte_length, "byte_length")?;
        let final_path = self.blob_path(&sha256)?;

        // Self-heal stale (>24h) abandoned upload sessions before enforcing MAX_ACTIVE_UPLOADS_PER_STORE.
        let pre_active_count: i64 = store.with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM blob_upload_sessions", [], |row| {
                row.get(0)
            })
            .map_err(LumiError::from)
        })?;
        if pre_active_count >= MAX_ACTIVE_UPLOADS_PER_STORE as i64 {
            let _ = self.gc_orphan_staging(store, DEFAULT_ORPHAN_STAGING_TTL_MS);
        }

        let mut created_part: Option<PathBuf> = None;
        let result = store.with_immediate_tx(|tx| {
            let existing: Option<(i64, String, String)> = tx
                .query_row(
                    "SELECT byte_length, mime, state FROM blob_objects WHERE sha256 = ?1",
                    params![sha256],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;

            if let Some((existing_len_i64, existing_mime, state_str)) = existing {
                if BlobObjectState::parse(&state_str) == BlobObjectState::Ready {
                    let existing_len = i64_to_u64(existing_len_i64, "byte_length")?;
                    if let Ok(meta) = fs::metadata(&final_path) {
                        if meta.is_file() {
                            if existing_len == req.byte_length && meta.len() == req.byte_length {
                                return Ok(BlobUploadSession {
                                    upload_id: format!(
                                        "{READY_PREFIX}{}",
                                        &sha256[..READY_PREFIX_HEX_LEN]
                                    ),
                                    sha256: sha256.clone(),
                                    byte_length: req.byte_length,
                                    mime: existing_mime,
                                    received_bytes: req.byte_length,
                                    state: BlobObjectState::Ready,
                                });
                            }
                            if existing_len != req.byte_length && meta.len() == existing_len {
                                return Err(LumiError::new(
                                    ErrorCode::Conflict,
                                    format!(
                                        "Blob '{sha256}' already exists with length {existing_len}"
                                    ),
                                ));
                            }
                        }
                    }
                }
            }

            let active_count: i64 =
                tx.query_row("SELECT COUNT(*) FROM blob_upload_sessions", [], |row| {
                    row.get(0)
                })?;
            if active_count >= MAX_ACTIVE_UPLOADS_PER_STORE as i64 {
                return Err(LumiError::new(
                    ErrorCode::QuotaExceeded,
                    format!("Active upload session limit reached ({MAX_ACTIVE_UPLOADS_PER_STORE})"),
                ));
            }

            let upload_id = format!("upl_{}", Uuid::new_v4().simple());
            let part_path = self.incoming_dir.join(format!("{upload_id}.part"));
            fs::create_dir_all(&self.incoming_dir)?;
            create_staging_file(&part_path)?;
            created_part = Some(part_path);

            let now = now_ms();
            tx.execute(
                "INSERT INTO blob_upload_sessions
                    (upload_id, sha256, byte_length, mime, received_bytes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
                params![upload_id, sha256, byte_length_i64, mime, now],
            )?;
            tx.execute(
                "INSERT INTO blob_objects
                    (sha256, byte_length, mime, state, received_bytes, updated_at)
                 VALUES (?1, ?2, ?3, 'incoming', 0, ?4)
                 ON CONFLICT(sha256) DO UPDATE SET
                    byte_length = excluded.byte_length,
                    mime = excluded.mime,
                    state = 'incoming',
                    received_bytes = 0,
                    updated_at = excluded.updated_at",
                params![sha256, byte_length_i64, mime, now],
            )?;

            Ok(BlobUploadSession {
                upload_id,
                sha256: sha256.clone(),
                byte_length: req.byte_length,
                mime: mime.clone(),
                received_bytes: 0,
                state: BlobObjectState::Incoming,
            })
        });

        if let (Err(_), Some(part_path)) = (&result, created_part) {
            let _ = fs::remove_file(part_path);
        }
        result
    }

    /// Appends a sequential chunk to an active upload session under an exclusive per-`upload_id`
    /// in-process writer lock (Gate 1 M10).
    pub fn write_chunk(
        &self,
        store: &UserStore,
        upload_id: &str,
        expected_offset: Option<u64>,
        chunk: &[u8],
    ) -> LumiResult<BlobUploadSession> {
        let upload_id = validate_upload_id(upload_id)?;
        let _guard = self.acquire_writer(upload_id)?;

        let session = load_upload_session(store, upload_id)?.ok_or_else(|| {
            LumiError::new(
                ErrorCode::NotFound,
                format!("Upload session '{upload_id}' not found"),
            )
        })?;
        validate_blob_size(session.byte_length)?;

        if let Some(off) = expected_offset {
            if off != session.received_bytes {
                return Err(LumiError::new(
                    ErrorCode::Conflict,
                    format!(
                        "Chunk offset mismatch: expected {}, got {off}",
                        session.received_bytes
                    ),
                ));
            }
        }

        let chunk_len = chunk.len() as u64;
        let new_received = session
            .received_bytes
            .checked_add(chunk_len)
            .ok_or_else(|| {
                LumiError::new(
                    ErrorCode::QuotaExceeded,
                    "Chunk write overflows blob byte offset",
                )
            })?;
        if new_received > session.byte_length {
            return Err(LumiError::new(
                ErrorCode::QuotaExceeded,
                format!(
                    "Chunk exceeds declared blob byte_length ({new_received} > {})",
                    session.byte_length
                ),
            ));
        }

        let part_path = self.staging_path(upload_id)?;
        let mut file = match OpenOptions::new().write(true).open(&part_path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(LumiError::new(
                    ErrorCode::StorageError,
                    format!("Staging file missing for upload '{upload_id}'"),
                ));
            }
            Err(err) => return Err(err.into()),
        };

        let existing_len = file.metadata()?.len();
        if existing_len < session.received_bytes {
            return Err(LumiError::new(
                ErrorCode::StorageError,
                format!(
                    "Staging file truncated for upload '{upload_id}' ({existing_len} < {})",
                    session.received_bytes
                ),
            ));
        }

        if !chunk.is_empty() {
            file.seek(SeekFrom::Start(session.received_bytes))?;
            file.write_all(chunk)?;
        }
        if existing_len > new_received {
            file.set_len(new_received)?;
        }
        file.flush()?;
        drop(file);

        let now = now_ms();
        let new_received_i64 = u64_to_i64(new_received, "received_bytes")?;
        store.with_immediate_tx(|tx| {
            let updated = tx.execute(
                "UPDATE blob_upload_sessions
                 SET received_bytes = ?1, updated_at = ?2
                 WHERE upload_id = ?3",
                params![new_received_i64, now, upload_id],
            )?;
            if updated == 0 {
                return Err(LumiError::new(
                    ErrorCode::NotFound,
                    format!("Upload session '{upload_id}' not found"),
                ));
            }
            tx.execute(
                "UPDATE blob_objects
                 SET received_bytes = ?1, updated_at = ?2
                 WHERE sha256 = ?3 AND state = 'incoming'",
                params![new_received_i64, now, session.sha256],
            )?;
            Ok(())
        })?;

        Ok(BlobUploadSession {
            upload_id: upload_id.to_string(),
            sha256: session.sha256,
            byte_length: session.byte_length,
            mime: session.mime,
            received_bytes: new_received,
            state: BlobObjectState::Incoming,
        })
    }

    /// Verifies the staged `.part` file with a streaming 64 KiB SHA-256 pass, promotes it
    /// atomically to `{blobs_root}/{sha256[0..2]}/{sha256}` with `0600` permissions (Unix),
    /// updates `blob_objects` to `ready`, and deletes the `blob_upload_sessions` row.
    ///
    /// Returns idempotently if the session was already finalized as `ready` with its blob present
    /// on disk. Deletes the `.part` file and session row on SHA-256 or byte-length mismatch.
    pub fn complete_upload(
        &self,
        store: &UserStore,
        upload_id: &str,
    ) -> LumiResult<BlobObjectMeta> {
        let upload_id = validate_upload_id(upload_id)?;
        let _guard = self.acquire_writer(upload_id)?;

        let Some(session) = load_upload_session(store, upload_id)? else {
            if let Some(meta) = self.resolve_already_finalized(store, upload_id)? {
                return Ok(meta);
            }
            return Err(LumiError::new(
                ErrorCode::NotFound,
                format!("Upload session '{upload_id}' not found"),
            ));
        };

        let sha256 = validate_sha256_hex(&session.sha256)?;
        validate_blob_size(session.byte_length)?;
        let part_path = self.staging_path(upload_id)?;
        let final_path = self.blob_path(&sha256)?;

        if !part_path.exists() {
            if let Some(ready_meta) = self.load_verified_ready_meta(store, &sha256)? {
                if ready_meta.byte_length == session.byte_length {
                    delete_upload_session(store, upload_id)?;
                    self.record_recent_completed(upload_id, &sha256);
                    return Ok(ready_meta);
                }
            }
            if session.received_bytes == session.byte_length && final_path.is_file() {
                let (actual_sha, actual_len) = verify_and_hash_file(&final_path)?;
                if actual_sha == sha256 && actual_len == session.byte_length {
                    let meta = finalize_session_in_db(
                        store,
                        upload_id,
                        &sha256,
                        session.byte_length,
                        &session.mime,
                    )?;
                    self.record_recent_completed(upload_id, &sha256);
                    return Ok(meta);
                }
            }
            return Err(LumiError::new(
                ErrorCode::StorageError,
                format!("Staging file missing for upload '{upload_id}'"),
            ));
        }

        if session.received_bytes != session.byte_length {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!(
                    "Upload incomplete: received {} of {} bytes",
                    session.received_bytes, session.byte_length
                ),
            ));
        }

        let (actual_sha256, actual_bytes) = verify_and_hash_file(&part_path)?;
        if actual_bytes != session.byte_length || actual_sha256 != sha256 {
            let _ = fs::remove_file(&part_path);
            abort_upload_session_in_db(store, upload_id, &sha256)?;
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                if actual_bytes != session.byte_length {
                    format!(
                        "Staged blob length mismatch: expected {}, got {actual_bytes}",
                        session.byte_length
                    )
                } else {
                    format!("Staged blob SHA-256 mismatch: expected {sha256}, got {actual_sha256}")
                },
            ));
        }

        atomic_promote_file(&part_path, &final_path, &sha256, session.byte_length)?;
        let meta = finalize_session_in_db(
            store,
            upload_id,
            &sha256,
            session.byte_length,
            &session.mime,
        )?;
        self.record_recent_completed(upload_id, &sha256);
        Ok(meta)
    }

    /// Explicitly aborts an unfinished upload session, deleting its `blob_upload_sessions` row,
    /// unreferenced `'incoming'` `blob_objects` entry, and `.incoming/{upload_id}.part` file
    /// (Gate 2 M-B). Returns `Ok(true)` if an active session was removed, or `Ok(false)` if absent.
    pub fn abort_upload(&self, store: &UserStore, upload_id: &str) -> LumiResult<bool> {
        let upload_id = validate_upload_id(upload_id)?;
        let _guard = self.acquire_writer(upload_id)?;

        let Some(session) = load_upload_session(store, upload_id)? else {
            if let Ok(part_path) = self.staging_path(upload_id) {
                let _ = remove_file_if_exists(&part_path)?;
            }
            return Ok(false);
        };

        abort_upload_session_in_db(store, upload_id, &session.sha256)?;
        if let Ok(part_path) = self.staging_path(upload_id) {
            let _ = remove_file_if_exists(&part_path)?;
        }
        Ok(true)
    }

    /// Single-shot atomic CAS ingest: computes SHA-256, enforces `1..=MAX_BLOB_BYTES`, stages to
    /// `.incoming/direct_<uuid>.part` (`0600` on Unix), atomically renames into place, and upserts
    /// `blob_objects(state = 'ready')`.
    pub fn put_verified_bytes(
        &self,
        store: &UserStore,
        bytes: &[u8],
        mime: &str,
    ) -> LumiResult<BlobObjectMeta> {
        let byte_length = bytes.len() as u64;
        validate_blob_size(byte_length)?;
        let mime = validate_mime(mime)?;
        let sha256 = compute_sha256_hex(bytes);
        let final_path = self.blob_path(&sha256)?;

        let direct_id = format!("direct_{}", Uuid::new_v4().simple());
        let _guard = self.acquire_writer(&direct_id)?;
        let part_path = self.incoming_dir.join(format!("{direct_id}.part"));

        fs::create_dir_all(&self.incoming_dir)?;
        let write_result = (|| -> LumiResult<()> {
            let mut file = create_staging_file(&part_path)?;
            file.write_all(bytes)?;
            file.flush()?;
            drop(file);
            atomic_promote_file(&part_path, &final_path, &sha256, byte_length)
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }

        let now = now_ms();
        let byte_length_i64 = u64_to_i64(byte_length, "byte_length")?;
        store.with_immediate_tx(|tx| {
            tx.execute(
                "INSERT INTO blob_objects
                    (sha256, byte_length, mime, state, received_bytes, updated_at)
                 VALUES (?1, ?2, ?3, 'ready', ?2, ?4)
                 ON CONFLICT(sha256) DO UPDATE SET
                    byte_length = excluded.byte_length,
                    mime = excluded.mime,
                    state = 'ready',
                    received_bytes = excluded.byte_length,
                    updated_at = excluded.updated_at",
                params![sha256, byte_length_i64, mime, now],
            )?;
            Ok(())
        })?;

        Ok(BlobObjectMeta {
            sha256,
            byte_length,
            mime,
            state: BlobObjectState::Ready,
            updated_at: now,
        })
    }

    /// Authorizes a tenant-referenced CAS blob and opens its underlying `File` seeked to `start`
    /// without allocating an in-memory buffer (Gate 2 M-C).
    pub fn authorize_and_open_range(
        &self,
        store: &UserStore,
        sha256: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> LumiResult<AuthorizedBlobFile> {
        let sha256 = validate_sha256_hex(sha256)?;
        if !store.is_blob_referenced(&sha256)? {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                format!("Blob '{sha256}' is not referenced by any document in this store"),
            ));
        }

        let (mut file, total_bytes) = self.open_ready_blob(store, &sha256)?;
        let (start, end_inclusive, is_partial) = match range {
            None => (0, total_bytes - 1, false),
            Some((req_start, req_end_opt)) => {
                if req_start >= total_bytes {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        format!(
                            "Range start {req_start} out of bounds for {total_bytes}-byte blob"
                        ),
                    ));
                }
                let raw_end = req_end_opt.unwrap_or(total_bytes - 1);
                if raw_end < req_start {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        format!("Byte range end {raw_end} is less than start {req_start}"),
                    ));
                }
                (req_start, raw_end.min(total_bytes - 1), true)
            }
        };

        if start > 0 {
            file.seek(SeekFrom::Start(start))?;
        }

        Ok(AuthorizedBlobFile {
            sha256,
            file,
            total_bytes,
            start,
            end_inclusive,
            is_partial,
        })
    }

    /// Gate 1 C1 tenant-projection authorization + optional HTTP Byte-Range read (`start..=end`).
    ///
    /// - Returns `ErrorCode::Forbidden` (HTTP 403) if `sha256` is not referenced by
    ///   `library_document_meta` in `store`.
    /// - Returns retryable `ErrorCode::BlobMissing` (HTTP 404) if referenced but not `ready` in
    ///   `store`'s `blob_objects` or missing/corrupt on disk.
    /// - Returns `ErrorCode::ValidationFailed` if `start >= total_bytes` or `end < start`.
    ///
    /// HTTP callers MUST emit hardened Gate 1 H6 headers (`Content-Type: application/octet-stream`,
    /// `X-Content-Type-Options: nosniff`, `Content-Disposition: attachment`,
    /// `Content-Security-Policy: sandbox; default-src 'none'`).
    pub fn authorize_and_read_range(
        &self,
        store: &UserStore,
        sha256: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> LumiResult<BlobRangeRead> {
        let mut opened = self.authorize_and_open_range(store, sha256, range)?;
        let read_len_u64 = opened.content_length();
        let read_len = usize::try_from(read_len_u64).map_err(|_| {
            LumiError::new(
                ErrorCode::QuotaExceeded,
                "Requested byte range exceeds addressable memory",
            )
        })?;

        let mut bytes = vec![0u8; read_len];
        opened.file.read_exact(&mut bytes)?;

        Ok(BlobRangeRead {
            sha256: opened.sha256,
            total_bytes: opened.total_bytes,
            start: opened.start,
            end_inclusive: opened.end_inclusive,
            is_partial: opened.is_partial,
            bytes,
        })
    }

    /// Reads the full bytes of a `ready` blob owned by `store` without requiring a projection
    /// reference in `library_document_meta`. Intended strictly for internal core callers (e.g.
    /// `library.rs` right before committing `ImportLibraryDocument` or `e2ee.rs` outbound sync).
    pub fn read_local_blob_bytes(&self, store: &UserStore, sha256: &str) -> LumiResult<Vec<u8>> {
        let sha256 = validate_sha256_hex(sha256)?;
        let (mut file, total_bytes) = self.open_ready_blob(store, &sha256)?;
        let read_len = usize::try_from(total_bytes).map_err(|_| {
            LumiError::new(
                ErrorCode::QuotaExceeded,
                "Blob size exceeds addressable memory",
            )
        })?;
        let mut bytes = vec![0u8; read_len];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// Garbage-collects stale `blob_upload_sessions` rows and orphan `.incoming/*.part` files
    /// older than `max_age_ms`. Active in-process writers and `ready` blobs are never touched.
    pub fn gc_orphan_staging(&self, store: &UserStore, max_age_ms: i64) -> LumiResult<usize> {
        let _gc_write = self.gc_lock.write();
        let now = now_ms();
        let clamped_age_ms = max_age_ms.max(0);
        let cutoff_ms = now.saturating_sub(clamped_age_ms);

        let stale_sessions: Vec<(String, String)> = store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT upload_id, sha256
                 FROM blob_upload_sessions
                 WHERE updated_at <= ?1",
            )?;
            let rows = stmt.query_map(params![cutoff_ms], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })?;

        let mut removed = 0usize;
        for (upload_id, sha256) in stale_sessions {
            let Ok(_guard) = self.acquire_writer(&upload_id) else {
                continue;
            };
            let deleted = store.with_immediate_tx(|tx| {
                let count = tx.execute(
                    "DELETE FROM blob_upload_sessions
                     WHERE upload_id = ?1 AND updated_at <= ?2",
                    params![upload_id, cutoff_ms],
                )?;
                if count > 0 {
                    tx.execute(
                        "DELETE FROM blob_objects
                         WHERE sha256 = ?1
                           AND state = 'incoming'
                           AND NOT EXISTS (
                               SELECT 1 FROM blob_upload_sessions WHERE sha256 = ?1
                           )",
                        params![sha256],
                    )?;
                }
                Ok(count > 0)
            })?;
            if deleted {
                if let Ok(part_path) = self.staging_path(&upload_id) {
                    remove_file_if_exists(&part_path)?;
                }
                removed += 1;
            }
        }

        let remaining_sessions: HashSet<String> = store.with_connection(|conn| {
            let mut stmt = conn.prepare("SELECT upload_id FROM blob_upload_sessions")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            let mut out = HashSet::new();
            for row in rows {
                out.insert(row?);
            }
            Ok(out)
        })?;

        let read_dir = match fs::read_dir(&self.incoming_dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(removed),
            Err(err) => return Err(err.into()),
        };

        let now_sys = SystemTime::now();
        let max_age = Duration::from_millis(clamped_age_ms as u64);

        for entry_res in read_dir {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            if !file_type.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            let Some(stem) = name_str.strip_suffix(".part") else {
                continue;
            };
            if remaining_sessions.contains(stem) {
                continue;
            }

            let is_stale = if clamped_age_ms == 0 {
                true
            } else {
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err.into()),
                };
                match meta.modified() {
                    Ok(modified) => now_sys
                        .duration_since(modified)
                        .map(|elapsed| elapsed >= max_age)
                        .unwrap_or(false),
                    Err(_) => false,
                }
            };
            if !is_stale {
                continue;
            }

            let Ok(_guard) = self.acquire_writer(stem) else {
                continue;
            };
            let has_session = store.with_connection(|conn| {
                let found: Option<i64> = conn
                    .query_row(
                        "SELECT 1 FROM blob_upload_sessions WHERE upload_id = ?1 LIMIT 1",
                        params![stem],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok(found.is_some())
            })?;
            if has_session {
                continue;
            }

            if remove_file_if_exists(&entry.path())? {
                removed += 1;
            }
        }

        Ok(removed)
    }

    fn staging_path(&self, upload_id: &str) -> LumiResult<PathBuf> {
        let valid = validate_upload_id(upload_id)?;
        Ok(self.incoming_dir.join(format!("{valid}.part")))
    }

    fn acquire_writer(&self, upload_id: &str) -> LumiResult<UploadWriteGuard<'_>> {
        let mut writers = self.active_writers.lock();
        if !writers.insert(upload_id.to_string()) {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                format!("Upload session '{upload_id}' currently has an active writer"),
            ));
        }
        Ok(UploadWriteGuard {
            active_writers: &self.active_writers,
            upload_id: upload_id.to_string(),
        })
    }

    fn record_recent_completed(&self, upload_id: &str, sha256: &str) {
        let mut recent = self.recent_completed.lock();
        if recent.iter().any(|(id, _)| id == upload_id) {
            return;
        }
        if recent.len() >= MAX_RECENT_COMPLETED {
            let _ = recent.pop_front();
        }
        recent.push_back((upload_id.to_string(), sha256.to_string()));
    }

    fn lookup_recent_completed(&self, upload_id: &str) -> Option<String> {
        let recent = self.recent_completed.lock();
        recent
            .iter()
            .rev()
            .find(|(id, _)| id == upload_id)
            .map(|(_, sha)| sha.clone())
    }

    fn resolve_already_finalized(
        &self,
        store: &UserStore,
        upload_id: &str,
    ) -> LumiResult<Option<BlobObjectMeta>> {
        if let Some(prefix) = upload_id.strip_prefix(READY_PREFIX) {
            if prefix.len() == READY_PREFIX_HEX_LEN && is_lowercase_hex(prefix) {
                let matches: Vec<BlobObjectMeta> = store.with_connection(|conn| {
                    let mut stmt = conn.prepare(
                        "SELECT sha256, byte_length, mime, updated_at
                         FROM blob_objects
                         WHERE state = 'ready' AND substr(sha256, 1, 16) = ?1
                         LIMIT 2",
                    )?;
                    let rows = stmt.query_map(params![prefix], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    })?;
                    let mut out = Vec::new();
                    for row in rows {
                        let (sha256, len_i64, mime, updated_at) = row?;
                        out.push(BlobObjectMeta {
                            sha256,
                            byte_length: i64_to_u64(len_i64, "byte_length")?,
                            mime,
                            state: BlobObjectState::Ready,
                            updated_at,
                        });
                    }
                    Ok(out)
                })?;
                if matches.len() == 1 {
                    if let Some(meta) = matches.into_iter().next() {
                        if self.has_blob_file_with_len(&meta.sha256, meta.byte_length)? {
                            return Ok(Some(meta));
                        }
                    }
                }
            }
            return Ok(None);
        }

        if let Some(sha256) = self.lookup_recent_completed(upload_id) {
            return self.load_verified_ready_meta(store, &sha256);
        }
        Ok(None)
    }

    fn load_verified_ready_meta(
        &self,
        store: &UserStore,
        sha256: &str,
    ) -> LumiResult<Option<BlobObjectMeta>> {
        let row: Option<(i64, String, String, i64)> = store.with_connection(|conn| {
            conn.query_row(
                "SELECT byte_length, mime, state, updated_at
                 FROM blob_objects
                 WHERE sha256 = ?1",
                params![sha256],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(LumiError::from)
        })?;

        let Some((len_i64, mime, state_str, updated_at)) = row else {
            return Ok(None);
        };
        if BlobObjectState::parse(&state_str) != BlobObjectState::Ready {
            return Ok(None);
        }
        let byte_length = i64_to_u64(len_i64, "byte_length")?;
        if !self.has_blob_file_with_len(sha256, byte_length)? {
            return Ok(None);
        }
        Ok(Some(BlobObjectMeta {
            sha256: sha256.to_string(),
            byte_length,
            mime,
            state: BlobObjectState::Ready,
            updated_at,
        }))
    }

    fn has_blob_file_with_len(&self, sha256: &str, expected_len: u64) -> LumiResult<bool> {
        let path = self.blob_path(sha256)?;
        match fs::metadata(&path) {
            Ok(meta) => Ok(meta.is_file() && meta.len() == expected_len),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn open_ready_blob(&self, store: &UserStore, sha256: &str) -> LumiResult<(File, u64)> {
        let meta_row: Option<(i64, String)> = store.with_connection(|conn| {
            conn.query_row(
                "SELECT byte_length, state FROM blob_objects WHERE sha256 = ?1",
                params![sha256],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(LumiError::from)
        })?;

        let Some((recorded_len_i64, state_str)) = meta_row else {
            return Err(LumiError::retryable(
                ErrorCode::BlobMissing,
                format!("Blob '{sha256}' is not available in local storage"),
            ));
        };
        if BlobObjectState::parse(&state_str) != BlobObjectState::Ready {
            return Err(LumiError::retryable(
                ErrorCode::BlobMissing,
                format!("Blob '{sha256}' is not ready in local storage"),
            ));
        }
        let recorded_len = i64_to_u64(recorded_len_i64, "byte_length")?;

        let path = self.blob_path(sha256)?;
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(LumiError::retryable(
                    ErrorCode::BlobMissing,
                    format!("Blob '{sha256}' file is missing from local storage"),
                ));
            }
            Err(err) => return Err(err.into()),
        };

        let file_meta = file.metadata()?;
        if !file_meta.is_file() {
            return Err(LumiError::retryable(
                ErrorCode::BlobMissing,
                format!("Blob '{sha256}' path is not a regular file"),
            ));
        }
        let total_bytes = file_meta.len();
        if total_bytes != recorded_len || total_bytes == 0 || total_bytes > MAX_BLOB_BYTES {
            return Err(LumiError::retryable(
                ErrorCode::BlobMissing,
                format!(
                    "Blob '{sha256}' size mismatch: expected {recorded_len}, got {total_bytes}"
                ),
            ));
        }

        Ok((file, total_bytes))
    }
}

fn is_lowercase_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_blob_size(byte_length: u64) -> LumiResult<()> {
    if byte_length == 0 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Blob byte_length must be greater than zero",
        ));
    }
    if byte_length > MAX_BLOB_BYTES {
        return Err(LumiError::new(
            ErrorCode::QuotaExceeded,
            format!("Blob exceeds maximum allowed size of {MAX_BLOB_BYTES} bytes"),
        ));
    }
    Ok(())
}

fn validate_mime(raw: &str) -> LumiResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MIME_LEN || trimmed.chars().any(char::is_control) {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!("Invalid MIME type: expected 1 to {MAX_MIME_LEN} non-control characters"),
        ));
    }
    Ok(trimmed.to_string())
}

fn u64_to_i64(val: u64, field: &str) -> LumiResult<i64> {
    i64::try_from(val).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            format!("{field} exceeds SQLite integer range"),
        )
    })
}

fn i64_to_u64(val: i64, field: &str) -> LumiResult<u64> {
    u64::try_from(val).map_err(|_| {
        LumiError::new(
            ErrorCode::StorageError,
            format!("Corrupt negative {field} in blob metadata"),
        )
    })
}

fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn verify_and_hash_file(path: &Path) -> LumiResult<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;

    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total_bytes = total_bytes.checked_add(n as u64).ok_or_else(|| {
                    LumiError::new(ErrorCode::QuotaExceeded, "Staged blob size overflow")
                })?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }

    Ok((hex::encode(hasher.finalize()), total_bytes))
}

fn create_staging_file(path: &Path) -> LumiResult<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    Ok(opts.open(path)?)
}

#[cfg(unix)]
fn set_private_file_permissions(path: &Path) -> LumiResult<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_private_file_permissions(_path: &Path) -> LumiResult<()> {
    Ok(())
}

fn atomic_promote_file(
    src: &Path,
    dst: &Path,
    expected_sha256: &str,
    expected_len: u64,
) -> LumiResult<()> {
    set_private_file_permissions(src)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) => {
            if dst.is_file() {
                if let Ok((existing_sha, existing_len)) = verify_and_hash_file(dst) {
                    if existing_sha == expected_sha256 && existing_len == expected_len {
                        set_private_file_permissions(dst)?;
                        let _ = fs::remove_file(src);
                        return Ok(());
                    }
                }
            }
            Err(err.into())
        }
    }
}

fn remove_file_if_exists(path: &Path) -> LumiResult<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn load_upload_session(store: &UserStore, upload_id: &str) -> LumiResult<Option<UploadSessionRow>> {
    let row: Option<(String, i64, String, i64)> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT sha256, byte_length, mime, received_bytes
             FROM blob_upload_sessions
             WHERE upload_id = ?1",
            params![upload_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(LumiError::from)
    })?;

    match row {
        None => Ok(None),
        Some((sha256, byte_length_i64, mime, received_bytes_i64)) => Ok(Some(UploadSessionRow {
            sha256,
            byte_length: i64_to_u64(byte_length_i64, "byte_length")?,
            mime,
            received_bytes: i64_to_u64(received_bytes_i64, "received_bytes")?,
        })),
    }
}

fn delete_upload_session(store: &UserStore, upload_id: &str) -> LumiResult<()> {
    store.with_immediate_tx(|tx| {
        tx.execute(
            "DELETE FROM blob_upload_sessions WHERE upload_id = ?1",
            params![upload_id],
        )?;
        Ok(())
    })
}

fn abort_upload_session_in_db(store: &UserStore, upload_id: &str, sha256: &str) -> LumiResult<()> {
    store.with_immediate_tx(|tx| {
        tx.execute(
            "DELETE FROM blob_upload_sessions WHERE upload_id = ?1",
            params![upload_id],
        )?;
        tx.execute(
            "DELETE FROM blob_objects
             WHERE sha256 = ?1
               AND state = 'incoming'
               AND NOT EXISTS (
                   SELECT 1 FROM blob_upload_sessions WHERE sha256 = ?1
               )",
            params![sha256],
        )?;
        Ok(())
    })
}

fn finalize_session_in_db(
    store: &UserStore,
    upload_id: &str,
    sha256: &str,
    byte_length: u64,
    mime: &str,
) -> LumiResult<BlobObjectMeta> {
    let now = now_ms();
    let byte_length_i64 = u64_to_i64(byte_length, "byte_length")?;
    store.with_immediate_tx(|tx| {
        tx.execute(
            "INSERT INTO blob_objects
                (sha256, byte_length, mime, state, received_bytes, updated_at)
             VALUES (?1, ?2, ?3, 'ready', ?2, ?4)
             ON CONFLICT(sha256) DO UPDATE SET
                byte_length = excluded.byte_length,
                mime = excluded.mime,
                state = 'ready',
                received_bytes = excluded.byte_length,
                updated_at = excluded.updated_at",
            params![sha256, byte_length_i64, mime, now],
        )?;
        tx.execute(
            "DELETE FROM blob_upload_sessions WHERE upload_id = ?1",
            params![upload_id],
        )?;
        Ok(())
    })?;

    Ok(BlobObjectMeta {
        sha256: sha256.to_string(),
        byte_length,
        mime: mime.to_string(),
        state: BlobObjectState::Ready,
        updated_at: now,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::models::{DomainCommand, EventActor, LibraryFormat};

    fn setup_store() -> (tempfile::TempDir, UserStore, CasBlobStore) {
        let dir = tempdir().unwrap();
        let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).unwrap();
        let cas = CasBlobStore::new(dir.path().join("blobs")).unwrap();
        (dir, store, cas)
    }

    fn reference_blob(store: &UserStore, doc_id: &str, sha256: &str, byte_length: u64) {
        store
            .commit_events(
                EventActor::User,
                &[DomainCommand::ImportLibraryDocument {
                    document_id: doc_id.to_string(),
                    source_id: None,
                    format: LibraryFormat::Markdown,
                    title: format!("Book {doc_id}"),
                    author: Some("Author".to_string()),
                    summary: "Test library document".to_string(),
                    published_at: 1_700_000_000_000,
                    blob_sha256: Some(sha256.to_string()),
                    blob_mime: Some("text/markdown".to_string()),
                    blob_bytes: Some(byte_length),
                    total_chapters: 1,
                    linear_chapters: 1,
                    toc: Vec::new(),
                    language: Some("en".to_string()),
                    isbn: None,
                    publisher: None,
                    revision_id: "rev_1".to_string(),
                }],
            )
            .unwrap();
    }

    #[test]
    fn chunked_upload_roundtrip_dedup_and_idempotent_complete() {
        let (_dir, store, cas) = setup_store();
        let payload = b"LumiRSS v3 content-addressed blob payload spanning multiple chunks!";
        let sha256 = compute_sha256_hex(payload);

        let session = cas
            .init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: sha256.clone(),
                    byte_length: payload.len() as u64,
                    mime: "application/epub+zip".to_string(),
                },
            )
            .unwrap();
        assert_eq!(session.state, BlobObjectState::Incoming);
        assert_eq!(session.received_bytes, 0);
        assert!(session.upload_id.starts_with("upl_"));

        let s1 = cas
            .write_chunk(&store, &session.upload_id, Some(0), &payload[..20])
            .unwrap();
        assert_eq!(s1.received_bytes, 20);

        // Incomplete upload must fail validation without deleting staging state.
        let incomplete_err = cas.complete_upload(&store, &session.upload_id).unwrap_err();
        assert_eq!(incomplete_err.code(), ErrorCode::ValidationFailed);

        let s2 = cas
            .write_chunk(&store, &session.upload_id, Some(20), &payload[20..45])
            .unwrap();
        assert_eq!(s2.received_bytes, 45);

        let s3 = cas
            .write_chunk(&store, &session.upload_id, None, &payload[45..])
            .unwrap();
        assert_eq!(s3.received_bytes, payload.len() as u64);

        let meta = cas.complete_upload(&store, &session.upload_id).unwrap();
        assert_eq!(meta.sha256, sha256);
        assert_eq!(meta.byte_length, payload.len() as u64);
        assert_eq!(meta.mime, "application/epub+zip");
        assert_eq!(meta.state, BlobObjectState::Ready);

        // Staging file and session row are cleaned up on completion.
        let final_path = cas.blob_path(&sha256).unwrap();
        assert!(final_path.is_file());
        assert!(!cas.staging_path(&session.upload_id).unwrap().exists());
        assert!(load_upload_session(&store, &session.upload_id)
            .unwrap()
            .is_none());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&final_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Calling complete_upload again on the finalized session is idempotent.
        let meta_again = cas.complete_upload(&store, &session.upload_id).unwrap();
        assert_eq!(meta_again.sha256, sha256);
        assert_eq!(meta_again.state, BlobObjectState::Ready);

        // Re-initializing the same blob in the same tenant deduplicates immediately.
        let dedup = cas
            .init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: sha256.clone(),
                    byte_length: payload.len() as u64,
                    mime: "application/epub+zip".to_string(),
                },
            )
            .unwrap();
        assert_eq!(dedup.state, BlobObjectState::Ready);
        assert_eq!(dedup.received_bytes, payload.len() as u64);
        assert_eq!(dedup.upload_id, format!("ready_{}", &sha256[..16]));

        let dedup_meta = cas.complete_upload(&store, &dedup.upload_id).unwrap();
        assert_eq!(dedup_meta.sha256, sha256);
        assert_eq!(dedup_meta.state, BlobObjectState::Ready);

        // Internal read_local_blob_bytes works before projection reference exists.
        assert_eq!(cas.read_local_blob_bytes(&store, &sha256).unwrap(), payload);
    }

    #[test]
    fn offset_mismatch_overflow_and_writer_lock_reject() {
        let (_dir, store, cas) = setup_store();
        let payload = b"0123456789abcdef";
        let sha256 = compute_sha256_hex(payload);

        let session = cas
            .init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256,
                    byte_length: payload.len() as u64,
                    mime: "application/octet-stream".to_string(),
                },
            )
            .unwrap();

        cas.write_chunk(&store, &session.upload_id, Some(0), b"0123")
            .unwrap();

        let err = cas
            .write_chunk(&store, &session.upload_id, Some(0), b"4567")
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);

        let err_ahead = cas
            .write_chunk(&store, &session.upload_id, Some(8), b"89ab")
            .unwrap_err();
        assert_eq!(err_ahead.code(), ErrorCode::Conflict);

        let overflow = cas
            .write_chunk(
                &store,
                &session.upload_id,
                Some(4),
                b"456789abcdef_extra_byte",
            )
            .unwrap_err();
        assert_eq!(overflow.code(), ErrorCode::QuotaExceeded);

        // Concurrent writer lock prevents simultaneous chunk PUTs to the same upload_id.
        let guard = cas.acquire_writer(&session.upload_id).unwrap();
        let busy = cas
            .write_chunk(&store, &session.upload_id, Some(4), b"4567")
            .unwrap_err();
        assert_eq!(busy.code(), ErrorCode::Conflict);
        drop(guard);

        let resumed = cas
            .write_chunk(&store, &session.upload_id, Some(4), b"4567")
            .unwrap();
        assert_eq!(resumed.received_bytes, 8);
    }

    #[test]
    fn sha256_tamper_rejected_and_staging_cleaned_up() {
        let (_dir, store, cas) = setup_store();
        let expected_payload = b"authentic book bytes";
        let tampered_payload = b"TAMPERED! book bytes";
        assert_eq!(expected_payload.len(), tampered_payload.len());
        let expected_sha = compute_sha256_hex(expected_payload);

        let session = cas
            .init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: expected_sha.clone(),
                    byte_length: expected_payload.len() as u64,
                    mime: "application/pdf".to_string(),
                },
            )
            .unwrap();

        cas.write_chunk(&store, &session.upload_id, Some(0), tampered_payload)
            .unwrap();

        let err = cas.complete_upload(&store, &session.upload_id).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);
        assert!(!cas.staging_path(&session.upload_id).unwrap().exists());
        assert!(!cas.blob_path(&expected_sha).unwrap().exists());
        assert!(load_upload_session(&store, &session.upload_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn authorize_enforces_forbidden_blob_missing_and_byte_ranges() {
        let (_dir, store, cas) = setup_store();
        let payload = b"abcdefghijklmnopqrstuvwxyz";
        let meta = cas
            .put_verified_bytes(&store, payload, "text/plain")
            .unwrap();

        // Gate 1 C1: Even a locally ready blob returns 403 Forbidden if unreferenced in projection.
        let unref_err = cas
            .authorize_and_read_range(&store, &meta.sha256, None)
            .unwrap_err();
        assert_eq!(unref_err.code(), ErrorCode::Forbidden);
        assert!(!unref_err.to_payload().retryable);

        // Reference a SHA-256 not yet uploaded/synced -> 404 BlobMissing (retryable).
        let unfetched_sha = compute_sha256_hex(b"not yet synced from e2ee peer");
        reference_blob(&store, "doc_missing", &unfetched_sha, 29);
        let missing_err = cas
            .authorize_and_read_range(&store, &unfetched_sha, None)
            .unwrap_err();
        let missing_payload = missing_err.to_payload();
        assert_eq!(missing_payload.code, ErrorCode::BlobMissing);
        assert!(missing_payload.retryable);

        // Now reference the ready blob and test full + partial byte-range reads.
        reference_blob(&store, "doc_ready", &meta.sha256, payload.len() as u64);

        let full = cas
            .authorize_and_read_range(&store, &meta.sha256, None)
            .unwrap();
        assert!(!full.is_partial);
        assert_eq!(full.total_bytes, 26);
        assert_eq!(full.start, 0);
        assert_eq!(full.end_inclusive, 25);
        assert_eq!(full.bytes, payload);

        let mid = cas
            .authorize_and_read_range(&store, &meta.sha256, Some((5, Some(10))))
            .unwrap();
        assert!(mid.is_partial);
        assert_eq!(mid.start, 5);
        assert_eq!(mid.end_inclusive, 10);
        assert_eq!(mid.bytes, b"fghijk");

        let tail = cas
            .authorize_and_read_range(&store, &meta.sha256, Some((22, None)))
            .unwrap();
        assert!(tail.is_partial);
        assert_eq!(tail.start, 22);
        assert_eq!(tail.end_inclusive, 25);
        assert_eq!(tail.bytes, b"wxyz");

        // End past EOF clamps to total_bytes - 1 per HTTP byte-range semantics.
        let clamped = cas
            .authorize_and_read_range(&store, &meta.sha256, Some((20, Some(999))))
            .unwrap();
        assert!(clamped.is_partial);
        assert_eq!(clamped.start, 20);
        assert_eq!(clamped.end_inclusive, 25);
        assert_eq!(clamped.bytes, b"uvwxyz");

        // Invalid ranges fail with ValidationFailed.
        assert_eq!(
            cas.authorize_and_read_range(&store, &meta.sha256, Some((26, None)))
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );
        assert_eq!(
            cas.authorize_and_read_range(&store, &meta.sha256, Some((10, Some(5))))
                .unwrap_err()
                .code(),
            ErrorCode::ValidationFailed
        );

        // Referenced + ready in DB but missing file on disk -> retryable BlobMissing.
        fs::remove_file(cas.blob_path(&meta.sha256).unwrap()).unwrap();
        let disk_missing = cas
            .authorize_and_read_range(&store, &meta.sha256, None)
            .unwrap_err();
        assert_eq!(disk_missing.code(), ErrorCode::BlobMissing);
        assert!(disk_missing.to_payload().retryable);
    }

    #[test]
    fn validators_reject_path_traversal_and_malformed_inputs() {
        let (_dir, store, cas) = setup_store();
        let valid_sha = "a".repeat(64);
        assert_eq!(
            validate_sha256_hex(&format!("  {valid_sha}\n")).unwrap(),
            valid_sha
        );

        let upper_sha = "A".repeat(64);
        let non_hex_sha = "g".repeat(64);
        let short_sha = "a".repeat(63);
        let long_sha = "a".repeat(65);
        let traversal_sha = format!("../{}", "a".repeat(61));
        let nul_sha = format!("{}\0", "a".repeat(63));
        let slash_sha = format!("{}/{}", "a".repeat(31), "a".repeat(32));
        let backslash_sha = format!("{}\\{}", "a".repeat(31), "a".repeat(32));
        for bad_sha in [
            "",
            "abc",
            upper_sha.as_str(),
            non_hex_sha.as_str(),
            short_sha.as_str(),
            long_sha.as_str(),
            "../../etc/passwd",
            traversal_sha.as_str(),
            nul_sha.as_str(),
            slash_sha.as_str(),
            backslash_sha.as_str(),
        ] {
            assert_eq!(
                validate_sha256_hex(bad_sha).unwrap_err().code(),
                ErrorCode::ValidationFailed,
                "expected rejection for sha256={bad_sha:?}"
            );
            assert_eq!(
                cas.blob_path(bad_sha).unwrap_err().code(),
                ErrorCode::ValidationFailed
            );
        }

        assert_eq!(
            validate_upload_id("upl_1234abcd-EF").unwrap(),
            "upl_1234abcd-EF"
        );
        let too_long_id = "x".repeat(65);
        for bad_id in [
            "",
            "short_7",
            too_long_id.as_str(),
            "../evil_upload",
            "upl_../../passwd",
            "upl_slash/1234",
            "upl_back\\1234",
            "upl_nul\x0012345",
            "upl_dot.12345",
            " upl_12345678 ",
        ] {
            assert_eq!(
                validate_upload_id(bad_id).unwrap_err().code(),
                ErrorCode::ValidationFailed,
                "expected rejection for upload_id={bad_id:?}"
            );
            assert_eq!(
                cas.write_chunk(&store, bad_id, Some(0), b"x")
                    .unwrap_err()
                    .code(),
                ErrorCode::ValidationFailed
            );
        }

        // Size & MIME bounds
        assert_eq!(
            cas.init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: valid_sha.clone(),
                    byte_length: 0,
                    mime: "application/pdf".to_string(),
                },
            )
            .unwrap_err()
            .code(),
            ErrorCode::ValidationFailed
        );
        assert_eq!(
            cas.init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: valid_sha.clone(),
                    byte_length: MAX_BLOB_BYTES + 1,
                    mime: "application/pdf".to_string(),
                },
            )
            .unwrap_err()
            .code(),
            ErrorCode::QuotaExceeded
        );
        assert_eq!(
            cas.init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: valid_sha,
                    byte_length: 16,
                    mime: "   ".to_string(),
                },
            )
            .unwrap_err()
            .code(),
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn enforces_max_active_upload_sessions_per_store() {
        let (_dir, store, cas) = setup_store();
        for idx in 0..MAX_ACTIVE_UPLOADS_PER_STORE {
            let sha = compute_sha256_hex(format!("blob-{idx}").as_bytes());
            cas.init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: sha,
                    byte_length: 12,
                    mime: "application/octet-stream".to_string(),
                },
            )
            .unwrap();
        }
        let extra_sha = compute_sha256_hex(b"blob-overflow");
        let err = cas
            .init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: extra_sha,
                    byte_length: 12,
                    mime: "application/octet-stream".to_string(),
                },
            )
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    }

    #[test]
    fn gc_orphan_staging_removes_stale_sessions_and_preserves_fresh_and_ready() {
        let (_dir, store, cas) = setup_store();

        let ready_meta = cas
            .put_verified_bytes(&store, b"keep-me-ready", "text/plain")
            .unwrap();

        let stale_sha = compute_sha256_hex(b"stale-upload");
        let stale = cas
            .init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: stale_sha.clone(),
                    byte_length: 12,
                    mime: "text/plain".to_string(),
                },
            )
            .unwrap();

        let fresh_sha = compute_sha256_hex(b"fresh-upload");
        let fresh = cas
            .init_upload(
                &store,
                &BlobUploadInitRequest {
                    sha256: fresh_sha,
                    byte_length: 12,
                    mime: "text/plain".to_string(),
                },
            )
            .unwrap();

        // Backdate stale session's updated_at by 2 hours.
        let two_hours_ago = now_ms() - 2 * 60 * 60 * 1_000;
        store
            .with_immediate_tx(|tx| {
                tx.execute(
                    "UPDATE blob_upload_sessions SET updated_at = ?1 WHERE upload_id = ?2",
                    params![two_hours_ago, stale.upload_id],
                )?;
                Ok(())
            })
            .unwrap();

        // Create an orphan .part file with no DB session.
        let orphan_path = cas.incoming_dir.join("upl_orphan_stray.part");
        fs::write(&orphan_path, b"stray").unwrap();

        // First GC with 1h TTL removes only the backdated session.
        let cleaned_1h = cas.gc_orphan_staging(&store, 60 * 60 * 1_000).unwrap();
        assert_eq!(cleaned_1h, 1);
        assert!(!cas.staging_path(&stale.upload_id).unwrap().exists());
        assert!(load_upload_session(&store, &stale.upload_id)
            .unwrap()
            .is_none());
        assert!(cas.staging_path(&fresh.upload_id).unwrap().exists());
        assert!(orphan_path.exists());
        assert!(cas.blob_path(&ready_meta.sha256).unwrap().is_file());

        // Stale incoming blob_objects row was cleaned up too.
        let stale_obj_exists: Option<i64> = store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT 1 FROM blob_objects WHERE sha256 = ?1",
                    params![stale_sha],
                    |r| r.get(0),
                )
                .optional()
                .map_err(LumiError::from)
            })
            .unwrap();
        assert!(stale_obj_exists.is_none());

        // Active writer guard protects the fresh session while 0-ms GC removes the orphan file.
        let guard = cas.acquire_writer(&fresh.upload_id).unwrap();
        let cleaned_zero = cas.gc_orphan_staging(&store, 0).unwrap();
        assert_eq!(cleaned_zero, 1);
        assert!(!orphan_path.exists());
        assert!(cas.staging_path(&fresh.upload_id).unwrap().exists());
        drop(guard);

        // Once writer releases, 0-ms GC cleans the fresh session while preserving the ready blob.
        let cleaned_final = cas.gc_orphan_staging(&store, 0).unwrap();
        assert_eq!(cleaned_final, 1);
        assert!(!cas.staging_path(&fresh.upload_id).unwrap().exists());
        assert_eq!(
            cas.read_local_blob_bytes(&store, &ready_meta.sha256)
                .unwrap(),
            b"keep-me-ready"
        );
    }

    #[test]
    fn tenant_isolation_prevents_cross_tenant_blob_claims() {
        let (_dir_a, store_a, cas_a) = setup_store();
        let (_dir_b, store_b, cas_b) = setup_store();

        let secret_bytes = b"tenant A private epub payload";
        let meta_a = cas_a
            .put_verified_bytes(&store_a, secret_bytes, "application/epub+zip")
            .unwrap();
        reference_blob(&store_a, "doc_a", &meta_a.sha256, meta_a.byte_length);

        // Tenant B without a reference receives 403 Forbidden.
        let unref = cas_b
            .authorize_and_read_range(&store_b, &meta_a.sha256, None)
            .unwrap_err();
        assert_eq!(unref.code(), ErrorCode::Forbidden);

        // Tenant B claiming tenant A's sha256 in ImportLibraryDocument only gets 404 BlobMissing.
        reference_blob(&store_b, "doc_b", &meta_a.sha256, meta_a.byte_length);
        let missing = cas_b
            .authorize_and_read_range(&store_b, &meta_a.sha256, None)
            .unwrap_err();
        let payload = missing.to_payload();
        assert_eq!(payload.code, ErrorCode::BlobMissing);
        assert!(payload.retryable);
    }
}
