"""Async-friendly SQLite access layer with per-file connection pooling.

Design:
- Each SQLite file gets a bounded LIFO pool of configured connections
  (``check_same_thread=False``; each checked-out connection is used by at
  most one worker thread at a time).
- PRAGMAs (``foreign_keys=ON``, ``busy_timeout=5000``, ``journal_mode=WAL``,
  ``synchronous=NORMAL``, ``cache_size=-8000``, ``temp_store=MEMORY``) and
  parent directory creation run ONCE when a connection is opened — never
  on every query — preserving SQLite's schema cache and page cache.
- ``close_pool`` / ``close_all_pools`` release OS file handles cleanly on
  shutdown and before live backup restores (essential on Windows).
"""

import asyncio
import contextlib
import queue
import sqlite3
import threading
import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any, Literal, TypeVar

T = TypeVar("T")

_POOL_MAX_IDLE = 4


class DatabaseError(Exception):
    """Any SQLite open / query / migration failure (message is browser-safe)."""


def configure_connection(connection: sqlite3.Connection) -> None:
    """Apply Lumi's standard SQLite PRAGMAs to a fresh connection."""
    connection.execute("PRAGMA foreign_keys = ON")
    connection.execute("PRAGMA busy_timeout = 5000")
    row = connection.execute("PRAGMA journal_mode").fetchone()
    current = str(row[0]).lower() if row is not None else ""
    if current != "wal":
        for attempt in range(3):
            try:
                connection.execute("PRAGMA journal_mode = WAL")
                break
            except sqlite3.OperationalError as exc:
                if "locked" not in str(exc).lower() or attempt == 2:
                    raise
                time.sleep(0.05 * (attempt + 1))
    connection.execute("PRAGMA synchronous = NORMAL")
    connection.execute("PRAGMA cache_size = -8000")
    connection.execute("PRAGMA temp_store = MEMORY")


class _ConnectionPool:
    """Thread-safe bounded LIFO pool of connections for one SQLite path."""

    def __init__(self, path: Path, max_idle: int = _POOL_MAX_IDLE) -> None:
        self._path = path
        self._idle: queue.LifoQueue[sqlite3.Connection] = queue.LifoQueue(maxsize=max_idle)
        self._closed = False
        self._dir_ready = False
        self._lock = threading.Lock()

    def _open_new(self) -> sqlite3.Connection:
        if not self._dir_ready:
            with self._lock:
                if not self._dir_ready:
                    try:
                        self._path.parent.mkdir(parents=True, exist_ok=True)
                    except OSError as exc:
                        raise DatabaseError(f"Could not open Lumi database {self._path}.") from exc
                    self._dir_ready = True
        try:
            conn = sqlite3.connect(
                str(self._path),
                timeout=5.0,
                check_same_thread=False,
            )
        except (OSError, sqlite3.Error) as exc:
            raise DatabaseError(f"Could not open Lumi database {self._path}.") from exc
        conn.row_factory = sqlite3.Row
        try:
            configure_connection(conn)
        except sqlite3.Error as exc:
            conn.close()
            raise DatabaseError("Could not configure Lumi database connection.") from exc
        return conn

    @contextlib.contextmanager
    def checkout(self) -> Iterator[sqlite3.Connection]:
        if not self._path.exists():
            # If underlying file was deleted/replaced externally, flush stale handles.
            self.drain()
        conn: sqlite3.Connection | None = None
        with contextlib.suppress(queue.Empty):
            conn = self._idle.get_nowait()
        if conn is None:
            conn = self._open_new()
        discard = False
        try:
            yield conn
        except sqlite3.Error:
            discard = True
            with contextlib.suppress(sqlite3.Error):
                if conn.in_transaction:
                    conn.rollback()
            raise
        except BaseException:
            with contextlib.suppress(sqlite3.Error):
                if conn.in_transaction:
                    conn.rollback()
            raise
        finally:
            if discard or self._closed:
                with contextlib.suppress(sqlite3.Error):
                    conn.close()
            else:
                if conn.in_transaction:
                    with contextlib.suppress(sqlite3.Error):
                        conn.rollback()
                try:
                    self._idle.put_nowait(conn)
                except queue.Full:
                    with contextlib.suppress(sqlite3.Error):
                        conn.close()

    def drain(self) -> None:
        while True:
            try:
                conn = self._idle.get_nowait()
            except queue.Empty:
                break
            with contextlib.suppress(sqlite3.Error):
                conn.close()

    def close(self) -> None:
        self._closed = True
        self.drain()


_pools_guard = threading.Lock()
_pools: dict[Path, _ConnectionPool] = {}


def _pool_for(path: Path) -> _ConnectionPool:
    resolved = path.resolve()
    with _pools_guard:
        pool = _pools.get(resolved)
        if pool is None:
            pool = _ConnectionPool(resolved)
            _pools[resolved] = pool
        return pool


def close_pool(path: str | Path) -> None:
    """Close and evict all pooled connections for ``path``."""
    resolved = Path(path).resolve()
    with _pools_guard:
        pool = _pools.pop(resolved, None)
    if pool is not None:
        pool.close()


def close_all_pools() -> None:
    """Close all pooled SQLite connections across the process."""
    with _pools_guard:
        pools = list(_pools.values())
        _pools.clear()
    for pool in pools:
        pool.close()


_path_locks_guard = asyncio.Lock()
_path_locks: dict[Path, asyncio.Lock] = {}


async def path_migrate_lock(path: Path) -> asyncio.Lock:
    resolved = path.resolve()
    async with _path_locks_guard:
        lock = _path_locks.get(resolved)
        if lock is None:
            lock = asyncio.Lock()
            _path_locks[resolved] = lock
        return lock


def _statement_write_result(cursor: sqlite3.Cursor, sql: str) -> int | None:
    verb = sql.lstrip()[:6].upper()
    if verb.startswith("INSERT"):
        return cursor.lastrowid
    return cursor.rowcount


SchemaKind = Literal["control", "user", "both"]


class Database:
    """Pooled SQLite handle with async thread-offloaded query methods."""

    def __init__(self, path: str | Path, *, schema_kind: SchemaKind = "both") -> None:
        self._path = Path(path)
        self._schema_kind: SchemaKind = schema_kind
        self._migrated = False
        self._migrate_lock = asyncio.Lock()

    @property
    def path(self) -> Path:
        return self._path

    @property
    def schema_kind(self) -> SchemaKind:
        return self._schema_kind

    def invalidate_migration_cache(self) -> None:
        self._migrated = False
        close_pool(self._path)

    def _connect(self) -> sqlite3.Connection:
        """Open a dedicated unpooled connection (used by migrations / backup)."""
        target = self.path
        try:
            target.parent.mkdir(parents=True, exist_ok=True)
            connection = sqlite3.connect(str(target), timeout=5.0)
        except (OSError, sqlite3.Error) as exc:
            raise DatabaseError(f"Could not open Lumi database {target}.") from exc
        connection.row_factory = sqlite3.Row
        try:
            configure_connection(connection)
        except sqlite3.Error as exc:
            connection.close()
            raise DatabaseError("Could not configure Lumi database connection.") from exc
        return connection

    @contextlib.contextmanager
    def checkout_connection(self) -> Iterator[sqlite3.Connection]:
        with _pool_for(self.path).checkout() as conn:
            yield conn

    async def _run(self, operation: Callable[..., T], *args: Any) -> T:
        return await asyncio.to_thread(operation, *args)

    async def migrate(self) -> list[int]:
        if self._migrated:
            return []
        async with self._migrate_lock:
            if self._migrated:
                return []
            from lumirss.migrations import apply_migrations

            async with await path_migrate_lock(self.path):
                if self._migrated:
                    return []
                applied = await self._run(apply_migrations, self)
                self._migrated = True
                return applied

    def _fetch_one_sync(self, db_path: Path, sql: str, params: tuple[Any, ...]) -> sqlite3.Row | None:
        with _pool_for(db_path).checkout() as conn:
            return conn.execute(sql, params).fetchone()

    def _fetch_all_sync(self, db_path: Path, sql: str, params: tuple[Any, ...]) -> list[sqlite3.Row]:
        with _pool_for(db_path).checkout() as conn:
            return list(conn.execute(sql, params).fetchall())

    def _execute_sync(self, db_path: Path, sql: str, params: tuple[Any, ...]) -> int | None:
        with _pool_for(db_path).checkout() as conn:
            cursor = conn.execute(sql, params)
            conn.commit()
            return _statement_write_result(cursor, sql)

    def _execute_many_sync(self, db_path: Path, sql: str, params: list[tuple[Any, ...]]) -> None:
        with _pool_for(db_path).checkout() as conn:
            conn.executemany(sql, params)
            conn.commit()

    async def fetch_one(self, sql: str, params: tuple[Any, ...] = ()) -> sqlite3.Row | None:
        target = self.path
        try:
            return await self._run(self._fetch_one_sync, target, sql, params)
        except sqlite3.Error as exc:
            raise DatabaseError("Database read failed.") from exc

    async def fetch_all(self, sql: str, params: tuple[Any, ...] = ()) -> list[sqlite3.Row]:
        target = self.path
        try:
            return await self._run(self._fetch_all_sync, target, sql, params)
        except sqlite3.Error as exc:
            raise DatabaseError("Database read failed.") from exc

    async def execute(self, sql: str, params: tuple[Any, ...] = ()) -> int | None:
        target = self.path
        try:
            return await self._run(self._execute_sync, target, sql, params)
        except sqlite3.Error as exc:
            raise DatabaseError("Database write failed.") from exc

    async def execute_many(self, sql: str, params: list[tuple[Any, ...]]) -> None:
        target = self.path
        try:
            await self._run(self._execute_many_sync, target, sql, params)
        except sqlite3.Error as exc:
            raise DatabaseError("Database batch write failed.") from exc

    async def close(self) -> None:
        close_pool(self._path)
