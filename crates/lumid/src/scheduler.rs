use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tracing::info;

use crate::tenant::AppState;

/// Background scheduler skeleton for 24/7 feed conditional-GET & scheduled maintenance (M1+).
pub async fn run_scheduler(_state: Arc<AppState>, mut shutdown_rx: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(Duration::from_secs(300));
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    info!("lumid background scheduler shutting down cleanly");
                    break;
                }
            }
            _ = ticker.tick() => {
                tracing::debug!("lumid background scheduler heartbeat");
            }
        }
    }
}
