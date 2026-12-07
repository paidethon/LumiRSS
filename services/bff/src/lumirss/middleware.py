"""Pure-ASGI request hardening & fast session authentication middleware."""

import asyncio
import json
import logging
import re
import time
import urllib.parse
import uuid
from contextvars import ContextVar
from pathlib import Path

from lumirss.config import get_lumi_settings
from lumirss.util import constant_time_equals

MAX_REQUEST_BODY_BYTES = 4 * 1024 * 1024

_request_id_var: ContextVar[str | None] = ContextVar(
    "lumirss_request_id", default=None
)
_REQUEST_ID_HEADER = b"x-request-id"
_SAFE_REQUEST_ID = re.compile(r"^[A-Za-z0-9_.-]{1,64}$")

_logger = logging.getLogger("lumirss.request")
_access_logger = logging.getLogger("lumirss.access")


def current_request_id() -> str | None:
    return _request_id_var.get()


class RequestCorrelationMiddleware:
    """Attach a correlation id to every request/response pair."""

    def __init__(self, app) -> None:
        self.app = app

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return
        headers = dict(scope.get("headers") or [])
        raw = headers.get(_REQUEST_ID_HEADER)
        inbound = raw.decode("ascii", "ignore") if raw else ""
        request_id = inbound if _SAFE_REQUEST_ID.match(inbound) else uuid.uuid4().hex
        token = _request_id_var.set(request_id)

        async def send_with_id(message) -> None:
            if message["type"] == "http.response.start":
                message = {
                    **message,
                    "headers": list(message.get("headers") or [])
                    + [(_REQUEST_ID_HEADER, request_id.encode("ascii"))],
                }
            await send(message)

        try:
            await self.app(scope, receive, send_with_id)
        except Exception:
            _logger.exception("request failed [request_id=%s]", request_id)
            raise
        finally:
            _request_id_var.reset(token)


class NoStoreCacheMiddleware:
    """Stamp ``Cache-Control: no-store`` on every /api/* response."""

    def __init__(self, app) -> None:
        self.app = app

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return
        is_api = scope.get("path", "").startswith("/api/")

        async def send_with_no_store(message) -> None:
            if (
                message["type"] == "http.response.start"
                and is_api
                and not any(
                    key == b"cache-control"
                    for key, _ in message.get("headers") or []
                )
            ):
                message = {
                    **message,
                    "headers": list(message.get("headers") or [])
                    + [(b"cache-control", b"no-store")],
                }
            await send(message)

        await self.app(scope, receive, send_with_no_store)


class RequestBodyTooLarge(Exception):
    def __init__(self) -> None:
        super().__init__("The request body is too large.")


REQUEST_TOO_LARGE_BODY = (
    b'{"error":{"type":"request_too_large",'
    b'"message":"The request body is too large."}}'
)


async def _reject_too_large(send) -> None:
    await send(
        {
            "type": "http.response.start",
            "status": 413,
            "headers": [
                (b"content-type", b"application/json"),
                (b"content-length", str(len(REQUEST_TOO_LARGE_BODY)).encode()),
            ],
        }
    )
    await send({"type": "http.response.body", "body": REQUEST_TOO_LARGE_BODY})


class RequestSizeLimitMiddleware:
    """Pure-ASGI body cap (Content-Length fast path + streamed guard)."""

    def __init__(self, app, max_bytes: int = MAX_REQUEST_BODY_BYTES) -> None:
        self.app = app
        self.max_bytes = max_bytes

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] != "http" or scope["method"] not in ("POST", "PUT", "PATCH"):
            await self.app(scope, receive, send)
            return
        headers = dict(scope.get("headers") or [])
        limit = self.max_bytes
        content_length = headers.get(b"content-length")
        if content_length is not None:
            try:
                if int(content_length) > limit:
                    await _reject_too_large(send)
                    return
            except ValueError:
                pass
        received = 0

        async def guarded_receive():
            nonlocal received
            message = await receive()
            if message["type"] == "http.request":
                received += len(message.get("body", b""))
                if received > limit:
                    raise RequestBodyTooLarge()
            return message

        await self.app(scope, guarded_receive, send)


_RATE_RULES: tuple[tuple[str, str, str, int, int], ...] = (
    ("POST", "/api/v1/auth/register", "register", 10, 60),
    ("POST", "/api/v1/restore", "restore", 10, 60),
    ("POST", "/api/v1/backups/webdav", "backup_webdav", 10, 60),
    ("POST", "/api/v1/backups", "backup", 12, 60),
    ("POST", "/api/v1/opml/import", "opml", 6, 60),
    ("POST", "/api/v1/feed-preview", "outbound", 30, 60),
    ("POST", "/api/v1/source-discovery", "outbound", 30, 60),
    ("POST", "/api/v1/entries/", "ai_generate", 120, 60),
    ("POST", "/api/v1/rsshub/", "rsshub_write", 60, 60),
    ("PUT", "/api/v1/rsshub/", "rsshub_write", 60, 60),
    ("PATCH", "/api/v1/rsshub/", "rsshub_write", 60, 60),
    ("DELETE", "/api/v1/rsshub/", "rsshub_write", 60, 60),
)

_rate_windows: dict[str, tuple[int, int]] = {}


class RateLimitMiddleware:
    """Pure-ASGI fixed-window limiter for expensive/control endpoints."""

    def __init__(self, app) -> None:
        self.app = app

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] == "http":
            method = scope.get("method", "")
            path = scope.get("path", "")
            for rule_method, prefix, bucket, maximum, window in _RATE_RULES:
                if method == rule_method and path.startswith(prefix):
                    now = int(time.time())
                    window_start, count = _rate_windows.get(bucket, (now, 0))
                    if window_start != now // window:
                        window_start, count = now // window, 0
                    count += 1
                    _rate_windows[bucket] = (window_start, count)
                    if count > maximum:
                        retry_after = window - (now % window)
                        await _reject_rate_limited(send, retry_after)
                        return
                    break
        await self.app(scope, receive, send)


async def _reject_rate_limited(send, retry_after: int) -> None:
    body = (
        b'{"error":{"type":"rate_limited",'
        b'"message":"Too many requests; slow down."}}'
    )
    await send(
        {
            "type": "http.response.start",
            "status": 429,
            "headers": [
                (b"content-type", b"application/json"),
                (b"content-length", str(len(body)).encode()),
                (b"retry-after", str(max(1, retry_after)).encode()),
            ],
        }
    )
    await send({"type": "http.response.body", "body": body})


class InternalTokenMiddleware:
    """Optional X-Lumi-Token gate between Caddy and BFF."""

    def __init__(self, app) -> None:
        self.app = app

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] == "http" and scope["method"] != "OPTIONS":
            path = scope.get("path", "")
            if path.startswith("/api/"):
                token = get_lumi_settings().LUMIRSS_INTERNAL_TOKEN.get_secret_value()
                if token:
                    supplied = ""
                    for key, value in scope.get("headers") or []:
                        if key == b"x-lumi-token":
                            supplied = value.decode("latin-1")
                            break
                    if not constant_time_equals(supplied, token):
                        await _reject_unauthorized(send)
                        return
        await self.app(scope, receive, send)


async def _reject_unauthorized(send) -> None:
    body = (
        b'{"error":{"type":"unauthorized",'
        b'"message":"Missing or invalid internal token."}}'
    )
    await send(
        {
            "type": "http.response.start",
            "status": 401,
            "headers": [
                (b"content-type", b"application/json"),
                (b"content-length", str(len(body)).encode()),
            ],
        }
    )
    await send({"type": "http.response.body", "body": body})


SECURE_SESSION_COOKIE_NAME = "__Host-lumirss_session"
PLAIN_SESSION_COOKIE_NAME = "lumirss_session"

SESSION_PUBLIC_PATHS = frozenset(
    {
        "/api/v1/auth/login",
        "/api/v1/auth/register",
        "/api/v1/auth/registration-policy",
        "/api/v1/auth/session",
        "/api/v1/auth/activate",
        "/api/v1/auth/activation-preview",
        "/api/v1/auth/recover",
        "/api/v1/auth/first-run",
        "/api/v1/auth/passkeys/login/options",
        "/api/v1/auth/passkeys/login",
        "/api/v1/auth/totp/verify",
        "/api/v1/version",
    }
)

_UNSAFE_METHODS = frozenset({"POST", "PUT", "PATCH", "DELETE"})


def session_cookie_name() -> str:
    if get_lumi_settings().LUMIRSS_SESSION_SECURE_COOKIES:
        return SECURE_SESSION_COOKIE_NAME
    return PLAIN_SESSION_COOKIE_NAME


def build_session_cookie(raw_token: str, max_age_seconds: int) -> str:
    parts = [
        f"{session_cookie_name()}={raw_token}",
        "Path=/",
        "HttpOnly",
        "SameSite=Strict",
        f"Max-Age={max_age_seconds}",
    ]
    if get_lumi_settings().LUMIRSS_SESSION_SECURE_COOKIES:
        parts.append("Secure")
    return "; ".join(parts)


def clear_session_cookie() -> str:
    parts = [
        f"{session_cookie_name()}=",
        "Path=/",
        "HttpOnly",
        "SameSite=Strict",
        "Max-Age=0",
    ]
    if get_lumi_settings().LUMIRSS_SESSION_SECURE_COOKIES:
        parts.append("Secure")
    return "; ".join(parts)


def parse_session_cookie(headers) -> str | None:
    name = session_cookie_name().encode("latin-1")
    for key, value in headers or []:
        if key != b"cookie":
            continue
        for part in value.split(b";"):
            chunk = part.strip()
            if chunk.startswith(name + b"="):
                return chunk[len(name) + 1 :].decode("latin-1")
    return None


def _origin_allowed(scope, headers) -> bool:
    expected = get_lumi_settings().LUMIRSS_PUBLIC_ORIGIN
    if expected:
        for key, value in headers or []:
            if key == b"origin":
                return value.decode("latin-1") == expected
        return True
    host = ""
    for key, value in scope.get("headers") or []:
        if key == b"host":
            host = value.decode("latin-1")
            break
    for key, value in headers or []:
        if key != b"origin":
            continue
        origin = urllib.parse.urlsplit(value.decode("latin-1"))
        return bool(origin.netloc) and origin.netloc.lower() == host.lower()
    return True


class SessionAuthMiddleware:
    """Fast 1-query cookie-session gate for /api/*."""

    def __init__(self, app) -> None:
        self.app = app

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] != "http" or scope.get("method") == "OPTIONS":
            await self.app(scope, receive, send)
            return
        settings = get_lumi_settings()
        if settings.LUMIRSS_AUTH_MODE != "session":
            owner_id = await _implicit_owner_id(scope, settings.LUMIRSS_DB_PATH)
            if owner_id is None:
                await _reject_session_required(send)
                return
            from lumirss.user_scope import load_user_env, user_context

            scope["lumi_principal"] = {"user_id": owner_id, "role": "owner", "username": "owner"}
            scope["lumi_user_env"] = await load_user_env(scope.get("app").state, owner_id, "owner", "owner")
            with user_context(owner_id):
                await self.app(scope, receive, send)
            return

        path = scope.get("path", "")
        if not path.startswith("/api/"):
            await self.app(scope, receive, send)
            return
        headers = scope.get("headers") or []
        method = scope.get("method", "")
        if method in _UNSAFE_METHODS and not _origin_allowed(scope, headers):
            await _reject_forbidden(send)
            return
        if path in SESSION_PUBLIC_PATHS:
            await self.app(scope, receive, send)
            return

        raw_token = parse_session_cookie(headers)
        state = scope.get("app").state if scope.get("app") else None
        if state is None or raw_token is None:
            await _reject_session_required(send)
            return
        from lumirss.auth_store import AuthStore

        principal = await AuthStore(state.control_db).resolve_session_principal(
            raw_token,
            settings.LUMIRSS_SESSION_MAX_AGE_DAYS,
        )
        if principal is None:
            await _reject_session_required(send)
            return
        user_id = principal["user_id"]
        from lumirss.user_scope import load_user_env, user_context

        scope["lumi_principal"] = principal
        scope["lumi_user_env"] = await load_user_env(
            state, user_id, principal["role"], principal["username"]
        )
        with user_context(user_id):
            await self.app(scope, receive, send)


_implicit_owner_lock = asyncio.Lock()
_implicit_owner_cache: dict[str, str] = {}


async def _implicit_owner_id(scope, db_path: str) -> str | None:
    app = scope.get("app")
    state = getattr(app, "state", None) if app else None
    if state is None:
        return None
    key = str(Path(db_path))
    cached = _implicit_owner_cache.get(key)
    if cached:
        return cached
    async with _implicit_owner_lock:
        cached = _implicit_owner_cache.get(key)
        if cached:
            return cached
        from lumirss.accounts_store import AccountsStore

        try:
            users = AccountsStore(state.control_db)
            for row in await users.list_users(limit=500):
                if row.get("role") == "owner":
                    uid = str(row["id"])
                    _implicit_owner_cache[key] = uid
                    return uid
        except Exception:  # noqa: BLE001
            return None
    return None


async def _reject_session_required(send) -> None:
    body = b'{"error":{"type":"session_required","message":"Login required."}}'
    await send(
        {
            "type": "http.response.start",
            "status": 401,
            "headers": [
                (b"content-type", b"application/json"),
                (b"content-length", str(len(body)).encode()),
                (b"cache-control", b"no-store"),
            ],
        }
    )
    await send({"type": "http.response.body", "body": body})


async def _reject_forbidden(send) -> None:
    body = b'{"error":{"type":"csrf_rejected","message":"Cross-origin request rejected."}}'
    await send(
        {
            "type": "http.response.start",
            "status": 403,
            "headers": [
                (b"content-type", b"application/json"),
                (b"content-length", str(len(body)).encode()),
            ],
        }
    )
    await send({"type": "http.response.body", "body": body})


LOGIN_FAILURE_LIMIT = 5
LOGIN_FAILURE_WINDOW_S = 60
_login_failures: dict[str, list[float]] = {}

_DEFAULT_TRUSTED_PROXY_NETWORKS = (
    "127.0.0.0/8",
    "::1/128",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "fc00::/7",
)


def _trusted_proxy_networks() -> tuple:
    import ipaddress

    raw = get_lumi_settings().LUMIRSS_TRUSTED_PROXY_NETWORKS
    nets = []
    for part in raw.split(","):
        part = part.strip()
        if part:
            nets.append(ipaddress.ip_network(part, strict=False))
    if nets:
        return tuple(nets)
    return tuple(ipaddress.ip_network(n) for n in _DEFAULT_TRUSTED_PROXY_NETWORKS)


def _is_trusted_proxy(peer: str) -> bool:
    import ipaddress

    try:
        addr = ipaddress.ip_address(peer)
    except ValueError:
        return False
    return any(addr in net for net in _trusted_proxy_networks())


def _client_key(scope) -> str:
    client = scope.get("client")
    peer = client[0] if client else "unknown"
    if not _is_trusted_proxy(peer):
        return peer
    raw_xff = dict(scope.get("headers") or []).get(b"x-forwarded-for")
    if raw_xff:
        last_hop = raw_xff.decode("latin-1").split(",")[-1].strip()
        if last_hop:
            return last_hop
    return peer


def login_attempts_allowed(scope) -> bool:
    now = time.monotonic()
    recent = [
        stamp
        for stamp in _login_failures.get(_client_key(scope), [])
        if now - stamp < LOGIN_FAILURE_WINDOW_S
    ]
    _login_failures[_client_key(scope)] = recent
    scope["lumi_login_admitted_at"] = now
    return len(recent) < LOGIN_FAILURE_LIMIT


def register_login_failure(scope) -> None:
    _login_failures.setdefault(_client_key(scope), []).append(time.monotonic())


def reset_login_failures(scope) -> None:
    key = _client_key(scope)
    stamps = _login_failures.get(key)
    if not stamps:
        return
    admitted_at = scope.get("lumi_login_admitted_at")
    if admitted_at is None:
        _login_failures.pop(key, None)
        return
    _login_failures[key] = [stamp for stamp in stamps if stamp > admitted_at]


def login_retry_after_s(scope) -> int:
    stamps = _login_failures.get(_client_key(scope), [])
    if not stamps:
        return 1
    elapsed = time.monotonic() - max(stamps)
    return max(1, int(LOGIN_FAILURE_WINDOW_S - elapsed))


class RequestLogMiddleware:
    """Structured JSON request log."""

    def __init__(self, app) -> None:
        self.app = app

    async def __call__(self, scope, receive, send) -> None:
        if scope["type"] != "http":
            await self.app(scope, receive, send)
            return
        if get_lumi_settings().LUMIRSS_ACCESS_LOG == "off":
            await self.app(scope, receive, send)
            return
        start = time.perf_counter()
        status: list[int] = [0]

        async def send_with_capture(message) -> None:
            if message["type"] == "http.response.start":
                status[0] = message["status"]
            await send(message)

        error_class: str | None = None
        try:
            await self.app(scope, receive, send_with_capture)
        except Exception as exc:
            error_class = type(exc).__name__
            raise
        finally:
            duration_ms = int((time.perf_counter() - start) * 1000)
            principal = scope.get("lumi_principal") or {}
            route = getattr(scope.get("route"), "path", None) or scope.get("path", "")
            record = {
                "event": "access",
                "component": "http",
                "request_id": current_request_id(),
                "method": scope.get("method", ""),
                "route": route,
                "status": status[0],
                "duration_ms": duration_ms,
                "user_id": principal.get("user_id"),
                "role": principal.get("role"),
                "error": error_class,
            }
            if status[0] >= 500 or error_class:
                level = logging.ERROR
            elif status[0] >= 400:
                level = logging.WARNING
            else:
                level = logging.INFO
            _access_logger.log(level, json.dumps(record, ensure_ascii=False))
