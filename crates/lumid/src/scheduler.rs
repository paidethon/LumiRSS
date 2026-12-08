use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use lumi_core::{
    agent::FencedStoreView, blobs::DEFAULT_ORPHAN_STAGING_TTL_MS,
    models::GenerateDailyDigestRequest, synthesis::generate_daily_digest,
};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::tenant::AppState;

const DEFAULT_SCHEDULER_TICK: Duration = Duration::from_secs(30);
const MAX_SOURCES_PER_TENANT_TICK: usize = 16;
const MAX_CONCURRENT_SCHEDULER_WORKERS: usize = 16;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const STAGING_GC_INTERVAL: Duration = Duration::from_secs(3600);
const DAILY_DIGEST_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// 24/7 background feed scheduler with round-robin multi-tenant fairness,
/// non-blocking per-source worker dispatch (slow WAN feeds never stall subsequent ticks),
/// singleflight non-reentrancy, conditional-GET watermarks, and graceful shutdown drain.
pub async fn run_scheduler(state: Arc<AppState>, shutdown_rx: watch::Receiver<bool>) {
    run_scheduler_with_interval(state, DEFAULT_SCHEDULER_TICK, shutdown_rx).await;
}

pub async fn run_scheduler_with_interval(
    state: Arc<AppState>,
    tick_interval: Duration,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(tick_interval);
    let mut round_robin_cursor: usize = 0;
    let mut last_staging_gc: Option<Instant> = None;
    let mut last_daily_digest: Option<Instant> = None;
    let digest_in_flight = Arc::new(AtomicBool::new(false));
    let worker_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_SCHEDULER_WORKERS));
    let mut active_workers: JoinSet<()> = JoinSet::new();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    info!("lumid 24/7 background scheduler draining in-flight jobs...");
                    break;
                }
            }
            _ = ticker.tick() => {
                while active_workers.try_join_next().is_some() {}
                if *shutdown_rx.borrow() {
                    break;
                }
                if last_staging_gc.is_none_or(|prev| prev.elapsed() >= STAGING_GC_INTERVAL) {
                    if let Err(err) = gc_all_tenant_orphan_staging(&state, &shutdown_rx).await {
                        warn!("lumid orphan blob staging GC error: {}", err);
                    }
                    last_staging_gc = Some(Instant::now());
                }
                if last_daily_digest.is_none_or(|prev| prev.elapsed() >= DAILY_DIGEST_INTERVAL)
                    && digest_in_flight
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    last_daily_digest = Some(Instant::now());
                    let digest_state = Arc::clone(&state);
                    let digest_shutdown = shutdown_rx.clone();
                    let flag = Arc::clone(&digest_in_flight);
                    active_workers.spawn(async move {
                        struct ResetFlag(Arc<AtomicBool>);
                        impl Drop for ResetFlag {
                            fn drop(&mut self) {
                                self.0.store(false, Ordering::Release);
                            }
                        }
                        let _reset = ResetFlag(flag);
                        if let Err(err) =
                            generate_daily_digests_for_all_tenants(&digest_state, &digest_shutdown)
                                .await
                        {
                            warn!("lumid scheduled daily digest sweep error: {}", err);
                        }
                    });
                }
                if let Err(err) = dispatch_due_tick(
                    &state,
                    &mut round_robin_cursor,
                    &worker_sem,
                    &mut active_workers,
                    &shutdown_rx,
                ).await {
                    warn!("lumid scheduler tick error: {}", err);
                }
            }
        }
    }

    let drain = async { while active_workers.join_next().await.is_some() {} };
    if tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, drain)
        .await
        .is_err()
    {
        active_workers.abort_all();
    }
    info!("lumid 24/7 background scheduler shut down cleanly");
}

async fn dispatch_due_tick(
    state: &Arc<AppState>,
    round_robin_cursor: &mut usize,
    worker_sem: &Arc<Semaphore>,
    active_workers: &mut JoinSet<()>,
    shutdown_rx: &watch::Receiver<bool>,
) -> lumi_core::LumiResult<()> {
    if worker_sem.available_permits() == 0 {
        return Ok(());
    }

    let st_users = Arc::clone(state);
    let mut users = tokio::task::spawn_blocking(move || st_users.control.list_users())
        .await
        .map_err(|e| lumi_core::LumiError::new(lumi_core::ErrorCode::Internal, e.to_string()))??;

    if users.is_empty() {
        return Ok(());
    }

    // Rotate starting tenant each tick so large accounts can never starve smaller accounts.
    let offset = *round_robin_cursor % users.len();
    users.rotate_left(offset);
    *round_robin_cursor = round_robin_cursor.wrapping_add(1);

    // Interleave due targets round-robin across tenants before dispatching to bounded workers.
    let mut per_tenant_queues = Vec::with_capacity(users.len());
    for user in users {
        if *shutdown_rx.borrow() {
            return Ok(());
        }
        let st_open = Arc::clone(state);
        let uid = user.id.clone();
        let Ok(Ok(store)) = tokio::task::spawn_blocking(move || st_open.user_store(&uid)).await
        else {
            continue;
        };
        let Ok(due) = state
            .ingestor
            .list_unscheduled_due_targets(&user.id, Arc::clone(&store), MAX_SOURCES_PER_TENANT_TICK)
            .await
        else {
            continue;
        };
        if !due.is_empty() {
            let policy = if user.role == lumi_core::models::UserRole::Admin {
                lumi_core::net::AllowlistPolicy::PermitOperatorAllowlist
            } else {
                lumi_core::net::AllowlistPolicy::PublicOnly
            };
            per_tenant_queues.push((user.id, store, policy, due.into_iter()));
        }
    }

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let mut dispatched_any_in_round = false;
        for (uid, store, policy, queue) in &mut per_tenant_queues {
            let Ok(permit) = Arc::clone(worker_sem).try_acquire_owned() else {
                return Ok(());
            };
            let Some(target) = queue.next() else {
                drop(permit);
                continue;
            };
            dispatched_any_in_round = true;
            let ingestor = Arc::clone(&state.ingestor);
            let scope = uid.clone();
            let st = Arc::clone(store);
            let tenant_policy = *policy;
            active_workers.spawn(async move {
                let _permit = permit;
                if let Some(outcome) = ingestor
                    .refresh_scheduled_target_with_policy(&scope, st, target, tenant_policy)
                    .await
                {
                    debug!(
                        "lumid scheduled poll finished: source={} outcome={:?} ingested={}",
                        outcome.source_id, outcome.outcome, outcome.ingested_count
                    );
                }
            });
        }
        if !dispatched_any_in_round {
            break;
        }
    }

    Ok(())
}

async fn gc_all_tenant_orphan_staging(
    state: &Arc<AppState>,
    shutdown_rx: &watch::Receiver<bool>,
) -> lumi_core::LumiResult<()> {
    let st_users = Arc::clone(state);
    let users = tokio::task::spawn_blocking(move || st_users.control.list_users())
        .await
        .map_err(|e| lumi_core::LumiError::new(lumi_core::ErrorCode::Internal, e.to_string()))??;

    for user in users {
        if *shutdown_rx.borrow() {
            break;
        }
        let st = Arc::clone(state);
        let uid = user.id;
        let _ = tokio::task::spawn_blocking(move || -> lumi_core::LumiResult<()> {
            let tenant = st.tenant(&uid)?;
            let removed = tenant
                .cas
                .gc_orphan_staging(&tenant.store, DEFAULT_ORPHAN_STAGING_TTL_MS)?;
            if removed > 0 {
                info!(user_id = %uid, removed, "GC cleaned stale CAS upload staging artifacts");
            }
            Ok(())
        })
        .await;
    }
    Ok(())
}

async fn generate_daily_digests_for_all_tenants(
    state: &Arc<AppState>,
    shutdown_rx: &watch::Receiver<bool>,
) -> lumi_core::LumiResult<()> {
    let st_users = Arc::clone(state);
    let users = tokio::task::spawn_blocking(move || st_users.control.list_users())
        .await
        .map_err(|e| lumi_core::LumiError::new(lumi_core::ErrorCode::Internal, e.to_string()))??;

    let req = GenerateDailyDigestRequest {
        digest_date: None,
        force: false,
        provider_id: None,
    };

    for user in users {
        if *shutdown_rx.borrow() {
            break;
        }
        let st_open = Arc::clone(state);
        let uid = user.id.clone();
        let tenant = match tokio::task::spawn_blocking(move || st_open.tenant(&uid)).await {
            Ok(Ok(ctx)) => ctx,
            Ok(Err(err)) => {
                warn!(user_id = %user.id, error = %err, "Failed to open tenant for daily digest");
                continue;
            }
            Err(err) => {
                warn!(user_id = %user.id, error = %err, "Daily digest tenant task failed");
                continue;
            }
        };

        let view = FencedStoreView::new(&tenant.store);
        match generate_daily_digest(&view, &state.ai, &tenant.vault, false, &req).await {
            Ok(record) => {
                debug!(
                    user_id = %user.id,
                    digest_date = %record.digest_date,
                    statements = record.statements.len(),
                    "Ensured deterministic UTC daily digest"
                );
            }
            Err(err) => {
                warn!(
                    user_id = %user.id,
                    error = %err,
                    "Scheduled daily digest generation failed"
                );
            }
        }
    }

    Ok(())
}
