"""Search projection storage — FTS5 trigram fast path + short-term LIKE fallback."""

from typing import Any

from .storage import Database

_MAX_SEARCH_TERMS = 4


def like_pattern(term: str) -> str:
    escaped = term.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")
    return "%" + escaped + "%"


def _fts5_phrase_query(terms: list[str]) -> str:
    """Build an AND-joined FTS5 quoted phrase query (safe for any punctuation)."""
    quoted = ['"' + term.replace('"', '""') + '"' for term in terms]
    return " AND ".join(quoted)


# Fast FTS5 trigram query for terms with >=3 chars each
_SQL_SEARCH_FTS = (
    "SELECT s.item_id, s.entry_ref, s.title, s.feed_title, s.feed_url,"
    " s.author, s.url, s.published_at, s.read, s.starred, s.content_text"
    " FROM search_entries s"
    " JOIN search_entries_fts fts ON fts.rowid = s.id"
    " WHERE search_entries_fts MATCH ?"
    " AND (? IS NULL OR s.feed_url = ?)"
    " AND (? IS NULL OR EXISTS (SELECT 1 FROM search_feeds f"
    "      WHERE f.category_id = ? AND f.feed_url = s.feed_url))"
    " AND (? = 0 OR s.read = 0)"
    " AND (? = 0 OR s.starred = 1)"
    " AND (? IS NULL OR s.published_at >= ?)"
    " AND (? IS NULL OR s.published_at < ?)"
    " AND (? IS NULL OR s.published_at < ?"
    "      OR (s.published_at = ? AND s.item_id < ?))"
    " ORDER BY s.published_at DESC, s.item_id DESC LIMIT ?"
)

# Fallback parameterized LIKE query when any term has <3 chars (e.g. "AI", "前端")
_SQL_SEARCH_SHORT = (
    "SELECT s.item_id, s.entry_ref, s.title, s.feed_title, s.feed_url,"
    " s.author, s.url, s.published_at, s.read, s.starred, s.content_text"
    " FROM search_entries s"
    " WHERE (? IS NULL OR s.title LIKE ? ESCAPE '\\' OR s.content_text LIKE ? ESCAPE '\\' OR s.author LIKE ? ESCAPE '\\')"
    "   AND (? IS NULL OR s.title LIKE ? ESCAPE '\\' OR s.content_text LIKE ? ESCAPE '\\' OR s.author LIKE ? ESCAPE '\\')"
    "   AND (? IS NULL OR s.title LIKE ? ESCAPE '\\' OR s.content_text LIKE ? ESCAPE '\\' OR s.author LIKE ? ESCAPE '\\')"
    "   AND (? IS NULL OR s.title LIKE ? ESCAPE '\\' OR s.content_text LIKE ? ESCAPE '\\' OR s.author LIKE ? ESCAPE '\\')"
    " AND (? IS NULL OR s.feed_url = ?)"
    " AND (? IS NULL OR EXISTS (SELECT 1 FROM search_feeds f"
    "      WHERE f.category_id = ? AND f.feed_url = s.feed_url))"
    " AND (? = 0 OR s.read = 0)"
    " AND (? = 0 OR s.starred = 1)"
    " AND (? IS NULL OR s.published_at >= ?)"
    " AND (? IS NULL OR s.published_at < ?)"
    " AND (? IS NULL OR s.published_at < ?"
    "      OR (s.published_at = ? AND s.item_id < ?))"
    " ORDER BY s.published_at DESC, s.item_id DESC LIMIT ?"
)


class SearchStore:
    """Read path for the derived search projection."""

    def __init__(self, database: Database) -> None:
        self._db = database

    async def ensure_migrated(self) -> None:
        await self._db.migrate()

    async def query(
        self,
        *,
        terms: list[str],
        feed_url: str | None,
        category_id: str | None,
        unread_only: bool,
        starred_only: bool,
        published_from: str | None,
        published_to: str | None,
        keyset: tuple[str, str] | None,
        limit: int,
    ) -> list:
        clean_terms = [t for t in terms[:_MAX_SEARCH_TERMS] if t]
        tail_params: list[Any] = [
            feed_url,
            feed_url,
            category_id,
            category_id,
            int(unread_only),
            int(starred_only),
            published_from,
            published_from,
            published_to,
            published_to,
            *(
                [keyset[0], keyset[0], keyset[0], keyset[1]]
                if keyset is not None
                else [None, None, None, None]
            ),
            limit,
        ]
        if clean_terms and all(len(t) >= 3 for t in clean_terms):
            fts_expr = _fts5_phrase_query(clean_terms)
            return await self._db.fetch_all(
                _SQL_SEARCH_FTS,
                (fts_expr, *tail_params),
            )
        term_params: list[Any] = []
        for idx in range(_MAX_SEARCH_TERMS):
            if idx < len(clean_terms):
                pat = like_pattern(clean_terms[idx])
                term_params.extend([pat, pat, pat, pat])
            else:
                term_params.extend([None, None, None, None])
        return await self._db.fetch_all(
            _SQL_SEARCH_SHORT,
            (*term_params, *tail_params),
        )

    async def count(self) -> int:
        row = await self._db.fetch_one("SELECT COUNT(*) AS n FROM search_entries")
        return int(row["n"]) if row is not None else 0

    async def known_states_for(self, item_ids: list[str]) -> dict[str, dict[str, Any]]:
        """Targeted state lookup for a single page of item IDs (up to 50)."""
        if not item_ids:
            return {}
        # Static 50-slot IN query avoids dynamic SQL interpolation while staying O(page).
        padded = list(item_ids[:50])
        while len(padded) < 50:
            padded.append(padded[0])
        placeholders = ", ".join(["?"] * 50)
        rows = await self._db.fetch_all(
            f"SELECT item_id, published_at, read, starred, content_hash FROM search_entries WHERE item_id IN ({placeholders})",
            tuple(padded),
        )
        return {
            str(r["item_id"]): {
                "published_at": str(r["published_at"] or ""),
                "read": int(r["read"] or 0),
                "starred": int(r["starred"] or 0),
                "content_hash": str(r["content_hash"] or ""),
            }
            for r in rows
        }

    async def meta_get(self, key: str) -> str | None:
        row = await self._db.fetch_one(
            "SELECT value FROM search_meta WHERE key = ?", (key,)
        )
        return str(row["value"]) if row is not None else None
