"""Portable app & reader settings routes."""

import json

from fastapi import APIRouter, Request, Response
from pydantic import ValidationError

from lumirss.app_settings import (
    AppSettingsConflict,
    InvalidAppSettings,
    PortableSettingsPatch,
)
from lumirss.deps import _get_app_settings_store
from lumirss.models import AppSettingsView

router = APIRouter()


def _reject_nonfinite(value: str) -> float:
    raise InvalidAppSettings(f"non-finite number '{value}' is not allowed")


def _parse_settings_patch(raw: bytes) -> tuple[PortableSettingsPatch, int | None]:
    try:
        parsed = json.loads(raw, parse_constant=_reject_nonfinite)
    except (json.JSONDecodeError, UnicodeDecodeError) as exc:
        raise InvalidAppSettings("request body must be a valid JSON object") from exc
    if not isinstance(parsed, dict):
        raise InvalidAppSettings("request body must be a JSON object")
    base_revision_raw = parsed.pop("baseRevision", None)
    if base_revision_raw is None:
        base_revision = None
    elif (
        isinstance(base_revision_raw, int)
        and not isinstance(base_revision_raw, bool)
        and base_revision_raw >= 0
    ):
        base_revision = base_revision_raw
    else:
        raise InvalidAppSettings("Invalid baseRevision: must be a non-negative int")
    try:
        patch = PortableSettingsPatch.model_validate(parsed)
    except ValidationError as exc:
        first = exc.errors()[0]
        location = ".".join(str(part) for part in first.get("loc", ()))
        raise InvalidAppSettings(
            f"Invalid {location}: {first.get('msg', 'value rejected')}"
        ) from exc
    return patch, base_revision


def _app_settings_json(
    document,
    stored: bool,
    revision: int | None = None,
    stored_keys: list[str] | None = None,
) -> dict[str, object]:
    payload = document.model_dump()
    view: dict[str, object] = {
        "schemaVersion": payload["schemaVersion"],
        "stored": stored,
        "storedKeys": stored_keys if stored_keys is not None else [],
        **payload,
    }
    if revision is not None:
        view["revision"] = revision
    return view


@router.get("/api/v1/settings", response_model=AppSettingsView)
async def get_app_settings(request: Request) -> dict[str, object]:
    store = _get_app_settings_store(request)
    document, stored, raw = await store.load_raw()
    stored_keys = sorted(raw) if raw else []
    return _app_settings_json(
        document, stored, await store.document_revision(), stored_keys
    )


@router.patch("/api/v1/settings", response_model=AppSettingsView)
async def patch_app_settings(request: Request) -> dict[str, object]:
    update, base_revision = _parse_settings_patch(await request.body())
    store = _get_app_settings_store(request)
    if base_revision is not None:
        current_revision = await store.document_revision()
        if current_revision != base_revision:
            raise AppSettingsConflict(
                "Settings were changed by another device; reload and retry."
            )
    try:
        saved = await store.save(update)
    except ValueError as exc:
        raise InvalidAppSettings(str(exc)) from exc
    return _app_settings_json(
        saved.document, True, await store.document_revision(), saved.stored_keys
    )


@router.delete("/api/v1/settings", status_code=204)
async def delete_app_settings(request: Request) -> Response:
    store = _get_app_settings_store(request)
    await store.reset()
    return Response(status_code=204)
