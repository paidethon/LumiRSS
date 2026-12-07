"""Operations status & redacted diagnostics routes."""

import asyncio
import time

from fastapi import APIRouter, Request

from lumirss.backup import _job_json
from lumirss.config import RssHubSettings, get_lumi_settings
from lumirss.deps import (
    _get_backup_jobs,
    _get_operations_service,
    _get_rsshub_control_store,
    _get_webdav_settings,
)
from lumirss.migrations import schema_version as _schema_version
from lumirss.models import OperationsStatus
from lumirss.user_scope import principal_of

router = APIRouter()


@router.get(
    "/api/v1/operations/status",
    response_model=OperationsStatus,
    response_model_exclude_none=False,
)
async def operations_status(request: Request) -> dict[str, object]:
    service = _get_operations_service(request)
    status = await service.full_status()
    rsshub_store = _get_rsshub_control_store(request)
    flags = await rsshub_store.restart_required_flags()
    status["rsshub"]["restartRequired"] = flags["count"] > 0
    status["rsshub"]["pendingConfigCount"] = flags["count"]
    webdav = _get_webdav_settings(request)
    doc = await webdav.load()
    jobs = _get_backup_jobs(request)
    last = await jobs.last_succeeded()
    status["backup"] = {
        "webdavConfigured": webdav.configured(doc),
        "lastBackup": _job_json(last) if last else None,
    }
    return status


@router.get("/api/v1/operations/diagnostics")
async def operations_diagnostics(request: Request) -> dict[str, object]:
    db = request.app.state.db
    settings = get_lumi_settings()
    status = await _get_operations_service(request).full_status()

    deps = [
        {"name": "sqlite", "status": status.get("sqlite", {}).get("status", "unknown")},
        {"name": "freshrss", "status": status.get("freshrss", {}).get("status", "unknown")},
        {"name": "rsshub", "status": status.get("rsshub", {}).get("status", "unknown")},
    ]

    ai_key_present = False
    try:
        ai_key_present = bool(settings.AI_API_KEY.get_secret_value())
    except Exception:  # noqa: BLE001
        ai_key_present = False

    feeds = entries = library_items = read_later_items = 0
    try:
        row = await db.fetch_one("SELECT COUNT(*) AS n FROM search_feeds", ())
        feeds = int(row["n"]) if row else 0
        row = await db.fetch_one("SELECT COUNT(*) AS n FROM search_entries", ())
        entries = int(row["n"]) if row else 0
        row = await db.fetch_one("SELECT COUNT(*) AS n FROM library_items", ())
        library_items = int(row["n"]) if row else 0
        row = await db.fetch_one("SELECT COUNT(*) AS n FROM read_later_items", ())
        read_later_items = int(row["n"]) if row else 0
    except Exception:  # noqa: BLE001
        pass

    try:
        schema = await asyncio.to_thread(_schema_version, db)
    except Exception:  # noqa: BLE001
        schema = 0

    return {
        "version": settings.LUMIRSS_VERSION,
        "schemaVersion": schema,
        "authMode": settings.LUMIRSS_AUTH_MODE,
        "uptimeS": int(time.monotonic()),
        "deps": deps,
        "configPresence": {
            "freshrss": await _freshrss_configured(request),
            "rsshub": _rsshub_configured(),
            "aiKey": ai_key_present,
        },
        "counts": {
            "feeds": feeds,
            "entriesIndexed": entries,
            "libraryItems": library_items,
            "readLaterItems": read_later_items,
        },
    }


async def _freshrss_configured(request: Request) -> bool:
    principal = principal_of(request.scope)
    if principal is None:
        return False
    try:
        await request.app.state.db.migrate()
        row = await request.app.state.db.fetch_one(
            "SELECT base_url FROM freshrss_binding WHERE id = 1"
        )
        return bool(row and row["base_url"])
    except Exception:  # noqa: BLE001
        return False


def _rsshub_configured() -> bool:
    try:
        return bool(RssHubSettings().RSSHUB_BASE_URL)
    except Exception:  # noqa: BLE001
        return False
