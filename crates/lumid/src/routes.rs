use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, Request, State,
    },
    http::{header, request::Parts, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use rust_embed::RustEmbed;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::sync::OwnedSemaphorePermit;
use tower_http::set_header::SetResponseHeaderLayer;

use lumi_core::{
    agent::{FencedStoreView, ScopedFencedView},
    backup,
    capture::list_site_catalog,
    dictionary,
    discovery::DiscoveryOptions,
    e2ee::{can_allow_private_endpoint, SharedPasswordReuseChecker},
    library::import_library_file,
    mailbox, mcp,
    models::{
        ActivateInviteRequest, AddPluginTrustRootRequest, AgentAskRequest, AgentCardsRequest,
        AgentSummaryRequest, ApplyFilterRulesRequest, BlobUploadInitRequest, CommitBatchRequest,
        ConfigureE2eeRequest, ConfigureImapRequest, CreateInviteRequest, CreateMcpTokenRequest,
        DocumentStreamQuery, EvaluatePluginRequest, EventActor, ExtractDocumentRequest,
        ExtractKnowledgeRequest, FetchPluginRegistryRequest, GenerateDailyDigestRequest,
        GrantPluginCapabilitiesRequest, ImportDictionaryRequest, ImportLibraryFileRequest,
        InstallPluginFromRegistryRequest, InstallPluginPackageRequest, InstallPluginRequest,
        LoginRequest, MergeKnowledgeEntityRequest, OpmlImportRequest, PreviewCaptureRequest,
        PutPluginSecretRequest, ReadingContextRequest, RefreshSourcesRequest,
        ReviewVocabCardRequest, RotateE2eePassphraseRequest, RuntimeHabitat, SetupRequest,
        SiteDiscoverRequest, StreamCursor, StreamFilterKind, StreamSortMode,
        SubscribeCaptureRequest, SubscribeSourceRequest, SyncPushRequest, SynthesisExportRequest,
        TranslateBlocksRequest, UnlockE2eeRequest, UpdateFenceSettingsRequest,
        UpdateRegistrationPolicyRequest, UpsertAiEgressGrantRequest, UpsertAiProviderRequest,
        UpsertTranslationProviderRequest, UserRole, UserSummary, ViewMode, APP_VERSION,
        PROTOCOL_VERSION,
    },
    net::AllowlistPolicy,
    plugin, synthesis, vocab, ErrorCode, LumiError, LumiResult,
};

use crate::tenant::{backup_selfcheck_name, AppState};

const SESSION_COOKIE_NAME: &str = "lumi_session";
const LARGE_PAYLOAD_BODY_LIMIT: usize = 8 * 1024 * 1024;
const BLOB_AND_BOOK_BODY_LIMIT: usize = 64 * 1024 * 1024;
const BLOB_STREAM_CHUNK_BYTES: usize = 64 * 1024;
const BLOB_STREAM_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const MCP_HTTP_BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
const BLOB_STREAM_LEASE_TIMEOUT: Duration = Duration::from_secs(120);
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
            ErrorCode::ParseFailed | ErrorCode::CryptoFailed | ErrorCode::SpoilerFenceViolation => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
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

/// Infallible peer address extractor working both under live
/// `into_make_service_with_connect_info::<SocketAddr>()` and in `tower::ServiceExt::oneshot` tests
/// where `ConnectInfo` is absent.
struct MaybeConnectInfo(pub Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for MaybeConnectInfo {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let addr = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0);
        Ok(Self(addr))
    }
}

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
        .route(
            "/auth/mcp-tokens",
            get(list_mcp_tokens_handler).post(create_mcp_token_handler),
        )
        .route("/auth/mcp-tokens/{id}", delete(revoke_mcp_token_handler))
        .route(
            "/auth/mcp-tokens/revoke-all",
            post(revoke_all_mcp_tokens_handler),
        )
        .route("/mcp/skill", get(mcp_skill_handler))
        .route(
            "/mcp",
            post(mcp_http_handler).layer(DefaultBodyLimit::max(mcp::MAX_MCP_BODY_BYTES)),
        )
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
        .route(
            "/maintenance/backup-selfcheck",
            post(backup_selfcheck_handler),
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
        .route(
            "/agent/fence-settings",
            get(get_fence_settings_handler).put(update_fence_settings_handler),
        )
        .route("/agent/context", post(assemble_agent_context_handler))
        .route("/agent/summarize", post(agent_summarize_handler))
        .route("/agent/cards", post(agent_cards_handler))
        .route("/agent/ask", post(agent_ask_handler))
        .route("/agent/threads", get(list_agent_threads_handler))
        .route("/agent/threads/{id}", get(get_agent_thread_handler))
        .route(
            "/ai/providers",
            get(list_ai_providers_handler).post(upsert_ai_provider_handler),
        )
        .route("/ai/providers/{id}", delete(delete_ai_provider_handler))
        .route(
            "/ai/egress-grants",
            get(list_ai_egress_grants_handler).post(upsert_ai_egress_grant_handler),
        )
        .route(
            "/ai/egress-grants/{id}",
            delete(delete_ai_egress_grant_handler),
        )
        .route("/synthesis/graph", get(synthesis_graph_handler))
        .route("/synthesis/extract", post(synthesis_extract_handler))
        .route(
            "/synthesis/proposals/{id}/confirm",
            post(confirm_agent_proposal_handler),
        )
        .route(
            "/synthesis/proposals/{id}/discard",
            post(discard_agent_proposal_handler),
        )
        .route(
            "/synthesis/entities/merge",
            post(merge_knowledge_entity_handler),
        )
        .route("/synthesis/digests", get(list_daily_digests_handler))
        .route(
            "/synthesis/digests/generate",
            post(generate_daily_digest_handler),
        )
        .route("/synthesis/export", post(synthesis_export_handler))
        .route("/synthesis/export-zip", post(synthesis_export_zip_handler))
        .route(
            "/plugins",
            get(list_plugins_handler)
                .post(install_plugin_handler)
                .layer(DefaultBodyLimit::max(LARGE_PAYLOAD_BODY_LIMIT)),
        )
        .route(
            "/plugins/package",
            post(install_plugin_package_handler)
                // A static path takes precedence over /plugins/{id}. Preserve uninstall
                // for existing plugins named "package" (singular is a valid plugin ID).
                .delete(uninstall_plugin_named_package_handler)
                .layer(DefaultBodyLimit::max(LARGE_PAYLOAD_BODY_LIMIT)),
        )
        .route(
            "/plugins/trust-roots",
            get(list_plugin_trust_roots_handler).post(add_plugin_trust_root_handler),
        )
        .route(
            "/plugins/trust-roots/{key_id}",
            delete(revoke_plugin_trust_root_handler),
        )
        .route(
            "/plugins/registry/fetch",
            post(fetch_plugin_registry_handler),
        )
        .route(
            "/plugins/registry/install",
            post(install_plugin_from_registry_handler),
        )
        .route("/plugins/{id}/secrets", post(put_plugin_secret_handler))
        .route("/plugins/audit", get(list_plugin_audit_handler))
        .route("/plugins/{id}", delete(uninstall_plugin_handler))
        .route(
            "/plugins/{id}/grants",
            post(grant_plugin_capabilities_handler),
        )
        .route("/plugins/{id}/evaluate", post(evaluate_plugin_handler))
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
    MaybeConnectInfo(peer_addr): MaybeConnectInfo,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let client_key = state.extract_client_bucket_key(&headers, peer_addr);
    state.check_prelogin_rate_limit(&client_key, &req.username)?;
    let _argon2_permit = state.acquire_argon2_permit().await?;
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
    MaybeConnectInfo(peer_addr): MaybeConnectInfo,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let client_key = state.extract_client_bucket_key(&headers, peer_addr);
    state.check_prelogin_rate_limit(&client_key, &req.username)?;
    let _argon2_permit = state.acquire_argon2_permit().await?;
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
    MaybeConnectInfo(peer_addr): MaybeConnectInfo,
    headers: HeaderMap,
    Json(req): Json<ActivateInviteRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let client_key = state.extract_client_bucket_key(&headers, peer_addr);
    state.check_prelogin_rate_limit(&client_key, &req.username)?;
    let _argon2_permit = state.acquire_argon2_permit().await?;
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
    MaybeConnectInfo(peer_addr): MaybeConnectInfo,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> ApiResult<Response> {
    verify_csrf_origin(&Method::POST, &headers, false)?;
    let client_key = state.extract_client_bucket_key(&headers, peer_addr);
    state.check_prelogin_rate_limit(&client_key, &req.username)?;
    let _argon2_permit = state.acquire_argon2_permit().await?;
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

struct BlobStreamState {
    file: tokio::fs::File,
    remaining: u64,
    lease_deadline: tokio::time::Instant,
    _permits: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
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

    let st_tenant = Arc::clone(&state);
    let uid = user.id;
    let tenant = run_blocking(move || st_tenant.tenant(&uid)).await?;
    let stream_permits = state.acquire_blob_stream_permits(&tenant).await?;

    let opened = run_blocking(move || {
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
    let lease_deadline = tokio::time::Instant::now() + BLOB_STREAM_LEASE_TIMEOUT;
    let stream_state = BlobStreamState {
        file: async_file,
        remaining: content_length,
        lease_deadline,
        _permits: Some(stream_permits),
    };
    let stream = futures_util::stream::unfold(stream_state, |mut st| async move {
        if st.remaining == 0 {
            return None;
        }
        let now = tokio::time::Instant::now();
        if now >= st.lease_deadline {
            st.remaining = 0;
            st._permits = None;
            return Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Blob stream lease deadline exceeded",
                )),
                st,
            ));
        }
        let step_timeout =
            BLOB_STREAM_CHUNK_TIMEOUT.min(st.lease_deadline.saturating_duration_since(now));
        let to_read = usize::try_from(st.remaining.min(BLOB_STREAM_CHUNK_BYTES as u64))
            .unwrap_or(BLOB_STREAM_CHUNK_BYTES);
        let mut buf = vec![0u8; to_read];
        match tokio::time::timeout(step_timeout, st.file.read(&mut buf)).await {
            Err(_) => {
                st.remaining = 0;
                st._permits = None;
                Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "Blob stream read timed out",
                    )),
                    st,
                ))
            }
            Ok(Ok(0)) => {
                st.remaining = 0;
                st._permits = None;
                Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "CAS blob truncated during stream",
                    )),
                    st,
                ))
            }
            Ok(Ok(n)) => {
                buf.truncate(n);
                st.remaining = st.remaining.saturating_sub(n as u64);
                if st.remaining == 0 {
                    st._permits = None;
                }
                Some((Ok(Bytes::from(buf)), st))
            }
            Ok(Err(err)) => {
                st.remaining = 0;
                st._permits = None;
                Some((Err(err), st))
            }
        }
    });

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
    let st = Arc::clone(&state);
    let tenant = run_blocking(move || st.tenant(&user.id)).await?;
    let _permits = state.acquire_heavy_parse_permits(&tenant).await?;
    let resp = run_blocking(move || import_library_file(&tenant.store, &tenant.cas, &req)).await?;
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
    let st = Arc::clone(&state);
    let tenant = run_blocking(move || st.tenant(&user.id)).await?;
    let _permits = state.acquire_heavy_parse_permits(&tenant).await?;
    let resp =
        run_blocking(move || dictionary::import_dictionary_corpus(&tenant.store, &req)).await?;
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
    let has_passphrase = req.passphrase.as_deref().is_some_and(|p| !p.is_empty());
    let _argon2_permit = if has_passphrase {
        state.acquire_user_e2ee_slot(&user.id)?;
        Some(state.acquire_argon2_permit().await?)
    } else {
        None
    };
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
    state.acquire_user_e2ee_slot(&user.id)?;
    let _argon2_permit = state.acquire_argon2_permit().await?;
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
    state.acquire_user_e2ee_slot(&user.id)?;
    let _argon2_permit = state.acquire_argon2_permit().await?;
    let st_tenant = Arc::clone(&state);
    let uid = user.id;
    let uid_check = uid.clone();
    let st_check = Arc::clone(&state);
    let tenant = run_blocking(move || st_tenant.tenant(&uid)).await?;
    let post_auth_checker: SharedPasswordReuseChecker = Arc::new(move |candidate: &str| {
        if candidate.is_empty() {
            return Ok(false);
        }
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

// ==================== M4 Pillar 1: Hard Spoiler-Fence Reading Agent & AI ====================

async fn get_fence_settings_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let settings = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).get_fence_settings()
    })
    .await?;
    Ok(Json(settings))
}

async fn update_fence_settings_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpdateFenceSettingsRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::PUT, &headers).await?;
    let settings = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).update_fence_settings(&req)
    })
    .await?;
    Ok(Json(settings))
}

async fn assemble_agent_context_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ReadingContextRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let manifest = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let bundle = FencedStoreView::new(&store).assemble_reading_context(&req)?;
        Ok(bundle.manifest().clone())
    })
    .await?;
    Ok(Json(manifest))
}

async fn agent_summarize_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AgentSummaryRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let caller_allows_private = user.role == UserRole::Admin;
    let st = Arc::clone(&state);
    let tenant = run_blocking(move || st.tenant(&user.id)).await?;
    let view = FencedStoreView::new(&tenant.store);
    let resp =
        synthesis::summarize_document(&view, &state.ai, &tenant.vault, caller_allows_private, &req)
            .await?;
    Ok(Json(resp))
}

async fn agent_cards_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AgentCardsRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::build_character_concept_cards(&view, &req)
    })
    .await?;
    Ok(Json(resp))
}

async fn agent_ask_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AgentAskRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let caller_allows_private = user.role == UserRole::Admin;
    let st = Arc::clone(&state);
    let tenant = run_blocking(move || st.tenant(&user.id)).await?;
    let view = FencedStoreView::new(&tenant.store);
    let resp =
        synthesis::ask_reading_agent(&view, &state.ai, &tenant.vault, caller_allows_private, &req)
            .await?;
    Ok(Json(resp))
}

#[derive(Debug, Default, Deserialize)]
struct AgentThreadsQuery {
    document_id: Option<String>,
}

async fn list_agent_threads_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<AgentThreadsQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let doc_id = q
        .document_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let threads = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).list_agent_threads(doc_id.as_deref())
    })
    .await?;
    Ok(Json(threads))
}

async fn get_agent_thread_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let detail = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).get_agent_thread_detail(&thread_id)
    })
    .await?
    .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Agent thread not found"))?;
    Ok(Json(detail))
}

async fn list_ai_providers_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let providers = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        FencedStoreView::new(&tenant.store).list_ai_providers(&tenant.vault)
    })
    .await?;
    Ok(Json(providers))
}

async fn upsert_ai_provider_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpsertAiProviderRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let caller_allows_private = user.role == UserRole::Admin;
    let provider = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        FencedStoreView::new(&tenant.store).upsert_ai_provider(
            &tenant.vault,
            caller_allows_private,
            &req,
        )
    })
    .await?;
    Ok(Json(provider))
}

async fn delete_ai_provider_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(provider_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::DELETE, &headers).await?;
    let deleted = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        FencedStoreView::new(&tenant.store).delete_ai_provider(&tenant.vault, &provider_id)
    })
    .await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn list_ai_egress_grants_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let grants = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).list_ai_egress_grants()
    })
    .await?;
    Ok(Json(grants))
}

async fn upsert_ai_egress_grant_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpsertAiEgressGrantRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let grant = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).upsert_ai_egress_grant(&req)
    })
    .await?;
    Ok(Json(grant))
}

async fn delete_ai_egress_grant_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(grant_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::DELETE, &headers).await?;
    let deleted = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).delete_ai_egress_grant(&grant_id)
    })
    .await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

// ==================== M4 Pillar 2: Knowledge Synthesis, Digests & Export ====================

async fn synthesis_graph_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let graph = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::get_knowledge_graph(&view)
    })
    .await?;
    Ok(Json(graph))
}

async fn synthesis_extract_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<ExtractKnowledgeRequest>>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::extract_knowledge(&view, &req)
    })
    .await?;
    Ok(Json(resp))
}

async fn confirm_agent_proposal_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(proposal_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::confirm_agent_proposal(&view, &proposal_id)
    })
    .await?;
    Ok(Json(resp))
}

async fn discard_agent_proposal_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(proposal_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let discarded = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::discard_agent_proposal(&view, &proposal_id)
    })
    .await?;
    Ok(Json(serde_json::json!({ "discarded": discarded })))
}

async fn merge_knowledge_entity_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<MergeKnowledgeEntityRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let resp = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::merge_knowledge_entity(&view, &req)
    })
    .await?;
    Ok(Json(resp))
}

#[derive(Debug, Default, Deserialize)]
struct DailyDigestsQuery {
    limit: Option<usize>,
}

async fn list_daily_digests_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<DailyDigestsQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let limit = q.limit.unwrap_or(30).clamp(1, 365);
    let digests = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).list_daily_digests(limit)
    })
    .await?;
    Ok(Json(digests))
}

async fn generate_daily_digest_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<GenerateDailyDigestRequest>>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let caller_allows_private = user.role == UserRole::Admin;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let st = Arc::clone(&state);
    let tenant = run_blocking(move || st.tenant(&user.id)).await?;
    let view = FencedStoreView::new(&tenant.store);
    let record = synthesis::generate_daily_digest(
        &view,
        &state.ai,
        &tenant.vault,
        caller_allows_private,
        &req,
    )
    .await?;
    Ok(Json(record))
}

async fn synthesis_export_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<SynthesisExportRequest>>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let bundle = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::render_export_bundle(&view, &req)
    })
    .await?;
    Ok(Json(bundle))
}

async fn synthesis_export_zip_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<SynthesisExportRequest>>,
) -> ApiResult<Response> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let zip_bytes = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        synthesis::render_export_zip(&view, &req)
    })
    .await?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"lumi-obsidian-export.zip\"",
        )
        .header(header::CONTENT_LENGTH, zip_bytes.len().to_string())
        .body(Body::from(zip_bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
}

// ==================== Plugin Sandbox ====================

async fn list_plugin_trust_roots_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    require_user_async(&state, Method::GET, &headers).await?;
    Ok(Json(
        run_blocking(move || state.control.list_plugin_trust_roots()).await?,
    ))
}

async fn add_plugin_trust_root_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AddPluginTrustRootRequest>,
) -> ApiResult<impl IntoResponse> {
    require_admin_async(&state, Method::POST, &headers).await?;
    Ok(Json(
        run_blocking(move || state.control.add_plugin_trust_root(&req)).await?,
    ))
}

async fn revoke_plugin_trust_root_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    require_admin_async(&state, Method::DELETE, &headers).await?;
    let revoked = run_blocking(move || {
        plugin::with_plugin_trust_commit_lock(|| {
            let revoked = state.control.revoke_plugin_trust_root(&key_id)?;
            let roots = state.control.list_plugin_trust_roots()?;
            state
                .tenants
                .sweep_revoked_trust_roots_across_tenants(&roots);
            Ok(revoked)
        })
    })
    .await?;
    Ok(Json(revoked))
}

async fn list_plugins_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let plugins = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).list_plugin_records()
    })
    .await?;
    Ok(Json(plugins))
}

async fn install_plugin_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<InstallPluginRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let record = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        let view = FencedStoreView::new(&tenant.store);
        let roots = state.control.list_plugin_trust_roots()?;
        plugin::install_plugin_with_policy(
            &view,
            &tenant.vault,
            &state.ssrf_guard,
            RuntimeHabitat::Server,
            user.role,
            &roots,
            &req,
        )
    })
    .await?;
    Ok(Json(record))
}

async fn install_plugin_package_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<InstallPluginPackageRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let record = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        let view = FencedStoreView::new(&tenant.store);
        let roots = state.control.list_plugin_trust_roots()?;
        plugin::install_plugin_package_with_policy(
            &view,
            &tenant.vault,
            &state.ssrf_guard,
            RuntimeHabitat::Server,
            user.role,
            &roots,
            &req,
        )
    })
    .await?;
    Ok(Json(record))
}

async fn fetch_plugin_registry_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<FetchPluginRegistryRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let st = Arc::clone(&state);
    let (tenant, roots) =
        run_blocking(move || Ok((st.tenant(&user.id)?, st.control.list_plugin_trust_roots()?)))
            .await?;
    let view = FencedStoreView::new(&tenant.store);
    let index =
        plugin::fetch_verified_plugin_registry(&view, &state.ssrf_guard, &roots, &req.registry_url)
            .await?;
    Ok(Json(index))
}

async fn install_plugin_from_registry_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<InstallPluginFromRegistryRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let st = Arc::clone(&state);
    let (tenant, roots) =
        run_blocking(move || Ok((st.tenant(&user.id)?, st.control.list_plugin_trust_roots()?)))
            .await?;
    let view = FencedStoreView::new(&tenant.store);
    let reload_state = Arc::clone(&state);
    let record = plugin::install_plugin_from_registry_with_roots_loader(
        &view,
        &tenant.vault,
        &state.ssrf_guard,
        &roots,
        move || reload_state.control.list_plugin_trust_roots(),
        &req,
    )
    .await?;
    Ok(Json(record))
}

async fn put_plugin_secret_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
    Json(req): Json<PutPluginSecretRequest>,
) -> ApiResult<Json<bool>> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        plugin::put_plugin_secret(
            &tenant.vault,
            &plugin_id,
            &req.secret_key,
            &req.secret_value,
        )
    })
    .await?;
    Ok(Json(true))
}

async fn uninstall_plugin_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::DELETE, &headers).await?;
    let deleted = run_blocking(move || {
        let tenant = state.tenant(&user.id)?;
        let view = FencedStoreView::new(&tenant.store);
        plugin::uninstall_plugin(&view, &tenant.vault, &plugin_id)
    })
    .await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn uninstall_plugin_named_package_handler(
    state: State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    uninstall_plugin_handler(state, headers, Path("package".to_owned())).await
}

async fn grant_plugin_capabilities_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
    Json(req): Json<GrantPluginCapabilitiesRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let record = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        let view = FencedStoreView::new(&store);
        plugin::grant_plugin_capabilities(&view, &plugin_id, &req)
    })
    .await?;
    Ok(Json(record))
}

async fn evaluate_plugin_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
    body: Option<Json<EvaluatePluginRequest>>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let st = Arc::clone(&state);
    let (tenant, roots) =
        run_blocking(move || Ok((st.tenant(&user.id)?, st.control.list_plugin_trust_roots()?)))
            .await?;
    let view = FencedStoreView::new(&tenant.store);
    let resp = plugin::evaluate_plugin_with_policy(
        &view,
        &tenant.vault,
        &state.ssrf_guard,
        &state.ai,
        RuntimeHabitat::Server,
        user.role,
        &roots,
        &plugin_id,
        &req,
    )
    .await?;
    Ok(Json(resp))
}

#[derive(Debug, Default, Deserialize)]
struct PluginAuditQuery {
    plugin_id: Option<String>,
    limit: Option<usize>,
}

async fn list_plugin_audit_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PluginAuditQuery>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    let plugin_id = q
        .plugin_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let limit = q.limit.unwrap_or(100).clamp(1, 5000);
    let entries = run_blocking(move || {
        let store = state.user_store(&user.id)?;
        FencedStoreView::new(&store).list_plugin_audit(plugin_id.as_deref(), limit)
    })
    .await?;
    Ok(Json(entries))
}

// ==================== Scoped MCP ====================

async fn list_mcp_tokens_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::GET, &headers).await?;
    Ok(Json(
        run_blocking(move || state.control.list_mcp_tokens(&user.id)).await?,
    ))
}

async fn create_mcp_token_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateMcpTokenRequest>,
) -> ApiResult<impl IntoResponse> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    Ok(Json(
        run_blocking(move || state.control.create_mcp_token(&user.id, &req)).await?,
    ))
}

async fn revoke_mcp_token_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(token_id): Path<String>,
) -> ApiResult<Json<bool>> {
    let (user, _) = require_user_async(&state, Method::DELETE, &headers).await?;
    Ok(Json(
        run_blocking(move || state.control.revoke_mcp_token(&user.id, &token_id)).await?,
    ))
}

async fn revoke_all_mcp_tokens_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<usize>> {
    let (user, _) = require_user_async(&state, Method::POST, &headers).await?;
    Ok(Json(
        run_blocking(move || state.control.revoke_all_mcp_tokens_for_user(&user.id)).await?,
    ))
}

async fn mcp_skill_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        mcp::LUMI_MCP_SKILL_MD,
    )
}

async fn mcp_http_handler(
    State(state): State<Arc<AppState>>,
    request: Request,
) -> ApiResult<Response> {
    let unauthorized = || {
        LumiError::new(
            ErrorCode::Unauthorized,
            "Valid Scoped MCP Bearer PAT required",
        )
    };
    let token = extract_bearer_token(request.headers())
        .ok_or_else(unauthorized)?
        .to_owned();
    let st = Arc::clone(&state);
    let tok_check = token.clone();
    let (initial_user, _, initial_token_id) = run_blocking(move || {
        st.control
            .authenticate_mcp_token(&tok_check)?
            .ok_or_else(unauthorized)
    })
    .await?;
    state
        .tenants
        .check_mcp_token_rate_limit(&initial_token_id)?;

    // Bound body reading in wall-clock time so slow-loris streams cannot park revoked tokens.
    let raw_bytes = match tokio::time::timeout(
        MCP_HTTP_BODY_READ_TIMEOUT,
        Bytes::from_request(request, &state),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(rejection)) => return Ok(rejection.into_response()),
        Err(_) => {
            return Err(HttpError(LumiError::retryable(
                ErrorCode::FetchFailed,
                "MCP HTTP request body read timed out",
            )));
        }
    };

    // Open the tenant context and acquire per-tenant + global MCP concurrency permits
    // BEFORE re-validating the PAT so queue wait time cannot widen the revocation window.
    let expected_user_id = initial_user.id;
    let tenant = run_blocking({
        let st = Arc::clone(&state);
        let uid = expected_user_id.clone();
        move || st.tenant(&uid)
    })
    .await?;
    let mcp_permits = state.tenants.acquire_mcp_permits(&tenant).await?;

    // Offload synchronous SQLite-heavy MCP JSON-RPC dispatch onto Tokio's blocking pool.
    let rt_handle = tokio::runtime::Handle::current();
    let st = Arc::clone(&state);
    let rpc_output = tokio::task::spawn_blocking(move || -> LumiResult<Option<String>> {
        let _mcp_permits = mcp_permits;
        // Re-validate PAT revocation, expiry, and user role immediately before MCP dispatch.
        let (user, scope, token_id) = st
            .control
            .authenticate_mcp_token(&token)?
            .ok_or_else(unauthorized)?;
        if user.id != expected_user_id {
            return Err(unauthorized());
        }
        let authorizer = || -> LumiResult<()> {
            st.control
                .authenticate_mcp_token(&token)?
                .ok_or_else(unauthorized)?;
            Ok(())
        };
        let view = FencedStoreView::new(&tenant.store);
        let scoped = ScopedFencedView::new(
            &view,
            &tenant.vault,
            &st.ai,
            scope,
            user.role == UserRole::Admin,
            format!("mcp:{token_id}"),
        )
        .with_authorizer(&authorizer);
        let rpc_output = rt_handle.block_on(mcp::handle_mcp_jsonrpc_bytes(&scoped, &raw_bytes));
        drop(scoped);
        // Suppress output if the PAT was revoked or expired while tool execution was running.
        authorizer()?;
        Ok(rpc_output)
    })
    .await
    .map_err(|e| LumiError::new(ErrorCode::Internal, format!("Blocking task error: {e}")))??;

    Ok(match rpc_output {
        None => StatusCode::ACCEPTED.into_response(),
        Some(json) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json,
        )
            .into_response(),
    })
}

struct CleanupDir(PathBuf);

impl CleanupDir {
    fn create(path: PathBuf) -> LumiResult<Self> {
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

impl Drop for CleanupDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            tracing::warn!(%error, path = %self.0.display(), "Could not remove backup self-check directory");
        }
    }
}

async fn backup_selfcheck_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let admin = require_admin_async(&state, Method::POST, &headers).await?;
    let report = run_blocking(move || {
        let db_path = state.tenants.tenant_db_path(&admin.id)?;
        let tenant = state.tenant(&admin.id)?;
        let root = state.tenants.backups_staging_root()?;
        let snapshot = CleanupDir::create(root.join(backup_selfcheck_name()))?;
        backup::create_online_backup(&db_path, &tenant.cas, &snapshot.0)?;
        backup::verify_backup(&snapshot.0)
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

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

fn extract_token(headers: &HeaderMap) -> Option<(String, bool)> {
    if let Some(token) = extract_bearer_token(headers) {
        return Some((token.to_owned(), true));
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
    if headers.contains_key(header::ORIGIN) {
        for origin in headers.get_all(header::ORIGIN) {
            verify_csrf_host(headers, origin)?;
        }
        return Ok(());
    }

    let mut has_same_origin_fetch_site = false;
    for site in headers.get_all("sec-fetch-site") {
        match site.to_str() {
            Ok("same-origin") => has_same_origin_fetch_site = true,
            Ok("none") => {}
            _ => {
                return Err(LumiError::new(
                    ErrorCode::Forbidden,
                    "Cross-origin cookie mutation rejected (Sec-Fetch-Site)",
                ));
            }
        }
    }
    let mut has_verified_referer = false;
    for referer in headers.get_all(header::REFERER) {
        verify_csrf_host(headers, referer)?;
        has_verified_referer = true;
    }
    let mut has_content_type = false;
    for content_type in headers.get_all(header::CONTENT_TYPE) {
        has_content_type = true;
        let media_type = content_type.to_str().ok().and_then(|s| s.split(';').next());
        let allowed = media_type.is_some_and(|s| {
            let media_type = s.trim();
            media_type.eq_ignore_ascii_case("application/json")
                || media_type.eq_ignore_ascii_case("application/octet-stream")
        });
        if !allowed {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "Cookie mutation without Origin requires a non-form Content-Type",
            ));
        }
    }
    if !has_content_type && !has_same_origin_fetch_site && !has_verified_referer {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Cookie mutation without Origin requires an approved Content-Type or positive same-origin header",
        ));
    }
    Ok(())
}

fn verify_csrf_host(headers: &HeaderMap, source: &HeaderValue) -> LumiResult<()> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            LumiError::new(
                ErrorCode::Forbidden,
                "Cross-origin cookie mutation rejected (missing Host)",
            )
        })?;
    let uri = source.to_str().ok().and_then(|s| s.parse::<Uri>().ok());
    let is_same_host = uri.as_ref().is_some_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri
                .authority()
                .is_some_and(|authority| authority.as_str().eq_ignore_ascii_case(host))
    });
    if !is_same_host {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_mutations_without_origin_check_fetch_site_referer_and_content_type() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("Example.com:8443"));
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        for site in ["cross-site", "same-site"] {
            headers.insert("sec-fetch-site", HeaderValue::from_static(site));
            assert_eq!(
                verify_csrf_origin(&Method::POST, &headers, false)
                    .unwrap_err()
                    .code(),
                ErrorCode::Forbidden
            );
        }
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        headers.insert(
            header::REFERER,
            HeaderValue::from_static("https://example.com:8443/reader"),
        );
        assert!(verify_csrf_origin(&Method::POST, &headers, false).is_ok());
        headers.insert(
            header::REFERER,
            HeaderValue::from_static("https://example.com/reader"),
        );
        assert_eq!(
            verify_csrf_origin(&Method::POST, &headers, false)
                .unwrap_err()
                .code(),
            ErrorCode::Forbidden
        );
        headers.remove(header::REFERER);
        for media_type in [
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=form-test",
            "Text/Plain; charset=UTF-8",
        ] {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(media_type));
            assert_eq!(
                verify_csrf_origin(&Method::POST, &headers, false)
                    .unwrap_err()
                    .code(),
                ErrorCode::Forbidden
            );
        }
        headers.remove(header::CONTENT_TYPE);
        headers.remove("sec-fetch-site");
        assert_eq!(
            verify_csrf_origin(&Method::POST, &headers, false)
                .unwrap_err()
                .code(),
            ErrorCode::Forbidden
        );
        // Bodyless DELETE with positive Sec-Fetch-Site: same-origin signal is permitted.
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(verify_csrf_origin(&Method::DELETE, &headers, false).is_ok());
        assert!(verify_csrf_origin(&Method::POST, &headers, true).is_ok());
        assert!(verify_csrf_origin(&Method::GET, &headers, false).is_ok());
    }

    #[test]
    fn cookie_mutations_with_origin_require_matching_host() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("example.com"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://EXAMPLE.com"),
        );
        assert!(verify_csrf_origin(&Method::POST, &headers, false).is_ok());
        headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert_eq!(
            verify_csrf_origin(&Method::POST, &headers, false)
                .unwrap_err()
                .code(),
            ErrorCode::Forbidden
        );
    }
}
