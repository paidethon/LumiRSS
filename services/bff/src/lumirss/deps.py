"""Per-request dependency accessors (lazily cached per verified user)."""

import re
from typing import Annotated

from fastapi import Request
from pydantic import BeforeValidator, SecretStr

from lumirss.adapters.freshrss import ConfigError, FreshRSSAdapter
from lumirss.adapters.freshrss_control import FreshRSSControlAdapter
from lumirss.ai_profiles import AiProfileStore, PurposeAiSettings
from lumirss.ai_settings import AiSettingsStore
from lumirss.ai_summary import SummaryService
from lumirss.ai_translation import TranslationService
from lumirss.ai_translation_segments import SegmentTranslationService
from lumirss.app_settings import AppSettingsStore
from lumirss.backup import BackupEngine, BackupJobStore, WebDavSettingsStore
from lumirss.config import FreshRSSSettings, get_lumi_settings
from lumirss.feed_preview import FeedPreviewService
from lumirss.library import LibraryStore
from lumirss.library_clips import ClipStore
from lumirss.operations import OperationsService
from lumirss.read_later import ReadLaterStore
from lumirss.restore import RestoreService
from lumirss.rsshub import RssHubPreviewCache, RssHubService
from lumirss.rsshub_control import RssHubControlStore, RssHubCustomCredentialStore
from lumirss.search_index import SearchIndexService
from lumirss.search_library import LibrarySearchWriter
from lumirss.secrets_store import SecretsStore
from lumirss.source_discovery import SourceDiscoveryService
from lumirss.user_scope import require_user_id

_CANONICAL_INT_RE = re.compile(r"^(?:0|[1-9][0-9]*)$")


def _parse_canonical_int(value: object) -> object:
    if isinstance(value, str) and not _CANONICAL_INT_RE.match(value):
        raise ValueError("resource id must be a canonical non-negative integer")
    return value


StrictId = Annotated[int, BeforeValidator(_parse_canonical_int)]


def _cached_on_app_state(request: Request, attr: str, build):
    """Lazily create and cache one service per (user_id, attr)."""
    injected = getattr(request.app.state, attr, None)
    if injected is not None:
        return injected
    scope = getattr(request, "scope", None)
    principal = scope.get("lumi_principal") if scope else None
    if principal is None:
        value = build()
        setattr(request.app.state, attr, value)
        return value
    cache = request.app.state.user_services
    key = (principal["user_id"], attr)
    if key not in cache:
        cache[key] = build()
        if get_lumi_settings().LUMIRSS_AUTH_MODE != "session":
            setattr(request.app.state, attr, cache[key])
    return cache[key]


def user_env(request: Request):
    env = request.scope.get("lumi_user_env")
    if env is None:
        raise ConfigError("Request has no verified user environment.")
    return env


def _user_secrets(request: Request) -> SecretsStore:
    return request.app.state.secrets_store


def _get_adapter(request: Request) -> FreshRSSAdapter:
    env = user_env(request)
    return _cached_on_app_state(
        request,
        "freshrss_adapter",
        lambda: _build_user_adapter(request, env),
    )


def _build_user_adapter(request: Request, env) -> FreshRSSAdapter:
    if not (env.freshrss_base_url and env.freshrss_username):
        raise ConfigError(
            "FreshRSS is not bound for this account yet. Finish account "
            "activation (FreshRSS binding) before reading feeds."
        )
    api_password = _user_secrets(request).get("freshrss_api_password") or ""
    if not api_password:
        raise ConfigError("FreshRSS API password is missing for this account.")
    settings = FreshRSSSettings(
        FRESHRSS_BASE_URL=env.freshrss_base_url,
        FRESHRSS_USERNAME=env.freshrss_username,
        FRESHRSS_API_PASSWORD=SecretStr(api_password),
        FRESHRSS_PUBLIC_URL=env.freshrss_public_url,
    )
    require_user_id()
    return FreshRSSAdapter(request.app.state.http_client, settings)


def _get_adapter_or_none(request: Request) -> FreshRSSAdapter | None:
    try:
        return _get_adapter(request)
    except ConfigError:
        return None


def _get_control_adapter(request: Request) -> FreshRSSControlAdapter:
    return _cached_on_app_state(
        request,
        "freshrss_control_adapter",
        lambda: FreshRSSControlAdapter(_get_adapter(request)),
    )


def _get_preview_service(request: Request) -> FeedPreviewService:
    return _cached_on_app_state(
        request,
        "feed_preview_service",
        lambda: FeedPreviewService(_get_control_adapter(request)),
    )


def _preview_json(preview) -> dict[str, object]:
    return {
        "title": preview.title,
        "feedUrl": preview.feed_url,
        "siteUrl": preview.site_url,
        "description": preview.description,
        "format": preview.format,
        "alreadySubscribed": preview.already_subscribed,
        "encodingInspection": getattr(preview, "encoding_info", None),
        "redirectChain": (
            preview.chain_json()
            if getattr(preview, "redirect_chain", None) is not None
            and hasattr(preview, "chain_json")
            else None
        ),
    }


def _get_discovery_service(request: Request) -> SourceDiscoveryService:
    return _cached_on_app_state(
        request,
        "source_discovery_service",
        lambda: SourceDiscoveryService(),
    )


def _get_rsshub_service(request: Request) -> RssHubService:
    return _cached_on_app_state(
        request,
        "rsshub_service",
        lambda: RssHubService(
            request.app.state.http_client, _get_control_adapter(request)
        ),
    )


def _get_rsshub_preview_cache(request: Request) -> RssHubPreviewCache:
    injected = getattr(request.app.state, "rsshub_preview_cache", None)
    if injected is not None:
        return injected
    cache = RssHubPreviewCache()
    request.app.state.rsshub_preview_cache = cache
    return cache


def _get_ai_settings_store(request: Request) -> AiSettingsStore:
    return _cached_on_app_state(
        request,
        "ai_settings_store",
        lambda: AiSettingsStore(request.app.state.db),
    )


def _get_ai_profile_store(request: Request) -> AiProfileStore:
    return _cached_on_app_state(
        request,
        "ai_profile_store",
        lambda: AiProfileStore(
            request.app.state.db, request.app.state.secrets_store
        ),
    )


def _get_secrets_store(request: Request) -> SecretsStore:
    return request.app.state.secrets_store


def _purpose_settings(request: Request, purpose: str) -> PurposeAiSettings:
    return PurposeAiSettings(
        _get_ai_settings_store(request), _get_ai_profile_store(request), purpose
    )


def _provider_factory_for(request: Request, purpose: str):
    async def factory(base_url: str, model: str):
        profile_store = _get_ai_profile_store(request)
        effective = await profile_store.effective_config(
            purpose,
            await _get_ai_settings_store(request).load(),
            get_lumi_settings().AI_API_KEY.get_secret_value(),
        )
        from lumirss.ai_provider import build_provider

        return build_provider(
            request.app.state.http_client,
            provider=effective.provider,
            base_url=effective.base_url or base_url,
            model=effective.model or model,
            api_key=effective.api_key or "",
        )

    return factory


def _get_segment_service(request: Request) -> SegmentTranslationService:
    return _cached_on_app_state(
        request,
        "segment_translation_service",
        lambda: SegmentTranslationService(
            db=request.app.state.db,
            settings_store=_purpose_settings(request, "translation"),
            provider_factory=_provider_factory_for(request, "translation"),
        ),
    )


def _get_app_settings_store(request: Request) -> AppSettingsStore:
    return _cached_on_app_state(
        request,
        "app_settings_store",
        lambda: AppSettingsStore(request.app.state.db),
    )


def _ai_service(request: Request, service_cls, attr: str, purpose: str):
    return _cached_on_app_state(
        request,
        attr,
        lambda: service_cls(
            db=request.app.state.db,
            adapter=_get_adapter(request),
            settings_store=_purpose_settings(request, purpose),
            provider_factory=_provider_factory_for(request, purpose),
        ),
    )


def _get_summary_service(request: Request) -> SummaryService:
    return _ai_service(request, SummaryService, "summary_service", "summary")


def _get_translation_service(request: Request) -> TranslationService:
    return _ai_service(
        request, TranslationService, "translation_service", "translation"
    )


def _get_operations_service(request: Request) -> OperationsService:
    return _cached_on_app_state(
        request,
        "operations_service",
        lambda: OperationsService(request.app.state.http_client, request.app.state.db),
    )


def _get_rsshub_credentials_store(request: Request) -> RssHubCustomCredentialStore:
    return _cached_on_app_state(
        request,
        "rsshub_credentials_store",
        lambda: RssHubCustomCredentialStore(
            request.app.state.db, request.app.state.secrets_store
        ),
    )


def _get_rsshub_control_store(request: Request) -> RssHubControlStore:
    return _cached_on_app_state(
        request,
        "rsshub_control_store",
        lambda: RssHubControlStore(
            request.app.state.db, request.app.state.secrets_store
        ),
    )


def _get_backup_jobs(request: Request) -> BackupJobStore:
    return _cached_on_app_state(
        request,
        "backup_jobs",
        lambda: BackupJobStore(request.app.state.db),
    )


def _get_webdav_settings(request: Request) -> WebDavSettingsStore:
    return _cached_on_app_state(
        request,
        "webdav_settings",
        lambda: WebDavSettingsStore(
            request.app.state.db, request.app.state.secrets_store
        ),
    )


def _get_backup_engine(request: Request) -> BackupEngine:
    def build():
        jobs = _get_backup_jobs(request)
        webdav = _get_webdav_settings(request)

        async def webdav_factory():
            doc = await webdav.load()
            return await webdav.build_client(doc)

        return BackupEngine(request.app.state.db, jobs, webdav, webdav_factory)

    return _cached_on_app_state(request, "backup_engine", build)


def _get_restore_service(request: Request) -> RestoreService:
    def build():
        engine = _get_backup_engine(request)
        return RestoreService(
            request.app.state.db,
            get_lumi_settings(),
            engine.create_safety_backup,
        )

    return _cached_on_app_state(request, "restore_service", build)


def _get_search_service(request: Request) -> SearchIndexService:
    def build():
        adapter = _get_adapter_or_none(request)
        return SearchIndexService(request.app.state.db, adapter)

    return _cached_on_app_state(request, "search_service", build)


def _get_library_store(request: Request) -> LibraryStore:
    return _cached_on_app_state(
        request,
        "library_store",
        lambda: LibraryStore(request.app.state.db),
    )


def _get_clip_store(request: Request) -> ClipStore:
    return _cached_on_app_state(
        request,
        "clip_store",
        lambda: ClipStore(request.app.state.db),
    )


def _get_read_later_store(request: Request) -> ReadLaterStore:
    return _cached_on_app_state(
        request,
        "read_later_store",
        lambda: ReadLaterStore(request.app.state.db),
    )


def _get_library_search_writer(request: Request) -> LibrarySearchWriter:
    return _cached_on_app_state(
        request,
        "library_search_writer",
        lambda: LibrarySearchWriter(request.app.state.db),
    )
