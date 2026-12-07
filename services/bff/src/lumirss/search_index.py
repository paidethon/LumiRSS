"""Global search — derived, rebuildable FTS5 projection."""

import asyncio
import contextlib
import json
import time
from typing import Any

from lumirss.cursor import InvalidCursor
from lumirss.opaque_ref import decode_opaque_ref, encode_opaque_ref

from .adapters.freshrss import ConfigError, FreshRSSAdapter
from .entry_intake import content_hash
from .models import EntryDocument
from .search_meta_store import SearchFeedStore
from .search_store import SearchStore
from .search_writer import SearchEntryWriter
from .storage import Database

_SEARCH_CURSOR_PREFIX = "q1."
_SEARCH_CURSOR_V2_PREFIX = "q2."
_SEARCH_CURSOR_MAX = 512
_MAX_SEARCH_TERMS = 4
_SYNC_INTERVAL_SECONDS = 60.0
_FEED_REFRESH_TTL_SECONDS = 300.0
_REBUILD_MAX_PAGES = 200
_INCREMENTAL_MAX_PAGES = 10
_SNIPPET_CHARS = 180


class SearchQueryError(ValueError):
    """A search parameter is structurally invalid (mapped to 400)."""


def split_terms(query: str) -> list[str]:
    return [term for term in query.split() if term]


def encode_search_cursor(
    published_at: str, item_id: str, *, scope: dict | None = None
) -> str:
    prefix = _SEARCH_CURSOR_V2_PREFIX if scope is not None else _SEARCH_CURSOR_PREFIX
    payload: dict[str, Any] = (
        {"p": published_at, "i": item_id, "s": scope}
        if scope is not None
        else {"p": published_at, "i": item_id}
    )
    return encode_opaque_ref(prefix, json.dumps(payload, ensure_ascii=False))


def decode_search_cursor(
    value: str, *, scope: dict | None = None
) -> tuple[str, str]:
    v2 = value.startswith(_SEARCH_CURSOR_V2_PREFIX)
    payload = decode_opaque_ref(
        value,
        prefix=_SEARCH_CURSOR_V2_PREFIX if v2 else _SEARCH_CURSOR_PREFIX,
        max_length=_SEARCH_CURSOR_MAX,
        error_type=InvalidCursor,
        description="Search cursor",
    )
    try:
        parsed = json.loads(payload)
        published_at, item_id = parsed["p"], parsed["i"]
        if not isinstance(published_at, str) or not isinstance(item_id, str):
            raise ValueError("cursor payload has wrong types")
        if v2 and (scope is None or parsed.get("s") != scope):
            raise ValueError("cursor scope mismatch")
    except (KeyError, ValueError, TypeError) as exc:
        raise InvalidCursor("Search cursor payload is invalid.") from exc
    return published_at, item_id


def build_snippet(content_text: str, terms: list[str]) -> str:
    text = " ".join((content_text or "").split())
    if not text:
        return ""
    lower = text.lower()
    pos = -1
    for term in terms:
        idx = lower.find(term.lower())
        if idx != -1 and (pos == -1 or idx < pos):
            pos = idx
    if pos <= 40:
        return text[:_SNIPPET_CHARS] + ("…" if len(text) > _SNIPPET_CHARS else "")
    start = max(0, pos - 40)
    end = min(len(text), start + _SNIPPET_CHARS)
    prefix = "…" if start > 0 else ""
    suffix = "…" if end < len(text) else ""
    return f"{prefix}{text[start:end].strip()}{suffix}"


def matched_fields_of(title: str, content_text: str, author: str, terms: list[str]) -> list[str]:
    fields: list[str] = []
    t_low = (title or "").lower()
    c_low = (content_text or "").lower()
    a_low = (author or "").lower()
    if any(term.lower() in t_low for term in terms):
        fields.append("title")
    if any(term.lower() in c_low for term in terms):
        fields.append("content")
    if any(term.lower() in a_low for term in terms):
        fields.append("author")
    return fields


class SearchIndexService:
    """Builds and queries the derived FTS5 search projection."""

    def __init__(
        self, database: Database, adapter: FreshRSSAdapter | None
    ) -> None:
        self._db = database
        self._adapter = adapter
        self._store = SearchStore(database)
        self._writer = SearchEntryWriter(database)
        self._feeds = SearchFeedStore(database)
        self._feed_title_to_url: dict[str, str] = {}
        self._feeds_refreshed_at: float = 0.0
        self._rebuild_lock = asyncio.Lock()

    @property
    def store(self) -> SearchStore:
        return self._store

    async def rebuild(self, *, max_pages: int = _REBUILD_MAX_PAGES) -> dict[str, Any]:
        async with self._rebuild_lock:
            return await self._rebuild_locked(max_pages=max_pages)

    async def _rebuild_locked(self, *, max_pages: int) -> dict[str, Any]:
        adapter = self._require_adapter()
        await self._db.migrate()
        started = time.time()
        await self._feeds.meta_set("rebuild_incomplete", "1")
        await self._refresh_feed_categories(int(started))
        await self._db.execute("DROP TABLE IF EXISTS search_rebuild_stage")
        await self._db.execute(
            "CREATE TABLE search_rebuild_stage (item_id TEXT NOT NULL, entry_ref TEXT NOT NULL, feed_url TEXT NOT NULL, feed_title TEXT NOT NULL DEFAULT '', title TEXT NOT NULL DEFAULT '', author TEXT NOT NULL DEFAULT '', url TEXT NOT NULL DEFAULT '', content_text TEXT NOT NULL DEFAULT '', published_at TEXT NOT NULL, read INTEGER NOT NULL DEFAULT 0, starred INTEGER NOT NULL DEFAULT 0, fetched_at INTEGER NOT NULL, content_max_len INTEGER NOT NULL DEFAULT 0, content_hash TEXT NOT NULL DEFAULT '', time_flags INTEGER NOT NULL DEFAULT 0, crawled_at TEXT)"
        )
        pages = 0
        total = 0
        continuation: str | None = None
        partial = False
        try:
            while pages < max_pages:
                page = await adapter.list_entry_documents(continuation=continuation)
                pages += 1
                if page.documents:
                    await self._writer.stage_documents(
                        page.documents,
                        feed_urls=[self._resolve_feed_url(doc) for doc in page.documents],
                        fetched_at=int(time.time()),
                    )
                    total += len(page.documents)
                continuation = page.upstreamContinuation
                if continuation is None:
                    break
            if continuation is not None:
                partial = True
            if total == 0 and await self._store.count() > 0:
                now = int(time.time())
                await self._db.execute("DROP TABLE IF EXISTS search_rebuild_stage")
                await self._feeds.meta_set("last_synced_at", str(now * 1000))
                await self._feeds.meta_set("partial", "1" if partial else "0")
                await self._feeds.meta_set("rebuild_incomplete", "0")
                return {
                    "entryCount": 0,
                    "pages": pages,
                    "partial": partial,
                    "elapsedMs": int((time.time() - started) * 1000),
                    "keptExisting": True,
                }
            now = int(time.time())
            await self._writer.swap_staged()
        except BaseException:
            with contextlib.suppress(Exception):
                await self._db.execute("DROP TABLE IF EXISTS search_rebuild_stage")
            raise
        await self._db.execute("DROP TABLE IF EXISTS search_rebuild_stage")
        await self._feeds.meta_set("last_synced_at", str(now * 1000))
        await self._feeds.meta_set("partial", "1" if partial else "0")
        await self._feeds.meta_set("rebuild_incomplete", "0")
        return {
            "entryCount": total,
            "pages": pages,
            "partial": partial,
            "elapsedMs": int((time.time() - started) * 1000),
            "keptExisting": False,
        }

    async def sync_incremental(
        self, *, max_pages: int = _INCREMENTAL_MAX_PAGES
    ) -> dict[str, Any]:
        """Targeted incremental sync: diffs only fetched page IDs, not the whole table."""
        adapter = self._require_adapter()
        await self._db.migrate()
        started = time.time()
        if not self._feed_title_to_url or started - self._feeds_refreshed_at > _FEED_REFRESH_TTL_SECONDS:
            await self._refresh_feed_categories(int(started))

        continuation: str | None = None
        scanned = 0
        updated = 0
        for _page in range(max_pages):
            page = await adapter.list_entry_documents(continuation=continuation)
            if not page.documents:
                break
            known = await self._store.known_states_for(
                [doc.item_id for doc in page.documents]
            )
            changed: list[EntryDocument] = []
            for doc in page.documents:
                scanned += 1
                state = known.get(doc.item_id)
                doc_hash = content_hash(doc.contentHtml or "")
                if (
                    state is not None
                    and state["published_at"] == doc.publishedAt
                    and state["read"] == int(doc.read)
                    and state["starred"] == int(doc.starred)
                    and state["content_hash"] == doc_hash
                ):
                    continue
                changed.append(doc)
                updated += 1
            if changed:
                await self._replace_documents(changed)
            else:
                break
            continuation = page.upstreamContinuation
            if continuation is None:
                break

        now = int(time.time())
        if updated > 0:
            await self._refresh_feed_categories(now)
        await self._feeds.meta_set("last_synced_at", str(now * 1000))
        await self._feeds.meta_set("partial", "0")
        return {
            "scanned": scanned,
            "updated": updated,
            "elapsedMs": int((time.time() - started) * 1000),
        }

    async def maybe_sync(self) -> None:
        if self._adapter is None:
            return
        try:
            count = await self.entry_count()
            incomplete = (await self._store.meta_get("rebuild_incomplete")) == "1"
            if count == 0 or incomplete:
                await self.rebuild()
            elif await self._stale():
                await self.sync_incremental()
        except ConfigError:
            return

    def _require_adapter(self) -> FreshRSSAdapter:
        if self._adapter is None:
            raise ConfigError("FreshRSS is not configured.")
        return self._adapter

    def _resolve_feed_url(self, doc: EntryDocument) -> str:
        return self._feed_title_to_url.get(doc.feedTitle) or doc.feedUrl or ""

    async def _refresh_feed_categories(self, now: int) -> None:
        adapter = self._require_adapter()
        feeds = await adapter.list_feeds()
        self._feed_title_to_url = {f.title: f.feed_url for f in feeds if f.title}
        self._feeds_refreshed_at = float(now)
        await self._feeds.replace_feeds(feeds, refreshed_at=now)

    async def _replace_documents(self, docs: list[EntryDocument]) -> None:
        await self._writer.replace_entries(
            docs,
            feed_urls=[self._resolve_feed_url(d) for d in docs],
            fetched_at=int(time.time()),
        )

    async def _stale(self) -> bool:
        raw = await self._store.meta_get("last_synced_at")
        if raw is None:
            return True
        try:
            synced_s = int(raw) / 1000.0
        except ValueError:
            return True
        return (time.time() - synced_s) >= _SYNC_INTERVAL_SECONDS

    async def entry_count(self) -> int:
        await self._db.migrate()
        return await self._store.count()

    async def index_info(self) -> dict[str, Any]:
        await self._db.migrate()
        count = await self._store.count()
        raw_synced = await self._store.meta_get("last_synced_at")
        partial = (await self._store.meta_get("partial")) == "1"
        last_synced_iso: str | None = None
        if raw_synced:
            with contextlib.suppress(ValueError):
                from datetime import UTC, datetime

                last_synced_iso = datetime.fromtimestamp(
                    int(raw_synced) / 1000.0, tz=UTC
                ).isoformat(timespec="seconds")
        return {
            "entryCount": count,
            "lastSyncedAt": last_synced_iso,
            "partial": partial,
        }

    async def mirror_state(
        self,
        entry_ref: str,
        *,
        read: bool | None = None,
        starred: bool | None = None,
    ) -> None:
        with contextlib.suppress(Exception):
            await self._db.migrate()
            if read is not None:
                await self._writer.set_read(entry_ref, int(read))
            if starred is not None:
                await self._writer.set_starred(entry_ref, int(starred))

    async def mirror_many_read(self, entry_refs: list[str], read: bool = True) -> None:
        with contextlib.suppress(Exception):
            await self._db.migrate()
            await self._writer.set_many_read(entry_refs, int(read))

    async def search(
        self,
        *,
        query: str,
        limit: int = 20,
        keyset: tuple[str, str] | None = None,
        feed_url: str | None = None,
        category_id: str | None = None,
        unread_only: bool = False,
        starred_only: bool = False,
        published_from: str | None = None,
        published_to: str | None = None,
    ) -> dict[str, Any]:
        terms = split_terms(query)
        if not terms:
            raise SearchQueryError("Search query is empty.")
        if len(terms) > _MAX_SEARCH_TERMS:
            raise SearchQueryError(f"At most {_MAX_SEARCH_TERMS} search terms are supported.")
        await self._db.migrate()
        rows = await self._store.query(
            terms=terms,
            feed_url=feed_url,
            category_id=category_id,
            unread_only=unread_only,
            starred_only=starred_only,
            published_from=published_from,
            published_to=published_to,
            keyset=keyset,
            limit=limit + 1,
        )
        has_more = len(rows) > limit
        page = rows[:limit]
        items = [
            {
                "entryRef": str(row["entry_ref"]),
                "title": str(row["title"]),
                "feedTitle": str(row["feed_title"]),
                "feedUrl": str(row["feed_url"] or ""),
                "author": str(row["author"]) or None,
                "url": str(row["url"]) or None,
                "publishedAt": str(row["published_at"]),
                "read": bool(row["read"]),
                "starred": bool(row["starred"]),
                "snippet": build_snippet(str(row["content_text"] or ""), terms),
                "matchedFields": matched_fields_of(
                    str(row["title"] or ""),
                    str(row["content_text"] or ""),
                    str(row["author"] or ""),
                    terms,
                ),
            }
            for row in page
        ]
        next_keyset = (
            (str(page[-1]["published_at"]), str(page[-1]["item_id"]))
            if has_more and page
            else None
        )
        return {
            "rows": items,
            "hasMore": has_more,
            "nextKeyset": next_keyset,
        }
