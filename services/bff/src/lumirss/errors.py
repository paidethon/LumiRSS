"""Stable error envelope: exception-type -> (status, type) mapping."""

from fastapi import Request
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse

from lumirss.adapters.freshrss import (
    AuthenticationError,
    ConfigError,
    EntryNotFound,
    UpstreamConnectionError,
    UpstreamError,
)
from lumirss.adapters.freshrss_control import (
    CategoryLabelConflict,
    CategoryNotFound,
    DefaultCategoryImmutable,
    FeedRejectedError,
    InvalidCategoryLabel,
    InvalidCategoryReference,
    InvalidFeedUrl,
    SubscriptionConflict,
    SubscriptionNotFound,
)
from lumirss.ai_profiles import AiProfileNotFound
from lumirss.ai_provider import (
    AiAuthError,
    AiInvalidResponse,
    AiModelError,
    AiNotConfigured,
    AiRateLimited,
    AiTimeout,
    AiUpstreamError,
)
from lumirss.ai_settings import InvalidAiSettings
from lumirss.ai_summary import AiContentUnavailable
from lumirss.ai_translation_segments import SegmentTranslationUnavailable
from lumirss.app_settings import AppSettingsConflict, InvalidAppSettings
from lumirss.auth_store import (
    InvalidCredentials,
    PasswordNotInitialized,
    WeakPassword,
)
from lumirss.backup import (
    BackupBusy,
    BackupChecksumMismatch,
    BackupFreshrssUnavailable,
    BackupInvalid,
    BackupNotFound,
    BackupUnsupportedVersion,
)
from lumirss.bookmarks_io import NetscapeParseError
from lumirss.clip_fetch import ClipFetchError, ClipForbidden
from lumirss.cursor import InvalidCursor
from lumirss.entryref import InvalidEntryReference
from lumirss.feed_preview import (
    FeedFetchError,
    FeedTooLarge,
    NotAFeedError,
    UnsafeFeedUrl,
)
from lumirss.itemref import InvalidItemRef
from lumirss.library import BookmarkInvalid, BookmarkNotFound
from lumirss.library_clips import ClipInvalid, ClipNotFound
from lumirss.middleware import RequestBodyTooLarge
from lumirss.opml import OpmlInvalid, OpmlTooLarge, OpmlTooManyFeeds
from lumirss.restore import (
    RestoreConfirmationRequired,
    RestoreFailed,
    RestorePreviewRequired,
)
from lumirss.rsshub import (
    RssHubFavoriteNotFound,
    RssHubFetchError,
    RssHubInvalidParameters,
    RssHubNotConfigured,
    RssHubRefreshRateLimited,
    RssHubRouteNotFound,
)
from lumirss.rsshub_control import (
    RssHubControlError,
    RssHubCustomCredentialError,
    RssHubInvalidValue,
    RssHubUnknownKey,
)
from lumirss.search_index import SearchQueryError
from lumirss.secrets_store import SecretsStoreError
from lumirss.source_discovery import InvalidSourceUrl, NoFeedDiscovered
from lumirss.subscriptionref import InvalidSubscriptionReference
from lumirss.webdav import WebDavError, WebDavInvalidSettings, WebDavNotConfigured

_ERROR_RESPONSES: dict[type[Exception], tuple[int, str]] = {
    ConfigError: (503, "configuration_error"),
    AuthenticationError: (502, "authentication_error"),
    UpstreamConnectionError: (502, "connection_error"),
    UpstreamError: (502, "upstream_error"),
    InvalidEntryReference: (400, "invalid_entry_reference"),
    EntryNotFound: (404, "entry_not_found"),
    InvalidCursor: (400, "invalid_cursor"),
    InvalidSubscriptionReference: (400, "invalid_subscription_reference"),
    InvalidFeedUrl: (400, "invalid_feed_url"),
    FeedRejectedError: (400, "feed_rejected"),
    SubscriptionConflict: (409, "subscription_conflict"),
    SubscriptionNotFound: (404, "subscription_not_found"),
    InvalidCategoryReference: (400, "invalid_category_reference"),
    InvalidCategoryLabel: (400, "invalid_category_label"),
    CategoryNotFound: (404, "category_not_found"),
    CategoryLabelConflict: (409, "category_label_conflict"),
    DefaultCategoryImmutable: (409, "default_category_immutable"),
    UnsafeFeedUrl: (400, "unsafe_feed_url"),
    FeedFetchError: (502, "feed_fetch_error"),
    FeedTooLarge: (413, "feed_too_large"),
    NotAFeedError: (400, "not_a_feed"),
    OpmlInvalid: (400, "opml_invalid"),
    OpmlTooLarge: (413, "opml_too_large"),
    OpmlTooManyFeeds: (400, "opml_too_many_feeds"),
    InvalidSourceUrl: (400, "invalid_source_url"),
    NoFeedDiscovered: (404, "no_feed_discovered"),
    RssHubNotConfigured: (503, "rsshub_not_configured"),
    RssHubRouteNotFound: (404, "rsshub_route_not_found"),
    RssHubInvalidParameters: (400, "rsshub_invalid_parameters"),
    RssHubFavoriteNotFound: (404, "rsshub_favorite_not_found"),
    InvalidAiSettings: (400, "invalid_ai_settings"),
    AiProfileNotFound: (404, "ai_profile_not_found"),
    InvalidAppSettings: (400, "invalid_app_settings"),
    AppSettingsConflict: (409, "app_settings_conflict"),
    AiNotConfigured: (503, "ai_not_configured"),
    SegmentTranslationUnavailable: (400, "translation_unavailable"),
    RssHubCustomCredentialError: (400, "rsshub_invalid_value"),
    AiAuthError: (502, "ai_auth_error"),
    AiModelError: (502, "ai_model_error"),
    AiRateLimited: (429, "ai_rate_limited"),
    AiTimeout: (504, "ai_timeout"),
    AiInvalidResponse: (502, "ai_invalid_response"),
    AiUpstreamError: (502, "ai_upstream_error"),
    AiContentUnavailable: (422, "ai_content_unavailable"),
    RssHubControlError: (400, "rsshub_invalid_value"),
    RssHubUnknownKey: (400, "rsshub_unknown_key"),
    RssHubInvalidValue: (400, "rsshub_invalid_value"),
    BackupBusy: (409, "backup_busy"),
    BackupNotFound: (404, "backup_not_found"),
    BackupInvalid: (400, "backup_invalid"),
    BackupChecksumMismatch: (400, "backup_checksum_mismatch"),
    BackupUnsupportedVersion: (409, "backup_unsupported_version"),
    BackupFreshrssUnavailable: (503, "backup_freshrss_unavailable"),
    WebDavNotConfigured: (503, "webdav_not_configured"),
    WebDavInvalidSettings: (400, "webdav_invalid_settings"),
    WebDavError: (502, "webdav_error"),
    RestoreConfirmationRequired: (400, "backup_restore_confirmation_required"),
    RestorePreviewRequired: (400, "backup_restore_preview_required"),
    RestoreFailed: (500, "restore_failed"),
    SecretsStoreError: (500, "secret_store_error"),
    RequestBodyTooLarge: (413, "request_too_large"),
    SearchQueryError: (400, "invalid_search_query"),
    InvalidCredentials: (401, "invalid_credentials"),
    PasswordNotInitialized: (503, "auth_not_initialized"),
    WeakPassword: (400, "weak_password"),
    NetscapeParseError: (400, "bookmarks_import_invalid"),
    BookmarkInvalid: (400, "invalid_bookmark"),
    BookmarkNotFound: (404, "bookmark_not_found"),
    InvalidItemRef: (400, "invalid_item_ref"),
    ClipFetchError: (502, "clip_fetch_failed"),
    ClipForbidden: (400, "clip_fetch_forbidden"),
    ClipInvalid: (400, "invalid_clip"),
    ClipNotFound: (404, "clip_not_found"),
}


def register_error_handlers(app) -> None:
    """Attach stable-envelope exception handlers to the FastAPI app."""

    async def adapter_error_handler(request: Request, exc: Exception) -> JSONResponse:
        status, error_type = _ERROR_RESPONSES[type(exc)]
        return JSONResponse(
            status_code=status,
            content={"error": {"type": error_type, "message": str(exc)}},
        )

    for exc_type in _ERROR_RESPONSES:
        if exc_type in (RssHubFetchError, FeedFetchError, UnsafeFeedUrl):
            continue
        app.add_exception_handler(exc_type, adapter_error_handler)

    @app.exception_handler(RssHubFetchError)
    async def rsshub_fetch_error_handler(
        request: Request, exc: RssHubFetchError
    ) -> JSONResponse:
        return JSONResponse(
            status_code=502,
            content={
                "error": {
                    "type": "rsshub_fetch_error",
                    "message": str(exc),
                    "failureClass": exc.failure_class,
                }
            },
        )

    @app.exception_handler(RssHubRefreshRateLimited)
    async def rsshub_refresh_rate_limited_handler(
        request: Request, exc: RssHubRefreshRateLimited
    ) -> JSONResponse:
        return JSONResponse(
            status_code=429,
            headers={"Retry-After": str(exc.retry_after_s)},
            content={
                "error": {
                    "type": "rsshub_refresh_rate_limited",
                    "message": str(exc),
                    "retryAfterSeconds": exc.retry_after_s,
                }
            },
        )

    @app.exception_handler(FeedFetchError)
    @app.exception_handler(UnsafeFeedUrl)
    async def feed_fetch_redirect_chain_handler(
        request: Request, exc: Exception
    ) -> JSONResponse:
        status, error_type = _ERROR_RESPONSES[type(exc)]
        chain = getattr(exc, "redirect_chain", None) or []
        content: dict[str, object] = {
            "error": {"type": error_type, "message": str(exc)}
        }
        if len(chain) > 1 or any(hop.get("status") is None for hop in chain):
            error_payload: dict[str, object] = content["error"]  # type: ignore[assignment]
            error_payload["redirectChain"] = [dict(hop) for hop in chain]
            error_payload["failedHop"] = chain[-1]["url"]
        return JSONResponse(status_code=status, content=content)

    @app.exception_handler(RequestValidationError)
    async def request_validation_handler(
        request: Request, exc: RequestValidationError
    ) -> JSONResponse:
        return JSONResponse(
            status_code=422,
            content={
                "error": {
                    "type": "invalid_request",
                    "message": "The request body failed validation.",
                }
            },
        )
