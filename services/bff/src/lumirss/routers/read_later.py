"""Read-later queue endpoints."""

from typing import Literal

from fastapi import APIRouter, Request, Response
from pydantic import BaseModel, Field

from lumirss.deps import _get_read_later_store
from lumirss.models import (
    ReadLaterItemView,
    ReadLaterListResponse,
    ReadLaterRefsResponse,
)
from lumirss.user_scope import current_user_id

router = APIRouter()


class ReadLaterPutBody(BaseModel):
    title: str = Field(default="", max_length=500)
    feedTitle: str = Field(default="", max_length=200)
    feedUrl: str | None = Field(default=None, max_length=2048)
    url: str | None = Field(default=None, max_length=2048)
    author: str | None = Field(default=None, max_length=200)
    publishedAt: str | None = Field(default=None, max_length=64)
    snippet: str | None = Field(default=None, max_length=400)


def _view_of(entry) -> ReadLaterItemView:
    return ReadLaterItemView(
        entryRef=entry.entry_ref,
        title=entry.title,
        feedTitle=entry.feed_title,
        feedUrl=entry.feed_url,
        url=entry.url,
        author=entry.author,
        publishedAt=entry.published_at,
        snippet=entry.snippet,
        read=entry.read,
        starred=entry.starred,
        addedAt=entry.added_at,
    )


@router.get("/api/v1/read-later/refs", response_model=ReadLaterRefsResponse)
async def list_read_later_refs(request: Request) -> ReadLaterRefsResponse:
    refs = await _get_read_later_store(request).list_refs()
    return ReadLaterRefsResponse(refs=refs)


@router.get("/api/v1/read-later", response_model=ReadLaterListResponse)
async def list_read_later(
    request: Request,
    order: Literal["newest", "oldest"] = "newest",
    limit: int = 50,
    cursor: str | None = None,
) -> ReadLaterListResponse:
    items, next_cursor = await _get_read_later_store(request).list_items(
        order=order,
        limit=limit,
        cursor=cursor,
        scope_account=current_user_id(),
    )
    return ReadLaterListResponse(
        items=[_view_of(item) for item in items],
        nextCursor=next_cursor,
    )


@router.put("/api/v1/read-later/{entry_ref}", response_model=ReadLaterItemView)
async def put_read_later(
    entry_ref: str,
    request: Request,
    body: ReadLaterPutBody | None = None,
) -> ReadLaterItemView:
    payload = body or ReadLaterPutBody()
    entry = await _get_read_later_store(request).add(
        entry_ref,
        title=payload.title,
        feed_title=payload.feedTitle,
        feed_url=payload.feedUrl,
        url=payload.url,
        author=payload.author,
        published_at=payload.publishedAt,
        snippet=payload.snippet,
    )
    return _view_of(entry)


@router.delete("/api/v1/read-later/{entry_ref}", status_code=204)
async def delete_read_later(entry_ref: str, request: Request) -> Response:
    await _get_read_later_store(request).remove(entry_ref)
    return Response(status_code=204)
