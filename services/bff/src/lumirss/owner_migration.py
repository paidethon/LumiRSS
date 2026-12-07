"""Legacy single-user → owner account migration (idempotent)."""

import logging
import secrets
import shutil
import sqlite3
from pathlib import Path

from lumirss.config import FreshRSSSettings, get_lumi_settings
from lumirss.storage import Database, close_pool

_logger = logging.getLogger("lumirss.accounts")


def _schema_is_pre_multitone(path: Path) -> bool:
    """True when the file exists and has a legacy pre-0067 schema."""
    if not path.exists():
        return False
    try:
        connection = sqlite3.connect(str(path), timeout=5.0)
        try:
            row = connection.execute(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations"
            ).fetchone()
            max_version = int(row[0]) if row else 0
            return 0 < max_version < 67
        finally:
            connection.close()
    except sqlite3.Error:
        return False


def _legacy_password_hash(path: Path) -> str | None:
    if not path.exists():
        return None
    try:
        connection = sqlite3.connect(str(path), timeout=5.0)
        try:
            row = connection.execute(
                "SELECT password_hash FROM auth_password WHERE id = 1"
            ).fetchone()
            return str(row[0]) if row else None
        finally:
            connection.close()
    except sqlite3.Error:
        return None


async def ensure_owner_migration(db: Database, control_secrets) -> str | None:
    """Converge the legacy layout; returns the owner user id."""
    from lumirss.accounts_store import AccountsStore, UsernameTaken, hash_password

    await db.migrate()
    accounts = AccountsStore(db)
    owner_id: str | None = None
    for row in await accounts.list_users(limit=500):
        if row.get("role") == "owner":
            owner_id = str(row["id"])
            break

    settings = get_lumi_settings()
    legacy_path = Path(settings.LUMIRSS_DB_PATH)
    users_root = legacy_path.parent / "users"

    if owner_id is not None:
        await _seed_owner_env_binding(
            db, control_secrets, owner_id, users_root, only_if_unbound=True
        )
        return owner_id

    legacy_hash = _legacy_password_hash(legacy_path)
    if legacy_hash is None:
        legacy_hash = hash_password(secrets.token_urlsafe(32))
    try:
        owner = await accounts.create_user(
            username="owner",
            password_hash=legacy_hash,
            role="owner",
            display_name="Owner",
        )
    except UsernameTaken:
        for row in await accounts.list_users(limit=500):
            if row.get("role") == "owner" and row.get("username") == "owner":
                owner_id = str(row["id"])
                await _seed_owner_env_binding(
                    db, control_secrets, owner_id, users_root, only_if_unbound=True
                )
                return owner_id
        raise
    owner_id = str(owner["id"])

    if _schema_is_pre_multitone(legacy_path):
        close_pool(legacy_path)
        target_dir = users_root / owner_id
        target_dir.mkdir(parents=True, exist_ok=True)
        target = target_dir / "lumi.sqlite"
        for sidecar in ("-wal", "-shm"):
            source_sidecar = Path(str(legacy_path) + sidecar)
            if source_sidecar.exists():
                shutil.move(str(source_sidecar), str(target) + sidecar)
        shutil.move(str(legacy_path), str(target))
        db.invalidate_migration_cache()
        await db.migrate()
        _logger.info("owner migration: legacy database moved to %s", target)

    await _seed_owner_env_binding(
        db, control_secrets, owner_id, users_root, only_if_unbound=False
    )
    await accounts.audit(
        actor="system",
        action="owner_migration",
        object_type="user",
        object_id=owner_id,
    )
    return owner_id


async def _seed_owner_env_binding(
    db: Database,
    control_secrets,
    owner_id: str,
    users_root: Path,
    *,
    only_if_unbound: bool,
) -> None:
    """Idempotently grant deployment env FreshRSS credentials to the owner account."""
    try:
        freshrss = FreshRSSSettings()
    except Exception:  # noqa: BLE001 — unconfigured installs bind later
        return
    from lumirss.user_scope import RoutingDatabase, RoutingSecretsStore, user_context

    user_db: Database = db
    user_secrets = control_secrets
    if not isinstance(db, RoutingDatabase):
        user_db = RoutingDatabase(db.path, users_root)
        user_secrets = RoutingSecretsStore(users_root)
    with user_context(owner_id):
        await user_db.migrate()
        if only_if_unbound:
            row = await user_db.fetch_one(
                "SELECT id FROM freshrss_binding WHERE id = 1"
            )
            if row is not None:
                return
        await user_db.execute(
            "INSERT OR REPLACE INTO freshrss_binding (id, base_url, username, public_url, bound_at, source) "
            "VALUES (1, ?, ?, ?, 0, 'env')",
            (
                freshrss.FRESHRSS_BASE_URL,
                freshrss.FRESHRSS_USERNAME,
                freshrss.FRESHRSS_PUBLIC_URL,
            ),
        )
        user_secrets.set(
            "freshrss_api_password",
            freshrss.FRESHRSS_API_PASSWORD.get_secret_value(),
        )
