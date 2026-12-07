"""AI settings, profile management, and secret write-only endpoints."""

from typing import Literal

from fastapi import APIRouter, Request, Response
from pydantic import BaseModel, Field, field_validator

from lumirss.ai_profiles import PURPOSES, AiProfileStore
from lumirss.ai_settings import (
    KEY_BASE_URL,
    KEY_MODEL,
    KEY_PROVIDER,
    KEY_QUOTA_MAX_CALLS,
    KEY_QUOTA_WINDOW,
    KEY_SUMMARY_LANGUAGE,
    KEY_TRANSLATION_ENGINE,
    KEY_TRANSLATION_LANGUAGE,
    AiSettingsUpdate,
)
from lumirss.config import get_lumi_settings
from lumirss.deps import _get_ai_profile_store, _get_ai_settings_store
from lumirss.models import AiProfile, AiSettingsView
from lumirss.rsshub_control import MAX_SECRET_LENGTH

router = APIRouter()


async def _ai_settings_json(
    values: dict[str, str],
    profiles: AiProfileStore | None = None,
) -> dict[str, object]:
    """Browser-safe AI settings view — NEVER contains an API key."""
    settings = get_lumi_settings()
    env_key = settings.AI_API_KEY.get_secret_value()
    payload: dict[str, object] = {
        "provider": values[KEY_PROVIDER],
        "baseUrl": values[KEY_BASE_URL],
        "model": values[KEY_MODEL],
        "summaryLanguage": values[KEY_SUMMARY_LANGUAGE],
        "translationLanguage": values[KEY_TRANSLATION_LANGUAGE],
        "translationEngine": values[KEY_TRANSLATION_ENGINE],
        "quotaWindow": values[KEY_QUOTA_WINDOW],
        "quotaMaxCalls": int(values[KEY_QUOTA_MAX_CALLS] or "0"),
        "configured": settings.ai_configured,
        "envKeyConfigured": bool(env_key.strip()),
        "defaultKeyConfigured": settings.ai_configured
        or (profiles is not None and profiles.default_key_configured()),
    }
    if profiles is not None:
        payload["purposes"] = await profiles.load_purposes()
        status: dict[str, object] = {}
        for purpose in PURPOSES:
            effective = await profiles.effective_config(purpose, values, env_key)
            status[purpose] = {
                "profileId": effective.profile_id or "default",
                "source": effective.source,
                "profileLabel": effective.profile_label,
                "baseUrl": effective.base_url,
                "model": effective.model,
                "keyConfigured": effective.api_key is not None,
                "keySource": effective.key_source,
                "configured": effective.configured,
            }
        payload["purposeStatus"] = status
    return payload


@router.get(
    "/api/v1/settings/ai",
    response_model=AiSettingsView,
    response_model_exclude_none=False,
)
async def get_ai_settings(request: Request) -> dict[str, object]:
    store = _get_ai_settings_store(request)
    profiles = _get_ai_profile_store(request)
    return await _ai_settings_json(await store.load(), profiles)


@router.put(
    "/api/v1/settings/ai",
    response_model=AiSettingsView,
    response_model_exclude_none=False,
)
async def put_ai_settings(
    update: AiSettingsUpdate, request: Request
) -> dict[str, object]:
    store = _get_ai_settings_store(request)
    profiles = _get_ai_profile_store(request)
    return await _ai_settings_json(await store.save(update), profiles)


class SecretValuePut(BaseModel):
    value: str = Field(min_length=1, max_length=MAX_SECRET_LENGTH)

    @field_validator("value")
    @classmethod
    def _reject_control_characters(cls, value: str) -> str:
        if any(ord(char) < 32 for char in value):
            raise ValueError("value must not contain control characters.")
        return value


class AiProfileCreate(BaseModel):
    label: str = Field(min_length=1)
    baseUrl: str = ""
    model: str = ""
    enabled: bool = True
    provider: Literal["openai_compatible", "gemini"] = "openai_compatible"


class AiProfileUpdate(BaseModel):
    label: str | None = None
    baseUrl: str | None = None
    model: str | None = None
    enabled: bool | None = None
    provider: Literal["openai_compatible", "gemini"] | None = None


class AiPurposesUpdate(BaseModel):
    summary: str | None = None
    translation: str | None = None
    chat: str | None = None


@router.put("/api/v1/settings/ai/key", status_code=204)
async def put_default_ai_key(secret: SecretValuePut, request: Request) -> Response:
    _get_ai_profile_store(request).set_default_key(secret.value.strip())
    return Response(status_code=204)


@router.delete("/api/v1/settings/ai/key", status_code=204)
async def delete_default_ai_key(request: Request) -> Response:
    _get_ai_profile_store(request).clear_default_key()
    return Response(status_code=204)


@router.get("/api/v1/settings/ai/profiles", response_model=list[AiProfile])
async def get_ai_profiles(request: Request) -> list[dict[str, object]]:
    return await _get_ai_profile_store(request).list_profiles()


@router.post(
    "/api/v1/settings/ai/profiles",
    status_code=201,
    response_model=AiProfile,
)
async def create_ai_profile(
    body: AiProfileCreate, request: Request
) -> dict[str, object]:
    return await _get_ai_profile_store(request).create_profile(
        label=body.label,
        base_url=body.baseUrl,
        model=body.model,
        enabled=body.enabled,
        provider=body.provider,
    )


@router.patch(
    "/api/v1/settings/ai/profiles/{profile_id}",
    response_model=AiProfile,
)
async def patch_ai_profile(
    profile_id: str, body: AiProfileUpdate, request: Request
) -> dict[str, object]:
    return await _get_ai_profile_store(request).update_profile(
        profile_id,
        label=body.label,
        base_url=body.baseUrl,
        model=body.model,
        enabled=body.enabled,
        provider=body.provider,
    )


@router.delete("/api/v1/settings/ai/profiles/{profile_id}", status_code=204)
async def delete_ai_profile(profile_id: str, request: Request) -> Response:
    await _get_ai_profile_store(request).delete_profile(profile_id)
    return Response(status_code=204)


@router.put("/api/v1/settings/ai/profiles/{profile_id}/secret", status_code=204)
async def put_ai_profile_secret(
    profile_id: str, secret: SecretValuePut, request: Request
) -> Response:
    profiles = _get_ai_profile_store(request)
    await profiles.get_profile(profile_id)
    profiles.set_profile_key(profile_id, secret.value.strip())
    return Response(status_code=204)


@router.delete("/api/v1/settings/ai/profiles/{profile_id}/secret", status_code=204)
async def delete_ai_profile_secret(profile_id: str, request: Request) -> Response:
    profiles = _get_ai_profile_store(request)
    await profiles.get_profile(profile_id)
    profiles.clear_profile_key(profile_id)
    return Response(status_code=204)


@router.get("/api/v1/settings/ai/purposes", response_model=dict[str, str])
async def get_ai_purposes(request: Request) -> dict[str, str]:
    return await _get_ai_profile_store(request).load_purposes()


@router.put("/api/v1/settings/ai/purposes", response_model=dict[str, str])
async def put_ai_purposes(
    body: AiPurposesUpdate, request: Request
) -> dict[str, str]:
    provided = {
        purpose: value
        for purpose, value in (
            ("summary", body.summary),
            ("translation", body.translation),
            ("chat", body.chat),
        )
        if value is not None
    }
    return await _get_ai_profile_store(request).save_purposes(provided)
