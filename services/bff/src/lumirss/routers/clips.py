"""Web clip routes — SSRF-pinned server-side fetch, extract, sanitize, and CRUD."""

from fastapi import APIRouter, Request, Response

from lumirss.clip_fetch import ClipFetchError, fetch_extract_sanitize
from lumirss.deps import _get_clip_store
from lumirss.library_clips import (
    ClipInvalid,
    ClipNotFound,
    ClipStore,
    ClipView,
)
from lumirss.models import (
    Clip,
    ClipCreateRequest,
    ClipDetail,
    ClipFetchArticleResult,
    ClipFetchRequest,
    ClipListResponse,
)
from lumirss.user_scope import current_user_id

router = APIRouter()

_DEFAULT_LIMIT = 50
_MAX_LIMIT = 200


def _clip_model(view: ClipView) -> Clip:
    return Clip(
        ref=view.ref,
        url=view.url,
        title=view.title,
        byline=view.byline,
        fetchedAt=view.fetched_at,
        createdAt=view.created_at,
    )


@router.post("/api/v1/library/clips/fetch", response_model=ClipFetchArticleResult)
async def fetch_for_clip(payload: ClipFetchRequest) -> ClipFetchArticleResult:
    """Server fetch (SSRF-pinned) + extraction + sanitization preview."""
    article = await fetch_extract_sanitize(payload.url)
    return ClipFetchArticleResult(
        url=payload.url,
        finalUrl=article.final_url,
        title=article.title,
        byline=article.byline,
        contentHtml=article.content_html,
        contentText=article.content_text,
    )


@router.post("/api/v1/library/clips", response_model=ClipDetail, status_code=201)
async def create_clip(payload: ClipCreateRequest, request: Request) -> ClipDetail:
    """Create a sanitized web clip derived exclusively on the server."""
    store: ClipStore = _get_clip_store(request)
    target = payload.finalUrl or payload.url
    article = await fetch_extract_sanitize(target)
    view, _created = await store.create_clip(
        url=article.final_url,
        title=article.title,
        content_html=article.content_html,
        content_text=article.content_text,
        byline=article.byline,
        fetched_at=None,
    )
    return ClipDetail(
        ref=view.ref,
        url=view.url,
        title=view.title,
        byline=view.byline,
        fetchedAt=view.fetched_at,
        createdAt=view.created_at,
        contentHtml=view.content_html,
        contentText=view.content_text,
    )


@router.get("/api/v1/library/clips", response_model=ClipListResponse)
async def list_clips(
    request: Request,
    cursor: str | None = None,
    limit: int = _DEFAULT_LIMIT,
) -> ClipListResponse:
    if limit < 1 or limit > _MAX_LIMIT:
        raise ClipInvalid(f"limit must be between 1 and {_MAX_LIMIT}.")
    store: ClipStore = _get_clip_store(request)
    items, next_cursor = await store.list_clips(
        cursor=cursor, limit=limit, scope_account=current_user_id()
    )
    return ClipListResponse(
        items=[_clip_model(view) for view in items],
        nextCursor=next_cursor,
    )


@router.get("/api/v1/library/clips/{item_uuid}", response_model=ClipDetail)
async def get_clip(item_uuid: str, request: Request) -> ClipDetail:
    store: ClipStore = _get_clip_store(request)
    view = await store.get_clip(item_uuid)
    if view is None:
        raise ClipNotFound(item_uuid)
    return ClipDetail(
        ref=view.ref,
        url=view.url,
        title=view.title,
        byline=view.byline,
        fetchedAt=view.fetched_at,
        createdAt=view.created_at,
        contentHtml=view.content_html,
        contentText=view.content_text,
    )


@router.delete("/api/v1/library/clips/{item_uuid}", status_code=204)
async def delete_clip(item_uuid: str, request: Request) -> Response:
    store: ClipStore = _get_clip_store(request)
    deleted = await store.delete_clip(item_uuid)
    if not deleted:
        raise ClipNotFound(item_uuid)
    return Response(status_code=204)


_ = ClipFetchError
