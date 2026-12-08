//! Milestone M4 Pillar 3: Zero-Privilege Default Capability-Gated Plugin Sandbox.
//!
//! All reads and writes are mediated strictly through `&FencedStoreView<'_>`
//! and `CapabilityBroker`, with isolated `plugin/<id>/secret/<key>` vault
//! entries and immutable `'allow'`/`'deny'` capability audit logging.

pub mod broker;
pub mod declarative;
pub mod manifest;

pub use broker::{evaluate_plugin, CapabilityBroker};
pub use declarative::{
    inspect_template_requirements, render_template, sanitize_plain_text, TemplateContext,
    TemplateRequirements,
};
pub use manifest::{
    plugin_vault_key, validate_allowlisted_host, validate_plugin_id, validate_plugin_manifest,
    validate_secret_key, PLUGIN_MANIFEST_MAX_BYTES, PLUGIN_SCHEMA_VERSION,
    PLUGIN_TEMPLATE_MAX_BYTES,
};

use crate::agent::FencedStoreView;
use crate::db::now_ms;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    Capability, GrantPluginCapabilitiesRequest, InstallPluginRequest, PluginRecord,
};
use crate::net::SsrfGuard;
use crate::plugin::manifest::is_capability_declared;
use crate::secrets::SecretVault;

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

/// Validates `req.manifest`, computes its lowercase SHA-256 digest, and installs
/// or upgrades the plugin with `enabled = false` (clearing prior grants whenever
/// `manifest_sha256` changes).
pub fn install_plugin(
    view: &FencedStoreView<'_>,
    ssrf_guard: &SsrfGuard,
    req: &InstallPluginRequest,
) -> LumiResult<PluginRecord> {
    let manifest_sha256 = validate_plugin_manifest(&req.manifest, ssrf_guard)?;
    view.upsert_plugin_manifest(&req.manifest, &manifest_sha256)
}

/// Grants a subset of declared capabilities to an installed plugin and updates
/// its `enabled` state. Rejects undeclared capabilities, scope widening, and
/// `Capability::EmitDomainCommand` (disabled in M4) with `ErrorCode::Forbidden`.
pub fn grant_plugin_capabilities(
    view: &FencedStoreView<'_>,
    plugin_id: &str,
    req: &GrantPluginCapabilitiesRequest,
) -> LumiResult<PluginRecord> {
    validate_plugin_id(plugin_id)?;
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

/// Removes an installed plugin and its stored grants.
pub fn uninstall_plugin(view: &FencedStoreView<'_>, plugin_id: &str) -> LumiResult<bool> {
    validate_plugin_id(plugin_id)?;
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
    vault.put(&key, secret_value)
}
