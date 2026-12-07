"""RSSHub route catalog, route preview, and RSSHub configuration routes."""

import asyncio
import contextlib
import os
import time
import urllib.parse
from typing import Literal

import httpx
from fastapi import APIRouter, Request, Response
from pydantic import BaseModel, Field

from lumirss.config import (
    RssHubSettings,
    _validate_service_base_url,
    get_lumi_settings,
)
from lumirss.deps import (
    _get_rsshub_control_store,
    _get_rsshub_credentials_store,
    _get_rsshub_preview_cache,
    _get_rsshub_service,
    _preview_json,
)
from lumirss.models import (
    RssHubCatalog,
    RssHubConfigView,
    RssHubPreviewResult,
)
from lumirss.routers.ai_settings import SecretValuePut
from lumirss.rsshub import (
    ZERO_ENTRY_HINT,
    RssHubInvalidParameters,
    RssHubNotConfigured,
    requires_json,
)
from lumirss.rsshub_control import (
    RssHubInvalidValue,
    config_view,
    export_env,
    render_env_file,
)
from lumirss.user_scope import current_user_id

router = APIRouter()

_SENSITIVE_PARAM_TOKENS = ("cookie", "token", "key", "secret", "auth", "password", "session")


def _compute_route_key(route_id: str, params: dict[str, str]) -> str:
    pairs = []
    for k in sorted(params):
        low = k.lower()
        masked = "***" if any(tok in low for tok in _SENSITIVE_PARAM_TOKENS) else params[k]
        pairs.append((k, masked))
    encoded = urllib.parse.urlencode(pairs)
    return f"{route_id}?{encoded}" if encoded else route_id


class RssHubPreviewRequest(BaseModel):
    routeId: str = Field(min_length=1)
    params: dict[str, str] = Field(default_factory=dict)
    baseUrl: str | None = Field(default=None, min_length=1, max_length=2000)


@router.get("/api/v1/rsshub/routes", response_model=RssHubCatalog)
async def rsshub_routes(request: Request) -> dict[str, object]:
    service = _get_rsshub_service(request)
    try:
        service.load_settings()
        configured = True
    except RssHubNotConfigured:
        configured = False
    return {
        "configured": configured,
        "routes": [
            {
                "id": route.id,
                "title": route.title,
                "description": route.description,
                "pathTemplate": route.path_template,
                "parameters": [
                    {
                        "key": parameter.key,
                        "label": parameter.label,
                        "required": parameter.required,
                        "pattern": parameter.pattern,
                        "example": parameter.example,
                        "help": parameter.help,
                    }
                    for parameter in route.parameters
                ],
                "requires": requires_json(route),
            }
            for route in service.list_routes()
        ],
    }


def _e2e_base_override(base_url: str | None) -> str | None:
    if base_url is None:
        return None
    if os.environ.get("LUMIRSS_E2E") != "1":
        raise RssHubInvalidParameters(
            "baseUrl override is only honored in the E2E stack (LUMIRSS_E2E=1)."
        )
    try:
        _validate_service_base_url(base_url, "baseUrl override")
    except ValueError as exc:
        raise RssHubInvalidParameters(str(exc)) from exc
    return base_url


@router.post(
    "/api/v1/rsshub/preview",
    response_model=RssHubPreviewResult,
    response_model_exclude_none=False,
)
async def rsshub_preview(
    body: RssHubPreviewRequest, request: Request
) -> dict[str, object]:
    override = _e2e_base_override(body.baseUrl)
    route_key = _compute_route_key(body.routeId, body.params)
    user_id = current_user_id() or "default"
    cache = _get_rsshub_preview_cache(request)

    from lumirss.rsshub import _CATALOG_BY_ID

    catalog_route = _CATALOG_BY_ID.get(body.routeId)
    route_requires = requires_json(catalog_route) if catalog_route else None

    if override is None:
        hit = cache.get(user_id, route_key)
        if hit is not None:
            cached_preview, age_s = hit
            data = _preview_json(cached_preview)
            data["routeKey"] = route_key
            data["cache"] = {"ageS": age_s, "fresh": False}
            data["requires"] = route_requires
            data["zeroEntryHint"] = (
                ZERO_ENTRY_HINT if cached_preview.entry_count == 0 else None
            )
            return data

    probe = getattr(request.app.state, "rsshub_route_probe", None)
    if probe is not None:
        preview = await probe(body.routeId, body.params, base_override=override)
    else:
        preview = await _get_rsshub_service(request).preview(
            body.routeId, body.params, base_override=override
        )
    if override is None:
        cache.put(user_id, route_key, preview)
    data = _preview_json(preview)
    data["routeKey"] = route_key
    data["cache"] = {"ageS": 0.0, "fresh": True}
    data["requires"] = route_requires
    data["zeroEntryHint"] = ZERO_ENTRY_HINT if preview.entry_count == 0 else None
    return data


async def _probe_rsshub(
    client: httpx.AsyncClient, url: str, source: str
) -> dict[str, object]:
    started = time.monotonic()
    try:
        response = await client.get(f"{url}/healthz", timeout=2.0)
        reachable = response.status_code == 200
    except Exception:  # noqa: BLE001
        reachable = False
    latency = int((time.monotonic() - started) * 1000)
    return {
        "url": url,
        "source": source,
        "reachable": reachable,
        "latencyMs": latency if reachable else None,
    }


def _rsshub_runtime_configured() -> bool:
    from pydantic import ValidationError as _ValidationError

    try:
        return bool(RssHubSettings().RSSHUB_BASE_URL)
    except _ValidationError:
        return False


class RssHubConfigPatch(BaseModel):
    values: dict[str, object] = Field(default_factory=dict)


async def _rsshub_config_view_async(request: Request) -> dict[str, object]:
    store = _get_rsshub_control_store(request)
    desired = await store.desired()
    flags = await store.restart_required_flags()
    return {
        "schemaVersion": 1,
        "configured": _rsshub_runtime_configured(),
        "pendingCount": flags["count"],
        "pendingSecrets": flags["pendingSecrets"],
        "groups": config_view(store, desired, flags),
    }


@router.get(
    "/api/v1/rsshub/config",
    response_model=RssHubConfigView,
    response_model_exclude_none=False,
    response_model_exclude_unset=True,
)
async def get_rsshub_config(request: Request) -> dict[str, object]:
    return await _rsshub_config_view_async(request)


@router.patch(
    "/api/v1/rsshub/config",
    response_model=RssHubConfigView,
    response_model_exclude_none=False,
    response_model_exclude_unset=True,
)
async def patch_rsshub_config(
    body: RssHubConfigPatch, request: Request
) -> dict[str, object]:
    store = _get_rsshub_control_store(request)
    await store.patch_desired(dict(body.values))
    return await _rsshub_config_view_async(request)


@router.get("/api/v1/rsshub/config/export")
async def export_rsshub_config(request: Request) -> Response:
    store = _get_rsshub_control_store(request)
    desired = await store.desired()
    return Response(
        content=export_env(store, desired),
        media_type="text/plain; charset=utf-8",
        headers={"Content-Disposition": 'attachment; filename="rsshub.env"'},
    )


class RssHubDetectCandidate(BaseModel):
    url: str
    source: str
    reachable: bool
    latencyMs: int | None = None


class RssHubDetectResult(BaseModel):
    configured: bool
    candidates: list[RssHubDetectCandidate] = Field(default_factory=list)


@router.get("/api/v1/rsshub/detect", response_model=RssHubDetectResult)
async def detect_rsshub(request: Request) -> dict[str, object]:
    configured = RssHubSettings().RSSHUB_BASE_URL
    probes: list[tuple[str, str]] = []
    if configured:
        probes.append((configured, "configured"))
    probes.append(("http://rsshub:1200", "compose-dns"))
    probes.append(("http://127.0.0.1:1200", "host-loopback"))
    client = request.app.state.http_client
    results = await asyncio.gather(
        *(_probe_rsshub(client, url, source) for url, source in probes),
        return_exceptions=True,
    )
    candidates = [item for item in results if not isinstance(item, BaseException)]
    return {"configured": bool(configured), "candidates": candidates}


class RssHubCredentialCreate(BaseModel):
    name: str = Field(min_length=1, max_length=80)
    domain: str = Field(min_length=1, max_length=253)
    envKey: str = Field(min_length=1, max_length=64)
    kind: Literal["cookie", "token", "api_key", "bearer", "other"]
    value: str = Field(min_length=1, max_length=10000)
    route: str = Field(default="", max_length=200)


class RssHubCredentialValuePut(BaseModel):
    value: str = Field(min_length=1, max_length=10000)


class RssHubCredentialMetadataPatch(BaseModel):
    name: str | None = None
    route: str | None = None


@router.get("/api/v1/rsshub/credentials", response_model=list[dict[str, object]])
async def list_rsshub_credentials(request: Request) -> list[dict[str, object]]:
    return await _get_rsshub_credentials_store(request).list_entries()


@router.post(
    "/api/v1/rsshub/credentials",
    response_model=dict[str, object],
    status_code=201,
)
async def create_rsshub_credential(
    body: RssHubCredentialCreate, request: Request
) -> dict[str, object]:
    return await _get_rsshub_credentials_store(request).create(
        name=body.name,
        domain=body.domain,
        env_key=body.envKey,
        kind=body.kind,
        value=body.value,
        route=body.route,
    )


@router.patch(
    "/api/v1/rsshub/credentials/{credential_id}",
    response_model=dict[str, object],
)
async def patch_rsshub_credential(
    credential_id: str, body: RssHubCredentialMetadataPatch, request: Request
) -> dict[str, object]:
    return await _get_rsshub_credentials_store(request).update_metadata(
        credential_id,
        name=body.name,
        route=body.route,
    )


@router.put("/api/v1/rsshub/credentials/{credential_id}/value", status_code=204)
async def put_rsshub_credential_value(
    credential_id: str, body: RssHubCredentialValuePut, request: Request
) -> Response:
    if not body.value.strip():
        raise RssHubInvalidValue("value must not be blank.")
    await _get_rsshub_credentials_store(request).set_value(credential_id, body.value)
    return Response(status_code=204)


@router.delete("/api/v1/rsshub/credentials/{credential_id}", status_code=204)
async def delete_rsshub_credential(credential_id: str, request: Request) -> Response:
    await _get_rsshub_credentials_store(request).delete(credential_id)
    return Response(status_code=204)


@router.post("/api/v1/rsshub/config/env-file")
async def materialize_rsshub_env_file(request: Request) -> dict[str, object]:
    store = _get_rsshub_control_store(request)
    credentials = _get_rsshub_credentials_store(request)
    desired = await store.desired()
    custom_values = await credentials.collect_values()
    content = render_env_file(store, desired, custom_values)
    settings = get_lumi_settings()
    target_dir = settings.data_dir / "rsshub"
    target_dir.mkdir(parents=True, mode=0o700, exist_ok=True)
    with contextlib.suppress(OSError):
        os.chmod(target_dir, 0o700)
    target = target_dir / "rsshub.env"
    tmp = target_dir / ".rsshub.env.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        handle.write(content)
    with contextlib.suppress(OSError):
        os.chmod(tmp, 0o600)
    os.replace(tmp, target)
    with contextlib.suppress(OSError):
        os.chmod(target, 0o600)
    secret_map = store.secret_configured_map()
    secret_count = sum(1 for configured in secret_map.values() if configured)
    return {
        "fileName": "rsshub.env",
        "dirName": "rsshub",
        "lineCount": len(content.splitlines()),
        "secretCount": secret_count,
        "customCredentialCount": len(custom_values),
        "note": "Written server-side (0600). Apply with apply_rsshub_config.py.",
    }


@router.put("/api/v1/rsshub/config/secrets/{key}", status_code=204)
async def put_rsshub_secret(
    key: str, body: SecretValuePut, request: Request
) -> Response:
    store = _get_rsshub_control_store(request)
    await store.set_secret(key, body.value)
    return Response(status_code=204)


@router.delete("/api/v1/rsshub/config/secrets/{key}", status_code=204)
async def delete_rsshub_secret(key: str, request: Request) -> Response:
    store = _get_rsshub_control_store(request)
    await store.delete_secret(key)
    return Response(status_code=204)


@router.post("/api/v1/rsshub/config/apply", status_code=204)
async def apply_rsshub_config(request: Request) -> Response:
    store = _get_rsshub_control_store(request)
    await store.mark_applied()
    return Response(status_code=204)
