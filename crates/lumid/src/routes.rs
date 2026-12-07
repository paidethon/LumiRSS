use std::sync::Arc;

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use rust_embed::RustEmbed;
use serde::Deserialize;
use tower_http::set_header::SetResponseHeaderLayer;

use lumi_core::{
    capture::list_site_catalog,
    discovery::DiscoveryOptions,
    models::{
        ActivateInviteRequest, ApplyFilterRulesRequest, CommitBatchRequest, CreateInviteRequest,
        DocumentStreamQuery, EventActor, ExtractDocumentRequest, LoginRequest, OpmlImportRequest,
        PreviewCaptureRequest, RefreshSourcesRequest, SetupRequest, SiteDiscoverRequest,
        StreamCursor, StreamFilterKind, StreamSortMode, SubscribeCaptureRequest,
        SubscribeSourceRequest, SyncPushRequest, UpdateRegistrationPolicyRequest, UserRole,
        UserSummary, ViewMode, APP_VERSION, PROTOCOL_VERSION,
    },
    net::AllowlistPolicy,
    ErrorCode, LumiError, LumiResult,
};

use crate::tenant::AppState;

const SESSION_COOKIE_NAME: &str = "lumi_session";
const LARGE_PAYLOAD_BODY_LIMIT: usize = 8 * 1024 * 1024;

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
            ErrorCode::ParseFailed => StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::UpgradeRequired => StatusCode::UPGRADE_REQUIRED,
            ErrorCode::FetchFailed => StatusCode::BAD_GATEWAY,
            ErrorCode::SchemaMismatch | ErrorCode::StorageError | ErrorCode::Internal => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let mut payload = self.0.to_payload();
        if payload.code == ErrorCode::SsrfBlocked {
            tracing::warn!(detail = %payload.message, "SSRF guard blocked outbound target");
            payload.message = "Target URL is blocked by SSRF security policy".to_string();
        }
        (status, Json(payload)).into_response()
    }
}

type ApiResult<T> = Result<T, HttpError>;

pub fn build_router(state: Arc<AppState>) -> Router {
    let large_routes = Router::new()
        .route("/sync/push", post(sync_push_handler))
        .route("/opml/import", post(opml_import_handler))
        .layer(DefaultBodyLimit::max(LARGE_PAYLOAD_BODY_LIMIT));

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
        .route("/sources/subscribe", post(subscribe_source_handler))
        .route("/sources/discover", post(discover_site_handler))
        .route("/sources/preview-capture", post(preview_capture_handler))
        .route(
            "/sources/subscribe-capture",
            post(subscribe_capture_handler),
        )
        .route("/sources/catalog", get(list_site_catalog_handler))
        .route("/sources/refresh", post(refresh_sources_handler))
        .route(
            "/documents/stream",
            get(query_document_stream_get_handler).post(query_document_stream_post_handler),
        )
        .route("/documents/detail", get(get_document_detail_handler))
        .route("/documents/extract", post(extract_document_handler))
        .route("/rules", get(list_filter_rules_handler))
        .route("/rules/apply", post(apply_filter_rules_handler))
        .route("/opml/export", get(opml_export_handler))
        .route("/sync/pull", get(sync_pull_handler))
        .route("/search", get(search_handler))
        .route(
            "/maintenance/rebuild-projections",
            post(rebuild_projections_handler),
        )
        .merge(large_routes);

    Router::new()
        .nest("/api/v1", api)
        .fallback(static_asset_fallback)
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; media-src 'self' https: http: blob:; connect-src 'self' https: http:; font-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
            ),
        ))
        .with_state(state)
}

async fn run_blocking<T, F>(f: F) -> LumiResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> LumiResult<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, format!("Blocking task error: {e}")))?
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
    let status = run_blocking(move || state.control.bootstrap_status(token.as_deref())).await?;
    Ok(Json(status))
}

async fn setup_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let auth = run_blocking(move || {
        let created = state.control.setup_initial_admin(&req)?;
        let _ = state.user_store(&created.user.id)?;
        Ok(created)
    })
    .await?;
    Ok(with_session_cookie(auth))
}

async fn login_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let auth = run_blocking(move || {
        let authed = state.control.login(&req)?;
        let _ = state.user_store(&authed.user.id)?;
        Ok(authed)
    })
    .await?;
    Ok(with_session_cookie(auth))
}

async fn logout_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if let Some((tok, is_bearer)) = extract_token(&headers) {
        verify_csrf_origin(&Method::POST, &headers, is_bearer)?;
        run_blocking(move || state.control.logout(&tok)).await?;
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
    let auth = run_blocking(move || {
        let activated = state.control.activate_invite(&req)?;
        let _ = state.user_store(&activated.user.id)?;
        Ok(activated)
    })
    .await?;
    Ok(with_session_cookie(auth))
}

async fn register_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let auth = run_blocking(move || {
        let registered = state.control.register_public(&req)?;
        let _ = state.user_store(&registered.user.id)?;
        Ok(registered)
    })
    .await?;
    Ok(with_session_cookie(auth))
}

async fn me_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    Ok(Json(user))
}

async fn admin_list_users_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let _ = require_admin_async(&state, Method::GET, &headers).await?;
    let users = run_blocking(move || state.control.list_users()).await?;
    Ok(Json(users))
}

async fn admin_list_invites_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let _ = require_admin_async(&state, Method::GET, &headers).await?;
    let invites = run_blocking(move || state.control.list_invites()).await?;
    Ok(Json(invites))
}

async fn admin_create_invite_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateInviteRequest>,
) -> ApiResult<impl IntoResponse> {
    let admin = require_admin_async(&state, Method::POST, &headers).await?;
    let created = run_blocking(move || state.control.create_invite(&admin.id, &req)).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn admin_update_registration_policy_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpdateRegistrationPolicyRequest>,
) -> ApiResult<impl IntoResponse> {
    let admin = require_admin_async(&state, Method::PUT, &headers).await?;
    let updated = run_blocking(move || {
        state
            .control
            .set_allow_public_registration(&admin.id, req.allow_public_registration)
    })
    .await?;
    Ok(Json(serde_json::json!({
        "allow_public_registration": updated
    })))
}

async fn workspace_snapshot_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let snap = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.snapshot()
    })
    .await?;
    Ok(Json(snap))
}

async fn commit_events_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CommitBatchRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let result = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.commit_events(EventActor::User, &req.commands)
    })
    .await?;
    Ok(Json(result))
}

async fn subscribe_source_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SubscribeSourceRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let st_open = Arc::clone(&state);
    let uid = user.id.clone();
    let store = run_blocking(move || st_open.user_store(&uid)).await?;
    let resp = state
        .ingestor
        .subscribe_and_fetch_with_policy(&user.id, store, req, policy)
        .await?;
    Ok(Json(resp))
}

fn tenant_allowlist_policy(user: &UserSummary) -> AllowlistPolicy {
    if user.role == UserRole::Admin {
        AllowlistPolicy::PermitOperatorAllowlist
    } else {
        AllowlistPolicy::PublicOnly
    }
}

async fn discover_site_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SiteDiscoverRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let configured_rsshub = std::env::var("LUMID_RSSHUB_BASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let resp = state
        .ingestor
        .discover_site_with_policy(
            req,
            DiscoveryOptions {
                configured_rsshub_base_url: configured_rsshub,
                allow_client_rsshub_override: false,
            },
            policy,
        )
        .await?;
    Ok(Json(resp))
}

async fn preview_capture_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PreviewCaptureRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let resp = state.ingestor.preview_capture(req, policy).await?;
    Ok(Json(resp))
}

async fn subscribe_capture_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SubscribeCaptureRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let st_open = Arc::clone(&state);
    let uid = user.id.clone();
    let store = run_blocking(move || st_open.user_store(&uid)).await?;
    let resp = state
        .ingestor
        .subscribe_capture(&user.id, store, req, policy)
        .await?;
    Ok(Json(resp))
}

async fn list_site_catalog_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let _ = require_user_async(&state, Method::GET, &headers).await?;
    Ok(Json(list_site_catalog()))
}

#[derive(Debug, Default, Deserialize)]
struct StreamGetParams {
    source_id: Option<String>,
    subscription_id: Option<String>,
    folder: Option<String>,
    view_mode: Option<String>,
    filter: Option<String>,
    sort_mode: Option<String>,
    collapse_stories: Option<bool>,
    limit: Option<u32>,
    cursor_published_at: Option<i64>,
    cursor_document_id: Option<String>,
    cursor_offset: Option<u32>,
}

async fn query_document_stream_get_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(p): Query<StreamGetParams>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let filter = match p.filter.as_deref() {
        Some("unread") => StreamFilterKind::Unread,
        Some("starred") => StreamFilterKind::Starred,
        Some("read_later" | "later") => StreamFilterKind::ReadLater,
        Some("library") => StreamFilterKind::Library,
        _ => StreamFilterKind::All,
    };
    let sort_mode = match p.sort_mode.as_deref() {
        Some("anti_bubble") => StreamSortMode::AntiBubble,
        _ => StreamSortMode::Chronological,
    };
    let cursor = match (p.cursor_published_at, p.cursor_document_id) {
        (Some(published_at), Some(document_id)) if !document_id.is_empty() => Some(StreamCursor {
            published_at,
            document_id,
            offset: p.cursor_offset,
        }),
        _ => None,
    };
    let query = DocumentStreamQuery {
        source_id: p.source_id,
        subscription_id: p.subscription_id,
        folder: p.folder,
        view_mode: p.view_mode.as_deref().map(ViewMode::parse),
        filter,
        sort_mode,
        collapse_stories: p.collapse_stories.unwrap_or(false),
        limit: p.limit,
        cursor,
    };
    let page = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.query_document_stream(&query)
    })
    .await?;
    Ok(Json(page))
}

async fn query_document_stream_post_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(query): Json<DocumentStreamQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let page = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.query_document_stream(&query)
    })
    .await?;
    Ok(Json(page))
}

#[derive(Debug, Deserialize)]
struct DocumentDetailQuery {
    id: String,
}

async fn get_document_detail_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<DocumentDetailQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let doc_id = q.id;
    let doc = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.get_document(&doc_id)
    })
    .await?
    .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Document not found"))?;
    Ok(Json(doc))
}

async fn list_filter_rules_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let rules = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.list_filter_rules()
    })
    .await?;
    Ok(Json(rules))
}

async fn apply_filter_rules_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<ApplyFilterRulesRequest>>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.apply_filter_rules(&req)
    })
    .await?;
    Ok(Json(resp))
}

async fn refresh_sources_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<RefreshSourcesRequest>>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let st_open = Arc::clone(&state);
    let uid = user.id.clone();
    let store = run_blocking(move || st_open.user_store(&uid)).await?;
    let resp = state
        .ingestor
        .refresh_sources_with_policy(&user.id, store, req, policy)
        .await?;
    Ok(Json(resp))
}

async fn extract_document_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ExtractDocumentRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let st_open = Arc::clone(&state);
    let uid = user.id;
    let store = run_blocking(move || st_open.user_store(&uid)).await?;
    let doc = state
        .ingestor
        .extract_document_full_text_with_policy(store, &req.document_id, policy)
        .await?;
    Ok(Json(doc))
}

async fn opml_import_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<OpmlImportRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let st_open = Arc::clone(&state);
    let uid = user.id.clone();
    let store = run_blocking(move || st_open.user_store(&uid)).await?;
    let resp = state
        .ingestor
        .import_opml_with_policy(&user.id, store, req, policy)
        .await?;
    Ok(Json(resp))
}

async fn opml_export_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let st_open = Arc::clone(&state);
    let uid = user.id.clone();
    let store = run_blocking(move || st_open.user_store(&uid)).await?;
    let title = format!("LumiRSS Subscriptions ({})", user.username);
    let resp = state.ingestor.export_opml(store, &title).await?;
    Ok(Json(resp))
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
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let after = q.after_seq.unwrap_or(0);
    let limit = q.limit.unwrap_or(200);
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.pull_events(after, limit)
    })
    .await?;
    Ok(Json(resp))
}

async fn sync_push_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SyncPushRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    if req.protocol_version < PROTOCOL_VERSION {
        return Err(LumiError::new(
            ErrorCode::UpgradeRequired,
            format!(
                "Client sync protocol v{} is older than required server protocol v{}",
                req.protocol_version, PROTOCOL_VERSION
            ),
        )
        .into());
    }
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.apply_remote_events_with_raw(&req.events, req.raw_commands.as_ref())
    })
    .await?;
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
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let query = q.q.unwrap_or_default();
    let limit = q.limit.unwrap_or(30);
    let hits = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.search(&query, limit)
    })
    .await?;
    Ok(Json(hits))
}

async fn rebuild_projections_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let report = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.rebuild_projections()
    })
    .await?;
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

async fn require_user_async(
    state: &Arc<AppState>,
    method: Method,
    headers: &HeaderMap,
) -> LumiResult<(UserSummary, bool)> {
    let (tok, is_bearer) = extract_token(headers).ok_or_else(|| {
        LumiError::new(ErrorCode::Unauthorized, "Authentication session required")
    })?;
    verify_csrf_origin(&method, headers, is_bearer)?;
    let st = Arc::clone(state);
    let user = run_blocking(move || {
        st.control
            .authenticate_session(&tok)?
            .ok_or_else(|| LumiError::new(ErrorCode::Unauthorized, "Session invalid or expired"))
    })
    .await?;
    Ok((user, is_bearer))
}

async fn require_admin_async(
    state: &Arc<AppState>,
    method: Method,
    headers: &HeaderMap,
) -> LumiResult<UserSummary> {
    let (user, _) = require_user_async(state, method, headers).await?;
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
