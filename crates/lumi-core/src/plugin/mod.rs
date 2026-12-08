//! Signed plugin installation and zero-privilege, capability-gated evaluation.
//!
//! Evaluation reaches fenced data and isolated secrets only through the capability
//! broker. Package and registry trust are local policy, not synced domain state.

pub mod broker;
pub mod declarative;
pub mod manifest;
mod registry;
mod signing;
mod wasm_host;

pub use broker::{evaluate_plugin, evaluate_plugin_with_policy, CapabilityBroker};
pub use declarative::{
    inspect_template_requirements, render_template, sanitize_plain_text, TemplateContext,
    TemplateRequirements,
};
pub use manifest::{
    plugin_vault_key, validate_allowlisted_host, validate_plugin_id, validate_plugin_manifest,
    validate_secret_key, PLUGIN_MANIFEST_MAX_BYTES, PLUGIN_SCHEMA_VERSION,
    PLUGIN_TEMPLATE_MAX_BYTES,
};

#[doc(hidden)]
pub use registry::commit_verified_registry_install;
pub use registry::{
    fetch_verified_plugin_registry, install_plugin_from_registry,
    install_plugin_from_registry_with_roots_loader,
};
pub use signing::{
    canonical_pubkey_and_fingerprint, generate_plugin_keypair, sign_plugin_package,
    sign_plugin_registry_index, verify_plugin_package_against_roots, verify_plugin_registry_index,
    GeneratedPluginKeypair,
};

use parking_lot::Mutex;
use semver::Version;

use crate::agent::FencedStoreView;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    now_ms, Capability, GrantPluginCapabilitiesRequest, InstallPluginPackageRequest,
    InstallPluginRequest, PluginManifestV1, PluginPackageV1, PluginRecord, PluginTrustRoot,
    RuntimeHabitat, UserRole,
};
use crate::net::SsrfGuard;
use crate::secrets::SecretVault;

use manifest::is_capability_declared;
use signing::{sha256_hex, validate_unsigned_package};

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
// Serialize state checks, grant changes and adjacent vault operations in each shell.
static PLUGIN_MUTATIONS: Mutex<()> = Mutex::new(());

/// Serializes plugin trust-root revocations and cross-tenant sweeps with plugin
/// persistence and signed registry install commits in the current process.
pub fn with_plugin_trust_commit_lock<T, F: FnOnce() -> LumiResult<T>>(f: F) -> LumiResult<T> {
    let _mutation = PLUGIN_MUTATIONS.lock();
    f()
}

#[derive(Clone, Copy)]
struct InstallPolicy<'a> {
    vault: Option<&'a SecretVault>,
    allow_unsigned_dev: bool,
    allow_downgrade: bool,
    allow_publisher_change: bool,
}

/// Desktop dev convenience API. A real vault is required for downgrades and publisher changes.
pub fn install_plugin(
    view: &FencedStoreView<'_>,
    ssrf_guard: &SsrfGuard,
    req: &InstallPluginRequest,
) -> LumiResult<PluginRecord> {
    install_manifest_or_package(
        view,
        ssrf_guard,
        &[],
        InstallPolicy {
            vault: None,
            allow_unsigned_dev: req.allow_unsigned_dev == Some(true),
            allow_downgrade: req.allow_downgrade == Some(true),
            allow_publisher_change: false,
        },
        req,
    )
}

pub fn install_plugin_with_policy(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    habitat: RuntimeHabitat,
    role: UserRole,
    trusted_roots: &[PluginTrustRoot],
    req: &InstallPluginRequest,
) -> LumiResult<PluginRecord> {
    install_manifest_or_package(
        view,
        ssrf_guard,
        trusted_roots,
        InstallPolicy {
            vault: Some(vault),
            allow_unsigned_dev: req.allow_unsigned_dev == Some(true)
                && (habitat == RuntimeHabitat::DesktopLocal || role == UserRole::Admin),
            allow_downgrade: req.allow_downgrade == Some(true),
            allow_publisher_change: req.allow_publisher_change == Some(true),
        },
        req,
    )
}

pub fn install_plugin_package_with_policy(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    habitat: RuntimeHabitat,
    role: UserRole,
    trusted_roots: &[PluginTrustRoot],
    req: &InstallPluginPackageRequest,
) -> LumiResult<PluginRecord> {
    install_package(
        view,
        ssrf_guard,
        trusted_roots,
        InstallPolicy {
            vault: Some(vault),
            allow_unsigned_dev: req.allow_unsigned_dev == Some(true)
                && (habitat == RuntimeHabitat::DesktopLocal || role == UserRole::Admin),
            allow_downgrade: req.allow_downgrade == Some(true),
            allow_publisher_change: req.allow_publisher_change == Some(true),
        },
        &req.package,
        None,
    )
}

fn install_manifest_or_package(
    view: &FencedStoreView<'_>,
    ssrf_guard: &SsrfGuard,
    trusted_roots: &[PluginTrustRoot],
    policy: InstallPolicy<'_>,
    req: &InstallPluginRequest,
) -> LumiResult<PluginRecord> {
    if let Some(package) = &req.package {
        return install_package(
            view,
            ssrf_guard,
            trusted_roots,
            policy,
            package,
            Some(&req.manifest),
        );
    }
    let manifest_raw_json = serde_json::to_string(&req.manifest)?;
    let package = PluginPackageV1 {
        package_version: 1,
        manifest_sha256: sha256_hex(manifest_raw_json.as_bytes()),
        manifest_raw_json,
        wasm_base64: None,
        signature: None,
    };
    install_package(view, ssrf_guard, trusted_roots, policy, &package, None)
}

fn install_package(
    view: &FencedStoreView<'_>,
    ssrf_guard: &SsrfGuard,
    trusted_roots: &[PluginTrustRoot],
    policy: InstallPolicy<'_>,
    package: &PluginPackageV1,
    expected_manifest: Option<&PluginManifestV1>,
) -> LumiResult<PluginRecord> {
    let (manifest, wasm, publisher) = if package.signature.is_some() {
        let (manifest, wasm, root) =
            verify_plugin_package_against_roots(package, trusted_roots, ssrf_guard)?;
        (manifest, wasm, Some(root))
    } else if policy.allow_unsigned_dev {
        let (manifest, wasm) = validate_unsigned_package(package, ssrf_guard)?;
        (manifest, wasm, None)
    } else {
        return Err(LumiError::new(
            ErrorCode::Forbidden,
            "Unsigned plugins require explicit opt-in and desktop local or admin access",
        ));
    };
    if expected_manifest.is_some_and(|expected| expected != &manifest) {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Install request manifest does not match the plugin package",
        ));
    }
    persist_package(
        view,
        policy,
        package,
        &manifest,
        wasm.as_deref(),
        publisher.as_ref(),
    )
}

fn persist_package(
    view: &FencedStoreView<'_>,
    policy: InstallPolicy<'_>,
    package: &PluginPackageV1,
    manifest: &PluginManifestV1,
    wasm: Option<&[u8]>,
    publisher: Option<&PluginTrustRoot>,
) -> LumiResult<PluginRecord> {
    let _mutation = PLUGIN_MUTATIONS.lock();
    persist_package_locked(view, policy, package, manifest, wasm, publisher)
}

fn persist_package_locked(
    view: &FencedStoreView<'_>,
    policy: InstallPolicy<'_>,
    package: &PluginPackageV1,
    manifest: &PluginManifestV1,
    wasm: Option<&[u8]>,
    publisher: Option<&PluginTrustRoot>,
) -> LumiResult<PluginRecord> {
    let key_id = publisher.map(|root| root.key_id.as_str());
    let fingerprint = publisher.map(|root| root.fingerprint_sha256.as_str());
    let force_reset_grants = if let Some(existing) = view.get_plugin_record(&manifest.id)? {
        let incoming = Version::parse(&manifest.version).map_err(|_| {
            LumiError::new(
                ErrorCode::ValidationFailed,
                "Plugin version must be valid SemVer",
            )
        })?;
        let installed = Version::parse(&existing.manifest.version).map_err(|_| {
            LumiError::new(
                ErrorCode::Conflict,
                "Installed plugin has an invalid version; uninstall it first",
            )
        })?;
        let downgrade = incoming.cmp_precedence(&installed).is_lt();
        if downgrade && !policy.allow_downgrade {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                "Plugin downgrade requires explicit approval",
            ));
        }
        let publisher_change = existing.publisher_key_id.as_deref() != key_id
            || existing.publisher_pubkey_fingerprint.as_deref() != fingerprint;
        if publisher_change && !policy.allow_publisher_change {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                "Plugin publisher change requires explicit approval and secret erasure",
            ));
        }
        if downgrade || publisher_change {
            let vault = policy.vault.ok_or_else(|| {
                let message = if publisher_change {
                    "Plugin publisher change requires explicit approval and secret erasure"
                } else {
                    "Plugin downgrade requires explicit approval and secret erasure"
                };
                LumiError::new(ErrorCode::Conflict, message)
            })?;
            vault.remove_prefix(&format!("plugin/{}/secret/", manifest.id))?;
        }
        downgrade
            || publisher_change
            || existing.manifest_sha256 != package.manifest_sha256
            || existing.manifest.entry_sha256 != manifest.entry_sha256
    } else {
        true
    };
    view.upsert_plugin_package_record(
        manifest,
        &package.manifest_raw_json,
        &package.manifest_sha256,
        wasm,
        key_id,
        fingerprint,
        publisher.is_some(),
        package
            .signature
            .as_ref()
            .map(|signature| signature.signed_at),
        force_reset_grants,
    )
}

/// Grants a subset of declared capabilities and updates the plugin's enabled state. Rejects
/// scope widening, and `Capability::EmitDomainCommand` with `ErrorCode::Forbidden`.
/// Co-granting network and fenced reads never grants egress: the broker checks
/// the separate `plugin:<id>` body-egress permission at every such fetch.
pub fn grant_plugin_capabilities(
    view: &FencedStoreView<'_>,
    plugin_id: &str,
    req: &GrantPluginCapabilitiesRequest,
) -> LumiResult<PluginRecord> {
    validate_plugin_id(plugin_id)?;
    let _mutation = PLUGIN_MUTATIONS.lock();
    let record = view.get_plugin_record(plugin_id)?.ok_or_else(|| {
        LumiError::new(
            ErrorCode::NotFound,
            format!("Plugin '{plugin_id}' not found"),
        )
    })?;

    for cap in &req.capabilities {
        if matches!(cap, Capability::EmitDomainCommand { .. }) {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                "emit_domain_command capability is disabled in M4",
            ));
        }
        if !is_capability_declared(cap, &record.manifest.capabilities) {
            return Err(LumiError::new(
                ErrorCode::Forbidden,
                format!(
                    "Capability '{}' is not declared by plugin '{plugin_id}' or exceeds declared scope",
                    cap.kind_name()
                ),
            ));
        }
    }

    let expires_at = match req.expires_in_days {
        Some(days) => {
            let delta = i64::from(days).checked_mul(DAY_MS).ok_or_else(|| {
                LumiError::new(ErrorCode::ValidationFailed, "expires_in_days overflow")
            })?;
            let ts = now_ms().checked_add(delta).ok_or_else(|| {
                LumiError::new(
                    ErrorCode::ValidationFailed,
                    "expires_in_days timestamp overflow",
                )
            })?;
            Some(ts)
        }
        None => None,
    };

    view.set_plugin_grants(plugin_id, &req.capabilities, req.enabled, expires_at)
}

/// Erases the isolated secrets and removes the installed plugin and its grants.
pub fn uninstall_plugin(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    plugin_id: &str,
) -> LumiResult<bool> {
    validate_plugin_id(plugin_id)?;
    let _mutation = PLUGIN_MUTATIONS.lock();
    vault.remove_prefix(&format!("plugin/{plugin_id}/secret/"))?;
    view.delete_plugin_record(plugin_id)
}

/// Stores an isolated plugin secret at `plugin/<plugin_id>/secret/<secret_key>`.
pub fn put_plugin_secret(
    vault: &SecretVault,
    plugin_id: &str,
    secret_key: &str,
    secret_value: &str,
) -> LumiResult<()> {
    let key = plugin_vault_key(plugin_id, secret_key)?;
    if secret_value.is_empty() {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin secret value cannot be empty",
        ));
    }
    let _mutation = PLUGIN_MUTATIONS.lock();
    vault.put(&key, secret_value)
}
