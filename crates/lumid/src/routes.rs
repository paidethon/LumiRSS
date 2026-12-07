use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use rust_embed::RustEmbed;
use serde::Deserialize;

use lumi_core::{
    models::{
        ActivateInviteRequest, CommitBatchRequest, CreateInviteRequest, EventActor, LoginRequest,
        SetupRequest, SyncPushRequest, UpdateRegistrationPolicyRequest, UserRole, UserSummary,
        APP_VERSION,
    },
    ErrorCode, LumiError, LumiResult,
};

use crate::tenant::AppState;

const SESSION_COOKIE_NAME: &str = "lumi_session";

#[derive(RustEmbed)]
#[folder = "../../apps/web/dist"]
struct EmbeddedWebAssets;

pub struct HttpError(pub LumiError);

impl From<LumiError> for HttpError {
    fn from(value: LumiError) -> Self {
        Self(value)
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let status = match self.0.code() {
            ErrorCode::Unauthorized | ErrorCode::InvalidCredentials => StatusCode::UNAUTHORIZED,
            ErrorCode::Forbidden | ErrorCode::RegistrationDisabled | ErrorCode::SsrfBlocked => {
                StatusCode::FORBIDDEN
            }
            ErrorCode::NotFound => StatusCode::NOT_FOUND,
            ErrorCode::Conflict | ErrorCode::SetupAlreadyCompleted | ErrorCode::SetupRequired => {
                StatusCode::CONFLICT
            }
            ErrorCode::ValidationFailed | ErrorCode::InvalidInvite => StatusCode::BAD_REQUEST,
            ErrorCode::SchemaMismatch | ErrorCode::StorageError | ErrorCode::Internal => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (status, Json(self.0.to_payload())).into_response()
    }
}

type ApiResult<T> = Result<T, HttpError>;

pub fn build_router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/health", get(health_handler))
        .route("/bootstrap", get(bootstrap_handler))
        .route("/auth/setup", post(setup_handler))
        .route("/auth/login", post(login_handler))
        .route("/auth/logout", post(logout_handler))
        .route("/auth/activate", post(activate_handler))
        .route("/auth/register", post(register_handler))
        .route("/auth/me", get(me_handler))
        .route("/admin/users", get(admin_list_users_handler))
        .route(
            "/admin/invites",
            get(admin_list_invites_handler).post(admin_create_invite_handler),
        )
        .route(
            "/admin/registration-policy",
            put(admin_update_registration_policy_handler),
        )
        .route("/workspace", get(workspace_snapshot_handler))
        .route("/events/commit", post(commit_events_handler))
        .route("/sync/pull", get(sync_pull_handler))
        .route("/sync/push", post(sync_push_handler))
        .route("/search", get(search_handler))
        .route(
            "/maintenance/rebuild-projections",
            post(rebuild_projections_handler),
        );

    Router::new()
        .nest("/api/v1", api)
        .fallback(static_asset_fallback)
        .with_state(state)
}

async fn health_handler() -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "service": "lumid",
        "version": APP_VERSION,
    }))
}

async fn bootstrap_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let token = extract_token(&headers).map(|(tok, _)| tok);
    let status = state.control.bootstrap_status(token.as_deref())?;
    Ok(Json(status))
}

async fn setup_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let auth = state.control.setup_initial_admin(&req)?;
    // Eagerly initialize the administrator's isolated reading DB
    let _ = state.user_store(&auth.user.id)?;
    Ok(with_session_cookie(auth))
}

async fn login_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let auth = state.control.login(&req)?;
    let _ = state.user_store(&auth.user.id)?;
    Ok(with_session_cookie(auth))
}

async fn logout_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if let Some((tok, is_bearer)) = extract_token(&headers) {
        verify_csrf_origin(&Method::POST, &headers, is_bearer)?;
        state.control.logout(&tok)?;
    }
    let clear_cookie = format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = header::HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn activate_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ActivateInviteRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let auth = state.control.activate_invite(&req)?;
    let _ = state.user_store(&auth.user.id)?;
    Ok(with_session_cookie(auth))
}

async fn register_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let auth = state.control.register_public(&req)?;
    let _ = state.user_store(&auth.user.id)?;
    Ok(with_session_cookie(auth))
}

async fn me_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user(&state, &Method::GET, &headers)?;
    Ok(Json(user))
}

async fn admin_list_users_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let _ = require_admin(&state, &Method::GET, &headers)?;
    Ok(Json(state.control.list_users()?))
}

async fn admin_list_invites_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let _ = require_admin(&state, &Method::GET, &headers)?;
    Ok(Json(state.control.list_invites()?))
}

async fn admin_create_invite_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateInviteRequest>,
) -> ApiResult<impl IntoResponse> {
    let admin = require_admin(&state, &Method::POST, &headers)?;
    let created = state.control.create_invite(&admin.id, &req)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn admin_update_registration_policy_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpdateRegistrationPolicyRequest>,
) -> ApiResult<impl IntoResponse> {
    let admin = require_admin(&state, &Method::PUT, &headers)?;
    let updated = state
        .control
        .set_allow_public_registration(&admin.id, req.allow_public_registration)?;
    Ok(Json(serde_json::json!({
        "allow_public_registration": updated
    })))
}

async fn workspace_snapshot_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user(&state, &Method::GET, &headers)?;
    let store = state.user_store(&user.id)?;
    Ok(Json(store.snapshot()?))
}

async fn commit_events_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CommitBatchRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user(&state, &Method::POST, &headers)?;
    let store = state.user_store(&user.id)?;
    let result = store.commit_events(EventActor::User, &req.commands)?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
struct SyncPullQuery {
    after_seq: Option<i64>,
    limit: Option<usize>,
}

async fn sync_pull_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<SyncPullQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user(&state, &Method::GET, &headers)?;
    let store = state.user_store(&user.id)?;
    let resp = store.pull_events(q.after_seq.unwrap_or(0), q.limit.unwrap_or(200))?;
    Ok(Json(resp))
}

async fn sync_push_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SyncPushRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user(&state, &Method::POST, &headers)?;
    let store = state.user_store(&user.id)?;
    let resp = store.apply_remote_events(&req.events)?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: Option<String>,
    limit: Option<usize>,
}

async fn search_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user(&state, &Method::GET, &headers)?;
    let store = state.user_store(&user.id)?;
    let hits = store.search(q.q.as_deref().unwrap_or(""), q.limit.unwrap_or(30))?;
    Ok(Json(hits))
}

async fn rebuild_projections_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user(&state, &Method::POST, &headers)?;
    let store = state.user_store(&user.id)?;
    let report = store.rebuild_projections()?;
    Ok(Json(report))
}

async fn static_asset_fallback(uri: Uri) -> Response {
    let rel_path = uri.path().trim_start_matches('/');
    if rel_path.starts_with("api/") {
        return HttpError(LumiError::new(
            ErrorCode::NotFound,
            "API endpoint not found",
        ))
        .into_response();
    }

    let candidate = if rel_path.is_empty() {
        "index.html"
    } else {
        rel_path
    };

    if let Some(asset) = EmbeddedWebAssets::get(candidate) {
        let mime = mime_guess::from_path(candidate).first_or_octet_stream();
        let cache_ctl = if candidate.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime.as_ref())
            .header(header::CACHE_CONTROL, cache_ctl)
            .body(Body::from(asset.data.into_owned()))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    if let Some(index) = EmbeddedWebAssets::get("index.html") {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::from(index.data.into_owned()))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    Html("<!doctype html><html><body><h1>LumiRSS lumid</h1><p>Web assets not embedded yet; run pnpm build:web before cargo build.</p></body></html>").into_response()
}

fn require_user(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
) -> LumiResult<(UserSummary, bool)> {
    let (tok, is_bearer) = extract_token(headers).ok_or_else(|| {
        LumiError::new(ErrorCode::Unauthorized, "Authentication session required")
    })?;
    verify_csrf_origin(method, headers, is_bearer)?;
    let user = state
        .control
        .authenticate_session(&tok)?
        .ok_or_else(|| LumiError::new(ErrorCode::Unauthorized, "Session invalid or expired"))?;
    Ok((user, is_bearer))
}

fn require_admin(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
) -> LumiResult<UserSummary> {
    let (user, _) = require_user(state, method, headers)?;
    if user.role != UserRole::Admin {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Administrator privileges required",
        ));
    }
    Ok(user)
}

fn extract_token(headers: &HeaderMap) -> Option<(String, bool)> {
    if let Some(auth_val) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(tok) = auth_val.strip_prefix("Bearer ") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), true));
            }
        }
    }

    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                if k.trim() == SESSION_COOKIE_NAME && !v.trim().is_empty() {
                    return Some((v.trim().to_string(), false));
                }
            }
        }
    }
    None
}

fn verify_csrf_origin(method: &Method, headers: &HeaderMap, is_bearer: bool) -> LumiResult<()> {
    if is_bearer || matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    let Some(origin_raw) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return Ok(());
    };
    let Some(host_raw) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Cross-origin cookie mutation rejected (missing Host)",
        ));
    };

    let origin_host = origin_raw
        .strip_prefix("https://")
        .or_else(|| origin_raw.strip_prefix("http://"))
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("");

    if !origin_host.eq_ignore_ascii_case(host_raw.trim()) {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Cross-origin cookie mutation rejected",
        ));
    }
    Ok(())
}

fn with_session_cookie(auth: lumi_core::models::AuthSuccessResponse) -> Response {
    let cookie = format!(
        "{SESSION_COOKIE_NAME}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000",
        auth.session_token
    );
    let mut resp = Json(auth).into_response();
    if let Ok(val) = header::HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}
