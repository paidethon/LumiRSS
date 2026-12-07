use std::path::{Path, PathBuf};

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use parking_lot::Mutex;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::{ensure_schema_kind, now_ms, open_wal_connection};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    ActivateInviteRequest, AuthSuccessResponse, BootstrapStatus, CreateInviteRequest,
    InviteCreatedResponse, InviteSummary, LoginRequest, RuntimeHabitat, SetupRequest, UserRole,
    UserSummary, APP_VERSION, PROTOCOL_VERSION,
};

const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// Control-plane database (`control.sqlite`, `schema_kind = "control"`).
/// Owns accounts, Argon2id credentials, SHA-256 session & one-time invite hashes,
/// instance policies, and append-only audit logs. Never holds RSS or reading data.
pub struct ControlStore {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl ControlStore {
    pub fn open(path: impl AsRef<Path>) -> LumiResult<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let conn = open_wal_connection(&path_buf)?;
        ensure_schema_kind(&conn, "control")?;
        Self::migrate(&conn)?;
        Ok(Self {
            path: path_buf,
            conn: Mutex::new(conn),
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

        let (user, stored_hash) = {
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

            match row {
                Some((id, uname, phash, role_str, created_at)) => (
                    UserSummary {
                        id,
                        username: uname,
                        role: UserRole::parse(&role_str),
                        created_at,
                    },
                    phash,
                ),
                None => {
                    return Err(LumiError::new(
                        ErrorCode::InvalidCredentials,
                        "Invalid username or password",
                    ))
                }
            }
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
        let password_hash = hash_password(&req.password)?;
        let now = now_ms();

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

        let username = req.username.trim().to_string();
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
        tx.execute(
            "UPDATE invites SET used_by = ?1, used_at = ?2 WHERE id = ?3",
            params![user_id, now, invite_id],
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
        let password_hash = hash_password(&req.password)?;
        let now = now_ms();

        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !self.read_allow_public_registration(&tx)? {
            return Err(LumiError::new(
                ErrorCode::RegistrationDisabled,
                "Public registration is disabled on this instance",
            ));
        }

        let username = req.username.trim().to_string();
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

fn hash_password(password: &str) -> LumiResult<String> {
    let salt = SaltString::generate(&mut OsRng);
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
}
