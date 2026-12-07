use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use lumi_core::{
    blobs::CasBlobStore,
    capture::list_site_catalog,
    dictionary,
    discovery::DiscoveryOptions,
    e2ee::E2eeSyncCoordinator,
    fetcher::FetchConfig,
    ingest::IngestionCoordinator,
    library::{default_mime_for_format, detect_library_format, import_library_file},
    models::{
        ApplyFilterRulesRequest, ConfigureE2eeRequest, CreateInviteRequest, E2eeBackendKind,
        EventActor, ImportDictionaryRequest, ImportLibraryFileRequest, OpmlImportRequest,
        PreviewCaptureRequest, RefreshSourcesRequest, ReviewVocabCardRequest,
        RotateE2eePassphraseRequest, SiteCaptureRule, SiteDiscoverRequest, SubscribeSourceRequest,
        TranslateBlocksRequest, UnlockE2eeRequest, UserRole, VocabReviewRating,
    },
    net::{AllowlistPolicy, SsrfGuard},
    secrets::SecretVault,
    translation::TranslationService,
    vocab::{self, UpsertVocabCardInput},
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
    /// Bookshelf unification: import EPUB / PDF / Markdown / RFC822 .eml files & inspect chapters
    Library {
        #[command(subcommand)]
        action: LibraryAction,
    },
    /// Offline dictionary lookup and TSV / CSV / JSON corpus import
    Dictionary {
        #[command(subcommand)]
        action: DictionaryAction,
    },
    /// FSRS-5 vocabulary deck inspection, card creation, and spaced-repetition review
    Vocab {
        #[command(subcommand)]
        action: VocabAction,
    },
    /// Non-destructive paragraph-level bilingual translation over unified coordinates
    Translate {
        document_id: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long, default_value_t = 0)]
        chapter_index: u32,
        #[arg(long, value_delimiter = ',', default_value = "0")]
        blocks: Vec<u32>,
        #[arg(long, default_value = "zh-CN")]
        target_lang: String,
        #[arg(long)]
        provider_id: Option<String>,
    },
    /// Zero-knowledge lock-free E2EE vault setup, passphrase rotation, and WebDAV / S3 sync
    E2ee {
        #[command(subcommand)]
        action: E2eeAction,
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

#[derive(Debug, Subcommand)]
enum LibraryAction {
    /// Import an EPUB 2/3, PDF, Markdown, or RFC 822 (.eml) file into CAS + event-sourced bookshelf
    Import {
        file: PathBuf,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        blobs_dir: Option<PathBuf>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        folder: Option<String>,
    },
    /// List chapter summaries (or inspect a specific chapter) of an imported library document
    Chapters {
        document_id: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        chapter: Option<u32>,
    },
}

#[derive(Debug, Subcommand)]
enum DictionaryAction {
    /// Look up a word or inflected surface form offline with morphological lemma fallback
    Lookup {
        query: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Import a TSV / StarDict TSV / ECDICT CSV / JSON dictionary corpus
    Import {
        file: PathBuf,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long, default_value = "tsv")]
        format: String,
    },
}

#[derive(Debug, Subcommand)]
enum VocabAction {
    /// Inspect aggregate FSRS-5 vocabulary deck statistics
    Stats {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
    /// List vocabulary cards ordered by due timestamp
    List {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        due_only: bool,
    },
    /// Add or update a deterministic coordinate-anchored vocabulary card
    Add {
        word: String,
        definition: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long, default_value = "en")]
        lang: String,
        #[arg(long)]
        translation: Option<String>,
        #[arg(long)]
        context: Option<String>,
        #[arg(long)]
        document_id: Option<String>,
        #[arg(long, default_value_t = 0)]
        chapter_index: u32,
        #[arg(long, default_value_t = 0)]
        block_index: u32,
        #[arg(long, default_value_t = 0)]
        sentence_index: u32,
    },
    /// Record an FSRS-5 review rating (`again` | `hard` | `good` | `easy`) on a vocabulary card
    Review {
        card_id: String,
        #[arg(long, default_value = "good")]
        rating: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum E2eeAction {
    /// Inspect local E2EE vault configuration, lock status, and sync cursors
    Status {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
    },
    /// Initialize or configure an E2EE WebDAV / S3 / Memory sync vault
    Init {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long, default_value = "web_dav")]
        backend: String,
        #[arg(long, default_value = "")]
        endpoint_url: String,
        #[arg(long)]
        bucket_or_root: String,
        #[arg(long)]
        region: Option<String>,
        #[arg(long)]
        access_key: Option<String>,
        #[arg(long)]
        secret_key: Option<String>,
        #[arg(long)]
        passphrase: String,
        #[arg(long)]
        allow_private: bool,
    },
    /// Unlock the configured E2EE vault using its passphrase
    Unlock {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        passphrase: String,
    },
    /// Rotate the E2EE vault passphrase without re-encrypting historical packs or blobs
    RotatePassphrase {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        old_passphrase: String,
        #[arg(long)]
        new_passphrase: String,
    },
    /// Execute a lock-free zero-knowledge E2EE push/pull sync cycle
    Sync {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        blobs_dir: Option<PathBuf>,
        #[arg(long)]
        vault: Option<PathBuf>,
    },
}

fn default_sibling_path(db: &Path, child_name: &str) -> PathBuf {
    db.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(child_name)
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
                    "library_books": snap.library_metas.as_ref().map_or(0, Vec::len),
                    "vocab_cards": snap.vocab_cards.as_ref().map_or(0, Vec::len),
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
        Commands::Library { action } => match action {
            LibraryAction::Import {
                file,
                db,
                blobs_dir,
                title,
                author,
                folder,
            } => {
                let raw_bytes = std::fs::read(&file)?;
                let filename = file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("document")
                    .to_string();
                let fmt = detect_library_format(&filename, None, &raw_bytes)?;
                let mime = default_mime_for_format(fmt).to_string();
                let cas_root = blobs_dir.unwrap_or_else(|| default_sibling_path(&db, "blobs"));
                let store = UserStore::open(db)?;
                let cas = CasBlobStore::new(cas_root)?;
                let blob_meta = cas.put_verified_bytes(&store, &raw_bytes, &mime)?;
                let resp = import_library_file(
                    &store,
                    &cas,
                    &ImportLibraryFileRequest {
                        filename,
                        mime: Some(mime),
                        data_base64: None,
                        blob_sha256: Some(blob_meta.sha256),
                        title_override: title,
                        author_override: author,
                        folder,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
            LibraryAction::Chapters {
                document_id,
                db,
                chapter,
            } => {
                let store = UserStore::open(db)?;
                if let Some(chapter_idx) = chapter {
                    let view = store
                        .get_document_chapter(&document_id, chapter_idx)?
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Chapter {} not found for document {}",
                                chapter_idx,
                                document_id
                            )
                        })?;
                    println!("{}", serde_json::to_string_pretty(&view)?);
                } else {
                    let meta = store.get_library_document_meta(&document_id)?;
                    let chapters = store.list_document_chapter_summaries(&document_id)?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "document_id": document_id,
                            "meta": meta,
                            "chapters": chapters,
                        }))?
                    );
                }
            }
        },
        Commands::Dictionary { action } => match action {
            DictionaryAction::Lookup { query, db, limit } => {
                let store = UserStore::open(db)?;
                let resp = dictionary::lookup_word(&store, &query, limit)?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
            DictionaryAction::Import { file, db, format } => {
                let content = std::fs::read_to_string(file)?;
                let store = UserStore::open(db)?;
                let resp = dictionary::import_dictionary_corpus(
                    &store,
                    &ImportDictionaryRequest { format, content },
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
        },
        Commands::Vocab { action } => match action {
            VocabAction::Stats { db } => {
                let store = UserStore::open(db)?;
                let stats = vocab::get_vocab_stats(&store, lumi_core::db::now_ms())?;
                println!("{}", serde_json::to_string_pretty(&stats)?);
            }
            VocabAction::List { db, due_only } => {
                let store = UserStore::open(db)?;
                let cutoff = if due_only {
                    Some(lumi_core::db::now_ms())
                } else {
                    None
                };
                let cards = vocab::list_vocab_cards(&store, cutoff)?;
                println!("{}", serde_json::to_string_pretty(&cards)?);
            }
            VocabAction::Add {
                word,
                definition,
                db,
                lang,
                translation,
                context,
                document_id,
                chapter_index,
                block_index,
                sentence_index,
            } => {
                let store = UserStore::open(db)?;
                let cmd = vocab::try_build_upsert_vocab_command(&UpsertVocabCardInput {
                    word: &word,
                    lang: &lang,
                    phonetic: None,
                    definition: &definition,
                    translation: translation.as_deref(),
                    document_id: document_id.as_deref(),
                    chapter_index,
                    block_index,
                    sentence_index,
                    context_sentence: context.as_deref().unwrap_or(&word),
                    source_title: None,
                    now_ms: lumi_core::db::now_ms(),
                })?;
                let batch = store.commit_events(EventActor::User, &[cmd])?;
                println!("{}", serde_json::to_string_pretty(&batch)?);
            }
            VocabAction::Review {
                card_id,
                rating,
                db,
            } => {
                let store = UserStore::open(db)?;
                let parsed_rating = match rating.trim().to_ascii_lowercase().as_str() {
                    "again" | "1" => VocabReviewRating::Again,
                    "hard" | "2" => VocabReviewRating::Hard,
                    "good" | "3" => VocabReviewRating::Good,
                    "easy" | "4" => VocabReviewRating::Easy,
                    other => anyhow::bail!(
                        "Invalid rating '{}': expected again | hard | good | easy",
                        other
                    ),
                };
                let resp = vocab::commit_vocab_review(
                    &store,
                    &ReviewVocabCardRequest {
                        card_id,
                        rating: parsed_rating,
                        now_ms: None,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
        },
        Commands::Translate {
            document_id,
            db,
            vault,
            chapter_index,
            blocks,
            target_lang,
            provider_id,
        } => {
            let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
            let store = Arc::new(UserStore::open(db)?);
            let secret_vault = Arc::new(SecretVault::new(vault_path));
            let translator = TranslationService::new(SsrfGuard::default());
            let resp = translator
                .translate_blocks(
                    store,
                    secret_vault,
                    true,
                    TranslateBlocksRequest {
                        document_id,
                        chapter_index,
                        block_indices: blocks,
                        target_lang,
                        provider_id,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
        Commands::E2ee { action } => match action {
            E2eeAction::Status { db, vault } => {
                let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                let store = UserStore::open(db)?;
                let secret_vault = SecretVault::new(vault_path);
                let coordinator = E2eeSyncCoordinator::new(SsrfGuard::default());
                let snap = coordinator.status(&store, &secret_vault)?;
                println!("{}", serde_json::to_string_pretty(&snap)?);
            }
            E2eeAction::Init {
                db,
                vault,
                backend,
                endpoint_url,
                bucket_or_root,
                region,
                access_key,
                secret_key,
                passphrase,
                allow_private,
            } => {
                let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                let store = Arc::new(UserStore::open(db)?);
                let secret_vault = Arc::new(SecretVault::new(vault_path));
                let coordinator = E2eeSyncCoordinator::new(SsrfGuard::default());
                let snap = coordinator
                    .configure(
                        store,
                        secret_vault,
                        ConfigureE2eeRequest {
                            enabled: true,
                            backend: E2eeBackendKind::parse(&backend),
                            endpoint_url,
                            bucket_or_root,
                            region,
                            access_key_or_user: access_key,
                            secret_key_or_password: secret_key,
                            passphrase: Some(passphrase),
                            allow_private_endpoint: allow_private,
                        },
                        true,
                        None,
                    )
                    .await?;
                println!("{}", serde_json::to_string_pretty(&snap)?);
            }
            E2eeAction::Unlock {
                db,
                vault,
                passphrase,
            } => {
                let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                let store = Arc::new(UserStore::open(db)?);
                let secret_vault = Arc::new(SecretVault::new(vault_path));
                let coordinator = E2eeSyncCoordinator::new(SsrfGuard::default());
                let snap = coordinator
                    .unlock(store, secret_vault, UnlockE2eeRequest { passphrase })
                    .await?;
                println!("{}", serde_json::to_string_pretty(&snap)?);
            }
            E2eeAction::RotatePassphrase {
                db,
                vault,
                old_passphrase,
                new_passphrase,
            } => {
                let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                let store = Arc::new(UserStore::open(db)?);
                let secret_vault = Arc::new(SecretVault::new(vault_path));
                let coordinator = E2eeSyncCoordinator::new(SsrfGuard::default());
                let snap = coordinator
                    .rotate_passphrase(
                        store,
                        secret_vault,
                        RotateE2eePassphraseRequest {
                            old_passphrase,
                            new_passphrase,
                        },
                        None,
                    )
                    .await?;
                println!("{}", serde_json::to_string_pretty(&snap)?);
            }
            E2eeAction::Sync {
                db,
                blobs_dir,
                vault,
            } => {
                let cas_root = blobs_dir.unwrap_or_else(|| default_sibling_path(&db, "blobs"));
                let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                let store = Arc::new(UserStore::open(db)?);
                let cas = Arc::new(CasBlobStore::new(cas_root)?);
                let secret_vault = Arc::new(SecretVault::new(vault_path));
                let coordinator = E2eeSyncCoordinator::new(SsrfGuard::default());
                let report = coordinator.sync_now(store, cas, secret_vault).await?;
                println!("{}", serde_json::to_string_pretty(&report)?);
            }
        },
    }
    Ok(())
}
