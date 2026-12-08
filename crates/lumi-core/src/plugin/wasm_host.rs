//! Fuel-bounded, interpreted WASM. The blocking worker owns no store view or vault.
//!
//! ABI v1: export `memory`, `lumi_alloc(len: i32) -> i32` and
//! `lumi_eval(ptr: i32, len: i32) -> i64`. The input is a JSON EvaluatePluginRequest;
//! the result is `(ptr << 32) | len` naming JSON `{rendered_output, citations?}`.
//! Any inline citation in the text must also have a structured citation anchor.
//! Optional `lumi_host` imports take `(ptr: i32, len: i32) -> i32`:
//! `host_call` consumes a JSON `{op, ...}` request and returns the reply byte count;
//! `read_response` copies and consumes that pending reply. Replies are JSON
//! `{ok: true, value: ...}` or `{ok: false, error: {code: ...}}`. A fence violation
//! closes the bridge without sending a reply; the guest cannot handle or catch it.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};
use wasmi::core::{HostError, TrapCode, ValType};
use wasmi::{
    Caller, CompilationMode, Config, EnforcedLimits, Engine, Error as WasmiError, Extern,
    ExternType, Linker, Memory, Module, StackLimits, Store, StoreLimits, StoreLimitsBuilder,
};

use crate::agent::{AiProviderService, FencedContextBundle};
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    CitationAnchor, EvaluatePluginRequest, EvaluatePluginResponse, PluginRuntime,
    ProposedDomainCommand,
};
use crate::net::SsrfGuard;
use crate::secrets::SecretVault;

use super::broker::{CapabilityBroker, TaintedContext};
use super::declarative::sanitize_plain_text;
use super::signing::sha256_hex;

pub(super) const MAX_WASM_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_WASM_FUEL: u64 = 5_000_000;
const MAX_WASM_MEMORY_BYTES: usize = 16 * 1024 * 1024;
const MAX_WASM_REQUEST_BYTES: usize = 64 * 1024;
const MAX_WASM_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_WASM_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_HOST_CALLS_PER_INVOCATION: u32 = 32;
const MAX_EMIT_EXPORT_CALLS_PER_INVOCATION: u32 = 4;
const MAX_TOUCHED_BUNDLES: usize = 133; // 100 due-vocab sources + 32 calls + request document.
const MAX_CITATIONS: usize = 128;
const MODULE_CACHE_CAPACITY: usize = 32;
const PERMIT_TIMEOUT: Duration = Duration::from_secs(5);
const EXECUTION_TIMEOUT: Duration = Duration::from_millis(5_000);
const HOST_NAMESPACE: &str = "lumi_host";

static MODULES: LazyLock<Mutex<WasmModuleCache>> = LazyLock::new(Mutex::default);
static GLOBAL_SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(8)));
static STORE_SLOTS: LazyLock<Mutex<HashMap<PathBuf, Weak<Semaphore>>>> =
    LazyLock::new(Mutex::default);

#[derive(Default)]
struct WasmModuleCache {
    entries: VecDeque<(String, Module)>,
}

impl WasmModuleCache {
    fn get(&mut self, digest: &str) -> Option<Module> {
        let position = self.entries.iter().position(|(key, _)| key == digest)?;
        let entry = self.entries.remove(position)?;
        let module = entry.1.clone();
        self.entries.push_back(entry);
        Some(module)
    }

    fn insert(&mut self, digest: &str, compiled: Module) -> Module {
        if let Some(existing) = self.get(digest) {
            return existing;
        }
        if self.entries.len() >= MODULE_CACHE_CAPACITY {
            self.entries.pop_front();
        }
        self.entries
            .push_back((digest.to_owned(), compiled.clone()));
        compiled
    }
}

fn interpreter() -> Engine {
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .ignore_custom_sections(true)
        .set_stack_limits(
            StackLimits::new(1024, 16 * 1024, 128).expect("valid sandbox stack limits"),
        )
        .enforced_limits(EnforcedLimits::strict())
        .compilation_mode(CompilationMode::Eager);
    // A separate engine per compiled module keeps the engine's allocation lifetime
    // tied to that module rather than retaining compiled code after cache eviction.
    Engine::new(&config)
}

fn has_func_type(ty: &ExternType, params: &[ValType], results: &[ValType]) -> bool {
    matches!(ty, ExternType::Func(ty) if ty.params() == params && ty.results() == results)
}

fn compile_module(bytes: &[u8]) -> LumiResult<Module> {
    if !(8..=MAX_WASM_BYTES).contains(&bytes.len()) || !bytes.starts_with(b"\0asm") {
        return Err(invalid("Invalid or oversized plugin WASM binary"));
    }
    let module = Module::new(&interpreter(), bytes)
        .map_err(|_| invalid("WASM validation failed under sandbox engine limits"))?;
    for import in module.imports() {
        if import.module() != HOST_NAMESPACE
            || !matches!(import.name(), "host_call" | "read_response")
            || !has_func_type(import.ty(), &[ValType::I32, ValType::I32], &[ValType::I32])
        {
            return Err(invalid(
                "Plugin WASM imports outside the lumi_host ABI are forbidden",
            ));
        }
    }
    if !matches!(module.get_export("memory"), Some(ExternType::Memory(_)))
        || !module
            .get_export("lumi_alloc")
            .is_some_and(|ty| has_func_type(&ty, &[ValType::I32], &[ValType::I32]))
        || !module
            .get_export("lumi_eval")
            .is_some_and(|ty| has_func_type(&ty, &[ValType::I32, ValType::I32], &[ValType::I64]))
    {
        return Err(invalid(
            "Plugin WASM must export memory, lumi_alloc and lumi_eval with the sandbox ABI types",
        ));
    }
    Ok(module)
}

pub(super) fn validate_wasm_module_bytes(bytes: &[u8]) -> LumiResult<()> {
    compile_module(bytes).map(|_| ())
}

fn cached_module(entry_sha256: &str, bytes: &[u8]) -> LumiResult<Module> {
    // Bytecode is loaded separately from the policy record. Verify its identity
    // even on a cache hit, including when a package changes during evaluation.
    if sha256_hex(bytes) != entry_sha256 {
        return Err(invalid(
            "Installed WASM bytecode does not match the plugin digest",
        ));
    }
    if let Some(module) = MODULES.lock().get(entry_sha256) {
        return Ok(module);
    }
    let compiled = compile_module(bytes)?;
    Ok(MODULES.lock().insert(entry_sha256, compiled))
}

async fn acquire_slots(
    store_path: &Path,
) -> LumiResult<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
    // Each store's operational vault identifies the store across view instances.
    // Weak entries are discarded when the store has no running or queued calls.
    let store_slots = {
        let mut slots = STORE_SLOTS.lock();
        slots.retain(|_, value| value.strong_count() > 0);
        if let Some(existing) = slots.get(store_path).and_then(Weak::upgrade) {
            existing
        } else {
            let semaphore = Arc::new(Semaphore::new(2));
            slots.insert(store_path.to_path_buf(), Arc::downgrade(&semaphore));
            semaphore
        }
    };
    tokio::time::timeout(PERMIT_TIMEOUT, async {
        // Queue locally first so a single tenant's waiters cannot hold global slots.
        let store = store_slots.acquire_owned().await?;
        let global = GLOBAL_SLOTS.clone().acquire_owned().await?;
        Ok::<_, tokio::sync::AcquireError>((store, global))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| {
        LumiError::retryable(
            ErrorCode::RateLimited,
            "Plugin WASM execution slots are busy",
        )
    })
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum WasmHostRequest {
    ReadFencedContext {
        #[serde(alias = "doc_id")]
        document_id: Option<String>,
        #[serde(default = "default_max_spans")]
        max_spans: u16,
        query: Option<String>,
    },
    ReadAnnotations {
        #[serde(alias = "doc_id")]
        document_id: Option<String>,
    },
    ReadVocabCards {
        #[serde(alias = "doc_id")]
        document_id: Option<String>,
    },
    SecretGet {
        secret_key: String,
    },
    NetworkFetchAllowlisted {
        url: String,
    },
    LlmInvoke {
        provider_id: String,
        #[serde(alias = "doc_id")]
        document_id: Option<String>,
        prompt: String,
    },
    SaveAgentProposal {
        #[serde(alias = "doc_id")]
        document_id: Option<String>,
        command: ProposedDomainCommand,
    },
    EmitExport {
        output: String,
    },
}

fn default_max_spans() -> u16 {
    1
}

impl WasmHostRequest {
    fn capability(&self) -> &'static str {
        match self {
            Self::ReadFencedContext { .. } => "read_fenced_context",
            Self::ReadAnnotations { .. } => "read_annotations",
            Self::ReadVocabCards { .. } => "read_vocab_cards",
            Self::SecretGet { .. } => "secret_get",
            Self::NetworkFetchAllowlisted { .. } => "network_fetch_allowlisted",
            Self::LlmInvoke { .. } => "llm_invoke",
            Self::SaveAgentProposal { .. } => "save_agent_proposal",
            Self::EmitExport { .. } => "emit_export",
        }
    }
}

struct HostStep {
    request: WasmHostRequest,
    reply: oneshot::Sender<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestOutput {
    rendered_output: String,
    #[serde(default)]
    citations: Vec<CitationAnchor>,
}

#[derive(Default)]
struct InvocationContext {
    taint: TaintedContext,
    bundles: Vec<FencedContextBundle>,
    emit_export_calls: u32,
}

impl InvocationContext {
    fn remember_bundle(&mut self, bundle: FencedContextBundle) -> LumiResult<()> {
        // Keep distinct fence snapshots even if the cursor moves during a call.
        if !self.bundles.iter().any(|previous| {
            previous.anchor().document_id() == bundle.anchor().document_id()
                && previous.anchor().fingerprint() == bundle.anchor().fingerprint()
        }) {
            if self.bundles.len() >= MAX_TOUCHED_BUNDLES {
                return Err(LumiError::new(
                    ErrorCode::QuotaExceeded,
                    "Too many plugin document contexts",
                ));
            }
            self.bundles.push(bundle);
        }
        Ok(())
    }

    fn record_read(&mut self, explicit_doc: Option<&str>, actual_doc: Option<&str>) {
        self.taint.tainted = true;
        self.taint.tainted_requires_all_scope |= explicit_doc.is_none();
        if let Some(doc_id) = actual_doc {
            self.taint.tainted_doc_ids.insert(doc_id.to_owned());
        }
    }

    fn record_fence_decision_taint(
        &mut self,
        explicit_doc: Option<&str>,
        default_doc: Option<&str>,
        command: Option<&ProposedDomainCommand>,
    ) {
        self.taint.tainted = true;
        for bundle in &self.bundles {
            self.taint
                .tainted_doc_ids
                .insert(bundle.anchor().document_id().to_owned());
        }
        let resolved_doc = explicit_doc
            .or(default_doc)
            .map(str::trim)
            .filter(|doc| !doc.is_empty());
        if let Some(doc_id) = resolved_doc {
            self.taint.tainted_doc_ids.insert(doc_id.to_owned());
        }
        if let Some(cmd) = command {
            match cmd {
                ProposedDomainCommand::ProposeAnnotation { document_id, .. } => {
                    let doc = document_id.trim();
                    if !doc.is_empty() {
                        self.taint.tainted_doc_ids.insert(doc.to_owned());
                    }
                }
                ProposedDomainCommand::ProposeVocabCard { document_id, .. } => {
                    if let Some(doc) = document_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|doc| !doc.is_empty())
                    {
                        self.taint.tainted_doc_ids.insert(doc.to_owned());
                    }
                }
                ProposedDomainCommand::ProposeKnowledgeEdge { evidence, .. }
                | ProposedDomainCommand::ProposeSynthesisNote {
                    anchors: evidence, ..
                } => {
                    for cit in evidence {
                        let doc = cit.document_id.trim();
                        if !doc.is_empty() {
                            self.taint.tainted_doc_ids.insert(doc.to_owned());
                        }
                    }
                }
                ProposedDomainCommand::ProposeKnowledgeEntity { .. } => {}
            }
        }
        if self.bundles.is_empty() || resolved_doc.is_none() {
            self.taint.tainted_requires_all_scope = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch(
        &mut self,
        broker: &CapabilityBroker<'_, '_>,
        vault: &SecretVault,
        ssrf_guard: &SsrfGuard,
        ai: &AiProviderService,
        caller_allows_private: bool,
        default_doc: Option<&str>,
        request: WasmHostRequest,
    ) -> LumiResult<Value> {
        broker.ensure_current()?;
        match request {
            WasmHostRequest::ReadFencedContext {
                document_id,
                max_spans,
                query,
            } => {
                let doc = requested_doc(document_id.as_deref(), default_doc)?;
                let bundle = broker.read_fenced_context(doc, max_spans, query.as_deref())?;
                let value = json!({
                    "document_title": bundle.document_title(),
                    "manifest": bundle.manifest(),
                    "spans": bundle.spans(),
                });
                self.remember_bundle(bundle)?;
                self.record_read(document_id.as_deref(), Some(doc));
                Ok(value)
            }
            WasmHostRequest::ReadAnnotations { document_id } => {
                let doc = requested_doc(document_id.as_deref(), default_doc)?;
                let highlights = broker.read_highlights(doc)?;
                self.remember_bundle(broker.output_bundle_for(doc)?)?;
                self.record_read(document_id.as_deref(), Some(doc));
                let items: Vec<_> = highlights
                    .into_iter()
                    .map(|item| {
                        json!({
                            "id": item.id,
                            "document_id": item.document_id,
                            "revision_id": item.revision_id,
                            "chapter_index": item.chapter_index,
                            "block_index": item.block_index,
                            "sentence_index": item.sentence_index,
                            "char_start": item.char_start,
                            "char_end": item.char_end,
                            "excerpt": item.excerpt,
                            "user_comment": item.user_comment,
                            "color": item.color,
                            "updated_at": item.updated_at,
                        })
                    })
                    .collect();
                Ok(Value::Array(items))
            }
            WasmHostRequest::ReadVocabCards { document_id } => {
                let vocab = broker.read_due_vocab()?;
                self.record_read(None, None);
                let mut docs = BTreeSet::new();
                let mut items = Vec::new();
                for item in vocab {
                    if document_id
                        .as_deref()
                        .is_some_and(|id| item.document_id.as_deref() != Some(id))
                    {
                        continue;
                    }
                    if let Some(doc_id) = item.document_id.as_deref() {
                        if docs.insert(doc_id.to_owned()) {
                            self.remember_bundle(broker.output_bundle_for(doc_id)?)?;
                            self.taint.tainted_doc_ids.insert(doc_id.to_owned());
                        }
                    }
                    items.push(json!({
                        "id": item.id,
                        "word": item.word,
                        "normalized_lemma": item.normalized_lemma,
                        "definition": item.definition,
                        "translation": item.translation,
                        "document_id": item.document_id,
                        "chapter_index": item.chapter_index,
                        "block_index": item.block_index,
                        "sentence_index": item.sentence_index,
                        "usage_excerpt": item.usage_excerpt,
                        "source_title": item.source_title,
                        "due_at": item.due_at,
                    }));
                }
                Ok(Value::Array(items))
            }
            WasmHostRequest::SecretGet { secret_key } => {
                Ok(json!(broker.get_secret(vault, &secret_key)?))
            }
            WasmHostRequest::NetworkFetchAllowlisted { url } => {
                let bytes = broker
                    .network_fetch_allowlisted(ssrf_guard, &url, &self.taint)
                    .await?;
                Ok(json!({ "body_base64": STANDARD.encode(bytes) }))
            }
            WasmHostRequest::LlmInvoke {
                provider_id,
                document_id,
                prompt,
            } => {
                let doc = requested_doc(document_id.as_deref(), default_doc)?;
                let (output, bundle) = broker
                    .invoke_llm_custom_prompt(
                        vault,
                        ai,
                        caller_allows_private,
                        &provider_id,
                        Some(doc),
                        &prompt,
                        &self.taint,
                    )
                    .await?;
                broker.scan_output(&output, &self.bundles)?;
                self.remember_bundle(bundle)?;
                self.record_read(document_id.as_deref(), Some(doc));
                Ok(json!({ "output": output }))
            }
            WasmHostRequest::SaveAgentProposal {
                document_id,
                command,
            } => {
                let proposal = broker.save_typed_proposal(
                    &command,
                    document_id.as_deref().or(default_doc),
                    &self.bundles,
                )?;
                self.record_fence_decision_taint(
                    document_id.as_deref(),
                    default_doc,
                    Some(&command),
                );
                Ok(json!({ "proposal_id": proposal.id, "state": proposal.state }))
            }
            WasmHostRequest::EmitExport { output } => {
                if self.emit_export_calls >= MAX_EMIT_EXPORT_CALLS_PER_INVOCATION {
                    broker.audit_deny("emit_export", "export_call_limit_exceeded", None)?;
                    return Err(LumiError::new(
                        ErrorCode::QuotaExceeded,
                        "Plugin WASM exceeded emit_export call limit per invocation",
                    ));
                }
                self.emit_export_calls += 1;
                let output = broker.emit_export(&output, &self.bundles)?;
                self.record_fence_decision_taint(None, default_doc, None);
                Ok(json!({ "output": output }))
            }
        }
    }
}

fn requested_doc<'a>(explicit: Option<&'a str>, fallback: Option<&'a str>) -> LumiResult<&'a str> {
    explicit
        .or(fallback)
        .map(str::trim)
        .filter(|doc| !doc.is_empty())
        .ok_or_else(|| invalid("A document_id is required for this plugin operation"))
}

pub(super) async fn evaluate_wasm_plugin(
    broker: &CapabilityBroker<'_, '_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    ai: &AiProviderService,
    caller_allows_private: bool,
    req: &EvaluatePluginRequest,
) -> LumiResult<EvaluatePluginResponse> {
    let input = serde_json::to_vec(req)?;
    if input.len() > MAX_WASM_REQUEST_BYTES {
        return Err(invalid("Plugin WASM input exceeds the host request limit"));
    }
    let permits = acquire_slots(vault.path()).await.inspect_err(|_| {
        let _ = broker.audit_deny("evaluate", "wasm_concurrency_limit", None);
    })?;
    let deadline = tokio::time::Instant::now() + EXECUTION_TIMEOUT;
    broker.ensure_current()?;
    let entry_sha256 = broker
        .record()
        .manifest
        .entry_sha256
        .clone()
        .ok_or_else(|| invalid("Installed WASM plugin is missing an entry digest"))?;
    let bytecode = broker.load_wasm_bytecode()?;
    let mut context = InvocationContext::default();
    let default_doc = req.document_id.as_deref().map(str::trim);
    if let Some(doc_id) = default_doc {
        context.remember_bundle(broker.output_bundle_for(doc_id)?)?;
    }
    if req
        .selection_text
        .as_ref()
        .is_some_and(|selection| !selection.is_empty())
    {
        // Selection supplied by the caller can itself contain fenced body text.
        context.record_read(default_doc, default_doc);
    }

    let fuel_limit = req
        .fuel_limit
        .unwrap_or(DEFAULT_WASM_FUEL)
        .clamp(10_000, 25_000_000);
    let (send, mut steps) = mpsc::channel(1);
    let cancel = CancelOnDrop(Arc::new(AtomicBool::new(false)));
    let flag = Arc::clone(&cancel.0);
    let mut worker = tokio::task::spawn_blocking(move || {
        // Never release the permits merely because the async caller timed out,
        // disconnected, or detected a fence violation. The worker owns them.
        let _permits = permits;
        run_guest(
            &entry_sha256,
            &bytecode,
            &input,
            send,
            flag,
            deadline.into_std(),
            fuel_limit,
        )
    });

    let worker_result = loop {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => return Err(WasmFailure::timeout().audit(broker)),
            result = &mut worker => break result.map_err(|_| {
                WasmFailure::new("wasm_worker_failed", ErrorCode::Internal, "Plugin WASM worker failed").audit(broker)
            })?,
            Some(step) = steps.recv() => {
                let capability = step.request.capability();
                let called = tokio::time::timeout_at(deadline, context.dispatch(
                    broker, vault, ssrf_guard, ai, caller_allows_private, default_doc, step.request,
                )).await;
                match called {
                    Ok(Err(err)) if err.code() == ErrorCode::SpoilerFenceViolation => {
                        cancel.0.store(true, Ordering::Release);
                        steps.close();
                        drop(step.reply);
                        broker.audit_spoiler(capability, None)?;
                        return Err(err);
                    }
                    Ok(result) => {
                        let bytes = encode_host_reply(result)?;
                        let _ = step.reply.send(bytes);
                    }
                    Err(_) => return Err(WasmFailure::timeout().audit(broker)),
                }
            }
        }
    };
    let (bytes, remaining_fuel) = worker_result.map_err(|err| err.audit(broker))?;
    let guest: GuestOutput = serde_json::from_slice(&bytes).map_err(|_| {
        WasmFailure::new(
            "wasm_invalid_output",
            ErrorCode::ValidationFailed,
            "Plugin WASM result is not a valid ABI JSON response",
        )
        .audit(broker)
    })?;
    if guest.citations.len() > MAX_CITATIONS {
        return Err(WasmFailure::new(
            "wasm_invalid_output",
            ErrorCode::ValidationFailed,
            "Plugin WASM returned too many citations",
        )
        .audit(broker));
    }

    broker.ensure_current()?;
    let rendered_output = sanitize_plain_text(&guest.rendered_output);
    if rendered_output.len() > MAX_WASM_OUTPUT_BYTES {
        return Err(WasmFailure::new(
            "wasm_invalid_output",
            ErrorCode::ValidationFailed,
            "Plugin WASM rendered output exceeds the size limit",
        )
        .audit(broker));
    }
    // Scan each snapshot separately so visible content in one document cannot
    // exempt a spoiler in another. Scan both forms when sanitization changes it.
    for bundle in &context.bundles {
        if tokio::time::Instant::now() >= deadline {
            return Err(WasmFailure::timeout().audit(broker));
        }
        broker.scan_output(&guest.rendered_output, [bundle])?;
        if rendered_output != guest.rendered_output {
            broker.scan_output(&rendered_output, [bundle])?;
        }
    }
    broker.verify_rendered_citations(&rendered_output, &guest.citations, &context.bundles)?;
    if tokio::time::Instant::now() >= deadline {
        return Err(WasmFailure::timeout().audit(broker));
    }
    broker.audit_allow(
        "evaluate",
        "wasm_completed",
        Some(&sha256_hex(rendered_output.as_bytes())),
    )?;
    Ok(EvaluatePluginResponse {
        plugin_id: broker.record().plugin_id.clone(),
        contribution_id: req.contribution_id.clone(),
        rendered_output,
        manifest: default_doc.and_then(|doc_id| {
            context
                .bundles
                .iter()
                .find(|bundle| bundle.anchor().document_id() == doc_id)
                .map(|bundle| bundle.manifest().clone())
        }),
        fuel_consumed: Some(fuel_limit.saturating_sub(remaining_fuel)),
        runtime: Some(PluginRuntime::Wasm32),
    })
}

fn encode_host_reply(result: LumiResult<Value>) -> LumiResult<Vec<u8>> {
    let reply = match result {
        Ok(value) => json!({ "ok": true, "value": value }),
        // Return only stable error codes. Never move host error details, paths,
        // network requests, or fence matching diagnostics into untrusted guest memory.
        Err(err) => json!({ "ok": false, "error": { "code": err.code() } }),
    };
    let bytes = serde_json::to_vec(&reply)?;
    if bytes.len() <= MAX_WASM_RESPONSE_BYTES {
        return Ok(bytes);
    }
    Ok(serde_json::to_vec(
        &json!({"ok": false, "error": {"code": ErrorCode::QuotaExceeded}}),
    )?)
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct WasmGuestState {
    limits: StoreLimits,
    host: mpsc::Sender<HostStep>,
    response: Vec<u8>,
    call_count: u32,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
}

impl WasmGuestState {
    fn check_live(&self) -> Result<(), WasmiError> {
        if self.cancelled.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            return Err(WasmiError::host(WorkerAbort::Deadline));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
enum WorkerAbort {
    #[error("WASM memory range out of bounds")]
    MemoryRange,
    #[error("WASM host call limit exceeded")]
    HostCallLimit,
    #[error("WASM host request does not match the ABI")]
    InvalidRequest,
    #[error("WASM invocation ended or exceeded its deadline")]
    Deadline,
}

impl HostError for WorkerAbort {}

fn checked_wasm_slice_range(
    ptr_i32: i32,
    len_i32: i32,
    max_allowed_len: usize,
    mem_byte_len: usize,
) -> Option<Range<usize>> {
    let ptr = usize::try_from(u32::try_from(ptr_i32).ok()?).ok()?;
    let len = usize::try_from(u32::try_from(len_i32).ok()?).ok()?;
    if len > max_allowed_len {
        return None;
    }
    let end = ptr.checked_add(len)?;
    (end <= mem_byte_len).then_some(ptr..end)
}

fn caller_memory(caller: &Caller<'_, WasmGuestState>) -> Result<Memory, WasmiError> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| WasmiError::host(WorkerAbort::MemoryRange))
}

fn host_call(
    mut caller: Caller<'_, WasmGuestState>,
    ptr: i32,
    len: i32,
) -> Result<i32, WasmiError> {
    caller.data().check_live()?;
    let memory = caller_memory(&caller)?;
    let bytes = memory.data(&caller);
    let range = checked_wasm_slice_range(ptr, len, MAX_WASM_REQUEST_BYTES, bytes.len())
        .ok_or_else(|| WasmiError::host(WorkerAbort::MemoryRange))?;
    if caller.data().call_count >= MAX_HOST_CALLS_PER_INVOCATION {
        return Err(WasmiError::host(WorkerAbort::HostCallLimit));
    }
    let raw = bytes
        .get(range)
        .ok_or_else(|| WasmiError::host(WorkerAbort::MemoryRange))?;
    let request =
        serde_json::from_slice(raw).map_err(|_| WasmiError::host(WorkerAbort::InvalidRequest))?;
    caller.data_mut().call_count += 1;
    let (reply, response) = oneshot::channel();
    caller
        .data()
        .host
        .try_send(HostStep { request, reply })
        .map_err(|_| WasmiError::host(WorkerAbort::Deadline))?;
    let response = response
        .blocking_recv()
        .map_err(|_| WasmiError::host(WorkerAbort::Deadline))?;
    caller.data().check_live()?;
    let len =
        i32::try_from(response.len()).map_err(|_| WasmiError::host(WorkerAbort::MemoryRange))?;
    caller.data_mut().response = response;
    Ok(len)
}

fn read_response(
    mut caller: Caller<'_, WasmGuestState>,
    ptr: i32,
    len: i32,
) -> Result<i32, WasmiError> {
    caller.data().check_live()?;
    let memory = caller_memory(&caller)?;
    let range =
        checked_wasm_slice_range(ptr, len, MAX_WASM_RESPONSE_BYTES, memory.data_size(&caller))
            .ok_or_else(|| WasmiError::host(WorkerAbort::MemoryRange))?;
    let response = std::mem::take(&mut caller.data_mut().response);
    let written =
        i32::try_from(response.len()).map_err(|_| WasmiError::host(WorkerAbort::MemoryRange))?;
    let out = memory
        .data_mut(&mut caller)
        .get_mut(range)
        .and_then(|target| target.get_mut(..response.len()))
        .ok_or_else(|| WasmiError::host(WorkerAbort::MemoryRange))?;
    out.copy_from_slice(&response);
    Ok(written)
}

fn run_guest(
    entry_sha256: &str,
    bytecode: &[u8],
    input: &[u8],
    host: mpsc::Sender<HostStep>,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    fuel_limit: u64,
) -> Result<(Vec<u8>, u64), WasmFailure> {
    let state = WasmGuestState {
        limits: StoreLimitsBuilder::new()
            .memory_size(MAX_WASM_MEMORY_BYTES)
            .table_elements(4096)
            .instances(1)
            .memories(1)
            .tables(2)
            .trap_on_grow_failure(false)
            .build(),
        host,
        response: Vec::new(),
        call_count: 0,
        cancelled,
        deadline,
    };
    state.check_live().map_err(WasmFailure::trap)?;
    let module = cached_module(entry_sha256, bytecode).map_err(|err| WasmFailure {
        reason: "wasm_invalid_module",
        err,
    })?;
    state.check_live().map_err(WasmFailure::trap)?;
    let engine = module.engine();
    let mut store = Store::new(engine, state);
    store.limiter(|state| &mut state.limits);
    store.set_fuel(fuel_limit).map_err(WasmFailure::trap)?;
    store.call_hook(|state, _| state.check_live());

    let mut linker = Linker::new(engine);
    linker
        .func_wrap(HOST_NAMESPACE, "host_call", host_call)
        .map_err(|_| WasmFailure::link())?;
    linker
        .func_wrap(HOST_NAMESPACE, "read_response", read_response)
        .map_err(|_| WasmFailure::link())?;
    let instance = linker
        .instantiate(&mut store, &module)
        .and_then(|instance| instance.start(&mut store))
        .map_err(WasmFailure::trap)?;
    let memory = instance
        .get_memory(&store, "memory")
        .ok_or_else(WasmFailure::link)?;
    let alloc = instance
        .get_typed_func::<i32, i32>(&store, "lumi_alloc")
        .map_err(WasmFailure::trap)?;
    let eval = instance
        .get_typed_func::<(i32, i32), i64>(&store, "lumi_eval")
        .map_err(WasmFailure::trap)?;

    let len = i32::try_from(input.len()).map_err(|_| WasmFailure::memory())?;
    let ptr = alloc.call(&mut store, len).map_err(WasmFailure::trap)?;
    let range =
        checked_wasm_slice_range(ptr, len, MAX_WASM_REQUEST_BYTES, memory.data_size(&store))
            .ok_or_else(WasmFailure::memory)?;
    let out = memory
        .data_mut(&mut store)
        .get_mut(range)
        .ok_or_else(WasmFailure::memory)?;
    out.copy_from_slice(input);

    let packed = eval
        .call(&mut store, (ptr, len))
        .map_err(WasmFailure::trap)?;
    let out_ptr = (packed >> 32) as i32;
    let out_len = packed as i32;
    let bytes = memory.data(&store);
    let range = checked_wasm_slice_range(out_ptr, out_len, MAX_WASM_OUTPUT_BYTES, bytes.len())
        .ok_or_else(WasmFailure::memory)?;
    let output = bytes.get(range).ok_or_else(WasmFailure::memory)?.to_vec();
    let remaining_fuel = store.get_fuel().map_err(WasmFailure::trap)?;
    Ok((output, remaining_fuel))
}

#[derive(Debug)]
struct WasmFailure {
    reason: &'static str,
    err: LumiError,
}

impl WasmFailure {
    fn new(reason: &'static str, code: ErrorCode, message: &'static str) -> Self {
        Self {
            reason,
            err: LumiError::new(code, message),
        }
    }

    fn timeout() -> Self {
        Self::new(
            "fuel_or_timeout_exhausted",
            ErrorCode::QuotaExceeded,
            "Plugin WASM exhausted its fuel or wall-clock budget",
        )
    }

    fn memory() -> Self {
        Self::new(
            "wasm_memory_oob",
            ErrorCode::ValidationFailed,
            "Plugin WASM used an out-of-bounds memory range",
        )
    }

    fn link() -> Self {
        Self::new(
            "wasm_trap",
            ErrorCode::ValidationFailed,
            "Plugin WASM did not link to the sandbox ABI",
        )
    }

    fn trap(error: WasmiError) -> Self {
        if let Some(abort) = error.downcast_ref::<WorkerAbort>() {
            return match abort {
                WorkerAbort::MemoryRange => Self::memory(),
                WorkerAbort::Deadline => Self::timeout(),
                WorkerAbort::HostCallLimit => Self::new(
                    "wasm_host_call_limit",
                    ErrorCode::QuotaExceeded,
                    "Plugin WASM exceeded the host call limit",
                ),
                WorkerAbort::InvalidRequest => Self::new(
                    "wasm_invalid_request",
                    ErrorCode::ValidationFailed,
                    "Plugin WASM sent an invalid host request",
                ),
            };
        }
        match error.as_trap_code() {
            Some(TrapCode::OutOfFuel) => Self::timeout(),
            Some(TrapCode::StackOverflow) => Self::new(
                "wasm_stack_overflow",
                ErrorCode::QuotaExceeded,
                "Plugin WASM exceeded the stack limit",
            ),
            Some(TrapCode::MemoryOutOfBounds | TrapCode::TableOutOfBounds) => Self::memory(),
            _ => Self::new(
                "wasm_trap",
                ErrorCode::ValidationFailed,
                "Plugin WASM trapped",
            ),
        }
    }

    fn audit(self, broker: &CapabilityBroker<'_, '_>) -> LumiError {
        match broker.audit_deny("evaluate", self.reason, None) {
            Ok(()) => self.err,
            Err(error) => error,
        }
    }
}

fn invalid(message: &'static str) -> LumiError {
    LumiError::new(ErrorCode::ValidationFailed, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_WAT: &str = r#"(module
        (memory (export "memory") 1)
        (func (export "lumi_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "lumi_eval") (param i32 i32) (result i64) i64.const 0)
    )"#;

    #[test]
    fn checked_ranges_reject_negative_and_oversized_values() {
        assert_eq!(checked_wasm_slice_range(7, 1, 1, 8), Some(7..8));
        assert_eq!(checked_wasm_slice_range(8, 0, 0, 8), Some(8..8));
        for (ptr, len, cap) in [(-1, 1, 8), (0, -1, 8), (7, 2, 8), (0, 3, 2), (9, 0, 8)] {
            assert!(checked_wasm_slice_range(ptr, len, cap, 8).is_none());
        }
    }

    #[test]
    fn validates_closed_abi_and_exact_signatures() {
        assert!(validate_wasm_module_bytes(&wat::parse_str(VALID_WAT).unwrap()).is_ok());
        let unsupported = VALID_WAT.replacen(
            "(module",
            r#"(module (import "outside" "host_call" (func))"#,
            1,
        );
        assert!(validate_wasm_module_bytes(&wat::parse_str(unsupported).unwrap()).is_err());
        let wrong_type = VALID_WAT.replace("(result i64) i64.const 0", "(result i32) i32.const 0");
        assert!(validate_wasm_module_bytes(&wat::parse_str(wrong_type).unwrap()).is_err());
    }

    #[test]
    fn worker_meters_wasm_and_maps_bounds_traps() {
        let execute = |module: &str| {
            let bytecode = wat::parse_str(module).unwrap();
            let (send, _recv) = mpsc::channel(1);
            run_guest(
                &sha256_hex(&bytecode),
                &bytecode,
                b"{}",
                send,
                Arc::new(AtomicBool::new(false)),
                Instant::now() + EXECUTION_TIMEOUT,
                DEFAULT_WASM_FUEL,
            )
        };
        assert!(execute(VALID_WAT).unwrap().1 < DEFAULT_WASM_FUEL);
        let invalid_alloc = VALID_WAT.replace("i32.const 1024", "i32.const -1");
        assert_eq!(
            execute(&invalid_alloc).unwrap_err().reason,
            "wasm_memory_oob"
        );
    }
}
