"""Unified global search routes over the derived FTS5 projection."""

import time
from typing import Any

from fastapi import APIRouter, Request

from lumirss.deps import _get_library_search_writer, _get_search_service
from lumirss.models import (
    LibrarySearchItem,
    SearchIndexInfo,
    SearchRebuildResult,
    SearchResponse,
)
from lumirss.search_index import (
    SearchQueryError,
    decode_search_cursor,
    encode_search_cursor,
)
from lumirss.search_library import (
    decode_library_search_cursor,
    encode_library_search_cursor,
)
from lumirss.user_scope import current_user_id

router = APIRouter()

_DEFAULT_LIMIT = 20
_MAX_LIMIT = 50


@router.get(
    "/api/v1/search",
    response_model=SearchResponse,
    response_model_exclude_none=False,
)
async def search(
    request: Request,
    q: str,
    cursor: str | None = None,
    libraryCursor: str | None = None,
    limit: int = _DEFAULT_LIMIT,
    feedUrl: str | None = None,
    categoryId: str | None = None,
    state: str | None = None,
    favorite: bool | None = None,
    from_: str | None = None,
    to: str | None = None,
) -> SearchResponse:
    """Global full-text search across RSS entries and Library items."""
    service = _get_search_service(request)
    query = q.strip()
    if not query:
        raise SearchQueryError("Search query is empty.")
    if len(query) > 200:
        raise SearchQueryError("Search query is too long.")
    if limit < 1 or limit > _MAX_LIMIT:
        raise SearchQueryError(f"limit must be between 1 and {_MAX_LIMIT}.")
    if feedUrl is not None and categoryId is not None:
        raise SearchQueryError("feedUrl and categoryId are mutually exclusive.")
    unread_only = False
    if state is not None:
        if state != "unread":
            raise SearchQueryError('state only supports "unread".')
        unread_only = True

    started = time.time()
    account = current_user_id()
    rss_scope: dict[str, Any] = {
        "q": query,
        "feedUrl": feedUrl,
        "categoryId": categoryId,
        "unread": unread_only,
        "favorite": bool(favorite),
        "from": from_,
        "to": to,
        "account": account,
    }
    library_scope: dict[str, Any] = {
        "q": query,
        "favorite": bool(favorite),
        "account": account,
    }

    keyset = (
        decode_search_cursor(cursor, scope=rss_scope)
        if cursor is not None
        else None
    )
    library_keyset = (
        decode_library_search_cursor(libraryCursor, scope=library_scope)
        if libraryCursor is not None
        else None
    )

    if cursor is None and libraryCursor is not None:
        result: dict[str, Any] = {
            "rows": [],
            "hasMore": False,
            "nextKeyset": None,
        }
    else:
        result = await service.search(
            query=query,
            limit=limit,
            keyset=keyset,
            feed_url=feedUrl,
            category_id=categoryId,
            unread_only=unread_only,
            starred_only=bool(favorite),
            published_from=from_,
            published_to=to,
        )

    next_cursor = None
    if result["hasMore"] and result["nextKeyset"] is not None:
        next_cursor = encode_search_cursor(*result["nextKeyset"], scope=rss_scope)
    index = await service.index_info()

    library_items = None
    library_error = None
    library_next_cursor = None
    library_has_more = False
    try:
        writer = _get_library_search_writer(request)
        hits, library_has_more = await writer.search_page(
            query,
            limit=limit,
            favorite_only=bool(favorite),
            keyset=library_keyset,
        )
        if library_has_more and hits:
            last = hits[-1]
            library_next_cursor = encode_library_search_cursor(
                str(last["updated_at"]),
                str(last["ref"]),
                scope=library_scope,
            )
        library_items = [
            LibrarySearchItem(
                ref=str(hit["ref"]),
                kind=str(hit["kind"]),
                title=str(hit["title"]),
                url=hit["url"],
                snippet=str(hit["body"])[:160],
                updatedAt=str(hit["updated_at"]),
            )
            for hit in hits
        ]
    except Exception:  # noqa: BLE001 — library leg failure never breaks RSS search
        library_error = "库搜索暂不可用，RSS 结果不受影响。"

    return SearchResponse(
        items=result["rows"],
        nextCursor=next_cursor,
        hasMore=result["hasMore"],
        elapsedMs=int((time.time() - started) * 1000),
        index=index,
        library=library_items,
        libraryError=library_error,
        libraryNextCursor=library_next_cursor,
        libraryHasMore=library_has_more,
    )


@router.get("/api/v1/search/status", response_model=SearchIndexInfo)
async def search_status(request: Request) -> SearchIndexInfo:
    info = await _get_search_service(request).index_info()
    return SearchIndexInfo(**info)


@router.post("/api/v1/search/rebuild", response_model=SearchRebuildResult)
async def rebuild_index(request: Request) -> SearchRebuildResult:
    service = _get_search_service(request)
    report = await service.rebuild()
    return SearchRebuildResult(
        entryCount=report["entryCount"],
        pages=report["pages"],
        partial=report["partial"],
        elapsedMs=report["elapsedMs"],
    )
