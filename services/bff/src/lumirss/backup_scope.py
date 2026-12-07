"""Backup scope selection — preview counts and snapshot pruning."""

import sqlite3
from typing import Any

from lumirss.storage import Database

SCOPE_COMPONENTS = ("readLater", "bookmarks", "clips", "sourceConfig")

ALWAYS_EXCLUDED = [
    "凭据与密钥（API Key / WebDAV / RSSHub / FreshRSS 密码；恢复后需重新配置）",
    "FreshRSS 内容（订阅与文章状态由 FreshRSS 持有，不随用户库裁剪）",
]

_COMPONENT_TABLES: dict[str, tuple[str, ...]] = {
    "readLater": ("read_later_items",),
    "bookmarks": ("library_bookmarks",),
    "clips": ("library_clips",),
    "sourceConfig": ("feed_filter_rules",),
}


def normalize_include(raw: Any) -> dict[str, bool]:
    include = {component: True for component in SCOPE_COMPONENTS}
    if raw is None:
        return include
    if not isinstance(raw, dict) and hasattr(raw, "model_dump"):
        raw = raw.model_dump()
    if isinstance(raw, dict):
        for component in SCOPE_COMPONENTS:
            if component in raw:
                include[component] = bool(raw[component])
    return include


def is_full_scope(include: dict[str, bool]) -> bool:
    return all(include[c] for c in SCOPE_COMPONENTS)


async def preview_scope_counts(
    db: Database, include: dict[str, bool]
) -> list[dict[str, Any]]:
    await db.migrate()
    rows: list[dict[str, Any]] = []
    for component in SCOPE_COMPONENTS:
        count = 0
        if include[component]:
            for table in _COMPONENT_TABLES[component]:
                if table == "read_later_items":
                    row = await db.fetch_one("SELECT COUNT(*) AS n FROM read_later_items")
                elif table == "library_bookmarks":
                    row = await db.fetch_one("SELECT COUNT(*) AS n FROM library_bookmarks")
                elif table == "library_clips":
                    row = await db.fetch_one("SELECT COUNT(*) AS n FROM library_clips")
                elif table == "feed_filter_rules":
                    row = await db.fetch_one("SELECT COUNT(*) AS n FROM feed_filter_rules")
                else:
                    row = None
                if row is not None:
                    count += int(row["n"])
        rows.append(
            {
                "component": component,
                "included": include[component],
                "count": count,
            }
        )
    return rows


def apply_scope_to_snapshot(path: Any, include: dict[str, bool]) -> None:
    connection = sqlite3.connect(str(path), timeout=5.0)
    try:
        existing = {
            str(row[0])
            for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            )
        }
        connection.execute("PRAGMA foreign_keys = OFF")
        if not include.get("readLater", True) and "read_later_items" in existing:
            connection.execute("DELETE FROM read_later_items")
        if not include.get("bookmarks", True) and "library_bookmarks" in existing:
            connection.execute("DELETE FROM library_bookmarks")
            if "library_items" in existing:
                connection.execute("DELETE FROM library_items WHERE kind = 'bookmark'")
        if not include.get("clips", True) and "library_clips" in existing:
            connection.execute("DELETE FROM library_clips")
            if "library_items" in existing:
                connection.execute("DELETE FROM library_items WHERE kind = 'clip'")
        if not include.get("sourceConfig", True) and "feed_filter_rules" in existing:
            connection.execute("DELETE FROM feed_filter_rules")
        connection.commit()
    finally:
        connection.close()
