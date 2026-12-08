use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;

use crate::capture::{execute_capture_rule, validate_capture_rule};
use crate::db::now_ms;
use crate::db::user::{CommitFeedPollSuccess, ScheduledFeedTarget, UserStore};
use crate::discovery::{discover_site_with_policy, DiscoveryOptions};
use crate::error::{ErrorCode, LumiError, LumiResult, PUBLIC_SSRF_BLOCKED_MESSAGE};
use crate::feed::{
    deterministic_source_id, deterministic_subscription_id, normalize_feed_url, parse_feed,
    ParsedFeed,
};
use crate::fetcher::{
    FetchConditionalHeaders, FetchConfig, FetchOutcome, SafeHttpFetcher, DEFAULT_ARTICLE_MAX_BYTES,
    DEFAULT_POLL_INTERVAL_MS,
};
use crate::models::{
    DocumentView, DomainCommand, EventActor, OpmlExportResponse, OpmlImportRequest,
    OpmlImportResponse, PreviewCaptureRequest, PreviewCaptureResponse, RefreshOutcomeKind,
    RefreshSourcesRequest, RefreshSourcesResponse, SiteDiscoverRequest, SiteDiscoverResponse,
    SourceKind, SourceRefreshOutcome, SubscribeCaptureRequest, SubscribeSourceRequest,
    SubscribeSourceResponse, ViewMode,
};
use crate::net::{AllowlistPolicy, SsrfGuard};
use crate::opml::{export_opml, parse_opml, plan_opml_import_commands};
use crate::readability::{extract_article, EXTRACTOR_VERSION};

type InflightKey = (String, String);
type InflightMap = Mutex<HashMap<InflightKey, watch::Receiver<Option<SourceRefreshOutcome>>>>;

struct InflightLeaderGuard {
    inflight: Arc<InflightMap>,
    key: InflightKey,
    tx: watch::Sender<Option<SourceRefreshOutcome>>,
}

impl InflightLeaderGuard {
    fn complete(self, outcome: SourceRefreshOutcome) {
        let _ = self.tx.send_replace(Some(outcome));
    }
}

impl Drop for InflightLeaderGuard {
    fn drop(&mut self) {
        self.inflight.lock().remove(&self.key);
    }
}

enum InflightRegistration {
    Leader(InflightLeaderGuard),
    Follower(watch::Receiver<Option<SourceRefreshOutcome>>),
}

/// Shared One-Core feed ingestion, OPML, Readability, and singleflight refresh coordinator
/// used identically by `lumid` (multi-tenant server) and `apps/desktop` (offline/local desktop).
pub struct IngestionCoordinator {
    fetcher: Arc<SafeHttpFetcher>,
    inflight: Arc<InflightMap>,
    parse_sem: Arc<Semaphore>,
    interactive_sem: Arc<Semaphore>,
    poll_interval_ms: i64,
}

const MAX_INTERACTIVE_CONCURRENCY: usize = 4;

fn default_parse_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
}

impl IngestionCoordinator {
    pub fn new(guard: SsrfGuard, config: FetchConfig) -> LumiResult<Arc<Self>> {
        Self::with_poll_interval_ms(guard, config, DEFAULT_POLL_INTERVAL_MS)
    }

    pub fn with_poll_interval_ms(
        guard: SsrfGuard,
        config: FetchConfig,
        poll_interval_ms: i64,
    ) -> LumiResult<Arc<Self>> {
        let fetcher = Arc::new(SafeHttpFetcher::new(guard, config)?);
        Ok(Arc::new(Self {
            fetcher,
            inflight: Arc::new(Mutex::new(HashMap::new())),
            parse_sem: Arc::new(Semaphore::new(default_parse_parallelism())),
            interactive_sem: Arc::new(Semaphore::new(MAX_INTERACTIVE_CONCURRENCY)),
            poll_interval_ms: poll_interval_ms.max(1_000),
        }))
    }

    pub fn fetcher(&self) -> &Arc<SafeHttpFetcher> {
        &self.fetcher
    }

    fn acquire_inflight(&self, scope_id: &str, source_id: &str) -> InflightRegistration {
        let key = (scope_id.to_string(), source_id.to_string());
        let mut guard = self.inflight.lock();
        if let Some(existing_rx) = guard.get(&key) {
            return InflightRegistration::Follower(existing_rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        guard.insert(key.clone(), rx);
        InflightRegistration::Leader(InflightLeaderGuard {
            inflight: Arc::clone(&self.inflight),
            key,
            tx,
        })
    }

    pub fn is_inflight(&self, scope_id: &str, source_id: &str) -> bool {
        self.inflight
            .lock()
            .contains_key(&(scope_id.to_string(), source_id.to_string()))
    }

    /// Runs 4-stage zero-RSSHub site discovery under an isolated interactive concurrency pool
    /// so user discovery requests cannot starve the 24/7 background feed scheduler.
    pub async fn discover_site(
        &self,
        req: SiteDiscoverRequest,
        opts: DiscoveryOptions,
    ) -> LumiResult<SiteDiscoverResponse> {
        self.discover_site_with_policy(req, opts, AllowlistPolicy::PermitOperatorAllowlist)
            .await
    }

    pub async fn discover_site_with_policy(
        &self,
        req: SiteDiscoverRequest,
        opts: DiscoveryOptions,
        policy: AllowlistPolicy,
    ) -> LumiResult<SiteDiscoverResponse> {
        let _interactive_permit = self
            .interactive_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LumiError::new(ErrorCode::Internal, "Interactive semaphore closed"))?;
        discover_site_with_policy(&self.fetcher, &req, &opts, policy).await
    }

    /// Tests a declarative CSS `SiteCaptureRule` online via `SafeHttpFetcher` (`SsrfGuard` +
    /// `AllowlistPolicy`) without mutating database state.
    pub async fn preview_capture(
        &self,
        req: PreviewCaptureRequest,
        policy: AllowlistPolicy,
    ) -> LumiResult<PreviewCaptureResponse> {
        let mut rule = req.rule;
        rule.list_url = normalize_feed_url(&rule.list_url)?;
        validate_capture_rule(&rule)?;
        let _ = self
            .fetcher
            .guard()
            .validate_url_syntax_with_policy(&rule.list_url, policy)?;

        let _interactive_permit = self
            .interactive_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LumiError::new(ErrorCode::Internal, "Interactive semaphore closed"))?;

        let fetch_res = self
            .fetcher
            .fetch_html_page_with_policy(&rule.list_url, DEFAULT_ARTICLE_MAX_BYTES, policy)
            .await
            .map_err(|f| f.into_lumi_error())?;

        let (final_url, body) = match fetch_res {
            FetchOutcome::Fetched {
                final_url, body, ..
            } => (final_url, body),
            FetchOutcome::NotModified { .. } => {
                return Err(LumiError::new(
                    ErrorCode::FetchFailed,
                    "Unexpected 304 Not Modified on capture preview",
                ));
            }
        };

        let now = now_ms();
        let parse_permit = self
            .parse_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LumiError::new(ErrorCode::Internal, "Parse semaphore closed"))?;
        let final_for_exec = final_url.clone();
        let out = tokio::task::spawn_blocking(move || {
            let _permit = parse_permit;
            let raw_html = String::from_utf8_lossy(&body);
            execute_capture_rule(&raw_html, &final_for_exec, &rule, "src_preview", now)
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        Ok(PreviewCaptureResponse {
            resolved_url: final_url.to_string(),
            page_title: out.page_title,
            items: out.preview_items,
        })
    }

    /// Validates, fetches, executes, and subscribes a declarative `SourceKind::WebCapture` rule
    /// end-to-end so the 24/7 scheduler polls it with identical Conditional-GET & backoff semantics.
    pub async fn subscribe_capture(
        self: &Arc<Self>,
        _scope_id: &str,
        store: Arc<UserStore>,
        req: SubscribeCaptureRequest,
        policy: AllowlistPolicy,
    ) -> LumiResult<SubscribeSourceResponse> {
        let normalized_url = normalize_feed_url(&req.rule.list_url)?;
        let mut rule = req.rule;
        rule.list_url = normalized_url.clone();
        validate_capture_rule(&rule)?;
        let _ = self
            .fetcher
            .guard()
            .validate_url_syntax_with_policy(&normalized_url, policy)?;

        let _interactive_permit = self
            .interactive_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LumiError::new(ErrorCode::Internal, "Interactive semaphore closed"))?;

        let fetch_res = self
            .fetcher
            .fetch_html_page_with_policy(&normalized_url, DEFAULT_ARTICLE_MAX_BYTES, policy)
            .await
            .map_err(|f| f.into_lumi_error())?;

        let (final_url, status, etag, last_modified, body) = match fetch_res {
            FetchOutcome::Fetched {
                final_url,
                status,
                etag,
                last_modified,
                body,
                ..
            } => (final_url, status, etag, last_modified, body),
            FetchOutcome::NotModified { .. } => {
                return Err(LumiError::new(
                    ErrorCode::FetchFailed,
                    "Unexpected 304 Not Modified on initial capture subscription",
                ));
            }
        };

        let source_id = deterministic_source_id(&normalized_url);
        let default_sub_id = deterministic_subscription_id(&source_id);
        let now = now_ms();
        let parse_permit = self
            .parse_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LumiError::new(ErrorCode::Internal, "Parse semaphore closed"))?;
        let final_for_exec = final_url.clone();
        let src_for_exec = source_id.clone();
        let rule_for_exec = rule.clone();
        let captured = tokio::task::spawn_blocking(move || {
            let _permit = parse_permit;
            let raw_html = String::from_utf8_lossy(&body);
            execute_capture_rule(
                &raw_html,
                &final_for_exec,
                &rule_for_exec,
                &src_for_exec,
                now,
            )
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let explicit_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let resolved_title = explicit_title
            .clone()
            .or_else(|| captured.page_title.clone())
            .unwrap_or_else(|| normalized_url.clone());
        let explicit_folder = req
            .folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let explicit_view_mode = req.view_mode;
        let catalog_id = req.catalog_id;
        let poll_interval = self.poll_interval_ms;
        let final_url_str = final_url.to_string();

        let (source, subscription, ingested_count, head_seq) =
            tokio::task::spawn_blocking(move || -> LumiResult<_> {
                let snap_before = store.snapshot()?;
                let existing_sub = snap_before
                    .subscriptions
                    .iter()
                    .find(|s| s.id == default_sub_id || s.source_id == source_id)
                    .cloned();
                let sub_id = existing_sub
                    .as_ref()
                    .map(|s| s.id.clone())
                    .unwrap_or(default_sub_id);
                let folder = explicit_folder
                    .or_else(|| existing_sub.as_ref().map(|s| s.folder.clone()))
                    .unwrap_or_else(|| "网页抓取".to_string());
                let title_override = explicit_title
                    .or_else(|| existing_sub.as_ref().and_then(|s| s.title_override.clone()));
                let view_mode = explicit_view_mode
                    .or_else(|| existing_sub.as_ref().map(|s| s.view_mode))
                    .unwrap_or(ViewMode::Article);
                let is_muted = existing_sub.as_ref().is_some_and(|s| s.is_muted);
                let is_paused = existing_sub.as_ref().is_some_and(|s| s.is_paused);
                let sort_order = existing_sub
                    .as_ref()
                    .map(|s| s.sort_order)
                    .unwrap_or(snap_before.subscriptions.len() as i32 + 1);

                let setup_cmds = vec![
                    DomainCommand::UpsertSource {
                        id: source_id.clone(),
                        kind: SourceKind::WebCapture,
                        title: resolved_title,
                        site_url: Some(final_url_str.clone()),
                        feed_url: Some(normalized_url.clone()),
                    },
                    DomainCommand::UpsertSourceCaptureRule {
                        source_id: source_id.clone(),
                        rule,
                        catalog_id,
                    },
                    DomainCommand::UpsertSubscription {
                        id: sub_id.clone(),
                        source_id: source_id.clone(),
                        folder,
                        title_override,
                        view_mode,
                        is_muted,
                        is_paused,
                        sort_order,
                    },
                ];
                store.commit_events(EventActor::User, &setup_cmds)?;

                let ingested = store.commit_feed_poll_success(CommitFeedPollSuccess {
                    actor: EventActor::User,
                    source_id: &source_id,
                    expected_feed_url: &normalized_url,
                    effective_url: &final_url_str,
                    require_active_subscription: false,
                    detected_kind: Some(SourceKind::WebCapture),
                    discovered_title: captured.page_title.as_deref(),
                    discovered_site_url: Some(&final_url_str),
                    etag: etag.as_deref(),
                    last_modified: last_modified.as_deref(),
                    http_status: status,
                    now_ms: now,
                    poll_interval_ms: poll_interval,
                    candidates: &captured.candidates,
                })?;

                let snap = store.snapshot()?;
                let src = snap
                    .sources
                    .into_iter()
                    .find(|s| s.id == source_id)
                    .ok_or_else(|| {
                        LumiError::new(ErrorCode::StorageError, "Subscribed capture source missing")
                    })?;
                let sub = snap
                    .subscriptions
                    .into_iter()
                    .find(|s| s.id == sub_id)
                    .ok_or_else(|| {
                        LumiError::new(ErrorCode::StorageError, "Subscription missing")
                    })?;
                Ok((src, sub, ingested, snap.head_seq))
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let refresh = SourceRefreshOutcome {
            source_id: source.id.clone(),
            title: source.title.clone(),
            outcome: RefreshOutcomeKind::Updated,
            ingested_count,
            http_status: Some(status),
            backoff_until: None,
            error: None,
        };

        Ok(SubscribeSourceResponse {
            source,
            subscription,
            refresh,
            head_seq,
        })
    }

    /// Validates, fetches, parses, and subscribes to a live RSS/Atom/JSON Feed URL end-to-end.
    pub async fn subscribe_and_fetch(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        req: SubscribeSourceRequest,
    ) -> LumiResult<SubscribeSourceResponse> {
        self.subscribe_and_fetch_with_policy(
            scope_id,
            store,
            req,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn subscribe_and_fetch_with_policy(
        self: &Arc<Self>,
        _scope_id: &str,
        store: Arc<UserStore>,
        req: SubscribeSourceRequest,
        policy: AllowlistPolicy,
    ) -> LumiResult<SubscribeSourceResponse> {
        let normalized_url = normalize_feed_url(&req.feed_url)?;
        // Fast upfront SSRF syntax/scheme/IP check before opening sockets
        let _ = self
            .fetcher
            .guard()
            .validate_url_syntax_with_policy(&normalized_url, policy)?;

        let fetch_res = self
            .fetcher
            .fetch_feed_with_policy(&normalized_url, &FetchConditionalHeaders::default(), policy)
            .await
            .map_err(|f| f.into_lumi_error())?;

        let (final_url, status, etag, last_modified, body) = match fetch_res {
            FetchOutcome::Fetched {
                final_url,
                status,
                etag,
                last_modified,
                body,
                ..
            } => (final_url, status, etag, last_modified, body),
            FetchOutcome::NotModified { .. } => {
                return Err(LumiError::new(
                    ErrorCode::FetchFailed,
                    "Unexpected 304 Not Modified on initial feed subscription",
                ));
            }
        };

        let source_id = deterministic_source_id(&normalized_url);
        let default_sub_id = deterministic_subscription_id(&source_id);
        let now = now_ms();
        let parse_permit = self
            .parse_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LumiError::new(ErrorCode::Internal, "Parse semaphore closed"))?;
        let final_for_parse = final_url.clone();
        let src_for_parse = source_id.clone();
        let parsed = tokio::task::spawn_blocking(move || {
            let _permit = parse_permit;
            parse_feed(&body, Some(&final_for_parse), &src_for_parse, now)
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let explicit_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let resolved_title = explicit_title
            .clone()
            .or_else(|| parsed.title.clone())
            .unwrap_or_else(|| normalized_url.clone());
        let explicit_folder = req
            .folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let explicit_view_mode = req.view_mode;
        let poll_interval = self.poll_interval_ms;
        let final_url_str = final_url.to_string();

        let (source, subscription, ingested_count, head_seq) =
            tokio::task::spawn_blocking(move || -> LumiResult<_> {
                let snap_before = store.snapshot()?;
                let existing_sub = snap_before
                    .subscriptions
                    .iter()
                    .find(|s| s.id == default_sub_id || s.source_id == source_id)
                    .cloned();
                let sub_id = existing_sub
                    .as_ref()
                    .map(|s| s.id.clone())
                    .unwrap_or(default_sub_id);
                let folder = explicit_folder
                    .or_else(|| existing_sub.as_ref().map(|s| s.folder.clone()))
                    .unwrap_or_else(|| "默认分组".to_string());
                let title_override = explicit_title
                    .or_else(|| existing_sub.as_ref().and_then(|s| s.title_override.clone()));
                let view_mode = explicit_view_mode
                    .or_else(|| existing_sub.as_ref().map(|s| s.view_mode))
                    .unwrap_or(ViewMode::Article);
                let is_muted = existing_sub.as_ref().is_some_and(|s| s.is_muted);
                let is_paused = existing_sub.as_ref().is_some_and(|s| s.is_paused);
                let sort_order = existing_sub
                    .as_ref()
                    .map(|s| s.sort_order)
                    .unwrap_or(snap_before.subscriptions.len() as i32 + 1);

                let setup_cmds = vec![
                    DomainCommand::UpsertSource {
                        id: source_id.clone(),
                        kind: parsed.kind,
                        title: resolved_title.clone(),
                        site_url: parsed.site_url.clone(),
                        feed_url: Some(normalized_url.clone()),
                    },
                    DomainCommand::UpsertSubscription {
                        id: sub_id.clone(),
                        source_id: source_id.clone(),
                        folder,
                        title_override,
                        view_mode,
                        is_muted,
                        is_paused,
                        sort_order,
                    },
                ];
                store.commit_events(EventActor::User, &setup_cmds)?;

                let ingested = store.commit_feed_poll_success(CommitFeedPollSuccess {
                    actor: EventActor::User,
                    source_id: &source_id,
                    expected_feed_url: &normalized_url,
                    effective_url: &final_url_str,
                    require_active_subscription: false,
                    detected_kind: Some(parsed.kind),
                    discovered_title: parsed.title.as_deref(),
                    discovered_site_url: parsed.site_url.as_deref(),
                    etag: etag.as_deref(),
                    last_modified: last_modified.as_deref(),
                    http_status: status,
                    now_ms: now,
                    poll_interval_ms: poll_interval,
                    candidates: &parsed.entries,
                })?;

                let snap = store.snapshot()?;
                let src = snap
                    .sources
                    .into_iter()
                    .find(|s| s.id == source_id)
                    .ok_or_else(|| {
                        LumiError::new(ErrorCode::StorageError, "Subscribed source missing")
                    })?;
                let sub = snap
                    .subscriptions
                    .into_iter()
                    .find(|s| s.id == sub_id)
                    .ok_or_else(|| {
                        LumiError::new(ErrorCode::StorageError, "Subscription missing")
                    })?;
                Ok((src, sub, ingested, snap.head_seq))
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let refresh = SourceRefreshOutcome {
            source_id: source.id.clone(),
            title: source.title.clone(),
            outcome: RefreshOutcomeKind::Updated,
            ingested_count,
            http_status: Some(status),
            backoff_until: None,
            error: None,
        };

        Ok(SubscribeSourceResponse {
            source,
            subscription,
            refresh,
            head_seq,
        })
    }

    /// Executes an immediate manual refresh for one or all active sources of a user/workspace.
    /// Safely reuses in-flight background polls via singleflight watch channels.
    pub async fn refresh_sources(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        req: RefreshSourcesRequest,
    ) -> LumiResult<RefreshSourcesResponse> {
        self.refresh_sources_with_policy(
            scope_id,
            store,
            req,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn refresh_sources_with_policy(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        req: RefreshSourcesRequest,
        policy: AllowlistPolicy,
    ) -> LumiResult<RefreshSourcesResponse> {
        let store_list = Arc::clone(&store);
        let ids = req.source_ids.clone();
        let force = req.force;
        let targets = tokio::task::spawn_blocking(move || {
            store_list.list_refresh_targets(ids.as_deref(), force)
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let outcomes = self
            .run_targets_bounded(
                scope_id,
                Arc::clone(&store),
                targets,
                EventActor::User,
                true,
                policy,
            )
            .await;

        let total_ingested: usize = outcomes.iter().map(|o| o.ingested_count).sum();
        let head_seq = tokio::task::spawn_blocking(move || store.head_seq())
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        Ok(RefreshSourcesResponse {
            outcomes,
            total_ingested,
            head_seq,
        })
    }

    pub async fn list_unscheduled_due_targets(
        &self,
        scope_id: &str,
        store: Arc<UserStore>,
        max_sources: usize,
    ) -> LumiResult<Vec<ScheduledFeedTarget>> {
        let now = now_ms();
        let candidates =
            tokio::task::spawn_blocking(move || store.list_due_feed_targets(now, max_sources))
                .await
                .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        Ok(candidates
            .into_iter()
            .filter(|t| !self.is_inflight(scope_id, &t.source_id))
            .collect())
    }

    pub async fn refresh_scheduled_target(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        target: ScheduledFeedTarget,
    ) -> Option<SourceRefreshOutcome> {
        self.refresh_scheduled_target_with_policy(
            scope_id,
            store,
            target,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn refresh_scheduled_target_with_policy(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        target: ScheduledFeedTarget,
        policy: AllowlistPolicy,
    ) -> Option<SourceRefreshOutcome> {
        self.refresh_one_target(
            scope_id,
            store,
            target,
            EventActor::Scheduler,
            false,
            policy,
        )
        .await
    }

    /// Runs all due, non-paused, non-backed-off sources for a store (called by 24/7 scheduler).
    pub async fn run_due_for_store(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        max_sources: usize,
    ) -> LumiResult<Vec<SourceRefreshOutcome>> {
        self.run_due_for_store_with_policy(
            scope_id,
            store,
            max_sources,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn run_due_for_store_with_policy(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        max_sources: usize,
        policy: AllowlistPolicy,
    ) -> LumiResult<Vec<SourceRefreshOutcome>> {
        let filtered = self
            .list_unscheduled_due_targets(scope_id, Arc::clone(&store), max_sources)
            .await?;

        if filtered.is_empty() {
            return Ok(Vec::new());
        }

        Ok(self
            .run_targets_bounded(
                scope_id,
                store,
                filtered,
                EventActor::Scheduler,
                false,
                policy,
            )
            .await)
    }

    async fn run_targets_bounded(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        targets: Vec<ScheduledFeedTarget>,
        actor: EventActor,
        is_manual: bool,
        policy: AllowlistPolicy,
    ) -> Vec<SourceRefreshOutcome> {
        const MAX_CONCURRENT_PER_BATCH: usize = 8;
        let mut set = JoinSet::new();
        let mut outcomes = Vec::with_capacity(targets.len());
        let mut iter = targets.into_iter();

        for _ in 0..MAX_CONCURRENT_PER_BATCH {
            let Some(target) = iter.next() else {
                break;
            };
            let coord = Arc::clone(self);
            let scope = scope_id.to_string();
            let st = Arc::clone(&store);
            let actor_clone = actor.clone();
            set.spawn(async move {
                coord
                    .refresh_one_target(&scope, st, target, actor_clone, is_manual, policy)
                    .await
            });
        }

        while let Some(joined) = set.join_next().await {
            if let Ok(Some(outcome)) = joined {
                outcomes.push(outcome);
            }
            if let Some(next_target) = iter.next() {
                let coord = Arc::clone(self);
                let scope = scope_id.to_string();
                let st = Arc::clone(&store);
                let actor_clone = actor.clone();
                set.spawn(async move {
                    coord
                        .refresh_one_target(&scope, st, next_target, actor_clone, is_manual, policy)
                        .await
                });
            }
        }

        outcomes
    }

    async fn refresh_one_target(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        target: ScheduledFeedTarget,
        actor: EventActor,
        is_manual: bool,
        policy: AllowlistPolicy,
    ) -> Option<SourceRefreshOutcome> {
        let leader_guard = match self.acquire_inflight(scope_id, &target.source_id) {
            InflightRegistration::Leader(g) => g,
            InflightRegistration::Follower(mut rx) => {
                if !is_manual {
                    // Scheduled poll skips immediately if source is already in-flight
                    return None;
                }
                // Manual refresh joins the in-flight request via singleflight channel
                if let Some(existing) = rx.borrow().clone() {
                    return Some(existing);
                }
                let _ = rx.changed().await;
                let res = rx.borrow().clone().unwrap_or(SourceRefreshOutcome {
                    source_id: target.source_id,
                    title: target.title,
                    outcome: RefreshOutcomeKind::Failed,
                    ingested_count: 0,
                    http_status: None,
                    backoff_until: None,
                    error: Some("In-flight refresh task cancelled".into()),
                });
                return Some(res);
            }
        };

        let outcome = self
            .execute_single_poll(store, &target, actor, is_manual, policy)
            .await;
        leader_guard.complete(outcome.clone());
        Some(outcome)
    }

    async fn execute_single_poll(
        &self,
        store: Arc<UserStore>,
        target: &ScheduledFeedTarget,
        actor: EventActor,
        is_manual: bool,
        policy: AllowlistPolicy,
    ) -> SourceRefreshOutcome {
        let conditional = FetchConditionalHeaders {
            etag: target.etag.clone(),
            last_modified: target.last_modified.clone(),
        };

        let is_web_capture = target.kind == SourceKind::WebCapture || target.capture_rule.is_some();
        let fetch_res = if is_web_capture {
            self.fetcher
                .fetch_with_limit_and_policy(
                    &target.feed_url,
                    &conditional,
                    DEFAULT_ARTICLE_MAX_BYTES,
                    "text/html, application/xhtml+xml;q=0.9, */*;q=0.5",
                    policy,
                )
                .await
        } else {
            self.fetcher
                .fetch_feed_with_policy(&target.feed_url, &conditional, policy)
                .await
        };

        let now = now_ms();
        let poll_interval = self.poll_interval_ms;

        match fetch_res {
            Ok(FetchOutcome::NotModified {
                final_url,
                etag,
                last_modified,
            }) => {
                let st = Arc::clone(&store);
                let src_id = target.source_id.clone();
                let exp_url = target.feed_url.clone();
                let eff_url = final_url.to_string();
                let nm_res = tokio::task::spawn_blocking(move || {
                    st.record_feed_not_modified(
                        &src_id,
                        &exp_url,
                        &eff_url,
                        etag.as_deref(),
                        last_modified.as_deref(),
                        now,
                        poll_interval,
                    )
                })
                .await;

                match nm_res {
                    Ok(Ok(())) => SourceRefreshOutcome {
                        source_id: target.source_id.clone(),
                        title: target.title.clone(),
                        outcome: RefreshOutcomeKind::NotModified,
                        ingested_count: 0,
                        http_status: Some(304),
                        backoff_until: None,
                        error: None,
                    },
                    Ok(Err(err)) => SourceRefreshOutcome {
                        source_id: target.source_id.clone(),
                        title: target.title.clone(),
                        outcome: RefreshOutcomeKind::Failed,
                        ingested_count: 0,
                        http_status: Some(304),
                        backoff_until: None,
                        error: Some(err.to_string()),
                    },
                    Err(join_err) => SourceRefreshOutcome {
                        source_id: target.source_id.clone(),
                        title: target.title.clone(),
                        outcome: RefreshOutcomeKind::Failed,
                        ingested_count: 0,
                        http_status: Some(304),
                        backoff_until: None,
                        error: Some(join_err.to_string()),
                    },
                }
            }
            Ok(FetchOutcome::Fetched {
                final_url,
                status,
                etag,
                last_modified,
                body,
                ..
            }) => {
                let parsed_res = match self.parse_sem.clone().acquire_owned().await {
                    Ok(permit) => {
                        let final_for_parse = final_url.clone();
                        let src_for_parse = target.source_id.clone();
                        let cap_rule = target.capture_rule.clone();
                        let target_kind = target.kind;
                        let target_url = target.feed_url.clone();
                        tokio::task::spawn_blocking(move || -> LumiResult<ParsedFeed> {
                            let _permit = permit;
                            if target_kind == SourceKind::WebCapture || cap_rule.is_some() {
                                let rule = cap_rule.ok_or_else(|| {
                                    LumiError::new(
                                        ErrorCode::ValidationFailed,
                                        format!(
                                            "WebCapture source '{}' has no capture rule configured",
                                            src_for_parse
                                        ),
                                    )
                                })?;
                                let raw_html = String::from_utf8_lossy(&body);
                                let out = execute_capture_rule(
                                    &raw_html,
                                    &final_for_parse,
                                    &rule,
                                    &src_for_parse,
                                    now,
                                )?;
                                Ok(ParsedFeed {
                                    kind: SourceKind::WebCapture,
                                    title: out.page_title,
                                    site_url: Some(target_url),
                                    entries: out.candidates,
                                })
                            } else {
                                parse_feed(&body, Some(&final_for_parse), &src_for_parse, now)
                            }
                        })
                        .await
                        .unwrap_or_else(|e| {
                            Err(LumiError::new(
                                ErrorCode::Internal,
                                format!("Feed/capture parse worker panicked: {e}"),
                            ))
                        })
                    }
                    Err(_) => Err(LumiError::new(
                        ErrorCode::Internal,
                        "Parse semaphore closed",
                    )),
                };
                match parsed_res {
                    Ok(parsed) => {
                        let st = Arc::clone(&store);
                        let src_id = target.source_id.clone();
                        let exp_url = target.feed_url.clone();
                        let eff_url = final_url.to_string();
                        let req_active = !is_manual;

                        let commit_res = tokio::task::spawn_blocking(move || {
                            st.commit_feed_poll_success(CommitFeedPollSuccess {
                                actor,
                                source_id: &src_id,
                                expected_feed_url: &exp_url,
                                effective_url: &eff_url,
                                require_active_subscription: req_active,
                                detected_kind: Some(parsed.kind),
                                discovered_title: parsed.title.as_deref(),
                                discovered_site_url: parsed.site_url.as_deref(),
                                etag: etag.as_deref(),
                                last_modified: last_modified.as_deref(),
                                http_status: status,
                                now_ms: now,
                                poll_interval_ms: poll_interval,
                                candidates: &parsed.entries,
                            })
                        })
                        .await;

                        match commit_res {
                            Ok(Ok(ingested_count)) => SourceRefreshOutcome {
                                source_id: target.source_id.clone(),
                                title: target.title.clone(),
                                outcome: RefreshOutcomeKind::Updated,
                                ingested_count,
                                http_status: Some(status),
                                backoff_until: None,
                                error: None,
                            },
                            Ok(Err(err)) => {
                                let msg = err.to_string();
                                let st_fail = Arc::clone(&store);
                                let src_fail = target.source_id.clone();
                                let url_fail = target.feed_url.clone();
                                let msg_fail = msg.clone();
                                let backoff = tokio::task::spawn_blocking(move || {
                                    st_fail.record_feed_failure(
                                        &src_fail,
                                        &url_fail,
                                        Some(status),
                                        &msg_fail,
                                        is_manual,
                                        ErrorCode::StorageError,
                                        None,
                                        now,
                                    )
                                })
                                .await
                                .ok()
                                .and_then(|r| r.ok())
                                .flatten();

                                SourceRefreshOutcome {
                                    source_id: target.source_id.clone(),
                                    title: target.title.clone(),
                                    outcome: RefreshOutcomeKind::Failed,
                                    ingested_count: 0,
                                    http_status: Some(status),
                                    backoff_until: backoff,
                                    error: Some(msg),
                                }
                            }
                            Err(join_err) => {
                                let msg = join_err.to_string();
                                let st_fail = Arc::clone(&store);
                                let src_fail = target.source_id.clone();
                                let url_fail = target.feed_url.clone();
                                let msg_fail = msg.clone();
                                let backoff = tokio::task::spawn_blocking(move || {
                                    st_fail.record_feed_failure(
                                        &src_fail,
                                        &url_fail,
                                        Some(status),
                                        &msg_fail,
                                        is_manual,
                                        ErrorCode::Internal,
                                        None,
                                        now,
                                    )
                                })
                                .await
                                .ok()
                                .and_then(|r| r.ok())
                                .flatten();

                                SourceRefreshOutcome {
                                    source_id: target.source_id.clone(),
                                    title: target.title.clone(),
                                    outcome: RefreshOutcomeKind::Failed,
                                    ingested_count: 0,
                                    http_status: Some(status),
                                    backoff_until: backoff,
                                    error: Some(msg),
                                }
                            }
                        }
                    }
                    Err(parse_err) => {
                        let msg = parse_err.to_string();
                        let code = parse_err.code();
                        let st = Arc::clone(&store);
                        let src_id = target.source_id.clone();
                        let furl = target.feed_url.clone();
                        let err_clone = msg.clone();
                        let backoff = tokio::task::spawn_blocking(move || {
                            st.record_feed_failure(
                                &src_id,
                                &furl,
                                Some(status),
                                &err_clone,
                                is_manual,
                                code,
                                None,
                                now,
                            )
                        })
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .flatten();

                        SourceRefreshOutcome {
                            source_id: target.source_id.clone(),
                            title: target.title.clone(),
                            outcome: RefreshOutcomeKind::Failed,
                            ingested_count: 0,
                            http_status: Some(status),
                            backoff_until: backoff,
                            error: Some(msg),
                        }
                    }
                }
            }
            Err(fail) => {
                let public_msg = if fail.code == ErrorCode::SsrfBlocked {
                    PUBLIC_SSRF_BLOCKED_MESSAGE.to_string()
                } else {
                    fail.message
                };
                let st = Arc::clone(&store);
                let src_id = target.source_id.clone();
                let furl = target.feed_url.clone();
                let msg = public_msg.clone();
                let status = fail.http_status;
                let code = fail.code;
                let ra = fail.retry_after_ms;
                let backoff = tokio::task::spawn_blocking(move || {
                    st.record_feed_failure(&src_id, &furl, status, &msg, is_manual, code, ra, now)
                })
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten();

                SourceRefreshOutcome {
                    source_id: target.source_id.clone(),
                    title: target.title.clone(),
                    outcome: RefreshOutcomeKind::Failed,
                    ingested_count: 0,
                    http_status: status,
                    backoff_until: backoff,
                    error: Some(public_msg),
                }
            }
        }
    }

    /// Fetches the canonical URL of an existing document through `SafeHttpFetcher` (`SsrfGuard`)
    /// and upgrades the document body + deterministic plain-text coordinates via Readability.
    pub async fn extract_document_full_text(
        &self,
        store: Arc<UserStore>,
        document_id: &str,
    ) -> LumiResult<DocumentView> {
        self.extract_document_full_text_with_policy(
            store,
            document_id,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn extract_document_full_text_with_policy(
        &self,
        store: Arc<UserStore>,
        document_id: &str,
        caller_policy: AllowlistPolicy,
    ) -> LumiResult<DocumentView> {
        let doc_id = document_id.trim().to_string();
        if doc_id.is_empty() {
            return Err(LumiError::new(
                ErrorCode::ValidationFailed,
                "document_id is required",
            ));
        }

        let st_read = Arc::clone(&store);
        let lookup_id = doc_id.clone();
        let (existing, source_feed_url) = tokio::task::spawn_blocking(move || -> LumiResult<_> {
            let doc = st_read
                .get_document(&lookup_id)?
                .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Document not found"))?;
            let src_url = if let Some(ref sid) = doc.source_id {
                st_read
                    .snapshot()?
                    .sources
                    .into_iter()
                    .find(|s| &s.id == sid)
                    .and_then(|s| s.feed_url)
            } else {
                None
            };
            Ok((doc, src_url))
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let canonical_url = existing
            .canonical_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .ok_or_else(|| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "Document does not have a canonical web URL for full-text extraction",
                )
            })?
            .to_string();

        // Gate 1 H1 Confused-Deputy SSRF defense: permit operator allow-list ONLY when the
        // caller holds `PermitOperatorAllowlist` AND the document's parent source `feed_url` was
        // itself allow-listed AND shares the exact same origin as `canonical_url`.
        let extract_policy = if caller_policy == AllowlistPolicy::PermitOperatorAllowlist {
            source_feed_url
                .as_deref()
                .and_then(|furl| self.fetcher.guard().validate_url_syntax(furl).ok())
                .filter(|checked_src| checked_src.is_allowlisted)
                .and_then(|checked_src| {
                    let target_parsed = url::Url::parse(&canonical_url).ok()?;
                    if target_parsed.origin() == checked_src.url.origin() {
                        Some(AllowlistPolicy::PermitOperatorAllowlist)
                    } else {
                        None
                    }
                })
                .unwrap_or(AllowlistPolicy::PublicOnly)
        } else {
            AllowlistPolicy::PublicOnly
        };

        let outcome = self
            .fetcher
            .fetch_html_page_with_policy(&canonical_url, DEFAULT_ARTICLE_MAX_BYTES, extract_policy)
            .await
            .map_err(|f| f.into_lumi_error())?;

        let (final_url, body) = match outcome {
            FetchOutcome::Fetched {
                final_url, body, ..
            } => (final_url, body),
            FetchOutcome::NotModified { .. } => {
                return Ok(existing);
            }
        };

        let parse_permit = self
            .parse_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LumiError::new(ErrorCode::Internal, "Parse semaphore closed"))?;
        let extracted = tokio::task::spawn_blocking(move || {
            let _permit = parse_permit;
            let raw_html = String::from_utf8_lossy(&body);
            extract_article(&raw_html, Some(&final_url))
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let st_write = Arc::clone(&store);
        let target_id = doc_id.clone();
        let updated = tokio::task::spawn_blocking(move || -> LumiResult<DocumentView> {
            let cmd = DomainCommand::AttachExtractedContent {
                document_id: target_id.clone(),
                title: extracted.title,
                author: extracted.byline,
                summary: Some(extracted.excerpt),
                content_html: extracted.content_html,
                plain_text: extracted.plain_text,
                extractor_version: EXTRACTOR_VERSION,
            };
            st_write.commit_events(EventActor::User, &[cmd])?;
            st_write
                .get_document(&target_id)?
                .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Document disappeared"))
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        Ok(updated)
    }

    pub async fn import_opml(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        req: OpmlImportRequest,
    ) -> LumiResult<OpmlImportResponse> {
        self.import_opml_with_policy(
            scope_id,
            store,
            req,
            AllowlistPolicy::PermitOperatorAllowlist,
        )
        .await
    }

    pub async fn import_opml_with_policy(
        self: &Arc<Self>,
        scope_id: &str,
        store: Arc<UserStore>,
        req: OpmlImportRequest,
        policy: AllowlistPolicy,
    ) -> LumiResult<OpmlImportResponse> {
        let default_folder = req
            .default_folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("默认分组");
        let mut parsed = parse_opml(&req.opml_xml, default_folder)?;
        let guard = self.fetcher.guard();
        let mut allowed_feeds = Vec::with_capacity(parsed.feeds.len());
        for feed in parsed.feeds {
            if guard
                .validate_url_syntax_with_policy(&feed.normalized_feed_url, policy)
                .is_err()
            {
                parsed.skipped_invalid += 1;
                if parsed.errors.len() < 25 {
                    parsed
                        .errors
                        .push(format!("{}: {}", feed.title, PUBLIC_SSRF_BLOCKED_MESSAGE));
                }
            } else {
                allowed_feeds.push(feed);
            }
        }
        parsed.feeds = allowed_feeds;

        let st_plan = Arc::clone(&store);
        let parsed_clone = parsed.clone();
        let (imported_sources, skipped_existing, imported_ids, mut head_seq) =
            tokio::task::spawn_blocking(move || -> LumiResult<_> {
                let snap = st_plan.snapshot()?;
                let (commands, imported, skipped) = plan_opml_import_commands(&parsed_clone, &snap);
                let mut new_source_ids = Vec::new();
                for cmd in &commands {
                    if let DomainCommand::UpsertSource { id, .. } = cmd {
                        new_source_ids.push(id.clone());
                    }
                }
                let seq = if commands.is_empty() {
                    snap.head_seq
                } else {
                    st_plan.commit_events(EventActor::User, &commands)?.head_seq
                };
                Ok((imported, skipped, new_source_ids, seq))
            })
            .await
            .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))??;

        let mut errors = parsed.errors;
        let mut ingested_documents = 0usize;

        if req.refresh_after_import && !imported_ids.is_empty() {
            let refresh_resp = self
                .refresh_sources_with_policy(
                    scope_id,
                    Arc::clone(&store),
                    RefreshSourcesRequest {
                        source_ids: Some(imported_ids),
                        force: false,
                    },
                    policy,
                )
                .await?;
            ingested_documents = refresh_resp.total_ingested;
            head_seq = refresh_resp.head_seq;
            for out in refresh_resp.outcomes {
                if let Some(err) = out.error {
                    if errors.len() < 25 {
                        errors.push(format!("{}: {}", out.title, err));
                    }
                }
            }
        }

        Ok(OpmlImportResponse {
            imported_sources,
            skipped_existing,
            skipped_invalid: parsed.skipped_invalid,
            ingested_documents,
            errors,
            head_seq,
        })
    }

    pub async fn export_opml(
        &self,
        store: Arc<UserStore>,
        doc_title: &str,
    ) -> LumiResult<OpmlExportResponse> {
        let title = doc_title.to_string();
        tokio::task::spawn_blocking(move || {
            let snap = store.snapshot()?;
            export_opml(&snap, &title)
        })
        .await
        .map_err(|e| LumiError::new(ErrorCode::Internal, e.to_string()))?
    }
}
