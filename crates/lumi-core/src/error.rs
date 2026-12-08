use serde::{Deserialize, Serialize};
use thiserror::Error;
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unauthorized,
    Forbidden,
    SetupRequired,
    SetupAlreadyCompleted,
    InvalidCredentials,
    InvalidInvite,
    RegistrationDisabled,
    ValidationFailed,
    NotFound,
    BlobMissing,
    Conflict,
    SsrfBlocked,
    FetchFailed,
    ParseFailed,
    CryptoFailed,
    SpoilerFenceViolation,
    QuotaExceeded,
    RateLimited,
    UpgradeRequired,
    SchemaMismatch,
    StorageError,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ApiErrorPayload {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Error)]
pub enum LumiError {
    #[error("{message}")]
    Domain {
        code: ErrorCode,
        message: String,
        retryable: bool,
    },
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

pub const PUBLIC_SSRF_BLOCKED_MESSAGE: &str = "Target URL is blocked by SSRF security policy";

impl LumiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Domain {
            code,
            message: message.into(),
            retryable: false,
        }
    }

    pub fn retryable(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Domain {
            code,
            message: message.into(),
            retryable: true,
        }
    }

    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Domain { code, .. } => *code,
            Self::Sqlite(_) | Self::Io(_) => ErrorCode::StorageError,
            Self::Json(_) => ErrorCode::ValidationFailed,
        }
    }

    pub fn to_payload(&self) -> ApiErrorPayload {
        match self {
            Self::Domain {
                code,
                message,
                retryable,
            } => ApiErrorPayload {
                code: *code,
                message: if *code == ErrorCode::SsrfBlocked {
                    PUBLIC_SSRF_BLOCKED_MESSAGE.to_string()
                } else {
                    message.clone()
                },
                retryable: *retryable,
            },
            Self::Sqlite(_) | Self::Io(_) => ApiErrorPayload {
                code: ErrorCode::StorageError,
                message: "Persistent storage operation failed".to_string(),
                retryable: true,
            },
            Self::Json(err) => ApiErrorPayload {
                code: ErrorCode::ValidationFailed,
                message: format!("Invalid structured payload: {err}"),
                retryable: false,
            },
        }
    }
}

pub type LumiResult<T> = Result<T, LumiError>;
