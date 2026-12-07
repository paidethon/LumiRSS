"""On-demand AI summary & translation routes (cached, explicit trigger only)."""

from fastapi import APIRouter, Request
from pydantic import BaseModel, Field

from lumirss.ai_settings import (
    KEY_TRANSLATION_ENGINE,
    KEY_TRANSLATION_LANGUAGE,
)
from lumirss.ai_translation_segments import (
    TRANSLATION_ENGINE_BROWSER,
    SegmentInput,
)
from lumirss.deps import (
    _get_segment_service,
    _get_summary_service,
    _get_translation_service,
)
from lumirss.entryref import decode_entry_ref
from lumirss.models import (
    EntrySummary,
    EntryTranslation,
    TranslationSegmentsView,
)

router = APIRouter()


class TranslationSegmentBlockIn(BaseModel):
    index: int = Field(ge=0, le=63)
    text: str = Field(min_length=1, max_length=20000)


class TranslationSegmentsBody(BaseModel):
    blocks: list[TranslationSegmentBlockIn] = Field(min_length=1, max_length=64)


class SummaryScopeBody(BaseModel):
    maxChars: int | None = Field(default=None, ge=512, le=50000)


def _segment_inputs(body: TranslationSegmentsBody) -> list[SegmentInput]:
    return [SegmentInput(index=b.index, text=b.text) for b in body.blocks]


def _segments_view(states, settings_values) -> dict[str, object]:
    return {
        "engine": settings_values[KEY_TRANSLATION_ENGINE],
        "targetLanguage": settings_values[KEY_TRANSLATION_LANGUAGE],
        "segments": [
            {
                "index": s.index,
                "status": s.status,
                "translatedText": s.translated_text,
                "failureType": s.failure_type,
                "cached": s.cached,
            }
            for s in states
        ],
    }


def _summary_json(state) -> dict[str, object]:
    return {
        "status": state.status,
        "summary": state.summary,
        "provider": state.provider,
        "model": state.model,
        "promptVersion": state.prompt_version,
        "language": state.language,
        "generatedAt": state.generated_at,
        "failureType": state.failure_type,
        "cached": state.cached,
        "inputChars": state.input_chars,
        "truncated": state.truncated,
    }


def _translation_json(state) -> dict[str, object]:
    return {
        "status": state.status,
        "translatedTitle": state.translated_title,
        "translatedText": state.translated_text,
        "provider": state.provider,
        "model": state.model,
        "promptVersion": state.prompt_version,
        "targetLanguage": state.target_language,
        "generatedAt": state.generated_at,
        "failureType": state.failure_type,
        "cached": state.cached,
    }


@router.get(
    "/api/v1/entries/{entry_ref}/summary",
    response_model=EntrySummary,
    response_model_exclude_none=False,
)
async def get_entry_summary(entry_ref: str, request: Request) -> dict[str, object]:
    """Read-only summary state — never calls the AI provider."""
    decode_entry_ref(entry_ref)
    service = _get_summary_service(request)
    state = await service.get_summary(entry_ref)
    return _summary_json(state)


@router.post(
    "/api/v1/entries/{entry_ref}/summary",
    response_model=EntrySummary,
    response_model_exclude_none=False,
)
async def generate_entry_summary(
    entry_ref: str, request: Request, body: SummaryScopeBody | None = None
) -> dict[str, object]:
    """Explicit summary generation (exact cache hit costs nothing)."""
    decode_entry_ref(entry_ref)
    max_chars = body.maxChars if body is not None else None
    service = _get_summary_service(request)
    state = await service.generate_summary(entry_ref, max_chars=max_chars)
    return _summary_json(state)


@router.get(
    "/api/v1/entries/{entry_ref}/translation",
    response_model=EntryTranslation,
    response_model_exclude_none=False,
)
async def get_entry_translation(
    entry_ref: str, request: Request
) -> dict[str, object]:
    """Read-only translation state — never calls the AI provider."""
    decode_entry_ref(entry_ref)
    service = _get_translation_service(request)
    return _translation_json(await service.get_translation(entry_ref))


@router.post(
    "/api/v1/entries/{entry_ref}/translation",
    response_model=EntryTranslation,
    response_model_exclude_none=False,
)
async def generate_entry_translation(
    entry_ref: str, request: Request
) -> dict[str, object]:
    """Explicit article translation generation."""
    decode_entry_ref(entry_ref)
    service = _get_translation_service(request)
    return _translation_json(await service.generate_translation(entry_ref))


@router.post(
    "/api/v1/entries/{entry_ref}/translation/segments/lookup",
    response_model=TranslationSegmentsView,
)
async def lookup_translation_segments(
    entry_ref: str, body: TranslationSegmentsBody, request: Request
) -> dict[str, object]:
    """Cached per-block translation state ONLY — never calls a provider."""
    decode_entry_ref(entry_ref)
    service = _get_segment_service(request)
    settings_values = await service._resolve_settings()
    if settings_values[KEY_TRANSLATION_ENGINE] == TRANSLATION_ENGINE_BROWSER:
        return {
            "engine": TRANSLATION_ENGINE_BROWSER,
            "targetLanguage": settings_values[KEY_TRANSLATION_LANGUAGE],
            "segments": [],
        }
    states = await service.lookup(entry_ref, _segment_inputs(body), settings_values)
    return _segments_view(states, settings_values)


@router.post(
    "/api/v1/entries/{entry_ref}/translation/segments/generate",
    response_model=TranslationSegmentsView,
)
async def generate_translation_segments(
    entry_ref: str, body: TranslationSegmentsBody, request: Request
) -> dict[str, object]:
    """Explicit block-aligned translation generation for bilingual/translated views."""
    decode_entry_ref(entry_ref)
    service = _get_segment_service(request)
    states = await service.generate(entry_ref, _segment_inputs(body))
    settings_values = await service._resolve_settings()
    return _segments_view(states, settings_values)
