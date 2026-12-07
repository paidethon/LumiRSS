"""Direct feed preview and website RSS/Atom source discovery routes."""

from fastapi import APIRouter, Request
from pydantic import BaseModel, Field

from lumirss.deps import _get_discovery_service, _get_preview_service, _preview_json
from lumirss.models import FeedPreviewResult, SourceDiscoveryResponse

router = APIRouter()


class FeedPreviewRequest(BaseModel):
    feedUrl: str = Field(min_length=1)


class SourceDiscoveryRequest(BaseModel):
    url: str = Field(min_length=1)


@router.post(
    "/api/v1/feed-preview",
    response_model=FeedPreviewResult,
    response_model_exclude_none=False,
)
async def preview_feed(
    body: FeedPreviewRequest, request: Request
) -> dict[str, object]:
    """Preview a direct RSS/Atom URL (SSRF-protected, strictly non-mutating)."""
    service = _get_preview_service(request)
    preview = await service.preview(body.feedUrl)
    return _preview_json(preview)


@router.post(
    "/api/v1/source-discovery",
    response_model=SourceDiscoveryResponse,
    response_model_exclude_none=False,
)
async def source_discovery(
    body: SourceDiscoveryRequest, request: Request
) -> dict[str, object]:
    """Discover RSS/Atom feed candidates for a public website URL."""
    service = _get_discovery_service(request)
    candidates = await service.discover(body.url)
    return {
        "candidates": [
            {
                "feedUrl": candidate.feed_url,
                "title": candidate.title,
                "source": candidate.source,
                "format": candidate.format,
            }
            for candidate in candidates
        ]
    }
