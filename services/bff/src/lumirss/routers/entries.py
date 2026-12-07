"""Entries routes — timeline, detail, set-semantics state, and batch mark-read."""

from typing import Literal

from fastapi import APIRouter, Request, Response
from fastapi.responses import JSONResponse
from pydantic import BaseModel, Field, model_validator

from lumirss.cursor import InvalidCursor, decode_cursor, encode_cursor
from lumirss.deps import _get_adapter, _get_search_service
from lumirss.entryref import InvalidEntryReference, decode_entry_ref
from lumirss.feed_filter_store import FeedFilterRuleStore, first_matching_rule
from lumirss.models import (
    BatchMarkReadRequest,
    BatchMarkReadResponse,
    EntryDetail,
    EntryListResponse,
)
from lumirss.user_scope import current_user_id
from lumirss.util import utc_now

router = APIRouter()


class EntryStateUpdate(BaseModel):
    """PATCH body: set (never toggle) read/starred; at least one bool required."""

    read: bool | None = Field(default=None, strict=True)
    starred: bool | None = Field(default=None, strict=True)

    @model_validator(mode="after")
    def at_least_one_bool(self) -> "EntryStateUpdate":
        if self.read is None and self.starred is None:
            raise ValueError("At least one of 'read' or 'starred' must be provided.")
        return self


@router.get(
    "/api/v1/entries",
    response_model=EntryListResponse,
    response_model_exclude_none=False,
)
async def entries(
    request: Request,
    view: Literal["all", "unread", "starred"] | None = None,
    feedUrl: str | None = None,
    sourceType: str | None = None,
    categoryId: str | None = None,
    cursor: str | None = None,
    includeHidden: bool = False,
) -> EntryListResponse:
    """One filtered page of entries — list metadata only, never bodies."""
    if sourceType is not None and sourceType != "rss":
        raise InvalidEntryReference("sourceType must be 'rss' (only source type today).")
    if feedUrl is not None and categoryId is not None:
        raise InvalidEntryReference("feedUrl and categoryId are mutually exclusive.")
    effective_view = view or "all"
    continuation: str | None = None
    account_id = current_user_id()
    if cursor is not None:
        scope = decode_cursor(cursor)
        if scope.account != account_id:
            raise InvalidCursor("cursor does not belong to this account.")
        if view is not None and scope.view != view:
            raise InvalidCursor("cursor scope does not match the requested view.")
        if feedUrl is not None and scope.feed_url != feedUrl:
            raise InvalidCursor("cursor scope does not match the requested feedUrl.")
        if sourceType is not None and scope.source_type != sourceType:
            raise InvalidCursor("cursor scope does not match the requested sourceType.")
        if categoryId is not None and scope.category_id != categoryId:
            raise InvalidCursor("cursor scope does not match the requested categoryId.")
        effective_view = scope.view
        feedUrl = scope.feed_url
        sourceType = scope.source_type
        categoryId = scope.category_id
        continuation = scope.continuation
    adapter = _get_adapter(request)
    page = await adapter.list_entries(
        view=effective_view,
        feed_url=feedUrl,
        category_id=categoryId,
        source_type=sourceType,
        continuation=continuation,
    )

    rules_by_feed: dict[str, list[dict[str, object]]] = {}
    store = FeedFilterRuleStore(request.app.state.db)
    for rule in await store.list_rules(None):
        if rule["enabled"]:
            rules_by_feed.setdefault(str(rule["feedUrl"]), []).append(rule)

    filtered_count = 0
    kept = []
    for item in page.items:
        item_feed_url = getattr(item, "feedUrl", None)
        rules = rules_by_feed.get(str(item_feed_url)) if item_feed_url else None
        hit = (
            first_matching_rule(
                rules, title=getattr(item, "title", None), author=getattr(item, "author", None)
            )
            if rules
            else None
        )
        if hit is None:
            kept.append(item)
            continue
        reason = (
            f"{'标题' if hit['field'] == 'title' else '作者'}"
            f"{'包含' if hit['op'] == 'contains' else '等于'}「{hit['value']}」"
        )
        if includeHidden:
            item.hiddenByRule = {"ruleId": str(hit["id"]), "reason": reason}
            kept.append(item)
        else:
            filtered_count += 1

    next_cursor = (
        encode_cursor(
            page.upstreamContinuation,
            effective_view,
            feedUrl,
            source_type=sourceType,
            category_id=categoryId,
            account=account_id,
        )
        if page.upstreamContinuation is not None
        else None
    )
    return EntryListResponse(items=kept, nextCursor=next_cursor, filteredCount=filtered_count)


@router.get(
    "/api/v1/entries/{entry_ref}",
    response_model=EntryDetail,
    response_model_exclude_none=False,
)
async def entry_detail(
    entry_ref: str, request: Request, extractOnce: bool = False
) -> Response:
    """Fetch one entry detail. Opening a detail NEVER marks anything as read."""
    item_id = decode_entry_ref(entry_ref)
    adapter = _get_adapter(request)
    detail = await adapter.get_entry(item_id)
    detail.extractPolicy = "web" if extractOnce else "rss"
    detail.extractionFailed = False
    if not extractOnce or not detail.url:
        return JSONResponse(detail.model_dump())

    await request.app.state.db.migrate()
    row = await request.app.state.db.fetch_one(
        "SELECT content_html, fetched_at FROM entry_extract_cache WHERE entry_ref = ?",
        (entry_ref,),
    )
    if row is not None:
        detail.contentHtml = row["content_html"]
        return JSONResponse(detail.model_dump())

    try:
        from lumirss.clip_fetch import fetch_extract_sanitize

        page = await fetch_extract_sanitize(detail.url)
    except Exception:  # noqa: BLE001 — fallback honestly to RSS content
        detail.extractionFailed = True
        return JSONResponse(detail.model_dump())

    detail.contentHtml = page.content_html
    await request.app.state.db.execute(
        "INSERT INTO entry_extract_cache (entry_ref, content_html, fetched_at) "
        "VALUES (?, ?, ?) "
        "ON CONFLICT(entry_ref) DO UPDATE SET content_html = excluded.content_html, fetched_at = excluded.fetched_at",
        (entry_ref, page.content_html, utc_now()),
    )
    return JSONResponse(detail.model_dump())


@router.patch("/api/v1/entries/{entry_ref}/state", status_code=204)
async def entry_state(entry_ref: str, update: EntryStateUpdate, request: Request) -> Response:
    """Set the read/starred state of one entry (set semantics, never toggle)."""
    item_id = decode_entry_ref(entry_ref)
    adapter = _get_adapter(request)
    await adapter.set_entry_state(item_id, read=update.read, starred=update.starred)
    await _get_search_service(request).mirror_state(
        entry_ref, read=update.read, starred=update.starred
    )
    return Response(status_code=204)


@router.post("/api/v1/entries/mark-read", response_model=BatchMarkReadResponse)
async def batch_mark_read(
    payload: BatchMarkReadRequest, request: Request
) -> BatchMarkReadResponse:
    """Batch mark entries as read/unread in a single FreshRSS edit-tag call."""
    seen: set[str] = set()
    clean_refs: list[str] = []
    item_ids: list[str] = []
    for ref in payload.entryRefs:
        if ref in seen:
            continue
        seen.add(ref)
        item_ids.append(decode_entry_ref(ref))
        clean_refs.append(ref)

    adapter = _get_adapter(request)
    await adapter.set_entries_state(item_ids, read=payload.read)
    await _get_search_service(request).mirror_many_read(clean_refs, read=payload.read)
    return BatchMarkReadResponse(updated=len(clean_refs))
