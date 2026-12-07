"""Multi-statement SQLite transaction helper over pooled connections."""

import sqlite3
from collections.abc import Callable

from lumirss.storage import Database, DatabaseError, _pool_for


async def transaction[T](
    database: Database,
    fn: Callable[[sqlite3.Connection], T],
) -> T:
    """Run ``fn(connection)`` inside a single ``BEGIN IMMEDIATE`` transaction."""
    target = database.path

    def _work() -> T:
        with _pool_for(target).checkout() as conn:
            conn.execute("BEGIN IMMEDIATE")
            try:
                result = fn(conn)
                conn.commit()
                return result
            except Exception:
                conn.rollback()
                raise

    try:
        return await database._run(_work)  # noqa: SLF001
    except sqlite3.IntegrityError:
        raise
    except sqlite3.Error as exc:
        raise DatabaseError("Database transaction failed.") from exc
