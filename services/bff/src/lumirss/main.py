"""LumiRSS BFF application entry point — lean core assembly."""

import asyncio
import logging
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path

import httpx
from fastapi import FastAPI

from lumirss.accounts_store import AccountsStore
from lumirss.config import get_lumi_settings
from lumirss.control_resources import user_freshrss_adapter
from lumirss.errors import register_error_handlers
from lumirss.middleware import (
    MAX_REQUEST_BODY_BYTES,  # noqa: F401
    InternalTokenMiddleware,
    NoStoreCacheMiddleware,
    RateLimitMiddleware,
    RequestCorrelationMiddleware,
    RequestLogMiddleware,
    RequestSizeLimitMiddleware,
    SessionAuthMiddleware,
)
from lumirss.owner_migration import ensure_owner_migration
from lumirss.routers import (
    admin,
    ai_settings,
    auth,
    backup,
    clips,
    discovery,
    entries,
    entry_ai,
    feed_filters,
    feeds,
    health,
    library,
    operations,
    opml,
    passkeys,
    read_later,
    rsshub,
    search,
    settings,
    subscriptions,
    totp,
)
from lumirss.runtime import SCHEDULERS
from lumirss.search_index import SearchIndexService
from lumirss.secrets_store import SecretsStore
from lumirss.storage import Database, close_all_pools
from lumirss.user_scope import (
    RoutingDatabase,
    RoutingSecretsStore,
    for_each_active_user,
)

_logger = logging.getLogger("lumirss.search")


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    """Startup/shutdown lifecycle: shared HTTP client, control & per-user DBs, search sync."""
    app.state.http_client = httpx.AsyncClient(
        timeout=httpx.Timeout(10.0, connect=5.0),
        trust_env=False,
    )

    control_settings = get_lumi_settings()
    app.state.control_db = Database(
        control_settings.LUMIRSS_DB_PATH, schema_kind="control"
    )
    users_root = Path(control_settings.LUMIRSS_DB_PATH).expanduser().parent / "users"
    app.state.users_root = users_root
    app.state.control_secrets = SecretsStore(
        Path(control_settings.secrets_path).parent / "control-secrets.json"
    )
    app.state.accounts = AccountsStore(app.state.control_db)
    owner_id = await ensure_owner_migration(
        app.state.control_db, app.state.control_secrets
    )
    app.state.owner_id = owner_id

    app.state.db = RoutingDatabase(control_settings.LUMIRSS_DB_PATH, users_root)
    app.state.secrets_store = RoutingSecretsStore(users_root)
    app.state.user_services = {}
    app.state.user_env_cache = {}

    # Lazy test/override slots
    app.state.ai_settings_store = None
    app.state.ai_profile_store = None
    app.state.app_settings_store = None
    app.state.summary_service = None
    app.state.translation_service = None
    app.state.freshrss_adapter = None
    app.state.freshrss_control_adapter = None
    app.state.feed_preview_service = None
    app.state.source_discovery_service = None
    app.state.rsshub_service = None
    app.state.rsshub_preview_cache = None
    app.state.rsshub_credentials_store = None
    app.state.segment_translation_service = None
    app.state.operations_service = None
    app.state.rsshub_control_store = None
    app.state.backup_jobs = None
    app.state.webdav_settings = None
    app.state.backup_engine = None
    app.state.restore_service = None
    app.state.search_service = None
    app.state.library_store = None
    app.state.clip_store = None
    app.state.read_later_store = None
    app.state.library_search_writer = None

    interval = control_settings.LUMIRSS_SEARCH_SYNC_INTERVAL
    app.state.search_sync_task = None
    if interval > 0:

        async def search_sync_loop() -> None:
            async def sync_user(uid: str) -> None:
                cache = app.state.user_services
                key = (uid, "search_service")
                service = cache.get(key)
                if service is None:
                    adapter = await user_freshrss_adapter(app.state, uid)
                    if adapter is None:
                        return
                    service = SearchIndexService(app.state.db, adapter)
                    cache[key] = service
                await service.maybe_sync()

            while True:
                await asyncio.sleep(interval)
                await for_each_active_user(
                    app.state, sync_user, logger=_logger, task_label="search_sync"
                )

        app.state.search_sync_task = SCHEDULERS.start(
            "search_sync", lambda: asyncio.create_task(search_sync_loop())
        )

    yield

    await SCHEDULERS.stop_all(timeout=10.0)
    await app.state.http_client.aclose()
    close_all_pools()


app = FastAPI(
    title="LumiRSS BFF",
    lifespan=lifespan,
    response_model_exclude_none=True,
)

app.add_middleware(RequestSizeLimitMiddleware)
app.add_middleware(RateLimitMiddleware)
app.add_middleware(InternalTokenMiddleware)
app.add_middleware(SessionAuthMiddleware)
app.add_middleware(RequestLogMiddleware)
app.add_middleware(NoStoreCacheMiddleware)
app.add_middleware(RequestCorrelationMiddleware)

app.include_router(health.router)
app.include_router(auth.router)
app.include_router(passkeys.router)
app.include_router(totp.router)
app.include_router(admin.router)
app.include_router(feeds.router)
app.include_router(entries.router)
app.include_router(read_later.router)
app.include_router(feed_filters.router)
app.include_router(subscriptions.router)
app.include_router(discovery.router)
app.include_router(rsshub.router)
app.include_router(opml.router)
app.include_router(ai_settings.router)
app.include_router(entry_ai.router)
app.include_router(settings.router)
app.include_router(operations.router)
app.include_router(backup.router)
app.include_router(search.router)
app.include_router(library.router)
app.include_router(clips.router)

register_error_handlers(app)
