use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use argon2::{
    password_hash::{
        rand_core::OsRng as ArgonOsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
    },
    Argon2,
};
use ed25519_dalek::VerifyingKey;
use parking_lot::Mutex;
use rand::{rngs::OsRng, RngCore};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::{ensure_schema_kind, now_ms, open_wal_connection};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    ActivateInviteRequest, AddPluginTrustRootRequest, AuthSuccessResponse, BootstrapStatus,
    CreateInviteRequest, CreateMcpTokenRequest, CreateMcpTokenResponse, InviteCreatedResponse,
    InviteSummary, LoginRequest, McpAccessScope, McpTokenSummary, PluginTrustRoot, RuntimeHabitat,
    SetupRequest, UserRole, UserSummary, APP_VERSION, PROTOCOL_VERSION,
};

const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
const DEFAULT_MCP_TOKEN_TTL_DAYS: u32 = 90;
const MIN_MCP_TOKEN_TTL_DAYS: u32 = 1;
const MAX_MCP_TOKEN_TTL_DAYS: u32 = 365;
const MCP_TOKEN_PREFIX: &str = "lumi_mcp_";
const MCP_TOKEN_HEX_LEN: usize = 48;
const MCP_LAST_USED_THROTTLE_MS: i64 = 60_000;

/// Control-plane database (`control.sqlite`, `schema_kind = "control"`).
/// Owns accounts, Argon2id credentials, SHA-256 session & one-time invite hashes,
/// instance policies, and append-only audit logs. Never holds RSS or reading data.
pub struct ControlStore {
    path: PathBuf,
    conn: Mutex<Connection>,
    dummy_password_hash: String,
}

impl ControlStore {
    pub fn open(path: impl AsRef<Path>) -> LumiResult<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let conn = open_wal_connection(&path_buf)?;
        ensure_schema_kind(&conn, "control")?;
        Self::migrate(&conn)?;
        let dummy_password_hash = precomputed_dummy_password_hash()?;
        Ok(Self {
            path: path_buf,
            conn: Mutex::new(conn),
            dummy_password_hash,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn migrate(conn: &Connection) -> LumiResult<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS users (
                id TEXT PRIMARY KEY NOT NULL,
                username TEXT NOT NULL UNIQUE COLLATE NOCASE,
                password_hash TEXT NOT NULL,
                role TEXT NOT NULL CHECK (role IN ('admin', 'member')),
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                token_sha256 TEXT PRIMARY KEY NOT NULL,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id);

            CREATE TABLE IF NOT EXISTS invites (
                id TEXT PRIMARY KEY NOT NULL,
                token_sha256 TEXT NOT NULL UNIQUE,
                note TEXT,
                created_by TEXT NOT NULL REFERENCES users(id),
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                used_by TEXT REFERENCES users(id),
                used_at INTEGER
            );

            CREATE TABLE IF NOT EXISTS instance_settings (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                actor_user_id TEXT,
                action TEXT NOT NULL,
                detail_json TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS mcp_access_tokens (
                id TEXT PRIMARY KEY NOT NULL,
                user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                label TEXT NOT NULL,
                token_prefix TEXT NOT NULL,
                token_sha256 TEXT NOT NULL UNIQUE,
                scope TEXT NOT NULL CHECK (scope IN ('read_fenced_only', 'read_and_propose')),
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                last_used_at INTEGER,
                revoked_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_mcp_access_tokens_user_id ON mcp_access_tokens(user_id);

            CREATE TABLE IF NOT EXISTS server_plugin_trust_roots (
                key_id TEXT PRIMARY KEY NOT NULL,
                label TEXT NOT NULL,
                pubkey_hex TEXT NOT NULL UNIQUE,
                fingerprint_sha256 TEXT NOT NULL UNIQUE,
                added_at INTEGER NOT NULL,
                revoked_at INTEGER
            );",
        )?;
        Ok(())
    }

    pub fn bootstrap_status(&self, session_token: Option<&str>) -> LumiResult<BootstrapStatus> {
        let current_user = match session_token {
            Some(tok) if !tok.trim().is_empty() => self.authenticate_session(tok)?,
            _ => None,
        };

        let conn = self.conn.lock();
        let user_count: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
        let allow_public_registration = self.read_allow_public_registration(&conn)?;

        Ok(BootstrapStatus {
            version: APP_VERSION.to_string(),
            protocol_version: PROTOCOL_VERSION,
            habitat: RuntimeHabitat::Server,
            needs_setup: user_count == 0,
            allow_public_registration,
            current_user,
        })
    }

    pub fn setup_initial_admin(&self, req: &SetupRequest) -> LumiResult<AuthSuccessResponse> {
        validate_credentials(&req.username, &req.password)?;
        // Cheap pre-Argon2id fast-reject so completed instances cannot be CPU-starved by setup probes.
        {
            let conn = self.conn.lock();
            let existing: i64 =
                conn.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
            if existing > 0 {
                return Err(LumiError::new(
                    ErrorCode::SetupAlreadyCompleted,
                    "Initial administrator setup has already been completed",
                ));
            }
        }
        let password_hash = hash_password(&req.password)?;
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let existing: i64 = tx.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
        if existing > 0 {
            return Err(LumiError::new(
                ErrorCode::SetupAlreadyCompleted,
                "Initial administrator setup has already been completed",
            ));
        }

        let now = now_ms();
        let user_id = Uuid::now_v7().to_string();
        let username = req.username.trim().to_string();
        tx.execute(
            "INSERT INTO users (id, username, password_hash, role, created_at)
             VALUES (?1, ?2, ?3, 'admin', ?4)",
            params![user_id, username, password_hash, now],
        )?;

        let raw_token = generate_secret_token("lumi_sess");
        let token_hash = sha256_hex(&raw_token);
        tx.execute(
            "INSERT INTO sessions (token_sha256, user_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![token_hash, user_id, now, now + SESSION_TTL_MS],
        )?;

        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (?1, 'setup_initial_admin', ?2, ?3)",
            params![
                user_id,
                serde_json::json!({ "username": username }).to_string(),
                now
            ],
        )?;

        tx.commit()?;
        Ok(AuthSuccessResponse {
            user: UserSummary {
                id: user_id,
                username,
                role: UserRole::Admin,
                created_at: now,
            },
            session_token: raw_token,
        })
    }

    pub fn login(&self, req: &LoginRequest) -> LumiResult<AuthSuccessResponse> {
        let username_trimmed = req.username.trim();
        if username_trimmed.is_empty() || req.password.is_empty() {
            return Err(LumiError::new(
                ErrorCode::InvalidCredentials,
                "Invalid username or password",
            ));
        }

        let lookup = {
            let conn = self.conn.lock();
            let total_users: i64 =
                conn.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
            if total_users == 0 {
                return Err(LumiError::new(
                    ErrorCode::SetupRequired,
                    "Instance setup is required before signing in",
                ));
            }

            let row: Option<(String, String, String, String, i64)> = conn
                .query_row(
                    "SELECT id, username, password_hash, role, created_at
                     FROM users WHERE username = ?1",
                    [username_trimmed],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;

            row.map(|(id, uname, phash, role_str, created_at)| {
                (
                    UserSummary {
                        id,
                        username: uname,
                        role: UserRole::parse(&role_str),
                        created_at,
                    },
                    phash,
                )
            })
        };

        let Some((user, stored_hash)) = lookup else {
            // Equalize Argon2id work across unknown and known usernames (with DB lock released).
            let _ = verify_password(&req.password, &self.dummy_password_hash);
            return Err(LumiError::new(
                ErrorCode::InvalidCredentials,
                "Invalid username or password",
            ));
        };

        verify_password(&req.password, &stored_hash)?;

        let now = now_ms();
        let raw_token = generate_secret_token("lumi_sess");
        let token_hash = sha256_hex(&raw_token);
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO sessions (token_sha256, user_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![token_hash, user.id, now, now + SESSION_TTL_MS],
        )?;

        Ok(AuthSuccessResponse {
            user,
            session_token: raw_token,
        })
    }

    pub fn authenticate_session(&self, raw_token: &str) -> LumiResult<Option<UserSummary>> {
        let token_hash = sha256_hex(raw_token.trim());
        let now = now_ms();
        let conn = self.conn.lock();
        let row: Option<(String, String, String, i64, i64)> = conn
            .query_row(
                "SELECT u.id, u.username, u.role, u.created_at, s.expires_at
                 FROM sessions s
                 JOIN users u ON u.id = s.user_id
                 WHERE s.token_sha256 = ?1",
                [&token_hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;

        match row {
            None => Ok(None),
            Some((_, _, _, _, expires_at)) if expires_at <= now => {
                conn.execute(
                    "DELETE FROM sessions WHERE token_sha256 = ?1",
                    [&token_hash],
                )?;
                Ok(None)
            }
            Some((id, username, role_str, created_at, _)) => Ok(Some(UserSummary {
                id,
                username,
                role: UserRole::parse(&role_str),
                created_at,
            })),
        }
    }

    pub fn logout(&self, raw_token: &str) -> LumiResult<()> {
        let token_hash = sha256_hex(raw_token.trim());
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM sessions WHERE token_sha256 = ?1",
            [&token_hash],
        )?;
        Ok(())
    }

    /// Checks whether `candidate_password` matches the Argon2id login password hash of `user_id`.
    /// Used to enforce zero-knowledge separation (forbidding reuse of the `lumid` account password
    /// as an E2EE vault passphrase).
    pub fn matches_user_password(
        &self,
        user_id: &str,
        candidate_password: &str,
    ) -> LumiResult<bool> {
        if user_id.trim().is_empty() || candidate_password.is_empty() {
            return Ok(false);
        }
        let stored_hash: Option<String> = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT password_hash FROM users WHERE id = ?1",
                [user_id.trim()],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(hash) = stored_hash else {
            return Ok(false);
        };
        Ok(verify_password(candidate_password, &hash).is_ok())
    }

    pub fn create_invite(
        &self,
        admin_user_id: &str,
        req: &CreateInviteRequest,
    ) -> LumiResult<InviteCreatedResponse> {
        let hours = req.expires_in_hours.unwrap_or(72).clamp(1, 24 * 30);
        let now = now_ms();
        let expires_at = now + i64::from(hours) * 3_600 * 1_000;
        let invite_id = Uuid::now_v7().to_string();
        let raw_code = generate_secret_token("lumi_inv");
        let token_hash = sha256_hex(&raw_code);
        let note = req
            .note
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO invites (id, token_sha256, note, created_by, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![invite_id, token_hash, note, admin_user_id, now, expires_at],
        )?;
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (?1, 'create_invite', ?2, ?3)",
            params![
                admin_user_id,
                serde_json::json!({ "invite_id": invite_id, "expires_at": expires_at }).to_string(),
                now
            ],
        )?;
        tx.commit()?;

        Ok(InviteCreatedResponse {
            invite: InviteSummary {
                id: invite_id,
                note,
                created_by: admin_user_id.to_string(),
                created_at: now,
                expires_at,
                used_by: None,
                used_at: None,
            },
            invite_code: raw_code,
        })
    }

    pub fn activate_invite(&self, req: &ActivateInviteRequest) -> LumiResult<AuthSuccessResponse> {
        validate_credentials(&req.username, &req.password)?;
        let code_trimmed = req.invite_code.trim();
        if code_trimmed.is_empty() {
            return Err(LumiError::new(
                ErrorCode::InvalidInvite,
                "Invite code is required",
            ));
        }
        let code_hash = sha256_hex(code_trimmed);
        let username = req.username.trim().to_string();

        // Phase 1: pre-Argon2id fast-reject under lock (released before hashing).
        {
            let pre_now = now_ms();
            let conn = self.conn.lock();
            let inv_row: Option<(i64, Option<String>)> = conn
                .query_row(
                    "SELECT expires_at, used_by FROM invites WHERE token_sha256 = ?1",
                    [&code_hash],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (expires_at, used_by) = inv_row.ok_or_else(|| {
                LumiError::new(ErrorCode::InvalidInvite, "Invalid or expired invite code")
            })?;
            if used_by.is_some() || expires_at <= pre_now {
                return Err(LumiError::new(
                    ErrorCode::InvalidInvite,
                    "Invite code has already been used or expired",
                ));
            }
            let taken: Option<String> = conn
                .query_row(
                    "SELECT id FROM users WHERE username = ?1",
                    [&username],
                    |r| r.get(0),
                )
                .optional()?;
            if taken.is_some() {
                return Err(LumiError::new(
                    ErrorCode::Conflict,
                    "Username is already taken",
                ));
            }
        }

        // Phase 2: Argon2id hashing outside DB lock.
        let password_hash = hash_password(&req.password)?;
        let now = now_ms();

        // Phase 3: authoritative TOCTOU-proof write transaction (`BEGIN IMMEDIATE`).
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let inv_row: Option<(String, i64, Option<String>)> = tx
            .query_row(
                "SELECT id, expires_at, used_by FROM invites WHERE token_sha256 = ?1",
                [&code_hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        let (invite_id, expires_at, used_by) = inv_row.ok_or_else(|| {
            LumiError::new(ErrorCode::InvalidInvite, "Invalid or expired invite code")
        })?;

        if used_by.is_some() || expires_at <= now {
            return Err(LumiError::new(
                ErrorCode::InvalidInvite,
                "Invite code has already been used or expired",
            ));
        }

        let taken: Option<String> = tx
            .query_row(
                "SELECT id FROM users WHERE username = ?1",
                [&username],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                "Username is already taken",
            ));
        }

        let user_id = Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO users (id, username, password_hash, role, created_at)
             VALUES (?1, ?2, ?3, 'member', ?4)",
            params![user_id, username, password_hash, now],
        )?;
        let updated_rows = tx.execute(
            "UPDATE invites SET used_by = ?1, used_at = ?2
             WHERE id = ?3 AND used_by IS NULL AND expires_at > ?2",
            params![user_id, now, invite_id],
        )?;
        if updated_rows != 1 {
            return Err(LumiError::new(
                ErrorCode::InvalidInvite,
                "Invite code has already been used or expired",
            ));
        }

        let raw_session = generate_secret_token("lumi_sess");
        let sess_hash = sha256_hex(&raw_session);
        tx.execute(
            "INSERT INTO sessions (token_sha256, user_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![sess_hash, user_id, now, now + SESSION_TTL_MS],
        )?;
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (?1, 'activate_invite', ?2, ?3)",
            params![
                user_id,
                serde_json::json!({ "invite_id": invite_id, "username": username }).to_string(),
                now
            ],
        )?;
        tx.commit()?;

        Ok(AuthSuccessResponse {
            user: UserSummary {
                id: user_id,
                username,
                role: UserRole::Member,
                created_at: now,
            },
            session_token: raw_session,
        })
    }

    pub fn register_public(&self, req: &SetupRequest) -> LumiResult<AuthSuccessResponse> {
        validate_credentials(&req.username, &req.password)?;
        let username = req.username.trim().to_string();

        // Phase 1: pre-Argon2id fast-reject under lock (released before hashing).
        {
            let conn = self.conn.lock();
            if !self.read_allow_public_registration(&conn)? {
                return Err(LumiError::new(
                    ErrorCode::RegistrationDisabled,
                    "Public registration is disabled on this instance",
                ));
            }
            let taken: Option<String> = conn
                .query_row(
                    "SELECT id FROM users WHERE username = ?1",
                    [&username],
                    |r| r.get(0),
                )
                .optional()?;
            if taken.is_some() {
                return Err(LumiError::new(
                    ErrorCode::Conflict,
                    "Username is already taken",
                ));
            }
        }

        // Phase 2: Argon2id hashing outside DB lock.
        let password_hash = hash_password(&req.password)?;
        let now = now_ms();

        // Phase 3: authoritative re-verification inside `BEGIN IMMEDIATE`.
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !self.read_allow_public_registration(&tx)? {
            return Err(LumiError::new(
                ErrorCode::RegistrationDisabled,
                "Public registration is disabled on this instance",
            ));
        }

        let taken: Option<String> = tx
            .query_row(
                "SELECT id FROM users WHERE username = ?1",
                [&username],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                "Username is already taken",
            ));
        }

        let user_id = Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO users (id, username, password_hash, role, created_at)
             VALUES (?1, ?2, ?3, 'member', ?4)",
            params![user_id, username, password_hash, now],
        )?;

        let raw_session = generate_secret_token("lumi_sess");
        let sess_hash = sha256_hex(&raw_session);
        tx.execute(
            "INSERT INTO sessions (token_sha256, user_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![sess_hash, user_id, now, now + SESSION_TTL_MS],
        )?;
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (?1, 'public_register', ?2, ?3)",
            params![
                user_id,
                serde_json::json!({ "username": username }).to_string(),
                now
            ],
        )?;
        tx.commit()?;

        Ok(AuthSuccessResponse {
            user: UserSummary {
                id: user_id,
                username,
                role: UserRole::Member,
                created_at: now,
            },
            session_token: raw_session,
        })
    }

    pub fn set_allow_public_registration(
        &self,
        admin_user_id: &str,
        allow: bool,
    ) -> LumiResult<bool> {
        let now = now_ms();
        let val = if allow { "true" } else { "false" };
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO instance_settings (key, value, updated_at)
             VALUES ('allow_public_registration', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![val, now],
        )?;
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (?1, 'update_registration_policy', ?2, ?3)",
            params![
                admin_user_id,
                serde_json::json!({ "allow_public_registration": allow }).to_string(),
                now
            ],
        )?;
        tx.commit()?;
        Ok(allow)
    }

    pub fn set_user_role(
        &self,
        actor_user_id: Option<&str>,
        target_user_id: &str,
        role: UserRole,
    ) -> LumiResult<UserSummary> {
        let target_id = target_user_id.trim();
        if target_id.is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Target user ID is required",
            ));
        }
        let now = now_ms();
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Option<(String, String, String, i64)> = tx
            .query_row(
                "SELECT id, username, role, created_at FROM users WHERE id = ?1",
                [target_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (id, username, previous_role, created_at) = existing.ok_or_else(|| {
            LumiError::new(ErrorCode::NotFound, format!("User '{target_id}' not found"))
        })?;
        let new_role = role.as_str();
        tx.execute(
            "UPDATE users SET role = ?1 WHERE id = ?2",
            params![new_role, id],
        )?;
        if previous_role != new_role {
            tx.execute(
                "UPDATE mcp_access_tokens
                 SET revoked_at = COALESCE(revoked_at, ?1)
                 WHERE user_id = ?2 AND revoked_at IS NULL",
                params![now, id],
            )?;
        }
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (?1, 'set_user_role', ?2, ?3)",
            params![
                actor_user_id,
                serde_json::json!({
                    "target_user_id": id,
                    "previous_role": previous_role,
                    "role": new_role,
                })
                .to_string(),
                now,
            ],
        )?;
        tx.commit()?;
        Ok(UserSummary {
            id,
            username,
            role,
            created_at,
        })
    }

    pub fn list_users(&self) -> LumiResult<Vec<UserSummary>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT id, username, role, created_at FROM users ORDER BY created_at ASC")?;
        let rows = stmt.query_map([], |r| {
            let role_str: String = r.get(2)?;
            Ok(UserSummary {
                id: r.get(0)?,
                username: r.get(1)?,
                role: UserRole::parse(&role_str),
                created_at: r.get(3)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn list_invites(&self) -> LumiResult<Vec<InviteSummary>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, note, created_by, created_at, expires_at, used_by, used_at
             FROM invites ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(InviteSummary {
                id: r.get(0)?,
                note: r.get(1)?,
                created_by: r.get(2)?,
                created_at: r.get(3)?,
                expires_at: r.get(4)?,
                used_by: r.get(5)?,
                used_at: r.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn create_mcp_token(
        &self,
        user_id: &str,
        req: &CreateMcpTokenRequest,
    ) -> LumiResult<CreateMcpTokenResponse> {
        let uid = user_id.trim();
        if uid.is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "User ID is required",
            ));
        }
        let label = req.label.trim();
        let label_chars = label.chars().count();
        if label_chars == 0 || label_chars > 64 || label.chars().any(char::is_control) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "MCP token label must be 1 to 64 printable characters",
            ));
        }
        let expires_in_days = req.expires_in_days.unwrap_or(DEFAULT_MCP_TOKEN_TTL_DAYS);
        if !(MIN_MCP_TOKEN_TTL_DAYS..=MAX_MCP_TOKEN_TTL_DAYS).contains(&expires_in_days) {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                format!(
                    "MCP token expires_in_days must be between {MIN_MCP_TOKEN_TTL_DAYS} and {MAX_MCP_TOKEN_TTL_DAYS}"
                ),
            ));
        }

        let mut entropy = [0u8; 24];
        OsRng.try_fill_bytes(&mut entropy).map_err(|_| {
            LumiError::new(
                ErrorCode::CryptoFailed,
                "OS randomness unavailable for MCP token generation",
            )
        })?;
        let hex_suffix = hex::encode(entropy);
        let plaintext_token = format!("{MCP_TOKEN_PREFIX}{hex_suffix}");
        let token_prefix = format!("{MCP_TOKEN_PREFIX}{}", &hex_suffix[..8]);
        let token_sha256 = sha256_hex(&plaintext_token);

        let now = now_ms();
        let ttl_ms = i64::from(expires_in_days) * 24 * 60 * 60 * 1_000;
        let expires_at = now.saturating_add(ttl_ms);
        let token_id = Uuid::now_v7().to_string();
        let scope_str = req.scope.as_str();

        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user_exists: Option<i64> = tx
            .query_row("SELECT 1 FROM users WHERE id = ?1", [uid], |r| r.get(0))
            .optional()?;
        if user_exists.is_none() {
            return Err(LumiError::new(
                ErrorCode::NotFound,
                format!("User '{uid}' not found"),
            ));
        }
        tx.execute(
            "INSERT INTO mcp_access_tokens
                (id, user_id, label, token_prefix, token_sha256, scope, created_at, expires_at, last_used_at, revoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL)",
            params![
                token_id,
                uid,
                label,
                token_prefix,
                token_sha256,
                scope_str,
                now,
                expires_at
            ],
        )?;
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (?1, 'create_mcp_token', ?2, ?3)",
            params![
                uid,
                serde_json::json!({
                    "token_id": token_id,
                    "scope": scope_str,
                    "expires_at": expires_at,
                })
                .to_string(),
                now
            ],
        )?;
        tx.commit()?;

        Ok(CreateMcpTokenResponse {
            token: McpTokenSummary {
                id: token_id,
                user_id: uid.to_string(),
                label: label.to_string(),
                token_prefix,
                scope: req.scope,
                created_at: now,
                expires_at,
                last_used_at: None,
                revoked_at: None,
            },
            plaintext_token,
        })
    }

    pub fn list_mcp_tokens(&self, user_id: &str) -> LumiResult<Vec<McpTokenSummary>> {
        let uid = user_id.trim();
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, user_id, label, token_prefix, scope, created_at, expires_at, last_used_at, revoked_at
             FROM mcp_access_tokens
             WHERE user_id = ?1
             ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([uid], |r| {
            let scope_raw: String = r.get(4)?;
            Ok(McpTokenSummary {
                id: r.get(0)?,
                user_id: r.get(1)?,
                label: r.get(2)?,
                token_prefix: r.get(3)?,
                scope: McpAccessScope::parse(&scope_raw).unwrap_or(McpAccessScope::ReadFencedOnly),
                created_at: r.get(5)?,
                expires_at: r.get(6)?,
                last_used_at: r.get(7)?,
                revoked_at: r.get(8)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn revoke_mcp_token(&self, user_id: &str, token_id: &str) -> LumiResult<bool> {
        let uid = user_id.trim();
        let tid = token_id.trim();
        if uid.is_empty() || tid.is_empty() {
            return Ok(false);
        }
        let now = now_ms();
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE mcp_access_tokens
             SET revoked_at = COALESCE(revoked_at, ?1)
             WHERE id = ?2 AND user_id = ?3 AND revoked_at IS NULL",
            params![now, tid, uid],
        )?;
        if updated > 0 {
            tx.execute(
                "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
                 VALUES (?1, 'revoke_mcp_token', ?2, ?3)",
                params![uid, serde_json::json!({ "token_id": tid }).to_string(), now],
            )?;
        }
        tx.commit()?;
        Ok(updated > 0)
    }

    pub fn revoke_all_mcp_tokens_for_user(&self, user_id: &str) -> LumiResult<usize> {
        let uid = user_id.trim();
        if uid.is_empty() {
            return Ok(0);
        }
        let now = now_ms();
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE mcp_access_tokens
             SET revoked_at = COALESCE(revoked_at, ?1)
             WHERE user_id = ?2 AND revoked_at IS NULL",
            params![now, uid],
        )?;
        if updated > 0 {
            tx.execute(
                "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
                 VALUES (?1, 'revoke_all_mcp_tokens', ?2, ?3)",
                params![
                    uid,
                    serde_json::json!({ "revoked_count": updated }).to_string(),
                    now
                ],
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn authenticate_mcp_token(
        &self,
        raw_token: &str,
    ) -> LumiResult<Option<(UserSummary, McpAccessScope, String)>> {
        let trimmed = raw_token.trim();
        let Some(suffix) = trimmed.strip_prefix(MCP_TOKEN_PREFIX) else {
            return Ok(None);
        };
        if suffix.len() != MCP_TOKEN_HEX_LEN
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Ok(None);
        }
        let token_hash = sha256_hex(trimmed);
        let now = now_ms();
        let conn = self.conn.lock();
        type AuthRow = (
            String,
            String,
            String,
            i64,
            String,
            String,
            i64,
            Option<i64>,
            Option<i64>,
        );
        let row: Option<AuthRow> = conn
            .query_row(
                "SELECT u.id, u.username, u.role, u.created_at,
                        t.id, t.scope, t.expires_at, t.revoked_at, t.last_used_at
                 FROM mcp_access_tokens t
                 JOIN users u ON u.id = t.user_id
                 WHERE t.token_sha256 = ?1",
                [&token_hash],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            user_id,
            username,
            role_str,
            created_at,
            token_id,
            scope_str,
            expires_at,
            revoked_at,
            last_used_at,
        )) = row
        else {
            return Ok(None);
        };

        if revoked_at.is_some() || expires_at <= now {
            return Ok(None);
        }
        let Some(scope) = McpAccessScope::parse(&scope_str) else {
            return Ok(None);
        };

        let should_update_last_used = match last_used_at {
            None => true,
            Some(prev) => now.saturating_sub(prev) >= MCP_LAST_USED_THROTTLE_MS,
        };
        if should_update_last_used {
            let cutoff = now.saturating_sub(MCP_LAST_USED_THROTTLE_MS);
            let _ = conn.execute(
                "UPDATE mcp_access_tokens
                 SET last_used_at = ?1
                 WHERE id = ?2 AND (last_used_at IS NULL OR last_used_at <= ?3)",
                params![now, token_id, cutoff],
            );
        }

        Ok(Some((
            UserSummary {
                id: user_id,
                username,
                role: UserRole::parse(&role_str),
                created_at,
            },
            scope,
            token_id,
        )))
    }

    pub fn list_plugin_trust_roots(&self) -> LumiResult<Vec<PluginTrustRoot>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT key_id, label, pubkey_hex, fingerprint_sha256, added_at, revoked_at
             FROM server_plugin_trust_roots
             ORDER BY added_at ASC, key_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PluginTrustRoot {
                key_id: r.get(0)?,
                label: r.get(1)?,
                pubkey_hex: r.get(2)?,
                fingerprint_sha256: r.get(3)?,
                added_at: r.get(4)?,
                revoked_at: r.get(5)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn add_plugin_trust_root(
        &self,
        req: &AddPluginTrustRootRequest,
    ) -> LumiResult<PluginTrustRoot> {
        let (key_id, label, pubkey_hex, fingerprint_sha256) =
            validate_and_canonicalize_trust_root(req)?;
        let now = now_ms();
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let conflict: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT key_id, revoked_at
                 FROM server_plugin_trust_roots
                 WHERE key_id = ?1 OR fingerprint_sha256 = ?2 OR pubkey_hex = ?3
                 LIMIT 1",
                params![key_id, fingerprint_sha256, pubkey_hex],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((existing_key_id, revoked_at)) = conflict {
            let reason = if revoked_at.is_some() {
                format!(
                    "Plugin trust root '{existing_key_id}' or its public key fingerprint was permanently revoked"
                )
            } else {
                format!(
                    "Plugin trust root '{existing_key_id}' or its public key fingerprint already exists"
                )
            };
            return Err(LumiError::new(ErrorCode::Conflict, reason));
        }

        tx.execute(
            "INSERT INTO server_plugin_trust_roots
                (key_id, label, pubkey_hex, fingerprint_sha256, added_at, revoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            params![key_id, label, pubkey_hex, fingerprint_sha256, now],
        )?;
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (NULL, 'add_plugin_trust_root', ?1, ?2)",
            params![
                serde_json::json!({
                    "key_id": key_id,
                    "fingerprint_sha256": fingerprint_sha256,
                })
                .to_string(),
                now
            ],
        )?;
        tx.commit()?;

        Ok(PluginTrustRoot {
            key_id,
            label,
            pubkey_hex,
            fingerprint_sha256,
            added_at: now,
            revoked_at: None,
        })
    }

    pub fn revoke_plugin_trust_root(&self, key_id: &str) -> LumiResult<PluginTrustRoot> {
        let kid = key_id.trim();
        if kid.is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "Trust root key_id is required",
            ));
        }
        let now = now_ms();
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE server_plugin_trust_roots
             SET revoked_at = COALESCE(revoked_at, ?2)
             WHERE key_id = ?1",
            params![kid, now],
        )?;
        if updated == 0 {
            return Err(LumiError::new(
                ErrorCode::NotFound,
                format!("Plugin trust root '{kid}' not found"),
            ));
        }
        let root = tx.query_row(
            "SELECT key_id, label, pubkey_hex, fingerprint_sha256, added_at, revoked_at
             FROM server_plugin_trust_roots
             WHERE key_id = ?1",
            [kid],
            |r| {
                Ok(PluginTrustRoot {
                    key_id: r.get(0)?,
                    label: r.get(1)?,
                    pubkey_hex: r.get(2)?,
                    fingerprint_sha256: r.get(3)?,
                    added_at: r.get(4)?,
                    revoked_at: r.get(5)?,
                })
            },
        )?;
        tx.execute(
            "INSERT INTO audit_log (actor_user_id, action, detail_json, created_at)
             VALUES (NULL, 'revoke_plugin_trust_root', ?1, ?2)",
            params![
                serde_json::json!({
                    "key_id": root.key_id,
                    "fingerprint_sha256": root.fingerprint_sha256,
                    "revoked_at": root.revoked_at,
                })
                .to_string(),
                now
            ],
        )?;
        tx.commit()?;
        Ok(root)
    }

    fn read_allow_public_registration(&self, conn: &Connection) -> LumiResult<bool> {
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM instance_settings WHERE key = 'allow_public_registration'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(matches!(raw.as_deref(), Some("true")))
    }
}

fn validate_credentials(username: &str, password: &str) -> LumiResult<()> {
    let uname = username.trim();
    if uname.len() < 3 || uname.len() > 32 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Username must be between 3 and 32 characters",
        ));
    }
    if !uname
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Username may only contain ASCII letters, digits, underscores, and hyphens",
        ));
    }
    if password.chars().count() < 8 {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Password must be at least 8 characters",
        ));
    }
    Ok(())
}

fn precomputed_dummy_password_hash() -> LumiResult<String> {
    static DUMMY_HASH: OnceLock<String> = OnceLock::new();
    if let Some(existing) = DUMMY_HASH.get() {
        return Ok(existing.clone());
    }
    let computed = hash_password(&generate_secret_token("lumi_dummy"))?;
    let _ = DUMMY_HASH.set(computed.clone());
    Ok(computed)
}

fn hash_password(password: &str) -> LumiResult<String> {
    let salt = SaltString::generate(&mut ArgonOsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|err| LumiError::new(ErrorCode::Internal, format!("Password hash error: {err}")))
}

fn verify_password(password: &str, stored_hash: &str) -> LumiResult<()> {
    let parsed = PasswordHash::new(stored_hash).map_err(|_| {
        LumiError::new(
            ErrorCode::InvalidCredentials,
            "Invalid username or password",
        )
    })?;
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .map_err(|_| {
            LumiError::new(
                ErrorCode::InvalidCredentials,
                "Invalid username or password",
            )
        })
}

fn generate_secret_token(prefix: &str) -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("{prefix}_{}", hex::encode(bytes))
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// Validates an `AddPluginTrustRootRequest` and returns canonical
/// `(key_id, label, pubkey_hex_lowercase, fingerprint_sha256_of_canonical_bytes)`.
pub(crate) fn validate_and_canonicalize_trust_root(
    req: &AddPluginTrustRootRequest,
) -> LumiResult<(String, String, String, String)> {
    let key_id = req.key_id.trim();
    let key_bytes = key_id.as_bytes();
    if key_bytes.is_empty()
        || key_bytes.len() > 64
        || !key_bytes[0].is_ascii_alphanumeric()
        || !key_bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b':' | b'-'))
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Trust root key_id must be 1 to 64 ASCII characters starting with alphanumeric ([A-Za-z0-9_.:-])",
        ));
    }

    let label = req.label.trim();
    let label_chars = label.chars().count();
    if label_chars == 0 || label_chars > 128 || label.chars().any(char::is_control) {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Trust root label must be 1 to 128 printable characters",
        ));
    }

    let raw_hex = req.pubkey_hex.trim();
    if raw_hex.len() != 64 || !raw_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Ed25519 pubkey_hex must be exactly 64 hexadecimal characters",
        ));
    }
    let mut raw_bytes = [0u8; 32];
    hex::decode_to_slice(raw_hex, &mut raw_bytes).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid hexadecimal encoding in Ed25519 pubkey_hex",
        )
    })?;
    let vk = VerifyingKey::from_bytes(&raw_bytes).map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Invalid Ed25519 verifying key bytes",
        )
    })?;
    if vk.is_weak() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Weak (small-order) Ed25519 verifying key is rejected",
        ));
    }
    let canonical_bytes = vk.to_bytes();
    if canonical_bytes != raw_bytes {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Non-canonical Ed25519 verifying key encoding is rejected",
        ));
    }
    let canonical_pubkey_hex = hex::encode(canonical_bytes);
    let fingerprint_sha256 = hex::encode(Sha256::digest(canonical_bytes));
    Ok((
        key_id.to_string(),
        label.to_string(),
        canonical_pubkey_hex,
        fingerprint_sha256,
    ))
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn setup_once_invite_once_and_registration_policy() {
        let dir = tempdir().unwrap();
        let store = ControlStore::open(dir.path().join("control.sqlite")).unwrap();

        let status0 = store.bootstrap_status(None).unwrap();
        assert!(status0.needs_setup);
        assert!(!status0.allow_public_registration);

        let admin = store
            .setup_initial_admin(&SetupRequest {
                username: "zephyr".into(),
                password: "correct-horse-battery".into(),
            })
            .unwrap();
        assert_eq!(admin.user.role, UserRole::Admin);

        let dup_setup = store.setup_initial_admin(&SetupRequest {
            username: "attacker".into(),
            password: "correct-horse-battery".into(),
        });
        assert_eq!(
            dup_setup.unwrap_err().code(),
            ErrorCode::SetupAlreadyCompleted
        );

        let pub_reg_blocked = store.register_public(&SetupRequest {
            username: "guest1".into(),
            password: "guest-password-123".into(),
        });
        assert_eq!(
            pub_reg_blocked.unwrap_err().code(),
            ErrorCode::RegistrationDisabled
        );

        let invite = store
            .create_invite(
                &admin.user.id,
                &CreateInviteRequest {
                    note: Some("Family iPad".into()),
                    expires_in_hours: Some(24),
                },
            )
            .unwrap();

        let member = store
            .activate_invite(&ActivateInviteRequest {
                invite_code: invite.invite_code.clone(),
                username: "alice".into(),
                password: "alice-secure-pass".into(),
            })
            .unwrap();
        assert_eq!(member.user.role, UserRole::Member);

        let reuse = store.activate_invite(&ActivateInviteRequest {
            invite_code: invite.invite_code,
            username: "bob".into(),
            password: "bob-secure-pass".into(),
        });
        assert_eq!(reuse.unwrap_err().code(), ErrorCode::InvalidInvite);

        let authed = store
            .authenticate_session(&member.session_token)
            .unwrap()
            .unwrap();
        assert_eq!(authed.username, "alice");
    }

    #[test]
    fn concurrent_activate_invite_allows_only_single_winner() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let dir = tempdir().unwrap();
        let store = Arc::new(ControlStore::open(dir.path().join("control.sqlite")).unwrap());
        let admin = store
            .setup_initial_admin(&SetupRequest {
                username: "admin".into(),
                password: "admin-secure-password".into(),
            })
            .unwrap();
        let invite = store
            .create_invite(
                &admin.user.id,
                &CreateInviteRequest {
                    note: Some("Race test".into()),
                    expires_in_hours: Some(24),
                },
            )
            .unwrap();

        const WORKERS: usize = 6;
        let barrier = Arc::new(Barrier::new(WORKERS));
        let mut handles = Vec::with_capacity(WORKERS);
        for idx in 0..WORKERS {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let code = invite.invite_code.clone();
            handles.push(thread::spawn(move || {
                barrier.wait();
                store.activate_invite(&ActivateInviteRequest {
                    invite_code: code,
                    username: format!("racer_{idx}"),
                    password: format!("secure-pass-{idx}-xyz"),
                })
            }));
        }

        let mut successes = 0usize;
        let mut invalid_invites = 0usize;
        for handle in handles {
            match handle.join().unwrap() {
                Ok(_) => successes += 1,
                Err(err) => {
                    assert_eq!(err.code(), ErrorCode::InvalidInvite);
                    invalid_invites += 1;
                }
            }
        }
        assert_eq!(
            successes, 1,
            "exactly one concurrent invite redemption must win"
        );
        assert_eq!(invalid_invites, WORKERS - 1);
        assert_eq!(store.list_users().unwrap().len(), 2);
    }

    #[test]
    fn setup_fast_reject_login_dummy_hash_and_set_user_role() {
        let dir = tempdir().unwrap();
        let store = ControlStore::open(dir.path().join("control.sqlite")).unwrap();

        // Pre-computed dummy hash must be a valid Argon2id PHC string.
        assert!(store.dummy_password_hash.starts_with("$argon2id$"));
        assert!(PasswordHash::new(&store.dummy_password_hash).is_ok());

        let admin = store
            .setup_initial_admin(&SetupRequest {
                username: "root_admin".into(),
                password: "root-admin-password-1".into(),
            })
            .unwrap();

        // Post-setup fast-reject runs before Argon2id hashing and still returns SetupAlreadyCompleted.
        let fast_start = std::time::Instant::now();
        for _ in 0..5 {
            let err = store
                .setup_initial_admin(&SetupRequest {
                    username: "late_user".into(),
                    password: "late-user-password-1".into(),
                })
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::SetupAlreadyCompleted);
        }
        assert!(
            fast_start.elapsed() < std::time::Duration::from_secs(2),
            "post-setup fast-reject should avoid repeated Argon2id hashing"
        );

        // Unknown username must execute dummy Argon2id verify path and return InvalidCredentials.
        let unknown_err = store
            .login(&LoginRequest {
                username: "does_not_exist".into(),
                password: "wrong-password-123".into(),
            })
            .unwrap_err();
        assert_eq!(unknown_err.code(), ErrorCode::InvalidCredentials);

        let wrong_pw_err = store
            .login(&LoginRequest {
                username: "root_admin".into(),
                password: "wrong-password-123".into(),
            })
            .unwrap_err();
        assert_eq!(wrong_pw_err.code(), ErrorCode::InvalidCredentials);

        // Promote/demote via set_user_role updates users.role and appends audit_log.
        let demoted = store
            .set_user_role(Some(&admin.user.id), &admin.user.id, UserRole::Member)
            .unwrap();
        assert_eq!(demoted.role, UserRole::Member);
        let authed = store
            .authenticate_session(&admin.session_token)
            .unwrap()
            .unwrap();
        assert_eq!(authed.role, UserRole::Member);

        let audit_count: i64 = {
            let conn = store.conn.lock();
            conn.query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'set_user_role'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(audit_count, 1);

        let missing = store
            .set_user_role(None, "missing-user-id", UserRole::Admin)
            .unwrap_err();
        assert_eq!(missing.code(), ErrorCode::NotFound);
    }
}
