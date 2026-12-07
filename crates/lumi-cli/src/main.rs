use std::path::PathBuf;

use clap::{Parser, Subcommand};
use lumi_core::{
    models::{CreateInviteRequest, UserRole},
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

fn main() -> anyhow::Result<()> {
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
