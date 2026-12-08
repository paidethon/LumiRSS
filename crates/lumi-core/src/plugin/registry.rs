//! Public HTTPS-only plugin registry fetching and signed package installation.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::{redirect::Policy, Client};
use serde::de::DeserializeOwned;
use url::Url;

use crate::agent::FencedStoreView;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    now_ms, InstallPluginFromRegistryRequest, PluginManifestV1, PluginPackageV1, PluginRecord,
    PluginRegistryEntryV1, PluginRegistryIndexV1, PluginTrustRoot,
};
use crate::net::{AllowlistPolicy, SsrfGuard, SsrfSafeDnsResolver};
use crate::secrets::SecretVault;

use super::{
    persist_package_locked, validate_plugin_id, verify_plugin_package_against_roots,
    verify_plugin_registry_index, InstallPolicy,
};

const MAX_REGISTRY_BYTES: usize = 2 * 1024 * 1024;
const MAX_PACKAGE_BYTES: usize = 6 * 1024 * 1024;
static WATERMARKS: Mutex<()> = Mutex::new(());

pub async fn fetch_verified_plugin_registry(
    view: &FencedStoreView<'_>,
    ssrf_guard: &SsrfGuard,
    trusted_roots: &[PluginTrustRoot],
    registry_url: &str,
) -> LumiResult<PluginRegistryIndexV1> {
    let url = checked_https_url(ssrf_guard, registry_url)?;
    fetch_registry(view, trusted_roots, &url).await
}

pub async fn install_plugin_from_registry(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    trusted_roots: &[PluginTrustRoot],
    req: &InstallPluginFromRegistryRequest,
) -> LumiResult<PluginRecord> {
    install_plugin_from_registry_with_roots_loader(
        view,
        vault,
        ssrf_guard,
        trusted_roots,
        || Ok(trusted_roots.to_vec()),
        req,
    )
    .await
}

pub async fn install_plugin_from_registry_with_roots_loader<F>(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    initial_trusted_roots: &[PluginTrustRoot],
    reload_trusted_roots: F,
    req: &InstallPluginFromRegistryRequest,
) -> LumiResult<PluginRecord>
where
    F: FnOnce() -> LumiResult<Vec<PluginTrustRoot>>,
{
    validate_plugin_id(&req.plugin_id)?;
    let registry_url = checked_https_url(ssrf_guard, &req.registry_url)?;
    let index = fetch_registry(view, initial_trusted_roots, &registry_url).await?;
    let entry = find_registry_entry(&index, &req.plugin_id)?;
    let package_url = checked_https_url(ssrf_guard, &entry.package_url)?;
    let package: PluginPackageV1 = fetch_json(package_url, MAX_PACKAGE_BYTES).await?;
    commit_fetched_registry_install(
        view,
        vault,
        ssrf_guard,
        &registry_url,
        &index,
        entry,
        &package,
        initial_trusted_roots,
        reload_trusted_roots,
        req,
    )
}

/// Validates a pre-fetched signed registry index and package through the same initial
/// verification and live trust-root commit boundary as
/// [`install_plugin_from_registry_with_roots_loader`].
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn commit_verified_registry_install<F>(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    initial_trusted_roots: &[PluginTrustRoot],
    reload_trusted_roots: F,
    req: &InstallPluginFromRegistryRequest,
    index: &PluginRegistryIndexV1,
    package: &PluginPackageV1,
) -> LumiResult<PluginRecord>
where
    F: FnOnce() -> LumiResult<Vec<PluginTrustRoot>>,
{
    validate_plugin_id(&req.plugin_id)?;
    let registry_url = checked_https_url(ssrf_guard, &req.registry_url)?;
    let initial_registry_root =
        verify_plugin_registry_index(index, initial_trusted_roots, now_ms())?;
    {
        let _watermarks = WATERMARKS.lock();
        check_watermark(view, &registry_url, index)?;
        view.advance_registry_watermark(
            registry_url.as_str(),
            &initial_registry_root.key_id,
            index.sequence,
        )?;
    }
    let entry = find_registry_entry(index, &req.plugin_id)?;
    let _ = checked_https_url(ssrf_guard, &entry.package_url)?;
    commit_fetched_registry_install(
        view,
        vault,
        ssrf_guard,
        &registry_url,
        index,
        entry,
        package,
        initial_trusted_roots,
        reload_trusted_roots,
        req,
    )
}

#[allow(clippy::too_many_arguments)]
fn commit_fetched_registry_install<F>(
    view: &FencedStoreView<'_>,
    vault: &SecretVault,
    ssrf_guard: &SsrfGuard,
    registry_url: &Url,
    index: &PluginRegistryIndexV1,
    entry: &PluginRegistryEntryV1,
    package: &PluginPackageV1,
    initial_trusted_roots: &[PluginTrustRoot],
    reload_trusted_roots: F,
    req: &InstallPluginFromRegistryRequest,
) -> LumiResult<PluginRecord>
where
    F: FnOnce() -> LumiResult<Vec<PluginTrustRoot>>,
{
    // There is no developer-mode fallback for registry installs.
    let (initial_manifest, _initial_wasm, initial_root) =
        verify_plugin_package_against_roots(package, initial_trusted_roots, ssrf_guard)?;
    verify_package_matches_entry(entry, package, &initial_manifest, &initial_root)?;

    // Reload and revalidate live trust roots, index freshness, package signature, and
    // sequence watermark under both locks (strict DAG: WATERMARKS -> PLUGIN_MUTATIONS) so
    // mid-download revocations or concurrent trust-root sweeps are fully serialized.
    let _watermarks = WATERMARKS.lock();
    let _mutation = super::PLUGIN_MUTATIONS.lock();
    let live_roots = reload_trusted_roots()?;
    verify_plugin_registry_index(index, &live_roots, now_ms())?;
    let (manifest, wasm, live_pkg_root) =
        verify_plugin_package_against_roots(package, &live_roots, ssrf_guard)?;
    verify_package_matches_entry(entry, package, &manifest, &live_pkg_root)?;
    check_watermark(view, registry_url, index)?;
    persist_package_locked(
        view,
        InstallPolicy {
            vault: Some(vault),
            allow_unsigned_dev: false,
            allow_downgrade: req.allow_downgrade == Some(true),
            allow_publisher_change: req.allow_publisher_change == Some(true),
        },
        package,
        &manifest,
        wasm.as_deref(),
        Some(&live_pkg_root),
    )
}

fn find_registry_entry<'a>(
    index: &'a PluginRegistryIndexV1,
    plugin_id: &str,
) -> LumiResult<&'a PluginRegistryEntryV1> {
    index
        .plugins
        .iter()
        .find(|entry| entry.id == plugin_id)
        .ok_or_else(|| LumiError::new(ErrorCode::NotFound, "Plugin not found in signed registry"))
}

fn verify_package_matches_entry(
    entry: &PluginRegistryEntryV1,
    package: &PluginPackageV1,
    manifest: &PluginManifestV1,
    root: &PluginTrustRoot,
) -> LumiResult<()> {
    if manifest.id != entry.id
        || manifest.name != entry.name
        || manifest.version != entry.version
        || manifest.runtime != entry.runtime
        || package.manifest_sha256 != entry.manifest_sha256
        || manifest.entry_sha256 != entry.entry_sha256
        || root.key_id != entry.publisher_key_id
        || manifest.min_core_version != entry.min_core_version
    {
        return Err(LumiError::new(
            ErrorCode::ValidationFailed,
            "Fetched plugin package does not match the signed registry entry",
        ));
    }
    Ok(())
}

async fn fetch_registry(
    view: &FencedStoreView<'_>,
    trusted_roots: &[PluginTrustRoot],
    url: &Url,
) -> LumiResult<PluginRegistryIndexV1> {
    let index = fetch_json(url.clone(), MAX_REGISTRY_BYTES).await?;
    let root = verify_plugin_registry_index(&index, trusted_roots, now_ms())?;
    let _watermarks = WATERMARKS.lock();
    check_watermark(view, url, &index)?;
    view.advance_registry_watermark(url.as_str(), &root.key_id, index.sequence)?;
    Ok(index)
}

fn check_watermark(
    view: &FencedStoreView<'_>,
    url: &Url,
    index: &PluginRegistryIndexV1,
) -> LumiResult<()> {
    if view
        .get_registry_watermark(url.as_str(), &index.signature.publisher_key_id)?
        .is_some_and(|max_sequence| index.sequence < max_sequence)
    {
        return Err(LumiError::new(
            ErrorCode::Conflict,
            "Plugin registry sequence rollback rejected",
        ));
    }
    Ok(())
}

fn checked_https_url(ssrf_guard: &SsrfGuard, raw_url: &str) -> LumiResult<Url> {
    let mut url = ssrf_guard
        .validate_url_syntax_with_policy(raw_url, AllowlistPolicy::PublicOnly)?
        .url;
    if url.scheme() != "https" {
        return Err(LumiError::new(
            ErrorCode::SsrfBlocked,
            "Plugins require public HTTPS registry and package URLs",
        ));
    }
    // Fragments do not affect HTTP requests and must not create new watermarks.
    url.set_fragment(None);
    Ok(url)
}

async fn fetch_json<T: DeserializeOwned>(url: Url, max_bytes: usize) -> LumiResult<T> {
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .dns_resolver(Arc::new(SsrfSafeDnsResolver::public_only()))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| {
            LumiError::new(
                ErrorCode::Internal,
                "Could not build plugin registry HTTP client",
            )
        })?;
    let mut response = client.get(url).send().await.map_err(fetch_failed)?;
    if response.status().is_redirection() {
        return Err(LumiError::new(
            ErrorCode::SsrfBlocked,
            "Plugin registry and package redirects are blocked",
        ));
    }
    if !response.status().is_success() {
        return Err(LumiError::retryable(
            ErrorCode::FetchFailed,
            format!(
                "Plugin registry request returned HTTP {}",
                response.status().as_u16()
            ),
        ));
    }
    let too_large = || {
        LumiError::new(
            ErrorCode::ValidationFailed,
            "Plugin registry or package response exceeds its byte limit",
        )
    };
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(fetch_failed)? {
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

fn fetch_failed(error: reqwest::Error) -> LumiError {
    if blocked_dns_error(&error) {
        return LumiError::new(
            ErrorCode::SsrfBlocked,
            "Plugin registry host resolved to a blocked address",
        );
    }
    LumiError::retryable(
        ErrorCode::FetchFailed,
        "Plugin registry network request failed",
    )
}

pub(super) fn blocked_dns_error(error: &reqwest::Error) -> bool {
    use std::error::Error as _;

    let mut source = error.source();
    while let Some(cause) = source {
        if cause
            .downcast_ref::<LumiError>()
            .is_some_and(|err| err.code() == ErrorCode::SsrfBlocked)
            || cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|err| err.kind() == std::io::ErrorKind::PermissionDenied)
        {
            return true;
        }
        source = cause.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_https_targets_are_accepted() {
        let guard = SsrfGuard::new(["operator.example.com"]);
        for blocked in [
            "http://registry.example.com/index.json",
            "https://127.0.0.1/index.json",
            "https://operator.example.com/index.json",
            "https://user:password@registry.example.com/index.json",
        ] {
            assert_eq!(
                checked_https_url(&guard, blocked).unwrap_err().code(),
                ErrorCode::SsrfBlocked
            );
        }
        assert_eq!(
            checked_https_url(&guard, "https://REGISTRY.example.com:443/index.json#ignore")
                .unwrap()
                .as_str(),
            "https://registry.example.com/index.json",
        );
    }
}
