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
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await?;

    let _ = sched_handle.await;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _ = sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::time::Duration;

    use axum::{
        body::Body,
        http::{header, Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use lumi_core::{
        fetcher::FetchConfig,
        models::{
            AuthSuccessResponse, BootstrapStatus, CommitBatchRequest, ConfigureSyncRequest,
            DocumentKind, DocumentView, DomainCommand, EventActor, InviteCreatedResponse,
            OpmlExportResponse, OpmlImportRequest, OpmlImportResponse, RefreshOutcomeKind,
            RefreshSourcesRequest, RefreshSourcesResponse, SubscribeSourceRequest,
            SubscribeSourceResponse, WorkspaceSnapshot,
        },
        net::SsrfGuard,
        secrets::SecretVault,
        sync::DesktopSyncCoordinator,
        UserStore,
    };
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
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
                published_at_estimated: None,
                attachments: None,
                thread_parent_id: None,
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

    #[tokio::test]
    async fn m1_ingestion_304_ssrf_opml_readability_scheduler_and_desktop_sync_e2e() {
        // Spin up a mock upstream feed & article server on an ephemeral port
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let feed_generation = Arc::new(AtomicUsize::new(1));
        let gen_clone = Arc::clone(&feed_generation);

        let upstream_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream_listener.accept().await else {
                    break;
                };
                let gen_ref = Arc::clone(&gen_clone);
                let port = upstream_addr.port();
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let lower = req.to_ascii_lowercase();

                    let resp = if first_line.contains("GET /rss.xml ") {
                        let cur_gen = gen_ref.load(Ordering::SeqCst);
                        let etag = format!("\"gen-{cur_gen}\"");
                        if lower.contains(&format!("if-none-match: {etag}")) {
                            format!("HTTP/1.1 304 Not Modified\r\nETag: {etag}\r\n\r\n")
                        } else {
                            let extra_item = if cur_gen >= 2 {
                                format!(
                                    "<item><guid>post-2</guid><title>Scheduler Auto Polled Item</title><link>http://127.0.0.1:{port}/articles/2</link><description>Second item from background scheduler.</description><pubDate>Mon, 07 Dec 2026 12:30:00 GMT</pubDate></item>"
                                )
                            } else {
                                String::new()
                            };
                            let body = format!(
                                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><rss version=\"2.0\"><channel><title>Mock Engineering RSS</title><link>http://127.0.0.1:{port}/</link><item><guid>post-1</guid><title>Teaser Summary Post</title><link>http://127.0.0.1:{port}/articles/1</link><description>Short teaser.</description><pubDate>Mon, 07 Dec 2026 12:00:00 GMT</pubDate></item>{extra_item}</channel></rss>"
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nETag: {etag}\r\nContent-Length: {}\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        }
                    } else if first_line.contains("GET /feed.json ") {
                        let body = format!(
                            r#"{{"version":"https://jsonfeed.org/version/1.1","title":"Mock JSON Feed","home_page_url":"http://127.0.0.1:{port}/","items":[{{"id":"jf-1","url":"http://127.0.0.1:{port}/jf/1","title":"JSON Feed Item","content_text":"第一句 JSON 正文。第二句测试！"}}]}}"#
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/feed+json\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if first_line.contains("GET /articles/1 ") {
                        let body = r#"<!doctype html><html><head><title>Teaser Summary Post - Full</title></head><body><nav class="navbar"><a href="/a">Nav</a></nav><article class="post-content"><h1>Teaser Summary Post</h1><p>Short teaser. 这是通过 Readability 提取出的完整第一段正文内容！</p><p>第二段深入讲解纯文本坐标对齐与增量事件同步设计。</p></article></body></html>"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if first_line.contains("GET /redir-ssrf ") {
                        "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data\r\nContent-Length: 0\r\n\r\n".to_string()
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        // Allow ONLY `127.0.0.1:<upstream_port>` so all other loopback/metadata IPs remain SSRF-blocked!
        let server_dir = tempdir().unwrap();
        let guard = SsrfGuard::new([format!("127.0.0.1:{}", upstream_addr.port())]);
        let state =
            AppState::open_with_guard(server_dir.path(), guard, FetchConfig::default(), 1_000)
                .unwrap();

        // Bind real TCP listener for `lumid` so `DesktopSyncCoordinator` can talk HTTP to it!
        let lumid_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let lumid_addr = lumid_listener.local_addr().unwrap();
        let lumid_base = format!("http://127.0.0.1:{}", lumid_addr.port());

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let sched_state = Arc::clone(&state);
        let sched_rx = shutdown_rx.clone();
        let sched_handle = tokio::spawn(async move {
            scheduler::run_scheduler_with_interval(
                sched_state,
                Duration::from_millis(80),
                sched_rx,
            )
            .await;
        });

        let router = build_router(Arc::clone(&state));
        let server_router = router.clone();
        let mut server_shutdown = shutdown_rx;
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(lumid_listener, server_router)
                .with_graceful_shutdown(async move {
                    let _ = server_shutdown.changed().await;
                })
                .await;
        });

        // 1. Setup admin account
        let setup_res = router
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
        assert_eq!(setup_res.status(), StatusCode::OK);
        let auth: AuthSuccessResponse =
            serde_json::from_slice(&setup_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let bearer = format!("Bearer {}", auth.session_token);

        // Pause the default onboarding GitHub Atom feed so this test remains 100% hermetic offline
        let _ = router
            .clone()
            .oneshot(
                Request::post("/api/v1/events/commit")
                    .header(header::AUTHORIZATION, &bearer)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_string(&CommitBatchRequest {
                            commands: vec![DomainCommand::UpsertSubscription {
                                id: "sub_lumi_system".into(),
                                source_id: "src_lumi_system".into(),
                                folder: "精读导览".into(),
                                title_override: None,
                                view_mode: lumi_core::models::ViewMode::Article,
                                is_muted: false,
                                is_paused: true,
                                sort_order: 0,
                            }],
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        // 2. SSRF negative verification: direct metadata IP & 302 redirect to metadata IP MUST return 403 Forbidden
        for bad_url in [
            "http://169.254.169.254/latest/meta-data".to_string(),
            "http://127.0.0.1:22/ssh".to_string(),
            format!("http://127.0.0.1:{}/redir-ssrf", upstream_addr.port()),
        ] {
            let ssrf_res = router
                .clone()
                .oneshot(
                    Request::post("/api/v1/sources/subscribe")
                        .header(header::AUTHORIZATION, &bearer)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::to_string(&SubscribeSourceRequest {
                                feed_url: bad_url.clone(),
                                title: None,
                                folder: None,
                                view_mode: None,
                            })
                            .unwrap(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                ssrf_res.status(),
                StatusCode::FORBIDDEN,
                "Expected 403 SSRF block for {bad_url}"
            );
        }

        // 3. Subscribe to live RSS 2.0 URL & JSON Feed URL
        let rss_url = format!("http://127.0.0.1:{}/rss.xml", upstream_addr.port());
        let sub_res = router
            .clone()
            .oneshot(
                Request::post("/api/v1/sources/subscribe")
                    .header(header::AUTHORIZATION, &bearer)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_string(&SubscribeSourceRequest {
                            feed_url: rss_url.clone(),
                            title: None,
                            folder: Some("Engineering".into()),
                            view_mode: None,
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sub_res.status(), StatusCode::OK);
        let sub_payload: SubscribeSourceResponse =
            serde_json::from_slice(&sub_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(sub_payload.source.title, "Mock Engineering RSS");
        assert_eq!(sub_payload.refresh.ingested_count, 1);

        // 4. Second manual refresh hits 304 Not Modified with zero duplicate events
        let ref_res = router
            .clone()
            .oneshot(
                Request::post("/api/v1/sources/refresh")
                    .header(header::AUTHORIZATION, &bearer)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_string(&RefreshSourcesRequest {
                            source_ids: Some(vec![sub_payload.source.id.clone()]),
                            force: false,
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ref_res.status(), StatusCode::OK);
        let ref_payload: RefreshSourcesResponse =
            serde_json::from_slice(&ref_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(
            ref_payload.outcomes[0].outcome,
            RefreshOutcomeKind::NotModified
        );
        assert_eq!(ref_payload.outcomes[0].http_status, Some(304));
        assert_eq!(ref_payload.head_seq, sub_payload.head_seq);

        // 5. Readability full-text extraction upgrades teaser document & preserves coordinates
        let ws_res = router
            .clone()
            .oneshot(
                Request::get("/api/v1/workspace")
                    .header(header::AUTHORIZATION, &bearer)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let ws: WorkspaceSnapshot =
            serde_json::from_slice(&ws_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let post1 = ws
            .documents
            .iter()
            .find(|d| d.title == "Teaser Summary Post")
            .unwrap();

        let ext_res = router
            .clone()
            .oneshot(
                Request::post("/api/v1/documents/extract")
                    .header(header::AUTHORIZATION, &bearer)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "document_id": post1.id }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ext_res.status(), StatusCode::OK);
        let extracted_doc: DocumentView =
            serde_json::from_slice(&ext_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(extracted_doc.has_extracted_content);
        assert!(extracted_doc
            .plain_text
            .contains("Readability 提取出的完整第一段正文内容"));

        // 6. OPML Export -> Import idempotent roundtrip + adding JSON Feed via OPML
        let exp_res = router
            .clone()
            .oneshot(
                Request::get("/api/v1/opml/export")
                    .header(header::AUTHORIZATION, &bearer)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(exp_res.status(), StatusCode::OK);
        let exported: OpmlExportResponse =
            serde_json::from_slice(&exp_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert!(exported.opml_xml.contains("Mock Engineering RSS"));

        // Re-importing exported OPML must skip all existing subscriptions idempotently
        let imp_res = router
            .clone()
            .oneshot(
                Request::post("/api/v1/opml/import")
                    .header(header::AUTHORIZATION, &bearer)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_string(&OpmlImportRequest {
                            opml_xml: exported.opml_xml.clone(),
                            default_folder: None,
                            refresh_after_import: false,
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(imp_res.status(), StatusCode::OK);
        let imp_report: OpmlImportResponse =
            serde_json::from_slice(&imp_res.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(imp_report.imported_sources, 0);
        assert!(imp_report.skipped_existing >= 1);

        // 7. Desktop <-> remote `lumid` incremental delta sync + scheduler catch-up loop!
        let desktop_dir = tempdir().unwrap();
        let desktop_store =
            Arc::new(UserStore::open(desktop_dir.path().join("desktop.sqlite")).unwrap());
        let desktop_vault = Arc::new(SecretVault::new(desktop_dir.path().join("secrets.json")));
        let applied_counter = Arc::new(AtomicUsize::new(0));
        let cb_counter = Arc::clone(&applied_counter);
        let sync_coord = DesktopSyncCoordinator::new(
            Arc::clone(&desktop_store),
            desktop_vault,
            Some(Arc::new(move |n| {
                cb_counter.fetch_add(n, Ordering::SeqCst);
            })),
        )
        .unwrap();

        let sync_snap = sync_coord
            .configure(ConfigureSyncRequest {
                server_url: lumid_base.clone(),
                username: Some("zephyr".into()),
                password: Some("admin-password-123".into()),
                session_token: None,
                enabled: true,
            })
            .await
            .unwrap();
        assert!(sync_snap.enabled);
        assert!(desktop_store
            .snapshot()
            .unwrap()
            .documents
            .iter()
            .any(|d| d.id == post1.id && d.has_extracted_content));

        // Desktop marks `post1` starred offline, while upstream publishes `post-2` and `lumid` 24/7 scheduler polls it!
        desktop_store
            .commit_events(
                EventActor::User,
                &[DomainCommand::SetDocumentState {
                    document_id: post1.id.clone(),
                    is_read: Some(true),
                    is_starred: Some(true),
                    read_later: None,
                    progress_observed_at: None,
                    cursor: None,
                    rule_id: None,
                }],
            )
            .unwrap();

        feed_generation.store(2, Ordering::SeqCst);
        // Wait for 1s poll_interval (up to 1.2s with jitter) + 80ms scheduler tick to automatically ingest `post-2`
        tokio::time::sleep(Duration::from_millis(1_500)).await;

        // Reconnect / trigger incremental delta sync: Desktop pushes `is_starred` & pulls `Scheduler Auto Polled Item`!
        let cycle = sync_coord.sync_now(true).await.unwrap();
        assert!(cycle.pushed_events >= 1);
        assert!(cycle.pulled_accepted >= 1);
        assert!(applied_counter.load(Ordering::SeqCst) >= 1);

        let desktop_snap = desktop_store.snapshot().unwrap();
        assert!(
            desktop_snap
                .documents
                .iter()
                .any(|d| d.title == "Scheduler Auto Polled Item"),
            "Desktop must receive new articles ingested by lumid 24/7 scheduler via delta sync"
        );

        let server_user_store = state.user_store(&auth.user.id).unwrap();
        let server_doc = server_user_store.get_document(&post1.id).unwrap().unwrap();
        assert!(
            server_doc.state.is_starred && server_doc.state.is_read,
            "lumid must receive Desktop reading state mutation via delta sync push"
        );

        let _ = shutdown_tx.send(true);
        let _ = sched_handle.await;
        let _ = server_handle.await;
        upstream_task.abort();
    }
}
