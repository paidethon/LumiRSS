"""Read-later queue store — lightweight per-user queue over RSS entry refs.

FreshRSS stays the source of truth for entry bodies and read/starred flags;
this table stores only the user's queued ``entry_ref`` plus lightweight display
metadata so the Read Later timeline renders in one query without N+1 upstream
fetches. Opening any item still reads FreshRSS via ``GET /api/v1/entries/{ref}``.
"""

import json
from dataclasses import dataclass

from lumirss.cursor import InvalidCursor, scope_fingerprint
from lumirss.entryref import decode_entry_ref
from lumirss.opaque_ref import decode_opaque_ref, encode_opaque_ref
from lumirss.storage import Database
from lumirss.util import utc_now

_CURSOR_PREFIX = "c1rl."
_MAX_CURSOR_LENGTH = 512


@dataclass(frozen=True)
class ReadLaterEntry:
    entry_ref: str
    title: str
    feed_title: str
    feed_url: str | None
    url: str | None
    author: str | None
    published_at: str | None
    snippet: str | None
    read: bool
    starred: bool
    added_at: str


def _encode_cursor(added_at: str, entry_ref: str, fp: str) -> str:
    payload = json.dumps({"a": added_at, "r": entry_ref, "f": fp}, ensure_ascii=False)
    return encode_opaque_ref(_CURSOR_PREFIX, payload)


def _decode_cursor(cursor: str, fp: str) -> tuple[str, str]:
    raw = decode_opaque_ref(
        cursor,
        prefix=_CURSOR_PREFIX,
        max_length=_MAX_CURSOR_LENGTH,
        error_type=InvalidCursor,
        description="Read-later cursor",
    )
    try:
        parsed = json.loads(raw)
        added_at = parsed["a"]
        entry_ref = parsed["r"]
        if not isinstance(added_at, str) or not isinstance(entry_ref, str):
            raise ValueError("bad cursor types")
        if parsed.get("f") != fp:
            raise ValueError("cursor scope mismatch")
    except (KeyError, ValueError, TypeError) as exc:
        raise InvalidCursor("Read-later cursor payload is invalid.") from exc
    return added_at, entry_ref


class ReadLaterStore:
    """Persistence for ``read_later_items``."""

    def __init__(self, db: Database) -> None:
        self._db = db

    async def list_refs(self, limit: int = 500) -> list[str]:
        await self._db.migrate()
        rows = await self._db.fetch_all(
            "SELECT entry_ref FROM read_later_items ORDER BY added_at DESC, entry_ref DESC LIMIT ?",
            (max(1, min(limit, 2000)),),
        )
        return [str(r["entry_ref"]) for r in rows]

    async def add(
        self,
        entry_ref: str,
        *,
        title: str = "",
        feed_title: str = "",
        feed_url: str | None = None,
        url: str | None = None,
        author: str | None = None,
        published_at: str | None = None,
        snippet: str | None = None,
    ) -> ReadLaterEntry:
        decode_entry_ref(entry_ref)
        await self._db.migrate()
        now = utc_now()
        # Hydrate missing display metadata from search_entries when available
        if not title:
            proj = await self._db.fetch_one(
                "SELECT title, feed_title, feed_url, url, author, published_at, content_text FROM search_entries WHERE entry_ref = ?",
                (entry_ref,),
            )
            if proj is not None:
                title = str(proj["title"] or "")
                feed_title = feed_title or str(proj["feed_title"] or "")
                feed_url = feed_url or (str(proj["feed_url"]) if proj["feed_url"] else None)
                url = url or (str(proj["url"]) if proj["url"] else None)
                author = author or (str(proj["author"]) if proj["author"] else None)
                published_at = published_at or (str(proj["published_at"]) if proj["published_at"] else None)
                if snippet is None and proj["content_text"]:
                    snippet = str(proj["content_text"])[:180]
        await self._db.execute(
            "INSERT INTO read_later_items (entry_ref, title, feed_title, feed_url, url, author, published_at, snippet, added_at) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) "
            "ON CONFLICT(entry_ref) DO UPDATE SET "
            "title = CASE WHEN excluded.title != '' THEN excluded.title ELSE read_later_items.title END, "
            "feed_title = CASE WHEN excluded.feed_title != '' THEN excluded.feed_title ELSE read_later_items.feed_title END, "
            "feed_url = COALESCE(excluded.feed_url, read_later_items.feed_url), "
            "url = COALESCE(excluded.url, read_later_items.url), "
            "author = COALESCE(excluded.author, read_later_items.author), "
            "published_at = COALESCE(excluded.published_at, read_later_items.published_at), "
            "snippet = COALESCE(excluded.snippet, read_later_items.snippet)",
            (
                entry_ref,
                (title or "")[:500],
                (feed_title or "")[:200],
                feed_url,
                url,
                author,
                published_at,
                (snippet or "")[:300] if snippet is not None else None,
                now,
            ),
        )
        item = await self.get(entry_ref)
        assert item is not None
        return item

    async def get(self, entry_ref: str) -> ReadLaterEntry | None:
        await self._db.migrate()
        row = await self._db.fetch_one(
            "SELECT r.entry_ref, r.title, r.feed_title, r.feed_url, r.url, r.author, r.published_at, r.snippet, r.added_at, "
            "COALESCE(s.read, 0) AS read, COALESCE(s.starred, 0) AS starred, "
            "s.title AS s_title, s.feed_title AS s_feed_title, s.feed_url AS s_feed_url, s.url AS s_url, s.author AS s_author, s.published_at AS s_published_at "
            "FROM read_later_items r LEFT JOIN search_entries s ON s.entry_ref = r.entry_ref "
            "WHERE r.entry_ref = ?",
            (entry_ref,),
        )
        return self._row_to_entry(row) if row is not None else None

    async def remove(self, entry_ref: str) -> bool:
        decode_entry_ref(entry_ref)
        await self._db.migrate()
        changed = await self._db.execute(
            "DELETE FROM read_later_items WHERE entry_ref = ?",
            (entry_ref,),
        )
        return bool(changed)

    async def list_items(
        self,
        *,
        order: str = "newest",
        limit: int = 50,
        cursor: str | None = None,
        scope_account: str | None = None,
    ) -> tuple[list[ReadLaterEntry], str | None]:
        await self._db.migrate()
        bounded = max(1, min(limit, 100))
        fp = scope_fingerprint("read_later", order, scope_account)
        keyset = _decode_cursor(cursor, fp) if cursor is not None else None
        if order == "oldest":
            rows = await self._db.fetch_all(
                "SELECT r.entry_ref, r.title, r.feed_title, r.feed_url, r.url, r.author, r.published_at, r.snippet, r.added_at, "
                "COALESCE(s.read, 0) AS read, COALESCE(s.starred, 0) AS starred, "
                "s.title AS s_title, s.feed_title AS s_feed_title, s.feed_url AS s_feed_url, s.url AS s_url, s.author AS s_author, s.published_at AS s_published_at "
                "FROM read_later_items r LEFT JOIN search_entries s ON s.entry_ref = r.entry_ref "
                "WHERE (? IS NULL OR r.added_at > ? OR (r.added_at = ? AND r.entry_ref > ?)) "
                "ORDER BY r.added_at ASC, r.entry_ref ASC LIMIT ?",
                (
                    keyset[0] if keyset else None,
                    keyset[0] if keyset else None,
                    keyset[0] if keyset else None,
                    keyset[1] if keyset else None,
                    bounded + 1,
                ),
            )
        else:
            rows = await self._db.fetch_all(
                "SELECT r.entry_ref, r.title, r.feed_title, r.feed_url, r.url, r.author, r.published_at, r.snippet, r.added_at, "
                "COALESCE(s.read, 0) AS read, COALESCE(s.starred, 0) AS starred, "
                "s.title AS s_title, s.feed_title AS s_feed_title, s.feed_url AS s_feed_url, s.url AS s_url, s.author AS s_author, s.published_at AS s_published_at "
                "FROM read_later_items r LEFT JOIN search_entries s ON s.entry_ref = r.entry_ref "
                "WHERE (? IS NULL OR r.added_at < ? OR (r.added_at = ? AND r.entry_ref < ?)) "
                "ORDER BY r.added_at DESC, r.entry_ref DESC LIMIT ?",
                (
                    keyset[0] if keyset else None,
                    keyset[0] if keyset else None,
                    keyset[0] if keyset else None,
                    keyset[1] if keyset else None,
                    bounded + 1,
                ),
            )
        has_more = len(rows) > bounded
        page_rows = rows[:bounded]
        items = [self._row_to_entry(r) for r in page_rows]
        next_cursor = (
            _encode_cursor(items[-1].added_at, items[-1].entry_ref, fp)
            if has_more and items
            else None
        )
        return items, next_cursor

    @staticmethod
    def _row_to_entry(row) -> ReadLaterEntry:
        title = str(row["s_title"] or row["title"] or "无标题")
        feed_title = str(row["s_feed_title"] or row["feed_title"] or "订阅源")
        feed_url = row["s_feed_url"] or row["feed_url"]
        url = row["s_url"] or row["url"]
        author = row["s_author"] or row["author"]
        published_at = row["s_published_at"] or row["published_at"]
        snippet = row["snippet"]
        return ReadLaterEntry(
            entry_ref=str(row["entry_ref"]),
            title=title,
            feed_title=feed_title,
            feed_url=str(feed_url) if feed_url else None,
            url=str(url) if url else None,
            author=str(author) if author else None,
            published_at=str(published_at) if published_at else None,
            snippet=str(snippet) if snippet else None,
            read=bool(row["read"]),
            starred=bool(row["starred"]),
            added_at=str(row["added_at"]),
        )
