use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use lumi_core::{
    agent::{AiProviderService, FencedStoreView, ScopedFencedView},
    backup,
    blobs::CasBlobStore,
    capture::list_site_catalog,
    dictionary,
    discovery::DiscoveryOptions,
    e2ee::E2eeSyncCoordinator,
    fetcher::FetchConfig,
    ingest::IngestionCoordinator,
    library::{default_mime_for_format, detect_library_format, import_library_file},
    mcp,
    models::{
        now_ms, AddPluginTrustRootRequest, AgentAskRequest, AgentCardsRequest, AgentSummaryRequest,
        ApplyFilterRulesRequest, Capability, ConfigureE2eeRequest, CreateInviteRequest,
        E2eeBackendKind, EvaluatePluginRequest, EventActor, ExportTargetKind,
        ExtractKnowledgeRequest, FenceAnchorPolicy, FenceStrictness, GenerateDailyDigestRequest,
        GrantPluginCapabilitiesRequest, ImportDictionaryRequest, ImportLibraryFileRequest,
        InstallPluginFromRegistryRequest, InstallPluginPackageRequest, InstallPluginRequest,
        McpAccessScope, OpmlImportRequest, PluginManifestV1, PluginPackageV1, PluginTrustRoot,
        PreviewCaptureRequest, RefreshSourcesRequest, ReviewVocabCardRequest,
        RotateE2eePassphraseRequest, RuntimeHabitat, SiteCaptureRule, SiteDiscoverRequest,
        SubscribeSourceRequest, SynthesisExportRequest, TranslateBlocksRequest, UnlockE2eeRequest,
        UpdateFenceSettingsRequest, UserRole, VocabReviewRating,
    },
    net::{AllowlistPolicy, SsrfGuard},
    plugin,
    secrets::SecretVault,
    synthesis,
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
    /// Hard spoiler-fence reading agent: summaries, character/concept cards, Q&A, and fence settings
    Agent {
        #[command(subcommand)]
        action: AgentAction,
    },
    /// Knowledge synthesis graph, fenced extraction, daily digests, and Obsidian/Markdown export
    Synthesis {
        #[command(subcommand)]
        action: SynthesisAction,
    },
    /// Zero-privilege capability-gated plugin manifest management, evaluation, and audit logs
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },
    /// Serve or inspect the spoiler-fenced Model Context Protocol interface
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Create and verify online library backups
    Backup {
        #[command(subcommand)]
        action: BackupAction,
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

#[derive(Debug, Subcommand)]
enum AgentAction {
    /// Generate a spoiler-fenced cited summary of a document
    Summary {
        document_id: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        target_sentences: Option<u16>,
        #[arg(long)]
        include_footnotes: bool,
        #[arg(long)]
        provider_id: Option<String>,
    },
    /// Extract spoiler-fenced character & concept cards for a document
    Cards {
        document_id: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        max_cards: Option<u16>,
        #[arg(long)]
        include_footnotes: bool,
    },
    /// Ask a spoiler-fenced question grounded strictly in visible citations
    Ask {
        document_id: String,
        question: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        thread_id: Option<String>,
        #[arg(long)]
        include_footnotes: bool,
        #[arg(long)]
        provider_id: Option<String>,
    },
    /// Inspect or update local operational spoiler-fence settings
    FenceSettings {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        /// Strictness mode: sentence | block | chapter
        #[arg(long)]
        strictness: Option<String>,
        /// Anchor policy: follow_cursor | session_high_water_mark | pinned_cursor
        #[arg(long)]
        anchor_policy: Option<String>,
        #[arg(long)]
        pinned_chapter: Option<u32>,
        #[arg(long)]
        pinned_block: Option<u32>,
        #[arg(long)]
        pinned_sentence: Option<u32>,
    },
}

#[derive(Debug, Subcommand)]
enum SynthesisAction {
    /// Extract fenced knowledge entities and co-occurrence edges into proposals (or auto-confirm)
    Extract {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long = "document-id")]
        document_ids: Vec<String>,
        #[arg(long)]
        auto_confirm: bool,
    },
    /// Dump the current knowledge graph snapshot (entities, edges, notes, clusters, proposals)
    Graph {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
    /// Generate (or list) spoiler-fenced UTC daily digests
    Digest {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        date: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        provider_id: Option<String>,
        #[arg(long)]
        list: bool,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Export knowledge notes & entities to an Obsidian vault / Markdown directory (or print bundle JSON)
    Export {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// Export format: obsidian_vault | markdown_dir
        #[arg(long, default_value = "obsidian_vault")]
        format: String,
        #[arg(long)]
        include_digests: bool,
        #[arg(long)]
        overwrite_conflicts: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PluginAction {
    /// List installed plugins and their active capability grants
    List {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
    /// Validate and install a PluginManifestV1 JSON file (zero-privilege disabled by default)
    Install {
        manifest: PathBuf,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        /// Allow unsigned local development manifests (enabled by default)
        #[arg(long, default_value_t = true, num_args = 0..=1, default_missing_value = "true", require_equals = true, action = clap::ArgAction::Set)]
        allow_unsigned_dev: bool,
    },
    /// Uninstall a plugin and remove its secrets
    Uninstall {
        plugin_id: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
    },
    /// Grant explicit capabilities and enable/disable an installed plugin
    Grant {
        plugin_id: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        /// JSON array of Capability objects to grant (default: [])
        #[arg(long)]
        capabilities_json: Option<String>,
        /// Grant all declared capabilities supported in M4 (excluding emit_domain_command)
        #[arg(long)]
        all_declared: bool,
        /// Disable the plugin instead of enabling it
        #[arg(long)]
        disable: bool,
        #[arg(long)]
        expires_in_days: Option<u32>,
    },
    /// Evaluate a plugin contribution or capability call inside the sandbox
    Eval {
        plugin_id: String,
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        document_id: Option<String>,
        #[arg(long)]
        contribution_id: Option<String>,
        /// Optional JSON-serialized Capability to invoke directly
        #[arg(long)]
        capability_json: Option<String>,
        #[arg(long)]
        user_input: Option<String>,
        #[arg(long)]
        fuel_limit: Option<u64>,
    },
    /// Inspect append-only plugin capability allow/deny audit entries
    Audit {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        plugin_id: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Generate an Ed25519 publisher keypair without printing the secret key
    Keygen {
        #[arg(long)]
        key_id: String,
        #[arg(long)]
        out_secret: PathBuf,
        #[arg(long)]
        out_public: PathBuf,
    },
    /// Sign the exact manifest bytes and optional WASM entry as a plugin package
    Sign {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        wasm: Option<PathBuf>,
        #[arg(long)]
        key_id: String,
        /// File containing the secret key JSON or hex
        #[arg(long)]
        secret_key: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Verify a signed plugin package against a publisher key
    Verify {
        #[arg(long)]
        package: PathBuf,
        /// Public key hex or path to a public key JSON/hex file
        #[arg(long)]
        pubkey: String,
        #[arg(long, default_value = "CLI verification")]
        label: String,
    },
    /// Add a local publisher trust root
    TrustAdd {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        key_id: String,
        #[arg(long)]
        label: String,
        /// Public key hex or path to a public key JSON/hex file
        #[arg(long)]
        pubkey: String,
    },
    /// List local publisher trust roots, including revoked roots
    TrustList {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
    },
    /// Permanently revoke a local publisher trust root and erase affected plugin secrets
    TrustRevoke {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        key_id: String,
    },
    /// Install a signed plugin package (or explicitly opt into an unsigned dev package)
    InstallPackage {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        package: PathBuf,
        #[arg(long)]
        allow_unsigned_dev: bool,
        #[arg(long)]
        allow_downgrade: bool,
        #[arg(long)]
        allow_publisher_change: bool,
    },
    /// Fetch and verify a publisher-signed registry index
    RegistryFetch {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        url: String,
    },
    /// Install a plugin from a verified registry
    RegistryInstall {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        url: String,
        #[arg(long)]
        plugin_id: String,
        #[arg(long)]
        allow_downgrade: bool,
        #[arg(long)]
        allow_publisher_change: bool,
    },
}

#[derive(Debug, Subcommand)]
enum McpAction {
    /// Serve newline-delimited MCP JSON-RPC on stdin/stdout
    Serve {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        vault: Option<PathBuf>,
        #[arg(long)]
        read_only: bool,
    },
    /// Print the embedded MCP skill
    Skill,
}

#[derive(Debug, Subcommand)]
enum BackupAction {
    /// Snapshot a live reading database and its referenced local blobs
    Create {
        #[arg(long, default_value = "./data/lumi.sqlite")]
        db: PathBuf,
        #[arg(long)]
        blobs: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Verify a snapshot and its blobs
    Verify {
        #[arg(long)]
        dir: PathBuf,
    },
}

fn default_sibling_path(db: &Path, child_name: &str) -> PathBuf {
    db.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(child_name)
}

fn local_vault(db: &Path, vault: Option<PathBuf>) -> SecretVault {
    SecretVault::new(vault.unwrap_or_else(|| default_sibling_path(db, "secrets.json")))
}

fn write_plugin_secret_key(
    path: &Path,
    keypair: &plugin::GeneratedPluginKeypair,
) -> anyhow::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    let key_id = serde_json::to_string(&keypair.key_id)?;
    writeln!(
        file,
        "{{\"key_id\":{key_id},\"secret_key_hex\":\"{}\"}}",
        keypair.secret_key_hex.as_str()
    )?;
    Ok(())
}

fn parse_plugin_key(raw: &str, key_id: &str, field: &str) -> anyhow::Result<String> {
    let raw = raw.trim();
    if !raw.starts_with('{') {
        return Ok(raw.to_owned());
    }
    // Don't include parser input or private key details in errors.
    let key: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| anyhow::anyhow!("Invalid plugin key JSON"))?;
    if let Some(file_id) = key.get("key_id") {
        anyhow::ensure!(
            file_id.as_str() == Some(key_id),
            "Plugin key ID does not match"
        );
    }
    key.get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("Plugin key JSON is missing {field}"))
}

fn read_plugin_public_key(input: &str, key_id: &str) -> anyhow::Result<String> {
    if input.len() == 64 && input.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(input.to_owned());
    }
    parse_plugin_key(&fs::read_to_string(input)?, key_id, "pubkey_hex")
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
        Commands::Agent { action } => match action {
            AgentAction::Summary {
                document_id,
                db,
                vault,
                target_sentences,
                include_footnotes,
                provider_id,
            } => {
                let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                let store = UserStore::open(db)?;
                let secret_vault = SecretVault::new(vault_path);
                let ai = AiProviderService::new(SsrfGuard::default());
                let view = FencedStoreView::new(&store);
                let resp = synthesis::summarize_document(
                    &view,
                    &ai,
                    &secret_vault,
                    true,
                    &AgentSummaryRequest {
                        document_id,
                        target_sentences,
                        include_footnotes,
                        provider_id,
                        max_cursor: None,
                    },
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
            AgentAction::Cards {
                document_id,
                db,
                max_cards,
                include_footnotes,
            } => {
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let resp = synthesis::build_character_concept_cards(
                    &view,
                    &AgentCardsRequest {
                        document_id,
                        max_cards,
                        include_footnotes,
                        max_cursor: None,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
            AgentAction::Ask {
                document_id,
                question,
                db,
                vault,
                thread_id,
                include_footnotes,
                provider_id,
            } => {
                let vault_path = vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                let store = UserStore::open(db)?;
                let secret_vault = SecretVault::new(vault_path);
                let ai = AiProviderService::new(SsrfGuard::default());
                let view = FencedStoreView::new(&store);
                let resp = synthesis::ask_reading_agent(
                    &view,
                    &ai,
                    &secret_vault,
                    true,
                    &AgentAskRequest {
                        document_id,
                        thread_id,
                        question,
                        include_footnotes,
                        provider_id,
                        max_cursor: None,
                    },
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
            AgentAction::FenceSettings {
                db,
                strictness,
                anchor_policy,
                pinned_chapter,
                pinned_block,
                pinned_sentence,
            } => {
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let current = view.get_fence_settings()?;
                let updating = strictness.is_some()
                    || anchor_policy.is_some()
                    || pinned_chapter.is_some()
                    || pinned_block.is_some()
                    || pinned_sentence.is_some();
                let result = if updating {
                    let next_strictness = match strictness.as_deref().map(str::trim) {
                        None => current.strictness,
                        Some("sentence") => FenceStrictness::Sentence,
                        Some("block") => FenceStrictness::Block,
                        Some("chapter") => FenceStrictness::Chapter,
                        Some(other) => anyhow::bail!(
                            "Invalid strictness '{}': expected sentence | block | chapter",
                            other
                        ),
                    };
                    let next_policy = match anchor_policy.as_deref().map(str::trim) {
                        None => current.anchor_policy,
                        Some("follow_cursor") => FenceAnchorPolicy::FollowCursor,
                        Some("session_high_water_mark") => FenceAnchorPolicy::SessionHighWaterMark,
                        Some("pinned_cursor") => FenceAnchorPolicy::PinnedCursor,
                        Some(other) => anyhow::bail!(
                            "Invalid anchor policy '{}': expected follow_cursor | session_high_water_mark | pinned_cursor",
                            other
                        ),
                    };
                    view.update_fence_settings(&UpdateFenceSettingsRequest {
                        strictness: next_strictness,
                        anchor_policy: next_policy,
                        pinned_chapter: pinned_chapter.or(current.pinned_chapter),
                        pinned_block: pinned_block.or(current.pinned_block),
                        pinned_sentence: pinned_sentence.or(current.pinned_sentence),
                    })?
                } else {
                    current
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
            }
        },
        Commands::Synthesis { action } => match action {
            SynthesisAction::Extract {
                db,
                document_ids,
                auto_confirm,
            } => {
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let req = ExtractKnowledgeRequest {
                    document_ids: if document_ids.is_empty() {
                        None
                    } else {
                        Some(document_ids)
                    },
                    auto_confirm,
                };
                let resp = synthesis::extract_knowledge(&view, &req)?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
            SynthesisAction::Graph { db } => {
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let graph = synthesis::get_knowledge_graph(&view)?;
                println!("{}", serde_json::to_string_pretty(&graph)?);
            }
            SynthesisAction::Digest {
                db,
                vault,
                date,
                force,
                provider_id,
                list,
                limit,
            } => {
                let store = UserStore::open(&db)?;
                let view = FencedStoreView::new(&store);
                if list {
                    let digests = view.list_daily_digests(limit.clamp(1, 365))?;
                    println!("{}", serde_json::to_string_pretty(&digests)?);
                } else {
                    let vault_path =
                        vault.unwrap_or_else(|| default_sibling_path(&db, "secrets.json"));
                    let secret_vault = SecretVault::new(vault_path);
                    let ai = AiProviderService::new(SsrfGuard::default());
                    let record = synthesis::generate_daily_digest(
                        &view,
                        &ai,
                        &secret_vault,
                        true,
                        &GenerateDailyDigestRequest {
                            digest_date: date,
                            force,
                            provider_id,
                        },
                    )
                    .await?;
                    println!("{}", serde_json::to_string_pretty(&record)?);
                }
            }
            SynthesisAction::Export {
                db,
                out_dir,
                format,
                include_digests,
                overwrite_conflicts,
            } => {
                let target_format = match format.trim() {
                    "obsidian_vault" => ExportTargetKind::ObsidianVault,
                    "markdown_dir" => ExportTargetKind::MarkdownDir,
                    other => anyhow::bail!(
                        "Invalid export format '{}': expected obsidian_vault | markdown_dir",
                        other
                    ),
                };
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let req = SynthesisExportRequest {
                    format: target_format,
                    include_digests,
                    overwrite_conflicts,
                };
                if let Some(dir) = out_dir {
                    let report = synthesis::export_to_directory(&view, &dir, &req)?;
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else {
                    let bundle = synthesis::render_export_bundle(&view, &req)?;
                    println!("{}", serde_json::to_string_pretty(&bundle)?);
                }
            }
        },
        Commands::Plugin { action } => match action {
            PluginAction::List { db } => {
                let store = UserStore::open(db)?;
                let plugins = FencedStoreView::new(&store).list_plugin_records()?;
                println!("{}", serde_json::to_string_pretty(&plugins)?);
            }
            PluginAction::Install {
                manifest,
                db,
                vault,
                allow_unsigned_dev,
            } => {
                let parsed: PluginManifestV1 = serde_json::from_slice(&fs::read(manifest)?)?;
                let secret_vault = local_vault(&db, vault);
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let record = plugin::install_plugin_with_policy(
                    &view,
                    &secret_vault,
                    &SsrfGuard::default(),
                    RuntimeHabitat::DesktopLocal,
                    UserRole::Admin,
                    &view.list_local_plugin_trust_roots()?,
                    &InstallPluginRequest {
                        manifest: parsed,
                        package: None,
                        allow_unsigned_dev: Some(allow_unsigned_dev),
                        allow_downgrade: None,
                        allow_publisher_change: None,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&record)?);
            }
            PluginAction::Uninstall {
                plugin_id,
                db,
                vault,
            } => {
                let secret_vault = local_vault(&db, vault);
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let deleted = plugin::uninstall_plugin(&view, &secret_vault, &plugin_id)?;
                println!("{}", serde_json::json!({ "deleted": deleted }));
            }
            PluginAction::Grant {
                plugin_id,
                db,
                capabilities_json,
                all_declared,
                disable,
                expires_in_days,
            } => {
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let capabilities: Vec<Capability> = if let Some(raw_json) = capabilities_json {
                    serde_json::from_str(&raw_json)?
                } else if all_declared {
                    let existing = view
                        .get_plugin_record(&plugin_id)?
                        .ok_or_else(|| anyhow::anyhow!("Plugin '{}' not found", plugin_id))?;
                    existing
                        .manifest
                        .capabilities
                        .into_iter()
                        .map(|req| req.capability)
                        .filter(|cap| !matches!(cap, Capability::EmitDomainCommand { .. }))
                        .collect()
                } else {
                    Vec::new()
                };
                let record = plugin::grant_plugin_capabilities(
                    &view,
                    &plugin_id,
                    &GrantPluginCapabilitiesRequest {
                        capabilities,
                        enabled: !disable,
                        expires_in_days,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&record)?);
            }
            PluginAction::Eval {
                plugin_id,
                db,
                vault,
                document_id,
                contribution_id,
                capability_json,
                user_input,
                fuel_limit,
            } => {
                let invoke_capability = match capability_json {
                    Some(raw_json) => Some(serde_json::from_str::<Capability>(&raw_json)?),
                    None => None,
                };
                let secret_vault = local_vault(&db, vault);
                let store = UserStore::open(db)?;
                let guard = SsrfGuard::default();
                let ai = AiProviderService::new(guard.clone());
                let view = FencedStoreView::new(&store);
                let roots = view.list_local_plugin_trust_roots()?;
                let resp = plugin::evaluate_plugin_with_policy(
                    &view,
                    &secret_vault,
                    &guard,
                    &ai,
                    RuntimeHabitat::DesktopLocal,
                    UserRole::Admin,
                    &roots,
                    &plugin_id,
                    &EvaluatePluginRequest {
                        document_id,
                        contribution_id,
                        invoke_capability,
                        user_input,
                        fuel_limit,
                        selection_text: None,
                    },
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
            }
            PluginAction::Audit {
                db,
                plugin_id,
                limit,
            } => {
                let store = UserStore::open(db)?;
                let entries = FencedStoreView::new(&store)
                    .list_plugin_audit(plugin_id.as_deref(), limit.clamp(1, 5000))?;
                println!("{}", serde_json::to_string_pretty(&entries)?);
            }
            PluginAction::Keygen {
                key_id,
                out_secret,
                out_public,
            } => {
                let keypair = plugin::generate_plugin_keypair(&key_id)?;
                write_plugin_secret_key(&out_secret, &keypair)?;
                let summary = serde_json::to_string_pretty(&serde_json::json!({
                    "key_id": keypair.key_id,
                    "pubkey_hex": keypair.pubkey_hex,
                    "fingerprint_sha256": keypair.fingerprint_sha256,
                }))?;
                let mut public = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(out_public)?;
                writeln!(public, "{summary}")?;
                println!("{summary}");
            }
            PluginAction::Sign {
                manifest,
                wasm,
                key_id,
                secret_key,
                out,
            } => {
                let manifest_raw_json = fs::read_to_string(manifest)?;
                let wasm_bytes = wasm.map(fs::read).transpose()?;
                let secret_key_hex =
                    parse_plugin_key(&fs::read_to_string(secret_key)?, &key_id, "secret_key_hex")?;
                let package = plugin::sign_plugin_package(
                    &manifest_raw_json,
                    wasm_bytes.as_deref(),
                    &key_id,
                    &secret_key_hex,
                    now_ms(),
                    &SsrfGuard::default(),
                )?;
                let output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(out)?;
                serde_json::to_writer_pretty(output, &package)?;
            }
            PluginAction::Verify {
                package,
                pubkey,
                label,
            } => {
                let package: PluginPackageV1 = serde_json::from_slice(&fs::read(package)?)?;
                let signature = package
                    .signature
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("A signed plugin package is required"))?;
                let key_id = &signature.publisher_key_id;
                let pubkey = read_plugin_public_key(&pubkey, key_id)?;
                let (pubkey_hex, fingerprint_sha256) =
                    plugin::canonical_pubkey_and_fingerprint(&pubkey)?;
                let roots = [PluginTrustRoot {
                    key_id: key_id.clone(),
                    label,
                    pubkey_hex,
                    fingerprint_sha256,
                    added_at: now_ms(),
                    revoked_at: None,
                }];
                let (manifest, _, root) = plugin::verify_plugin_package_against_roots(
                    &package,
                    &roots,
                    &SsrfGuard::default(),
                )?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "verified": true,
                        "manifest": manifest,
                        "trust_root": root,
                    }))?
                );
            }
            PluginAction::TrustAdd {
                db,
                key_id,
                label,
                pubkey,
            } => {
                let pubkey_hex = read_plugin_public_key(&pubkey, &key_id)?;
                let store = UserStore::open(db)?;
                let root = FencedStoreView::new(&store).add_local_plugin_trust_root(
                    &AddPluginTrustRootRequest {
                        key_id,
                        label,
                        pubkey_hex,
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&root)?);
            }
            PluginAction::TrustList { db } => {
                let store = UserStore::open(db)?;
                let roots = FencedStoreView::new(&store).list_local_plugin_trust_roots()?;
                println!("{}", serde_json::to_string_pretty(&roots)?);
            }
            PluginAction::TrustRevoke { db, vault, key_id } => {
                let secret_vault = local_vault(&db, vault);
                let store = UserStore::open(db)?;
                let (revoked, disabled) =
                    FencedStoreView::new(&store).revoke_local_plugin_trust_root(&key_id)?;
                for plugin_id in disabled {
                    secret_vault.remove_prefix(&format!("plugin/{plugin_id}/secret/"))?;
                }
                println!("{}", serde_json::to_string_pretty(&revoked)?);
            }
            PluginAction::InstallPackage {
                db,
                vault,
                package,
                allow_unsigned_dev,
                allow_downgrade,
                allow_publisher_change,
            } => {
                let package = serde_json::from_slice(&fs::read(package)?)?;
                let secret_vault = local_vault(&db, vault);
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let record = plugin::install_plugin_package_with_policy(
                    &view,
                    &secret_vault,
                    &SsrfGuard::default(),
                    RuntimeHabitat::DesktopLocal,
                    UserRole::Admin,
                    &view.list_local_plugin_trust_roots()?,
                    &InstallPluginPackageRequest {
                        package,
                        allow_unsigned_dev: Some(allow_unsigned_dev),
                        allow_downgrade: Some(allow_downgrade),
                        allow_publisher_change: Some(allow_publisher_change),
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&record)?);
            }
            PluginAction::RegistryFetch { db, url } => {
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let guard = SsrfGuard::default();
                let roots = view.list_local_plugin_trust_roots()?;
                let index =
                    plugin::fetch_verified_plugin_registry(&view, &guard, &roots, &url).await?;
                println!("{}", serde_json::to_string_pretty(&index)?);
            }
            PluginAction::RegistryInstall {
                db,
                vault,
                url,
                plugin_id,
                allow_downgrade,
                allow_publisher_change,
            } => {
                let secret_vault = local_vault(&db, vault);
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let guard = SsrfGuard::default();
                let roots = view.list_local_plugin_trust_roots()?;
                let record = plugin::install_plugin_from_registry_with_roots_loader(
                    &view,
                    &secret_vault,
                    &guard,
                    &roots,
                    || view.list_local_plugin_trust_roots(),
                    &InstallPluginFromRegistryRequest {
                        registry_url: url,
                        plugin_id,
                        allow_downgrade: Some(allow_downgrade),
                        allow_publisher_change: Some(allow_publisher_change),
                    },
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&record)?);
            }
        },
        Commands::Mcp { action } => match action {
            McpAction::Serve {
                db,
                vault,
                read_only,
            } => {
                let vault = local_vault(&db, vault);
                let store = UserStore::open(db)?;
                let view = FencedStoreView::new(&store);
                let ai = AiProviderService::new(SsrfGuard::default());
                let scope = if read_only {
                    McpAccessScope::ReadFencedOnly
                } else {
                    McpAccessScope::ReadAndPropose
                };
                let scoped =
                    ScopedFencedView::new(&view, &vault, &ai, scope, true, "mcp:stdio".to_owned());
                // stdout is exclusively reserved for JSON-RPC frames.
                mcp::serve_mcp_stdio(
                    &scoped,
                    tokio::io::BufReader::new(tokio::io::stdin()),
                    tokio::io::stdout(),
                )
                .await?;
            }
            McpAction::Skill => print!("{}", mcp::LUMI_MCP_SKILL_MD),
        },
        Commands::Backup { action } => match action {
            BackupAction::Create { db, blobs, out } => {
                let cas =
                    CasBlobStore::new(blobs.unwrap_or_else(|| default_sibling_path(&db, "blobs")))?;
                let manifest = backup::create_online_backup(&db, &cas, &out)?;
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            }
            BackupAction::Verify { dir } => {
                let report = backup::verify_backup(&dir)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
            }
        },
    }
    Ok(())
}
