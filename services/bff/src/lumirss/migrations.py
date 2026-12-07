"""Clean baseline SQLite schema runner with separated control/user planes.

Supports fresh databases (single fast transaction) as well as upgrading
existing LumiRSS databases seamlessly (idempotent ``IF NOT EXISTS`` DDL +
automatic FTS5 backfill + legacy read-later workspace migration).
"""

import re
import sqlite3
from pathlib import Path

from lumirss.storage import Database, DatabaseError
from lumirss.util import utc_now as _utc_now

MIGRATIONS_DIR = Path(__file__).resolve().parent / "migrations"
_MIGRATION_NAME = re.compile(r"^(?P<version>\d{4})_(?P<name>[A-Za-z0-9_-]+)\.sql$")

_CONTROL_MARKER = "-- ==================== CONTROL PLANE ===================="
_USER_MARKER = "-- ==================== PER-USER PLANE ===================="

SCHEMA_BASELINE_VERSION = 3000


def list_migrations() -> list[tuple[int, Path]]:
    entries: dict[int, Path] = {}
    for path in MIGRATIONS_DIR.glob("*.sql"):
        match = _MIGRATION_NAME.match(path.name)
        if match is None:
            raise DatabaseError(
                f"Migration file '{path.name}' does not match NNNN_name.sql."
            )
        version = int(match.group("version"))
        if version in entries:
            raise DatabaseError(f"Duplicate migration version {version:04d}.")
        entries[version] = path
    return sorted(entries.items())


def _statements(sql: str) -> list[str]:
    statements: list[str] = []
    buffer = ""
    for line in sql.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("--"):
            continue
        buffer += line + "\n"
        if sqlite3.complete_statement(buffer.strip()):
            statements.append(buffer.strip())
            buffer = ""
    if buffer.strip():
        raise DatabaseError("Migration file ends with an incomplete SQL statement.")
    return statements


def _slice_baseline_sql(raw_sql: str, kind: str) -> str:
    if kind == "both" or _USER_MARKER not in raw_sql:
        return raw_sql
    control_part, user_part = raw_sql.split(_USER_MARKER, 1)
    if kind == "control":
        return control_part
    return user_part


def _post_upgrade_user_plane(connection: sqlite3.Connection) -> None:
    """Backfill FTS5 indexes and migrate legacy read-later items if upgrading."""
    tables = {
        str(row[0])
        for row in connection.execute(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'view')"
        )
    }
    if "search_entries" in tables and "search_entries_fts" in tables:
        has_entries = connection.execute("SELECT 1 FROM search_entries LIMIT 1").fetchone()
        if has_entries is not None:
            connection.execute("INSERT INTO search_entries_fts(search_entries_fts) VALUES('rebuild')")
    if "search_library" in tables and "search_library_fts" in tables:
        has_lib = connection.execute("SELECT 1 FROM search_library LIMIT 1").fetchone()
        if has_lib is not None:
            connection.execute("INSERT INTO search_library_fts(search_library_fts) VALUES('rebuild')")
    # Migrate legacy read-later workspace items into read_later_items once
    if "workspaces" in tables and "workspace_items" in tables and "read_later_items" in tables:
        connection.execute(
            "INSERT OR IGNORE INTO read_later_items (entry_ref, added_at) "
            "SELECT substr(wi.item_ref, 5), wi.added_at "
            "FROM workspace_items wi JOIN workspaces w ON w.id = wi.workspace_id "
            "WHERE w.slug = 'read-later' AND wi.item_ref LIKE 'rss:%'"
        )


def apply_migrations(database: Database) -> list[int]:
    connection = database._connect()  # noqa: SLF001
    try:
        connection.execute(
            "CREATE TABLE IF NOT EXISTS schema_migrations ("
            "version INTEGER PRIMARY KEY, "
            "applied_at TEXT NOT NULL)"
        )
        connection.commit()
        applied = {
            int(row[0])
            for row in connection.execute("SELECT version FROM schema_migrations")
        }
        if SCHEMA_BASELINE_VERSION in applied:
            return []

        baseline_path = MIGRATIONS_DIR / "0001_baseline.sql"
        raw_sql = baseline_path.read_text(encoding="utf-8")
        scoped_sql = _slice_baseline_sql(raw_sql, database.schema_kind)

        connection.execute("BEGIN IMMEDIATE")
        try:
            for statement in _statements(scoped_sql):
                connection.execute(statement)
            if database.schema_kind in ("user", "both"):
                _post_upgrade_user_plane(connection)
            connection.execute(
                "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (?, ?)",
                (SCHEMA_BASELINE_VERSION, _utc_now()),
            )
            connection.commit()
        except Exception as exc:
            connection.rollback()
            raise DatabaseError("Baseline schema migration failed and was rolled back.") from exc
        return [SCHEMA_BASELINE_VERSION]
    finally:
        connection.close()


def schema_version(database: Database) -> int:
    with database.checkout_connection() as connection:
        exists = connection.execute(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'"
        ).fetchone()
        if exists is None:
            return 0
        row = connection.execute(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
        ).fetchone()
        return int(row[0]) if row is not None else 0
