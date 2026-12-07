use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use lumi_core::{
    capture::list_site_catalog,
    discovery::DiscoveryOptions,
    fetcher::FetchConfig,
    ingest::IngestionCoordinator,
    models::{
        ApplyFilterRulesRequest, CreateInviteRequest, OpmlImportRequest, PreviewCaptureRequest,
        RefreshSourcesRequest, SiteCaptureRule, SiteDiscoverRequest, SubscribeSourceRequest,
        UserRole,
    },
    net::{AllowlistPolicy, SsrfGuard},
    ControlStore, UserStore,
};

#[derive(Debug, Parser)]
#[command(
    name = "lumi",
    version,
    about = "LumiRSS headless CLI over lumi-core SQLite stores"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Inspect local or per-user reading database summary
    Stats {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
    /// Run FTS5 trigram + fallback search directly against a reading database
    Search {
        query: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Deterministically rebuild all projections and FTS index from domain_events
    Rebuild {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
    /// Run 4-stage zero-RSSHub site feed & declarative capture auto-discovery
    Discover {
        url: String,
        #[arg(long)]
        rsshub_base: Option<String>,
    },
    /// Preview a declarative CSS capture rule against a live web page
    PreviewCapture {
        #[arg(long)]
        url: String,
        #[arg(long)]
        item_selector: String,
        #[arg(long)]
        title_selector: Option<String>,
        #[arg(long)]
        link_selector: Option<String>,
        #[arg(long)]
        summary_selector: Option<String>,
        #[arg(long)]
        use_json_ld: bool,
        #[arg(long, default_value_t = 20)]
        max_items: u32,
    },
    /// List built-in declarative Site Catalog templates
    Catalog,
    /// Inspect or batch-apply event-sourced IF-THEN filter rules
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// Subscribe to a live RSS / Atom / JSON Feed URL and ingest its articles immediately
    Subscribe {
        feed_url: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        folder: Option<String>,
        #[arg(long)]
        title: Option<String>,
    },
    /// Refresh all active (or specified) feed sources in a reading database
    Refresh {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        source_id: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Import an OPML 2.0 subscription file idempotently
    ImportOpml {
        file: PathBuf,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        refresh: bool,
    },
    /// Export subscriptions to OPML 2.0 XML
    ExportOpml {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Mint a one-time member invite code from a lumid data directory
    CreateInvite {
        #[arg(long, default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long)]
        note: Option<String>,
        #[arg(long, default_value_t = 72)]
        hours: u32,
    },
}

#[derive(Debug, Subcommand)]
enum RulesAction {
    /// List all stored IF-THEN filter rules and their validation status
    List {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
    /// Evaluate and commit diff-only IF-THEN filter rule actions across existing documents
    Apply {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Stats { db } => {
            let store = UserStore::open(db)?;
            let snap = store.snapshot()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "head_seq": snap.head_seq,
                    "sources": snap.sources.len(),
                    "subscriptions": snap.subscriptions.len(),
                    "documents": snap.documents.len(),
                    "annotations": snap.annotations.len(),
                    "capture_rules": snap.capture_rules.as_ref().map_or(0, Vec::len),
                    "filter_rules": snap.filter_rules.as_ref().map_or(0, Vec::len),
                }))?
            );
        }
        Commands::Search { query, db, limit } => {
            let store = UserStore::open(db)?;
            let hits = store.search(&query, limit)?;
            println!("{}", serde_json::to_string_pretty(&hits)?);
        }
        Commands::Rebuild { db } => {
            let store = UserStore::open(db)?;
            let report = store.rebuild_projections()?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::Discover { url, rsshub_base } => {
            let ingestor = IngestionCoordinator::new(SsrfGuard::default(), FetchConfig::default())?;
            let resp = ingestor
                .discover_site(
                    SiteDiscoverRequest {
                        url,
                        rsshub_base_url: rsshub_base.clone(),
                    },
                    DiscoveryOptions {
                        configured_rsshub_base_url: rsshub_base,
                        allow_client_rsshub_override: true,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
        Commands::PreviewCapture {
            url,
            item_selector,
            title_selector,
            link_selector,
            summary_selector,
            use_json_ld,
            max_items,
        } => {
            let ingestor = IngestionCoordinator::new(SsrfGuard::default(), FetchConfig::default())?;
            let rule = SiteCaptureRule {
                list_url: url,
                item_selector,
                title_selector,
                title_attr: None,
                link_selector,
                link_attr: Some("href".into()),
                summary_selector,
                summary_attr: None,
                content_selector: None,
                author_selector: None,
                author_attr: None,
                published_selector: None,
                published_attr: None,
                image_selector: Some("img".into()),
                image_attr: Some("src".into()),
                media_selector: None,
                media_attr: None,
                thread_parent_selector: None,
                thread_parent_attr: None,
                use_json_ld,
                max_items,
            };
            let resp = ingestor
                .preview_capture(PreviewCaptureRequest { rule }, AllowlistPolicy::PublicOnly)
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
        Commands::Catalog => {
            println!("{}", serde_json::to_string_pretty(&list_site_catalog())?);
        }
        Commands::Rules { action } => match action {
            RulesAction::List { db } => {
                let store = UserStore::open(db)?;
                let rules = store.list_filter_rules()?;
                println!("{}", serde_json::to_string_pretty(&rules)?);
            }
            RulesAction::Apply { db } => {
                let store = UserStore::open(db)?;
                let report = store.apply_filter_rules(&ApplyFilterRulesRequest::default())?;
                println!("{}", serde_json::to_string_pretty(&report)?);
            }
        },
        Commands::Subscribe {
            feed_url,
            db,
            folder,
            title,
        } => {
            let store = Arc::new(UserStore::open(db)?);
            let ingestor = IngestionCoordinator::new(SsrfGuard::default(), FetchConfig::default())?;
            let resp = ingestor
                .subscribe_and_fetch(
                    "cli",
                    store,
                    SubscribeSourceRequest {
                        feed_url,
                        title,
                        folder,
                        view_mode: None,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
        Commands::Refresh {
            db,
            source_id,
            force,
        } => {
            let store = Arc::new(UserStore::open(db)?);
            let ingestor = IngestionCoordinator::new(SsrfGuard::default(), FetchConfig::default())?;
            let resp = ingestor
                .refresh_sources(
                    "cli",
                    store,
                    RefreshSourcesRequest {
                        source_ids: source_id.map(|id| vec![id]),
                        force,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
        Commands::ImportOpml { file, db, refresh } => {
            let opml_xml = std::fs::read_to_string(file)?;
            let store = Arc::new(UserStore::open(db)?);
            let ingestor = IngestionCoordinator::new(SsrfGuard::default(), FetchConfig::default())?;
            let resp = ingestor
                .import_opml(
                    "cli",
                    store,
                    OpmlImportRequest {
                        opml_xml,
                        default_folder: None,
                        refresh_after_import: refresh,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
        Commands::ExportOpml { db, output } => {
            let store = Arc::new(UserStore::open(db)?);
            let ingestor = IngestionCoordinator::new(SsrfGuard::default(), FetchConfig::default())?;
            let resp = ingestor.export_opml(store, "LumiRSS Subscriptions").await?;
            if let Some(out_path) = output {
                std::fs::write(&out_path, &resp.opml_xml)?;
                println!(
                    "Wrote {} subscriptions to {}",
                    resp.subscription_count,
                    out_path.display()
                );
            } else {
                print!("{}", resp.opml_xml);
            }
        }
        Commands::CreateInvite {
            data_dir,
            note,
            hours,
        } => {
            let control = ControlStore::open(data_dir.join("control.sqlite"))?;
            let users = control.list_users()?;
            let admin = users
                .iter()
                .find(|u| u.role == UserRole::Admin)
                .ok_or_else(|| anyhow::anyhow!("No admin user found; complete /setup first"))?;
            let created = control.create_invite(
                &admin.id,
                &CreateInviteRequest {
                    note,
                    expires_in_hours: Some(hours),
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&created)?);
        }
    }
    Ok(())
}
