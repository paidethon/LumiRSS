use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use rust_embed::RustEmbed;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tower_http::set_header::SetResponseHeaderLayer;

use lumi_core::{
    capture::list_site_catalog,
    dictionary,
    discovery::DiscoveryOptions,
    e2ee::{can_allow_private_endpoint, SharedPasswordReuseChecker},
    library::import_library_file,
    mailbox,
    models::{
        ActivateInviteRequest, ApplyFilterRulesRequest, BlobUploadInitRequest, CommitBatchRequest,
        ConfigureE2eeRequest, ConfigureImapRequest, CreateInviteRequest, DocumentStreamQuery,
        EventActor, ExtractDocumentRequest, ImportDictionaryRequest, ImportLibraryFileRequest,
        LoginRequest, OpmlImportRequest, PreviewCaptureRequest, RefreshSourcesRequest,
        ReviewVocabCardRequest, RotateE2eePassphraseRequest, RuntimeHabitat, SetupRequest,
        SiteDiscoverRequest, StreamCursor, StreamFilterKind, StreamSortMode,
        SubscribeCaptureRequest, SubscribeSourceRequest, SyncPushRequest, TranslateBlocksRequest,
        UnlockE2eeRequest, UpdateRegistrationPolicyRequest, UpsertTranslationProviderRequest,
        UserRole, UserSummary, ViewMode, APP_VERSION, PROTOCOL_VERSION,
    },
    net::AllowlistPolicy,
    vocab, ErrorCode, LumiError, LumiResult,
};

use crate::tenant::AppState;

const SESSION_COOKIE_NAME: &str = "lumi_session";
const LARGE_PAYLOAD_BODY_LIMIT: usize = 8 * 1024 * 1024;
const BLOB_AND_BOOK_BODY_LIMIT: usize = 64 * 1024 * 1024;
const BLOB_STREAM_CHUNK_BYTES: usize = 64 * 1024;
const LEGACY_SW_CLEANUP_JS: &str = "\
self.addEventListener('install', () => { self.skipWaiting(); });
self.addEventListener('activate', (event) => {
  event.waitUntil((async () => {
    try {
      const keys = await caches.keys();
      await Promise.all(keys.map((k) => caches.delete(k)));
    } catch (_) {}
    await self.registration.unregister();
    const clients = await self.clients.matchAll({ type: 'window' });
    for (const client of clients) { client.navigate(client.url); }
  })());
});
";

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
            ErrorCode::NotFound | ErrorCode::BlobMissing => StatusCode::NOT_FOUND,
            ErrorCode::Conflict | ErrorCode::SetupAlreadyCompleted | ErrorCode::SetupRequired => {
                StatusCode::CONFLICT
            }
            ErrorCode::ValidationFailed | ErrorCode::InvalidInvite => StatusCode::BAD_REQUEST,
            ErrorCode::ParseFailed | ErrorCode::CryptoFailed => StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::QuotaExceeded => StatusCode::PAYLOAD_TOO_LARGE,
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

    let blob_and_book_routes = Router::new()
        .route(
            "/blobs/uploads/{upload_id}",
            put(blob_upload_chunk_handler).delete(blob_abort_upload_handler),
        )
        .route("/library/import", post(import_library_file_handler))
        .route("/dictionary/import", post(import_dictionary_handler))
        .layer(DefaultBodyLimit::max(BLOB_AND_BOOK_BODY_LIMIT));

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
        .route(
            "/documents/{id}/chapters/{chapter_index}",
            get(get_document_chapter_handler),
        )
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
        .route("/blobs/uploads", post(blob_init_upload_handler))
        .route(
            "/blobs/uploads/{upload_id}/complete",
            post(blob_complete_upload_handler),
        )
        .route("/blobs/{sha256}", get(blob_get_handler))
        .route(
            "/mailbox/imap",
            get(get_imap_config_handler).put(configure_imap_handler),
        )
        .route("/mailbox/imap/pull", post(pull_imap_handler))
        .route(
            "/translation/providers",
            get(list_translation_providers_handler).post(upsert_translation_provider_handler),
        )
        .route(
            "/translation/providers/{id}",
            delete(delete_translation_provider_handler),
        )
        .route("/translation/blocks", post(translate_blocks_handler))
        .route("/dictionary/lookup", get(lookup_dictionary_handler))
        .route("/vocab/cards", get(list_vocab_cards_handler))
        .route("/vocab/stats", get(vocab_stats_handler))
        .route("/vocab/review", post(review_vocab_card_handler))
        .route("/e2ee/status", get(e2ee_status_handler))
        .route("/e2ee/configure", post(e2ee_configure_handler))
        .route("/e2ee/unlock", post(e2ee_unlock_handler))
        .route(
            "/e2ee/rotate-passphrase",
            post(e2ee_rotate_passphrase_handler),
        )
        .route("/e2ee/sync", post(e2ee_sync_handler))
        .merge(large_routes)
        .merge(blob_and_book_routes);

    Router::new()
        .route("/sw.js", get(legacy_sw_cleanup_handler))
        .route("/service-worker.js", get(legacy_sw_cleanup_handler))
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

async fn legacy_sw_cleanup_handler() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )
        .header(
            header::CACHE_CONTROL,
            "no-store, no-cache, must-revalidate, max-age=0",
        )
        .header("Service-Worker-Allowed", "/")
        .body(Body::from(LEGACY_SW_CLEANUP_JS))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ==================== M3 Pillar 1: CAS Blobs, Bookshelf & Mailbox ====================

async fn blob_init_upload_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<BlobUploadInitRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let session = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        tenant.cas.init_upload(&tenant.store, &req)
    })
    .await?;
    Ok(Json(session))
}

async fn blob_upload_chunk_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(upload_id): Path<String>,
    chunk: Bytes,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::PUT, &headers).await?;
    let expected_offset = match headers.get("x-lumi-chunk-offset") {
        Some(raw_val) => {
            let text = raw_val.to_str().map_err(|_| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Invalid X-Lumi-Chunk-Offset header",
                )
            })?;
            let parsed = text.trim().parse::<u64>().map_err(|_| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "X-Lumi-Chunk-Offset must be a non-negative integer",
                )
            })?;
            Some(parsed)
        }
        None => None,
    };
    let session = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        tenant
            .cas
            .write_chunk(&tenant.store, &upload_id, expected_offset, &chunk)
    })
    .await?;
    Ok(Json(session))
}

async fn blob_complete_upload_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(upload_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let meta = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        tenant.cas.complete_upload(&tenant.store, &upload_id)
    })
    .await?;
    Ok(Json(meta))
}

async fn blob_abort_upload_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(upload_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::DELETE, &headers).await?;
    let aborted = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        tenant.cas.abort_upload(&tenant.store, &upload_id)
    })
    .await?;
    Ok(Json(serde_json::json!({ "aborted": aborted })))
}

fn parse_http_byte_range(raw: &str) -> LumiResult<(u64, Option<u64>)> {
    let rest = raw.trim().strip_prefix("bytes=").ok_or_else(|| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Range header must use bytes=start-[end] format",
        )
    })?;
    if rest.contains(',') {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Multi-part Range headers are not supported",
        ));
    }
    let (start_str, end_str) = rest.split_once('-').ok_or_else(|| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Malformed Range header: expected bytes=start-[end]",
        )
    })?;
    let start = start_str.trim().parse::<u64>().map_err(|_| {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Range start offset must be a non-negative integer",
        )
    })?;
    let end_trimmed = end_str.trim();
    let end = if end_trimmed.is_empty() {
        None
    } else {
        Some(end_trimmed.parse::<u64>().map_err(|_| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                "Range end offset must be a non-negative integer",
            )
        })?)
    };
    Ok((start, end))
}

async fn blob_get_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(sha256): Path<String>,
) -> ApiResult<Response> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let requested_range = match headers.get(header::RANGE) {
        Some(val) => {
            let raw = val.to_str().map_err(|_| {
                LumiError::new(ErrorCode::ValidationFailed, "Malformed Range header")
            })?;
            Some(parse_http_byte_range(raw)?)
        }
        None => None,
    };

    let stream_permit = Arc::clone(&state.blob_stream_semaphore)
        .acquire_owned()
        .await
        .map_err(|_| LumiError::new(ErrorCode::Internal, "Blob stream semaphore closed"))?;

    let opened = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        tenant
            .cas
            .authorize_and_open_range(&tenant.store, &sha256, requested_range)
    })
    .await?;

    let content_length = opened.content_length();
    let status = if opened.is_partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let disposition = format!("attachment; filename=\"{}.bin\"", opened.sha256);
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(
            header::CONTENT_SECURITY_POLICY,
            "sandbox; default-src 'none'",
        )
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_length.to_string());

    if opened.is_partial {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!(
                "bytes {}-{}/{}",
                opened.start, opened.end_inclusive, opened.total_bytes
            ),
        );
    }

    let async_file = tokio::fs::File::from_std(opened.file);
    let stream = futures_util::stream::unfold(
        (async_file, content_length, stream_permit),
        |(mut file, remaining, permit)| async move {
            if remaining == 0 {
                return None;
            }
            let to_read = usize::try_from(remaining.min(BLOB_STREAM_CHUNK_BYTES as u64))
                .unwrap_or(BLOB_STREAM_CHUNK_BYTES);
            let mut buf = vec![0u8; to_read];
            match file.read(&mut buf).await {
                Ok(0) => Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "CAS blob truncated during stream",
                    )),
                    (file, 0, permit),
                )),
                Ok(n) => {
                    buf.truncate(n);
                    Some((
                        Ok(Bytes::from(buf)),
                        (file, remaining.saturating_sub(n as u64), permit),
                    ))
                }
                Err(err) => Some((Err(err), (file, 0, permit))),
            }
        },
    );

    Ok(builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
}

async fn import_library_file_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ImportLibraryFileRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let _permit = state
        .heavy_parse_semaphore
        .acquire()
        .await
        .map_err(|_| LumiError::new(ErrorCode::Internal, "Heavy parse semaphore closed"))?;
    let st = Arc::clone(&state);
    let resp = run_blocking(move || {
        let tenant = st.tenant(&user.id)?;
        import_library_file(&tenant.store, &tenant.cas, &req)
    })
    .await?;
    Ok(Json(resp))
}

async fn get_document_chapter_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((doc_id, chapter_index)): Path<(String, u32)>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let chapter = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        store.get_document_chapter(&doc_id, chapter_index)
    })
    .await?
    .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Document chapter not found"))?;
    Ok(Json(chapter))
}

async fn get_imap_config_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let cfg = run_blocking(move || {
        let vault = state.user_vault(&user.id)?;
        mailbox::load_imap_config(&vault)
    })
    .await?
    .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "IMAP mailbox is not configured"))?;
    Ok(Json(cfg))
}

async fn configure_imap_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ConfigureImapRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::PUT, &headers).await?;
    let policy = tenant_allowlist_policy(&user);
    let cfg = run_blocking(move || {
        let vault = state.user_vault(&user.id)?;
        mailbox::save_imap_config(&vault, &state.ssrf_guard, policy, &req)
    })
    .await?;
    Ok(Json(cfg))
}

async fn pull_imap_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let st = Arc::clone(&state);
    let uid = user.id;
    let tenant = run_blocking(move || st.tenant(&uid)).await?;
    let resp = mailbox::pull_imap_newsletters(tenant.store, tenant.cas, tenant.vault).await?;
    Ok(Json(resp))
}

// ==================== M3 Pillar 2: Translation, Dictionary & FSRS-5 Vocab ====================

async fn list_translation_providers_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let providers = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        state
            .translator
            .list_providers(&tenant.store, &tenant.vault)
    })
    .await?;
    Ok(Json(providers))
}

async fn upsert_translation_provider_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpsertTranslationProviderRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let caller_allows_private = user.role == UserRole::Admin;
    let provider = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        state
            .translator
            .upsert_provider(&tenant.store, &tenant.vault, caller_allows_private, &req)
    })
    .await?;
    Ok(Json(provider))
}

async fn delete_translation_provider_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(provider_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::DELETE, &headers).await?;
    let deleted = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        state
            .translator
            .delete_provider(&tenant.store, &tenant.vault, &provider_id)
    })
    .await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn translate_blocks_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<TranslateBlocksRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let caller_allows_private = user.role == UserRole::Admin;
    let st = Arc::clone(&state);
    let uid = user.id;
    let tenant = run_blocking(move || st.tenant(&uid)).await?;
    let resp = state
        .translator
        .translate_blocks(tenant.store, tenant.vault, caller_allows_private, req)
        .await?;
    Ok(Json(resp))
}

async fn lookup_dictionary_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let query = q.q.unwrap_or_default();
    let limit = q.limit.unwrap_or(10);
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        dictionary::lookup_word(&store, &query, limit)
    })
    .await?;
    Ok(Json(resp))
}

async fn import_dictionary_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ImportDictionaryRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let _permit = state
        .heavy_parse_semaphore
        .acquire()
        .await
        .map_err(|_| LumiError::new(ErrorCode::Internal, "Heavy parse semaphore closed"))?;
    let st = Arc::clone(&state);
    let resp = run_blocking(move || {
        let store = st.user_store(&user.id)?;
        dictionary::import_dictionary_corpus(&store, &req)
    })
    .await?;
    Ok(Json(resp))
}

#[derive(Debug, Default, Deserialize)]
struct VocabCardsQuery {
    due_only: Option<bool>,
}

async fn list_vocab_cards_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<VocabCardsQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let due_cutoff = if q.due_only.unwrap_or(false) {
        Some(lumi_core::db::now_ms())
    } else {
        None
    };
    let cards = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        vocab::list_vocab_cards(&store, due_cutoff)
    })
    .await?;
    Ok(Json(cards))
}

async fn vocab_stats_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let stats = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        vocab::get_vocab_stats(&store, lumi_core::db::now_ms())
    })
    .await?;
    Ok(Json(stats))
}

async fn review_vocab_card_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ReviewVocabCardRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        vocab::commit_vocab_review(&store, &req)
    })
    .await?;
    Ok(Json(resp))
}

// ==================== M3 Pillar 3: Zero-Knowledge E2EE Sync ====================

async fn e2ee_status_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let status = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        state.e2ee.status(&tenant.store, &tenant.vault)
    })
    .await?;
    Ok(Json(status))
}

async fn reject_if_login_password_reused(
    state: &Arc<AppState>,
    user_id: &str,
    candidate_passphrase: &str,
) -> LumiResult<()> {
    if candidate_passphrase.is_empty() {
        return Ok(());
    }
    state.acquire_password_check_slot(user_id)?;
    let st = Arc::clone(state);
    let uid = user_id.to_string();
    let pass = candidate_passphrase.to_string();
    let reused = run_blocking(move || st.control.matches_user_password(&uid, &pass)).await?;
    if reused {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "E2EE passphrase must differ from your account login password",
        ));
    }
    Ok(())
}

async fn e2ee_configure_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ConfigureE2eeRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let allow_private = can_allow_private_endpoint(RuntimeHabitat::Server, user.role);
    if (req.backend == lumi_core::models::E2eeBackendKind::Memory || req.allow_private_endpoint)
        && !allow_private
    {
        return Err(HttpError(LumiError::new(
            ErrorCode::Forbidden,
            "Requested E2EE backend or private endpoint requires administrator privileges",
        )));
    }
    if let Some(ref pass) = req.passphrase {
        reject_if_login_password_reused(&state, &user.id, pass).await?;
    }
    let st = Arc::clone(&state);
    let uid = user.id;
    let tenant = run_blocking(move || st.tenant(&uid)).await?;
    let status = state
        .e2ee
        .configure(tenant.store, tenant.vault, req, allow_private, None)
        .await?;
    Ok(Json(status))
}

async fn e2ee_unlock_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UnlockE2eeRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let allow_private = can_allow_private_endpoint(RuntimeHabitat::Server, user.role);
    let st = Arc::clone(&state);
    let uid = user.id;
    let tenant = run_blocking(move || st.tenant(&uid)).await?;
    let status = state
        .e2ee
        .unlock_with_policy(tenant.store, tenant.vault, req, allow_private)
        .await?;
    Ok(Json(status))
}

async fn e2ee_rotate_passphrase_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RotateE2eePassphraseRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let allow_private = can_allow_private_endpoint(RuntimeHabitat::Server, user.role);
    let st_tenant = Arc::clone(&state);
    let uid = user.id;
    let uid_check = uid.clone();
    let st_check = Arc::clone(&state);
    let tenant = run_blocking(move || st_tenant.tenant(&uid)).await?;
    let post_auth_checker: SharedPasswordReuseChecker = Arc::new(move |candidate: &str| {
        if candidate.is_empty() {
            return Ok(false);
        }
        st_check.acquire_password_check_slot(&uid_check)?;
        st_check
            .control
            .matches_user_password(&uid_check, candidate)
    });
    let status = state
        .e2ee
        .rotate_passphrase_with_policy(
            tenant.store,
            tenant.vault,
            req,
            allow_private,
            Some(post_auth_checker),
        )
        .await?;
    Ok(Json(status))
}

async fn e2ee_sync_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let allow_private = can_allow_private_endpoint(RuntimeHabitat::Server, user.role);
    let st = Arc::clone(&state);
    let uid = user.id;
    let tenant = run_blocking(move || st.tenant(&uid)).await?;
    let report = state
        .e2ee
        .sync_now_with_policy(tenant.store, tenant.cas, tenant.vault, allow_private)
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
