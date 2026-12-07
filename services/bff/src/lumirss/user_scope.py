"""Per-user data scoping — server-derived identity & pooled routing DB."""

import asyncio
import contextlib
from contextlib import contextmanager
from contextvars import ContextVar
from pathlib import Path

from lumirss.storage import Database, DatabaseError, close_pool

_current_user_id: ContextVar[str | None] = ContextVar("lumi_user_id", default=None)


class NoUserContextError(DatabaseError):
    """A private database was touched without a verified user identity."""


def current_user_id() -> str | None:
    return _current_user_id.get()


def require_user_id() -> str:
    uid = _current_user_id.get()
    if not uid:
        raise NoUserContextError("No authenticated user in this context.")
    return uid


@contextmanager
def user_context(user_id: str):
    token = _current_user_id.set(validate_user_id(user_id))
    try:
        yield
    finally:
        _current_user_id.reset(token)


def validate_user_id(user_id: str) -> str:
    if not user_id or not user_id.isalnum() or len(user_id) > 40:
        raise NoUserContextError("Malformed user id.")
    return user_id


def bind_user_context(user_id: str) -> None:
    _current_user_id.set(validate_user_id(user_id))


class RoutingDatabase(Database):
    """``Database`` facade resolving each pooled connection to the active user's SQLite file."""

    def __init__(self, control_path: str | Path, users_root: str | Path) -> None:
        super().__init__(Path(control_path), schema_kind="user")
        self._users_root = Path(users_root)
        self._locks: dict[str, asyncio.Lock] = {}
        self._migrated_users: set[str] = set()
        self._guard = asyncio.Lock()

    def user_db_path(self, user_id: str) -> Path:
        return self._users_root / validate_user_id(user_id) / "lumi.sqlite"

    def user_root(self, user_id: str) -> Path:
        return self._users_root / validate_user_id(user_id)

    @property
    def path(self) -> Path:
        uid = require_user_id()
        return self.user_db_path(uid)

    async def migrate(self) -> list[int]:
        uid = require_user_id()
        if uid in self._migrated_users:
            return []
        from lumirss.storage import path_migrate_lock

        async with self._guard:
            lock = self._locks.get(uid)
            if lock is None:
                lock = asyncio.Lock()
                self._locks[uid] = lock
        async with lock:
            if uid in self._migrated_users:
                return []
            target = self.user_db_path(uid)
            async with await path_migrate_lock(target):
                if uid in self._migrated_users:
                    return []
                from lumirss.migrations import apply_migrations

                applied = await self._run(apply_migrations, self)
                self._migrated_users.add(uid)
                return applied

    def invalidate_migration_cache(self) -> None:
        for uid in list(self._migrated_users):
            with contextlib.suppress(Exception):
                close_pool(self.user_db_path(uid))
        self._migrated_users.clear()

    def invalidate_user_migration(self, user_id: str) -> None:
        clean_uid = validate_user_id(user_id)
        self._migrated_users.discard(clean_uid)
        close_pool(self.user_db_path(clean_uid))


class RoutingSecretsStore:
    """SecretsStore facade resolving to ``<users_root>/<uid>/secrets.json``."""

    def __init__(self, users_root: str | Path) -> None:
        from lumirss.secrets_store import SecretsStore

        self._users_root = Path(users_root)
        self._store_cls = SecretsStore

    def store_for(self, user_id: str | None = None):
        uid = user_id or require_user_id()
        return self._store_cls(self._users_root / validate_user_id(uid) / "secrets.json")

    def get(self, key: str) -> str | None:
        return self.store_for().get(key)

    def configured(self, key: str) -> bool:
        return self.store_for().configured(key)

    def configured_map(self, keys: list[str]) -> dict[str, bool]:
        return self.store_for().configured_map(keys)

    def set(self, key: str, value: str) -> None:
        self.store_for().set(key, value)

    def delete(self, key: str) -> bool:
        return self.store_for().delete(key)

    @property
    def path(self) -> Path:
        return self.store_for().path


class UserEnv:
    """Per-request identity + cached FreshRSS binding snapshot."""

    __slots__ = (
        "user_id",
        "role",
        "username",
        "freshrss_base_url",
        "freshrss_username",
        "freshrss_public_url",
        "freshrss_bound",
    )

    def __init__(
        self,
        *,
        user_id: str,
        role: str,
        username: str,
        freshrss_base_url: str = "",
        freshrss_username: str = "",
        freshrss_public_url: str = "",
        freshrss_bound: bool = False,
    ) -> None:
        self.user_id = user_id
        self.role = role
        self.username = username
        self.freshrss_base_url = freshrss_base_url
        self.freshrss_username = freshrss_username
        self.freshrss_public_url = freshrss_public_url
        self.freshrss_bound = freshrss_bound

    @property
    def is_admin(self) -> bool:
        return self.role in ("owner", "admin")


def invalidate_user_env_cache(state, user_id: str | None = None) -> None:
    cache = getattr(state, "user_env_cache", None)
    if isinstance(cache, dict):
        if user_id is None:
            cache.clear()
        else:
            cache.pop(user_id, None)


async def load_user_env(
    state,
    user_id: str,
    role: str = "member",
    username: str = "",
) -> UserEnv:
    """Read (and cache while bound) the user's FreshRSS binding."""
    cache = getattr(state, "user_env_cache", None)
    if isinstance(cache, dict):
        cached = cache.get(user_id)
        if isinstance(cached, UserEnv) and cached.freshrss_bound:
            cached.role = role
            cached.username = username
            return cached

    env = UserEnv(user_id=user_id, role=role, username=username)
    with user_context(user_id):
        try:
            await state.db.migrate()
            row = await state.db.fetch_one(
                "SELECT base_url, username, public_url FROM freshrss_binding WHERE id = 1"
            )
            if row is not None:
                env.freshrss_base_url = str(row["base_url"] or "")
                env.freshrss_username = str(row["username"] or "")
                env.freshrss_public_url = str(row["public_url"] or "")
                env.freshrss_bound = bool(env.freshrss_base_url and env.freshrss_username)
                if env.freshrss_bound and isinstance(cache, dict):
                    cache[user_id] = env
        except DatabaseError:
            pass
    return env


def principal_of(scope) -> dict[str, str] | None:
    principal = scope.get("lumi_principal")
    if isinstance(principal, dict) and principal.get("user_id"):
        return principal
    return None


async def for_each_active_user(
    state,
    step_fn,
    *,
    logger=None,
    task_label: str = "bg",
) -> None:
    """Run ``await step_fn(uid)`` inside ``user_context(uid)`` for each active user."""
    from lumirss.accounts_store import AccountsStore

    try:
        user_ids = await AccountsStore(state.control_db).active_user_ids()
    except Exception:  # noqa: BLE001
        if logger is not None:
            logger.exception("%s could not enumerate active users", task_label)
        return
    for uid in user_ids:
        try:
            with user_context(uid):
                await step_fn(uid)
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001
            if logger is not None:
                logger.exception("%s failed for user=%s", task_label, uid)
