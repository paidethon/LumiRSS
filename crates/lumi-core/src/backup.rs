//! Non-blocking online hot backup (`VACUUM INTO` + CAS blobs) and defensive verification.
//!
//! Creates portable backups containing a compacted point-in-time `lumi.sqlite` snapshot,
//! referenced local CAS blobs under `blobs/<aa>/<sha256>`, and a SHA-256 `backup-manifest.json`.
//! `SecretVault` files (`secrets.json` and `.secrets.json.master.key`) are intentionally excluded.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::blobs::{validate_sha256_hex, CasBlobStore, MAX_BLOB_BYTES};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{now_ms, BackupBlobEntry, BackupManifestV1, BackupVerifyReport, APP_VERSION};

pub const BACKUP_FORMAT_VERSION_V1: u32 = 1;

const SNAPSHOT_FILENAME: &str = "lumi.sqlite";
const MANIFEST_FILENAME: &str = "backup-manifest.json";
const BLOBS_DIRNAME: &str = "blobs";
const STREAM_BUF_BYTES: usize = 64 * 1024;
const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
const SQLITE_BUSY_TIMEOUT_MS: u64 = 5_000;

struct SnapshotMetadata {
    store_epoch: String,
    head_seq: i64,
    events_count: i64,
    documents_count: usize,
    referenced_blobs: Vec<String>,
}

/// Creates a point-in-time online hot backup of `db_path` and its locally cached referenced
/// CAS blobs inside `dest_dir` without acquiring the live `UserStore` write mutex.
///
/// Acquires [`CasBlobStore::gc_shared_guard`] before `VACUUM INTO` and holds it until all
/// referenced local CAS blobs are copied and SHA-256 verified.
pub fn create_online_backup(
    db_path: &Path,
    blobs: &CasBlobStore,
    dest_dir: &Path,
) -> LumiResult<BackupManifestV1> {
    let db_meta = match fs::metadata(db_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(LumiError::new(
                ErrorCode::NotFound,
                "Source SQLite database does not exist",
            ));
        }
        Err(err) => return Err(err.into()),
    };
    if !db_meta.is_file() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Source SQLite path is not a regular file",
        ));
    }

    if let Ok(dest_meta) = fs::symlink_metadata(dest_dir) {
        if dest_meta.file_type().is_symlink() || !dest_meta.file_type().is_dir() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Backup destination exists and is not a regular directory",
            ));
        }
    } else {
        fs::create_dir_all(dest_dir)?;
    }

    let snapshot_path = dest_dir.join(SNAPSHOT_FILENAME);
    let manifest_path = dest_dir.join(MANIFEST_FILENAME);
    if fs::symlink_metadata(&snapshot_path).is_ok() || fs::symlink_metadata(&manifest_path).is_ok()
    {
        return Err(LumiError::new(
            ErrorCode::Conflict,
            "Backup destination directory already contains a backup snapshot",
        ));
    }

    let snapshot_str = snapshot_path.to_str().ok_or_else(|| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup destination path must be valid UTF-8",
        )
    })?;
    if snapshot_str.contains('\0') {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup destination path must not contain NUL bytes",
        ));
    }

    // Hold the shared blob-GC guard across VACUUM INTO + blob copying so concurrent GC cannot
    // delete a blob referenced by the point-in-time snapshot.
    let _gc_guard = blobs.gc_shared_guard();

    // Separate read-only SQLite connection so active writers and UI reads remain unblocked.
    {
        let src_conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        src_conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))?;
        src_conn.execute("VACUUM INTO ?1", [snapshot_str])?;
    }
    set_private_file_permissions(&snapshot_path)?;

    // Read all manifest metadata exclusively from the immutable point-in-time snapshot.
    let meta = {
        let snap_conn = open_defensive_readonly(&snapshot_path)?;
        assert_no_triggers_or_views(&snap_conn)?;
        read_snapshot_metadata(&snap_conn)?
    };

    let dest_blobs_root = dest_dir.join(BLOBS_DIRNAME);
    let mut backed_up_blobs = Vec::new();
    let mut uncached_remote_blobs = Vec::new();

    for sha256 in meta.referenced_blobs {
        let src_blob_path = blobs.blob_path(&sha256)?;
        let src_exists = match fs::metadata(&src_blob_path) {
            Ok(m) => m.is_file(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => return Err(err.into()),
        };
        if !src_exists {
            uncached_remote_blobs.push(sha256);
            continue;
        }

        let shard_dir = dest_blobs_root.join(&sha256[..2]);
        fs::create_dir_all(&shard_dir)?;
        let dst_blob_path = shard_dir.join(&sha256);
        let byte_length = copy_and_verify_sha256(&src_blob_path, &dst_blob_path, &sha256)?;
        backed_up_blobs.push(BackupBlobEntry {
            sha256,
            byte_length,
        });
    }

    drop(_gc_guard);

    let (sqlite_sha256, sqlite_byte_length) = stream_sha256_file(&snapshot_path)?;
    let manifest = BackupManifestV1 {
        format_version: BACKUP_FORMAT_VERSION_V1,
        app_version: APP_VERSION.to_string(),
        store_epoch: meta.store_epoch,
        head_seq: meta.head_seq,
        events_count: meta.events_count,
        documents_count: meta.documents_count,
        sqlite_sha256,
        sqlite_byte_length,
        blobs: backed_up_blobs,
        uncached_remote_blobs,
        created_at: now_ms(),
    };

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    write_private_new_file(&manifest_path, &manifest_bytes)?;
    Ok(manifest)
}

/// Defensively verifies a backup directory against `backup-manifest.json`.
///
/// Verification order (fail-closed):
/// 1. Parse and validate `backup-manifest.json` (`<= 32 MiB`, `format_version == 1`).
/// 2. Verify `lumi.sqlite` regular-file metadata, exact `byte_length`, and streaming SHA-256
///    **before** passing the file to SQLite.
/// 3. Open `lumi.sqlite` read-only with `SQLITE_DBCONFIG_DEFENSIVE = true`,
///    `SQLITE_DBCONFIG_TRUSTED_SCHEMA = false`, `PRAGMA trusted_schema = OFF`, and
///    `PRAGMA query_only = ON`.
/// 4. Assert zero triggers and zero views in `sqlite_schema`.
/// 5. Run `PRAGMA integrity_check` and require exact single-row `"ok"`.
/// 6. Cross-check `schema_kind == "user"`, `store_epoch`, `head_seq`, `events_count`,
///    `documents_count`, and every referenced `blob_sha256`.
/// 7. Validate every blob digest with [`validate_sha256_hex`] and stream-verify exact
///    `byte_length` and SHA-256 of every copied CAS file (rejecting symlinks).
pub fn verify_backup(backup_dir: &Path) -> LumiResult<BackupVerifyReport> {
    let started = Instant::now();

    let root_dir = VerifiedDir::open_root(backup_dir)?;

    // Reject any SQLite WAL/SHM/journal companion sidecars relative to the opened root handle.
    for sidecar in ["lumi.sqlite-wal", "lumi.sqlite-shm", "lumi.sqlite-journal"] {
        root_dir.ensure_absent(
            sidecar,
            &format!("Backup directory contains forbidden SQLite sidecar '{sidecar}'"),
        )?;
    }

    let (mut manifest_file, manifest_len) = root_dir.open_regular_file(
        MANIFEST_FILENAME,
        ErrorCode::NotFound,
        "Backup manifest (backup-manifest.json) is missing",
        "Backup manifest must be a regular file",
    )?;
    if manifest_len > MAX_MANIFEST_BYTES {
        return Err(LumiError::new(
            ErrorCode::QuotaExceeded,
            "Backup manifest exceeds maximum allowed size",
        ));
    }
    let manifest_bytes = read_exact_bounded_handle(
        &mut manifest_file,
        manifest_len,
        MAX_MANIFEST_BYTES,
        ErrorCode::QuotaExceeded,
        "Backup manifest changed length or exceeded maximum allowed size while reading",
    )?;
    drop(manifest_file);
    let manifest: BackupManifestV1 = serde_json::from_slice(&manifest_bytes)?;

    if manifest.format_version != BACKUP_FORMAT_VERSION_V1 {
        return Err(LumiError::new(
            ErrorCode::SchemaMismatch,
            format!(
                "Unsupported backup format_version {}; expected {BACKUP_FORMAT_VERSION_V1}",
                manifest.format_version
            ),
        ));
    }
    if manifest.store_epoch.trim().is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup manifest store_epoch must not be empty",
        ));
    }
    if manifest.head_seq < 0 || manifest.events_count < 0 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup manifest contains negative sequence or event count",
        ));
    }
    let expected_sqlite_sha = validate_sha256_hex(&manifest.sqlite_sha256)?;

    // Open `lumi.sqlite` relative to `root_dir` without following symlinks and stream-copy bounded
    // bytes from that opened handle into a private sidecar-free staging directory while hashing.
    let (mut snapshot_file, snap_len) = root_dir.open_regular_file(
        SNAPSHOT_FILENAME,
        ErrorCode::NotFound,
        "Backup snapshot (lumi.sqlite) is missing",
        "Backup snapshot (lumi.sqlite) must be a regular file",
    )?;
    if snap_len != manifest.sqlite_byte_length {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Backup lumi.sqlite length mismatch: manifest declares {}, found {}",
                manifest.sqlite_byte_length, snap_len
            ),
        ));
    }
    let verify_stage = PrivateVerifyStage::create()?;
    let staged_snapshot_path = verify_stage.0.join(SNAPSHOT_FILENAME);
    let (actual_sqlite_sha, actual_sqlite_len) = stage_and_hash_opened_file(
        &mut snapshot_file,
        &staged_snapshot_path,
        manifest.sqlite_byte_length,
    )?;
    drop(snapshot_file);
    if actual_sqlite_len != manifest.sqlite_byte_length || actual_sqlite_sha != expected_sqlite_sha
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup lumi.sqlite SHA-256 checksum mismatch",
        ));
    }

    // Validate manifest blob digests and check for duplicates / overlaps before opening SQLite.
    let mut manifest_blob_set = BTreeSet::new();
    let mut normalized_blobs = Vec::with_capacity(manifest.blobs.len());
    for entry in &manifest.blobs {
        let valid_sha = validate_sha256_hex(&entry.sha256)?;
        if entry.sha256 != valid_sha {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Backup manifest blob digest must be canonical lowercase hex without whitespace",
            ));
        }
        if entry.byte_length == 0 || entry.byte_length > MAX_BLOB_BYTES {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Backup blob '{valid_sha}' has out-of-range byte_length"),
            ));
        }
        if !manifest_blob_set.insert(valid_sha.clone()) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Duplicate blob entry '{valid_sha}' in backup manifest"),
            ));
        }
        normalized_blobs.push((valid_sha, entry.byte_length));
    }

    let mut uncached_set = BTreeSet::new();
    let mut normalized_uncached = Vec::with_capacity(manifest.uncached_remote_blobs.len());
    for raw_sha in &manifest.uncached_remote_blobs {
        let valid_sha = validate_sha256_hex(raw_sha)?;
        if raw_sha != &valid_sha {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Backup manifest uncached blob digest must be canonical lowercase hex",
            ));
        }
        if manifest_blob_set.contains(&valid_sha) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Blob '{valid_sha}' listed as both backed-up and uncached"),
            ));
        }
        if !uncached_set.insert(valid_sha.clone()) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Duplicate uncached blob '{valid_sha}' in backup manifest"),
            ));
        }
        normalized_uncached.push(valid_sha);
    }

    // Open the isolated private staged snapshot defensively read-only.
    let snap_conn = open_defensive_readonly(&staged_snapshot_path)?;
    assert_no_triggers_or_views(&snap_conn)?;

    let integrity_rows: Vec<String> = {
        let mut stmt = snap_conn.prepare("PRAGMA integrity_check")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    if integrity_rows.len() != 1 || integrity_rows[0] != "ok" {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!(
                "Backup SQLite integrity_check failed: {}",
                integrity_rows.join("; ")
            ),
        ));
    }

    let snap_meta_values = read_snapshot_metadata(&snap_conn)?;
    drop(snap_conn);

    if snap_meta_values.store_epoch != manifest.store_epoch {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup store_epoch does not match manifest",
        ));
    }
    if snap_meta_values.head_seq != manifest.head_seq {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup head_seq does not match manifest",
        ));
    }
    if snap_meta_values.events_count != manifest.events_count {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup events_count does not match manifest",
        ));
    }
    if snap_meta_values.documents_count != manifest.documents_count {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup documents_count does not match manifest",
        ));
    }

    for ref_sha in &snap_meta_values.referenced_blobs {
        if !manifest_blob_set.contains(ref_sha) && !uncached_set.contains(ref_sha) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!("Referenced blob '{ref_sha}' is missing from backup manifest"),
            ));
        }
    }

    // Stream SHA-256 verification of all copied blobs via directory-handle-relative nofollow opens.
    let blobs_dir_opt = root_dir.open_optional_subdir(
        BLOBS_DIRNAME,
        normalized_blobs.is_empty(),
        ErrorCode::BlobMissing,
        "Backup blobs directory is missing",
        "Backup blobs path must be a regular directory",
    )?;
    if let Some(blobs_dir) = blobs_dir_opt {
        for (sha, expected_len) in &normalized_blobs {
            let shard_dir = blobs_dir.open_subdir(
                &sha[..2],
                ErrorCode::BlobMissing,
                &format!("Backup blob shard for '{sha}' is missing"),
                &format!("Backup blob shard for '{sha}' must be a regular directory"),
            )?;
            let (mut blob_file, blob_len) = shard_dir.open_regular_file(
                sha,
                ErrorCode::BlobMissing,
                &format!("Backup blob file '{sha}' is missing"),
                &format!("Backup blob path '{sha}' must be a regular file"),
            )?;
            if blob_len != *expected_len {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    format!(
                        "Backup blob '{sha}' length mismatch: expected {expected_len}, found {blob_len}"
                    ),
                ));
            }
            let (actual_sha, actual_len) =
                stream_sha256_opened_file(&mut blob_file, Some(*expected_len))?;
            if actual_len != *expected_len || actual_sha != *sha {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    format!("Backup blob '{sha}' SHA-256 checksum mismatch"),
                ));
            }
        }
    }

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(BackupVerifyReport {
        ok: true,
        store_epoch: snap_meta_values.store_epoch,
        head_seq: snap_meta_values.head_seq,
        events_count: snap_meta_values.events_count,
        documents_count: snap_meta_values.documents_count,
        sqlite_sha256: actual_sqlite_sha,
        sqlite_byte_length: actual_sqlite_len,
        verified_blobs: normalized_blobs.len(),
        uncached_remote_blobs: normalized_uncached,
        elapsed_ms,
    })
}

#[cfg(unix)]
struct VerifiedDir {
    fd: std::os::fd::OwnedFd,
}

#[cfg(unix)]
impl VerifiedDir {
    fn open_root(path: &Path) -> LumiResult<Self> {
        use rustix::fs::{fstat, open, Mode, OFlags};
        use rustix::io::Errno;

        let fd = match open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => {
                return Err(LumiError::new(
                    ErrorCode::NotFound,
                    "Backup directory does not exist",
                ));
            }
            Err(Errno::LOOP | Errno::NOTDIR) => {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Backup path must be a regular directory (symlinks are forbidden)",
                ));
            }
            Err(errno) => return Err(io::Error::from(errno).into()),
        };
        let stat = fstat(&fd).map_err(io::Error::from)?;
        let ft = rustix::fs::FileType::from_raw_mode(stat.st_mode);
        if !ft.is_dir() || ft.is_symlink() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Backup path must be a regular directory (symlinks are forbidden)",
            ));
        }
        Ok(Self { fd })
    }

    fn ensure_absent(&self, child_name: &str, err_msg: &str) -> LumiResult<()> {
        use rustix::fs::{statat, AtFlags};
        use rustix::io::Errno;

        match statat(&self.fd, child_name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Err(LumiError::new(
                ErrorCode::ValidationFailed,
                err_msg.to_owned(),
            )),
            Err(Errno::NOENT) => Ok(()),
            Err(errno) => Err(io::Error::from(errno).into()),
        }
    }

    fn open_optional_subdir(
        &self,
        child_name: &str,
        allow_missing: bool,
        missing_code: ErrorCode,
        missing_msg: &str,
        invalid_msg: &str,
    ) -> LumiResult<Option<Self>> {
        use rustix::fs::{fstat, openat, Mode, OFlags};
        use rustix::io::Errno;

        validate_single_child_name(child_name)?;
        match openat(
            &self.fd,
            child_name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => {
                let stat = fstat(&fd).map_err(io::Error::from)?;
                if !rustix::fs::FileType::from_raw_mode(stat.st_mode).is_dir() {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        invalid_msg.to_owned(),
                    ));
                }
                Ok(Some(Self { fd }))
            }
            Err(Errno::NOENT) if allow_missing => Ok(None),
            Err(Errno::NOENT) => Err(LumiError::new(missing_code, missing_msg.to_owned())),
            Err(Errno::LOOP | Errno::NOTDIR) => Err(LumiError::new(
                ErrorCode::ValidationFailed,
                invalid_msg.to_owned(),
            )),
            Err(errno) => Err(io::Error::from(errno).into()),
        }
    }

    fn open_subdir(
        &self,
        child_name: &str,
        missing_code: ErrorCode,
        missing_msg: &str,
        invalid_msg: &str,
    ) -> LumiResult<Self> {
        self.open_optional_subdir(child_name, false, missing_code, missing_msg, invalid_msg)?
            .ok_or_else(|| LumiError::new(missing_code, missing_msg.to_owned()))
    }

    fn open_regular_file(
        &self,
        child_name: &str,
        missing_code: ErrorCode,
        missing_msg: &str,
        invalid_msg: &str,
    ) -> LumiResult<(File, u64)> {
        use rustix::fs::{openat, Mode, OFlags};
        use rustix::io::Errno;

        validate_single_child_name(child_name)?;
        let fd = match openat(
            &self.fd,
            child_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => {
                return Err(LumiError::new(missing_code, missing_msg.to_owned()));
            }
            Err(Errno::LOOP | Errno::ISDIR | Errno::MLINK) => {
                return Err(LumiError::new(
                    ErrorCode::ValidationFailed,
                    invalid_msg.to_owned(),
                ));
            }
            Err(errno) => return Err(io::Error::from(errno).into()),
        };
        let file = File::from(fd);
        let meta = file.metadata()?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                invalid_msg.to_owned(),
            ));
        }
        Ok((file, meta.len()))
    }
}

#[cfg(not(unix))]
struct VerifiedDir {
    path: PathBuf,
}

#[cfg(not(unix))]
impl VerifiedDir {
    fn open_root(path: &Path) -> LumiResult<Self> {
        let dir_meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(LumiError::new(
                    ErrorCode::NotFound,
                    "Backup directory does not exist",
                ));
            }
            Err(err) => return Err(err.into()),
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Backup path must be a regular directory (symlinks are forbidden)",
            ));
        }
        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    fn ensure_absent(&self, child_name: &str, err_msg: &str) -> LumiResult<()> {
        validate_single_child_name(child_name)?;
        match fs::symlink_metadata(self.path.join(child_name)) {
            Ok(_) => Err(LumiError::new(
                ErrorCode::ValidationFailed,
                err_msg.to_owned(),
            )),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn open_optional_subdir(
        &self,
        child_name: &str,
        allow_missing: bool,
        missing_code: ErrorCode,
        missing_msg: &str,
        invalid_msg: &str,
    ) -> LumiResult<Option<Self>> {
        validate_single_child_name(child_name)?;
        let sub = self.path.join(child_name);
        match fs::symlink_metadata(&sub) {
            Ok(m) => {
                if m.file_type().is_symlink() || !m.file_type().is_dir() {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        invalid_msg.to_owned(),
                    ));
                }
                Ok(Some(Self { path: sub }))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound && allow_missing => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Err(LumiError::new(missing_code, missing_msg.to_owned()))
            }
            Err(err) => Err(err.into()),
        }
    }

    fn open_subdir(
        &self,
        child_name: &str,
        missing_code: ErrorCode,
        missing_msg: &str,
        invalid_msg: &str,
    ) -> LumiResult<Self> {
        self.open_optional_subdir(child_name, false, missing_code, missing_msg, invalid_msg)?
            .ok_or_else(|| LumiError::new(missing_code, missing_msg.to_owned()))
    }

    fn open_regular_file(
        &self,
        child_name: &str,
        missing_code: ErrorCode,
        missing_msg: &str,
        invalid_msg: &str,
    ) -> LumiResult<(File, u64)> {
        validate_single_child_name(child_name)?;
        let target = self.path.join(child_name);
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            // FILE_FLAG_OPEN_REPARSE_POINT prevents Windows from silently following symlinks/junctions.
            opts.custom_flags(0x0020_0000);
        }
        let file = match opts.open(&target) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(LumiError::new(missing_code, missing_msg.to_owned()));
            }
            Err(err) => return Err(err.into()),
        };
        let meta = file.metadata()?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                invalid_msg.to_owned(),
            ));
        }
        Ok((file, meta.len()))
    }
}

fn validate_single_child_name(name: &str) -> LumiResult<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid backup child component name",
        ));
    }
    Ok(())
}

fn read_exact_bounded_handle(
    file: &mut File,
    expected_len: u64,
    max_len: u64,
    exceed_code: ErrorCode,
    err_msg: &str,
) -> LumiResult<Vec<u8>> {
    let cap = expected_len.min(max_len);
    let mut out = Vec::with_capacity(usize::try_from(cap).unwrap_or(0));
    file.take(cap.saturating_add(1)).read_to_end(&mut out)?;
    if out.len() as u64 > max_len {
        return Err(LumiError::new(exceed_code, err_msg.to_owned()));
    }
    if out.len() as u64 != expected_len {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            err_msg.to_owned(),
        ));
    }
    Ok(out)
}

struct PrivateVerifyStage(PathBuf);

impl PrivateVerifyStage {
    fn create() -> LumiResult<Self> {
        let path = std::env::temp_dir().join(format!(".lumi-backup-verify-{}", Uuid::now_v7()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for PrivateVerifyStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stage_and_hash_opened_file(
    reader: &mut File,
    dst: &Path,
    expected_len: u64,
) -> LumiResult<(String, u64)> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut writer = opts.open(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    let mut total: u64 = 0;
    let mut bounded = reader.take(expected_len.saturating_add(1));
    loop {
        match bounded.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.checked_add(n as u64).ok_or_else(|| {
                    LumiError::new(
                        ErrorCode::QuotaExceeded,
                        "File size overflow during hashing",
                    )
                })?;
                if total > expected_len {
                    return Err(LumiError::new(
                        ErrorCode::ValidationFailed,
                        "Backup lumi.sqlite grew beyond expected length while reading",
                    ));
                }
                writer.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    writer.sync_all()?;
    Ok((hex::encode(hasher.finalize()), total))
}

fn open_defensive_readonly(path: &Path) -> LumiResult<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.pragma_update(None, "trusted_schema", "OFF")?;
    conn.pragma_update(None, "query_only", "ON")?;
    Ok(conn)
}

fn assert_no_triggers_or_views(conn: &Connection) -> LumiResult<()> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type IN ('trigger', 'view')",
        [],
        |r| r.get(0),
    )?;
    if count != 0 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            format!("Backup SQLite schema contains {count} forbidden trigger/view object(s)"),
        ));
    }
    Ok(())
}

fn read_snapshot_metadata(conn: &Connection) -> LumiResult<SnapshotMetadata> {
    let schema_kind: Option<String> = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_kind'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if schema_kind.as_deref() != Some("user") {
        return Err(LumiError::new(
            ErrorCode::SchemaMismatch,
            format!(
                "Backup schema_kind mismatch: expected 'user', found '{}'",
                schema_kind.as_deref().unwrap_or("<missing>")
            ),
        ));
    }

    let store_epoch: String = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'store_epoch'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .filter(|s: &String| !s.trim().is_empty())
        .ok_or_else(|| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                "Backup snapshot is missing schema_meta.store_epoch",
            )
        })?;

    let head_seq: i64 =
        conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM domain_events", [], |r| {
            r.get(0)
        })?;
    let events_count: i64 =
        conn.query_row("SELECT COUNT(*) FROM domain_events", [], |r| r.get(0))?;
    let docs_i64: i64 = conn.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
    let documents_count = usize::try_from(docs_i64).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Backup snapshot documents_count is invalid",
        )
    })?;

    let mut stmt = conn.prepare(
        "SELECT DISTINCT blob_sha256
         FROM library_document_meta
         WHERE blob_sha256 IS NOT NULL AND TRIM(blob_sha256) != ''
         ORDER BY blob_sha256 ASC",
    )?;
    let raw_shas = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut ref_set = BTreeSet::new();
    for row in raw_shas {
        let valid = validate_sha256_hex(&row?)?;
        ref_set.insert(valid);
    }

    Ok(SnapshotMetadata {
        store_epoch,
        head_seq,
        events_count,
        documents_count,
        referenced_blobs: ref_set.into_iter().collect(),
    })
}

fn stream_sha256_file(path: &Path) -> LumiResult<(String, u64)> {
    let mut file = File::open(path)?;
    stream_sha256_opened_file(&mut file, None)
}

fn stream_sha256_opened_file(
    file: &mut File,
    max_expected: Option<u64>,
) -> LumiResult<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    let mut total: u64 = 0;
    let cap = max_expected.map_or(u64::MAX, |limit| limit.saturating_add(1));
    let mut bounded = file.take(cap);
    loop {
        match bounded.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.checked_add(n as u64).ok_or_else(|| {
                    LumiError::new(
                        ErrorCode::QuotaExceeded,
                        "File size overflow during hashing",
                    )
                })?;
                if let Some(limit) = max_expected {
                    if total > limit {
                        return Err(LumiError::new(
                            ErrorCode::ValidationFailed,
                            "Backup blob grew beyond expected length while reading",
                        ));
                    }
                }
                hasher.update(&buf[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok((hex::encode(hasher.finalize()), total))
}

fn copy_and_verify_sha256(src: &Path, dst: &Path, expected_sha256: &str) -> LumiResult<u64> {
    let mut reader = File::open(src)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut writer = opts.open(dst)?;
    let copy_res = (|| -> LumiResult<(String, u64)> {
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; STREAM_BUF_BYTES];
        let mut total: u64 = 0;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    writer.write_all(&buf[..n])?;
                    hasher.update(&buf[..n]);
                    total = total.checked_add(n as u64).ok_or_else(|| {
                        LumiError::new(ErrorCode::QuotaExceeded, "Blob size overflow during backup")
                    })?;
                    if total > MAX_BLOB_BYTES {
                        return Err(LumiError::new(
                            ErrorCode::QuotaExceeded,
                            format!("Blob '{expected_sha256}' exceeds maximum allowed size"),
                        ));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        writer.sync_all()?;
        Ok((hex::encode(hasher.finalize()), total))
    })();
    drop(writer);

    match copy_res {
        Ok((actual_sha, total)) if actual_sha == expected_sha256 && total > 0 => Ok(total),
        Ok((actual_sha, total)) => {
            let _ = fs::remove_file(dst);
            Err(LumiError::new(
                ErrorCode::StorageError,
                if total == 0 {
                    format!("CAS blob '{expected_sha256}' is unexpectedly empty")
                } else {
                    format!(
                        "CAS blob '{expected_sha256}' failed SHA-256 verification during backup (got {actual_sha})"
                    )
                },
            ))
        }
        Err(err) => {
            let _ = fs::remove_file(dst);
            Err(err)
        }
    }
}

fn write_private_new_file(path: &Path, bytes: &[u8]) -> LumiResult<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::models::{DomainCommand, EventActor, LibraryFormat};
    use crate::UserStore;

    #[test]
    fn online_backup_and_verify_detects_tampering_and_handles_uncached_blobs() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("lumi.sqlite");
        let store = UserStore::open_empty(&db_path).unwrap();
        let blobs = CasBlobStore::new(dir.path().join("blobs")).unwrap();

        let local_bytes = b"Verified local EPUB payload for hot backup";
        let local_meta = blobs
            .put_verified_bytes(&store, local_bytes, "application/epub+zip")
            .unwrap();
        let missing_sha = "a".repeat(64);

        store
            .commit_events(
                EventActor::User,
                &[
                    DomainCommand::ImportLibraryDocument {
                        document_id: "book_local".into(),
                        source_id: None,
                        format: LibraryFormat::Epub,
                        title: "Local Book".into(),
                        author: None,
                        summary: "Has local blob".into(),
                        published_at: 1_700_000_000_000,
                        blob_sha256: Some(local_meta.sha256.clone()),
                        blob_mime: Some("application/epub+zip".into()),
                        blob_bytes: Some(local_meta.byte_length),
                        total_chapters: 1,
                        linear_chapters: 1,
                        toc: Vec::new(),
                        language: None,
                        isbn: None,
                        publisher: None,
                        revision_id: "rev_1".into(),
                    },
                    DomainCommand::ImportLibraryDocument {
                        document_id: "book_remote".into(),
                        source_id: None,
                        format: LibraryFormat::Epub,
                        title: "Remote Book".into(),
                        author: None,
                        summary: "Uncached remote blob".into(),
                        published_at: 1_700_000_000_001,
                        blob_sha256: Some(missing_sha.clone()),
                        blob_mime: Some("application/epub+zip".into()),
                        blob_bytes: Some(128),
                        total_chapters: 1,
                        linear_chapters: 1,
                        toc: Vec::new(),
                        language: None,
                        isbn: None,
                        publisher: None,
                        revision_id: "rev_1".into(),
                    },
                ],
            )
            .unwrap();

        let backup_dir = dir.path().join("backup_v1");
        let manifest = create_online_backup(&db_path, &blobs, &backup_dir).unwrap();
        assert_eq!(manifest.format_version, BACKUP_FORMAT_VERSION_V1);
        assert_eq!(manifest.blobs.len(), 1);
        assert_eq!(manifest.blobs[0].sha256, local_meta.sha256);
        assert_eq!(manifest.uncached_remote_blobs, vec![missing_sha.clone()]);
        assert_eq!(manifest.documents_count, 2);

        let report = verify_backup(&backup_dir).unwrap();
        assert!(report.ok);
        assert_eq!(report.verified_blobs, 1);
        assert_eq!(report.uncached_remote_blobs, vec![missing_sha]);
        assert_eq!(report.store_epoch, manifest.store_epoch);
        assert_eq!(report.head_seq, manifest.head_seq);

        // Tamper with a copied blob and ensure verify_backup rejects it.
        let copied_blob = backup_dir
            .join("blobs")
            .join(&local_meta.sha256[..2])
            .join(&local_meta.sha256);
        let mut tampered = fs::read(&copied_blob).unwrap();
        tampered[0] ^= 0xff;
        fs::write(&copied_blob, &tampered).unwrap();
        assert_eq!(
            verify_backup(&backup_dir).unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
    }
}
