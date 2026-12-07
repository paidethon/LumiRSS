mod routes;
mod scheduler;
mod tenant;

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tokio::sync::watch;
use tower_http::trace::TraceLayer;
use tracing::info;

use crate::routes::build_router;
use crate::tenant::AppState;

#[derive(Debug, Parser)]
#[command(
    name = "lumid",
    version,
    about = "LumiRSS v3 single-binary self-hosted server"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the single-binary HTTP API, embedded Web/PWA client, and background scheduler
    Serve {
        #[arg(long, env = "LUMID_BIND", default_value = "0.0.0.0:8080")]
        bind: SocketAddr,
        #[arg(long, env = "LUMID_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "lumid=info,tower_http=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let (bind, data_dir) = match cli.command {
        Some(Commands::Serve { bind, data_dir }) => (bind, data_dir),
        None => ("0.0.0.0:8080".parse()?, PathBuf::from("./data")),
    };

    let state = AppState::open(&data_dir)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let sched_state = state.clone();
    let sched_handle = tokio::spawn(async move {
        scheduler::run_scheduler(sched_state, shutdown_rx).await;
    });

    let data_root_display = state.data_dir().display().to_string();
    let app = build_router(state).layer(TraceLayer::new_for_http());
    let listener = tokio::net::TcpListener::bind(bind).await?;
    info!(
        "lumid listening on http://{} (data_dir={})",
        bind, data_root_display
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = shutdown_tx.send(true);
        })
        .await?;

    let _ = sched_handle.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{header, Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use lumi_core::models::{
        AuthSuccessResponse, BootstrapStatus, CommitBatchRequest, DocumentKind, DomainCommand,
        InviteCreatedResponse, WorkspaceSnapshot,
    };
    use tempfile::tempdir;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn full_multi_account_isolation_and_csrf_e2e() {
        let dir = tempdir().unwrap();
        let state = AppState::open(dir.path()).unwrap();
        let app = build_router(state);

        // 1. Fresh instance needs setup
        let res = app
            .clone()
            .oneshot(
                Request::get("/api/v1/bootstrap")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let boot: BootstrapStatus =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(boot.needs_setup);

        // 2. Setup initial admin
        let res = app
            .clone()
            .oneshot(
                Request::post("/api/v1/auth/setup")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"username":"zephyr","password":"admin-password-123"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let admin_auth: AuthSuccessResponse =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();

        // 3. Cross-origin cookie mutation is blocked by CSRF guard
        let csrf_res = app
            .clone()
            .oneshot(
                Request::post("/api/v1/admin/invites")
                    .header(
                        header::COOKIE,
                        format!("lumi_session={}", admin_auth.session_token),
                    )
                    .header(header::HOST, "lumi.local")
                    .header(header::ORIGIN, "https://evil.example")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"note":"evil"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_res.status(), StatusCode::FORBIDDEN);

        // 4. Create one-time invite as admin
        let inv_res = app
            .clone()
            .oneshot(
                Request::post("/api/v1/admin/invites")
                    .header(
                        header::AUTHORIZATION,
                        format!("Bearer {}", admin_auth.session_token),
                    )
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"note":"Alice Account","expires_in_hours":48}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(inv_res.status(), StatusCode::CREATED);
        let invite: InviteCreatedResponse =
            serde_json::from_slice(&inv_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();

        // 5. Activate member Alice
        let act_res = app
            .clone()
            .oneshot(
                Request::post("/api/v1/auth/activate")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "invite_code": invite.invite_code,
                            "username": "alice",
                            "password": "alice-password-123"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(act_res.status(), StatusCode::OK);
        let alice_auth: AuthSuccessResponse =
            serde_json::from_slice(&act_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();

        // 6. Admin commits a private document; Alice's physical SQLite store must NOT see it
        let commit_payload = CommitBatchRequest {
            commands: vec![DomainCommand::IngestDocument {
                id: "doc_secret_admin".into(),
                source_id: None,
                kind: DocumentKind::LibraryItem,
                canonical_url: None,
                title: "Zephyr Private Research Memo".into(),
                author: Some("Zephyr".into()),
                summary: "Confidential architecture notes".into(),
                content_html: "<p>Top secret memo.</p>".into(),
                plain_text: "Top secret memo.".into(),
                published_at: 1_700_000_123_000,
            }],
        };
        let c_res = app
            .clone()
            .oneshot(
                Request::post("/api/v1/events/commit")
                    .header(
                        header::AUTHORIZATION,
                        format!("Bearer {}", admin_auth.session_token),
                    )
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_string(&commit_payload).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(c_res.status(), StatusCode::OK);

        let alice_ws_res = app
            .clone()
            .oneshot(
                Request::get("/api/v1/workspace")
                    .header(
                        header::AUTHORIZATION,
                        format!("Bearer {}", alice_auth.session_token),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let alice_ws: WorkspaceSnapshot =
            serde_json::from_slice(&alice_ws_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(
            alice_ws
                .documents
                .iter()
                .all(|d| d.id != "doc_secret_admin"),
            "Alice must never see Zephyr's private documents"
        );
    }
}
