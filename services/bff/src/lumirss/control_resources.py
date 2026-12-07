"""Control-plane resource helpers (multi-account FreshRSS pool binding & background adapters)."""

from pydantic import SecretStr

from lumirss.adapters.freshrss import FreshRSSAdapter
from lumirss.config import FreshRSSSettings
from lumirss.user_scope import invalidate_user_env_cache, user_context

_MAX_SOURCE_RESULTS_ERROR_CHARS = 200


async def bind_freshrss_account(
    state,
    user_id: str,
    freshrss_username: str,
    base_url: str,
    public_url: str = "",
    source: str = "pool",
) -> None:
    """Write a user's FreshRSS binding row + API password secret and invalidate cached adapters."""
    control_secrets = state.control_secrets
    password = control_secrets.get(f"freshrss_pool:{freshrss_username}")
    if not password:
        raise LookupError("Pool account password missing — re-register the pool entry.")
    with user_context(user_id):
        await state.db.migrate()
        await state.db.execute(
            "INSERT OR REPLACE INTO freshrss_binding (id, base_url, username, public_url, bound_at, source) "
            "VALUES (1, ?, ?, ?, strftime('%s','now'), ?)",
            (base_url, freshrss_username, public_url, source),
        )
        state.secrets_store.set("freshrss_api_password", password)
    invalidate_user_env_cache(state, user_id)
    user_services = getattr(state, "user_services", None)
    if isinstance(user_services, dict):
        for slot in ("freshrss_adapter", "freshrss_control_adapter", "search_service"):
            user_services.pop((user_id, slot), None)


async def user_freshrss_adapter(state, user_id: str) -> FreshRSSAdapter | None:
    """Build (or reuse) the per-user FreshRSSAdapter from the shared ``(uid, 'freshrss_adapter')`` slot."""
    cache_key = (user_id, "freshrss_adapter")
    cached = state.user_services.get(cache_key)
    if cached is not None:
        return cached
    with user_context(user_id):
        await state.db.migrate()
        row = await state.db.fetch_one(
            "SELECT base_url, username, public_url FROM freshrss_binding WHERE id = 1"
        )
        if row is None or not row["base_url"] or not row["username"]:
            return None
        password = state.secrets_store.get("freshrss_api_password")
        if not password:
            return None
        settings = FreshRSSSettings(
            FRESHRSS_BASE_URL=str(row["base_url"]),
            FRESHRSS_USERNAME=str(row["username"]),
            FRESHRSS_PUBLIC_URL=str(row["public_url"] or ""),
            FRESHRSS_API_PASSWORD=SecretStr(password),
        )
        adapter = FreshRSSAdapter(state.http_client, settings)
    state.user_services[cache_key] = adapter
    return adapter


async def apply_scheme_initial_sources(
    state, user_id: str, source_urls: list[str]
) -> list[dict[str, object]]:
    """Best-effort subscription of an invite scheme's initial sources."""
    adapter = await user_freshrss_adapter(state, user_id)
    if adapter is None:
        return [
            {"url": url, "ok": False, "error": "freshrss_binding_pending"}
            for url in source_urls
        ]
    from lumirss.adapters.freshrss_control import FreshRSSControlAdapter

    control = FreshRSSControlAdapter(adapter)
    results: list[dict[str, object]] = []
    for url in source_urls:
        try:
            await control.subscribe(url)
            results.append({"url": url, "ok": True, "error": None})
        except Exception as exc:  # noqa: BLE001 — best-effort by contract
            results.append(
                {
                    "url": url,
                    "ok": False,
                    "error": str(exc)[:_MAX_SOURCE_RESULTS_ERROR_CHARS],
                }
            )
    return results
