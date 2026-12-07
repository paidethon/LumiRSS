"""Derived library search projection (FTS5 trigram + short-term fallback)."""

import json
import sqlite3
from typing import Any

from lumirss.cursor import InvalidCursor, decode_opaque_ref, encode_opaque_ref
from lumirss.storage import Database
from lumirss.util import utc_now

_LIBRARY_CURSOR_PREFIX = "ql1."
_LIBRARY_CURSOR_MAX = 512
_HARD_ROW_CAP = 200


def _escape_like(value: str) -> str:
    return value.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


class LibrarySearchWriter:
    """Projection writer & reader for library bookmarks and clips."""

    def __init__(self, db: Database) -> None:
        self._db = db

    async def upsert(
        self,
        *,
        ref: str,
        kind: str,
        title: str,
        body: str,
        url: str | None,
    ) -> None:
        await self._db.migrate()
        now = utc_now()
        existing = await self._db.fetch_one(
            "SELECT ref FROM search_library WHERE ref = ?",
            (ref,),
        )
        if existing is None:
            await self._db.execute(
                "INSERT INTO search_library (ref, kind, title, body, url, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
                (ref, kind, title, body, url, now),
            )
        else:
            await self._db.execute(
                "UPDATE search_library SET kind = ?, title = ?, body = ?, url = ?, updated_at = ? WHERE ref = ?",
                (kind, title, body, url, now, ref),
            )

    async def delete(self, ref: str) -> None:
        await self._db.migrate()
        await self._db.execute(
            "DELETE FROM search_library WHERE ref = ?",
            (ref,),
        )

    async def search(
        self,
        query: str,
        *,
        kind: str | None = None,
        limit: int = 20,
        keyset: tuple[str, str] | None = None,
    ) -> list[dict[str, Any]]:
        await self._db.migrate()
        terms = [t for t in query.strip().split() if t][:4]
        if not terms:
            return []
        bounded_limit = max(1, min(limit, _HARD_ROW_CAP))
        ks_params = (
            None if keyset is None else keyset[0],
            None if keyset is None else keyset[0],
            None if keyset is None else keyset[0],
            None if keyset is None else keyset[1],
        )
        if all(len(t) >= 3 for t in terms):
            fts_expr = " AND ".join('"' + t.replace('"', '""') + '"' for t in terms)
            rows = await self._db.fetch_all(
                "SELECT l.ref, l.kind, l.title, l.body, l.url, l.updated_at"
                " FROM search_library l"
                " JOIN search_library_fts fts ON fts.rowid = l.rowid"
                " WHERE search_library_fts MATCH ?"
                " AND (? IS NULL OR l.kind = ?)"
                " AND (? IS NULL OR l.updated_at < ? OR (l.updated_at = ? AND l.ref < ?))"
                " ORDER BY l.updated_at DESC, l.ref DESC LIMIT ?",
                (fts_expr, kind, kind, *ks_params, bounded_limit),
            )
            return [dict(row) for row in rows]

        needle = f"%{_escape_like(query.strip())}%"
        rows = await self._db.fetch_all(
            "SELECT ref, kind, title, body, url, updated_at FROM search_library"
            " WHERE (title LIKE ? ESCAPE '\\' OR body LIKE ? ESCAPE '\\' OR url LIKE ? ESCAPE '\\')"
            " AND (? IS NULL OR kind = ?)"
            " AND (? IS NULL OR updated_at < ? OR (updated_at = ? AND ref < ?))"
            " ORDER BY updated_at DESC, ref DESC LIMIT ?",
            (needle, needle, needle, kind, kind, *ks_params, bounded_limit),
        )
        return [dict(row) for row in rows]

    async def search_page(
        self,
        query: str,
        *,
        limit: int = 20,
        favorite_only: bool = False,
        keyset: tuple[str, str] | None = None,
    ) -> tuple[list[dict[str, Any]], bool]:
        if favorite_only:
            return [], False
        rows = await self.search(query, limit=limit + 1, keyset=keyset)
        has_more = len(rows) > limit
        return rows[:limit], has_more

    async def count(self) -> int:
        await self._db.migrate()
        row = await self._db.fetch_one("SELECT COUNT(*) AS n FROM search_library")
        return int(row["n"]) if row is not None else 0


def encode_library_search_cursor(
    updated_at: str, ref: str, *, scope: dict[str, Any]
) -> str:
    payload = json.dumps(
        {"u": updated_at, "r": ref, "s": scope}, ensure_ascii=False
    )
    return encode_opaque_ref(_LIBRARY_CURSOR_PREFIX, payload)


def decode_library_search_cursor(
    value: str, *, scope: dict[str, Any]
) -> tuple[str, str]:
    payload = decode_opaque_ref(
        value,
        prefix=_LIBRARY_CURSOR_PREFIX,
        max_length=_LIBRARY_CURSOR_MAX,
        error_type=InvalidCursor,
        description="Library search cursor",
    )
    try:
        parsed = json.loads(payload)
        updated_at, ref, cursor_scope = parsed["u"], parsed["r"], parsed["s"]
        if (
            not isinstance(updated_at, str)
            or not isinstance(ref, str)
            or cursor_scope != scope
        ):
            raise ValueError("cursor payload or scope mismatch")
    except (KeyError, ValueError, TypeError) as exc:
        raise InvalidCursor("Library search cursor is invalid for this query.") from exc
    return updated_at, ref


def upsert_search_row(
    conn: sqlite3.Connection,
    *,
    ref: str,
    kind: str,
    title: str,
    body: str,
    url: str | None,
    now: str,
) -> None:
    row = conn.execute("SELECT ref FROM search_library WHERE ref = ?", (ref,)).fetchone()
    if row is None:
        conn.execute(
            "INSERT INTO search_library (ref, kind, title, body, url, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
            (ref, kind, title, body, url, now),
        )
    else:
        conn.execute(
            "UPDATE search_library SET kind = ?, title = ?, body = ?, url = ?, updated_at = ? WHERE ref = ?",
            (kind, title, body, url, now, ref),
        )


def delete_search_row(conn: sqlite3.Connection, ref: str) -> None:
    conn.execute("DELETE FROM search_library WHERE ref = ?", (ref,))
