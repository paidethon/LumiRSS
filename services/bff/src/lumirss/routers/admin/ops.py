"""Admin ops slice — system diagnostics & public registration policy."""

import asyncio
import os
import platform
import time
from datetime import UTC, datetime
from pathlib import Path

from fastapi import APIRouter, Request
from pydantic import BaseModel

from lumirss.config import get_lumi_settings
from lumirss.deps import _get_operations_service, _get_webdav_settings
from lumirss.instance_settings import InstanceSettingsStore
from lumirss.routers.admin._common import (
    _accounts,
    _forbid,
    _iso,
    _require_admin,
)

router = APIRouter()

_SYSTEM_TASK_SLOTS: tuple[tuple[str, str], ...] = (
    ("search_sync_task", "search_sync"),
)

_PROBE_STALE_AFTER_S = 300.0


def _task_state(task: object) -> str:
    if task is None:
        return "off"
    if not isinstance(task, asyncio.Task):
        return "unknown"
    if task.cancelled():
        return "cancelled"
    if not task.done():
        return "running"
    return "failed" if task.exception() is not None else "completed"


def _probe_freshness(
    checked_at: str | None, now_epoch: float | None = None
) -> tuple[str | None, bool]:
    if now_epoch is None:
        now_epoch = time.time()
    if not checked_at:
        return (
            time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime()),
            False,
        )
    try:
        parsed = datetime.fromisoformat(str(checked_at))
        if parsed.tzinfo is None:
            parsed = parsed.replace(tzinfo=UTC)
        age_s = now_epoch - parsed.timestamp()
    except ValueError:
        return (
            time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime()),
            False,
        )
    return str(checked_at), age_s > _PROBE_STALE_AFTER_S


def _uptime_seconds() -> int | None:
    try:
        stat = Path("/proc/self/stat").read_text()
        fields = stat.rsplit(")", 1)[1].split()
        start_ticks = int(fields[19])
        clk = os.sysconf("SC_CLK_TCK")
        boot_uptime = float(Path("/proc/uptime").read_text().split()[0])
        return max(0, int(boot_uptime - start_ticks / clk))
    except Exception:  # noqa: BLE001
        return None


def _process_metrics() -> dict[str, object]:
    rss_bytes: int | None = None
    try:
        for line in Path("/proc/self/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                rss_bytes = int(line.split()[1]) * 1024
                break
    except Exception:  # noqa: BLE001
        rss_bytes = None
    peak_bytes: int | None = None
    cpu_seconds: float | None = None
    try:
        import resource

        usage = resource.getrusage(resource.RUSAGE_SELF)
        peak_bytes = int(usage.ru_maxrss) * 1024
        cpu_seconds = round(usage.ru_utime + usage.ru_stime, 3)
    except Exception:  # noqa: BLE001
        pass
    return {"rssBytes": rss_bytes, "peakRssBytes": peak_bytes, "cpuTimeS": cpu_seconds}


async def _system_counts(request: Request) -> dict[str, int]:
    counts = {
        "users": 0,
        "activeUsers": 0,
        "invites": 0,
        "freshrssPoolReady": 0,
        "freshrssPoolAssigned": 0,
        "sessions": 0,
        "feeds": 0,
        "entriesIndexed": 0,
        "libraryItems": 0,
    }
    control = request.app.state.control_db
    try:
        await control.migrate()
        for key, sql in (
            ("users", "SELECT COUNT(*) AS n FROM users"),
            ("activeUsers", "SELECT COUNT(*) AS n FROM users WHERE status = 'active'"),
            ("invites", "SELECT COUNT(*) AS n FROM invites"),
            ("freshrssPoolReady", "SELECT COUNT(*) AS n FROM freshrss_pool WHERE state = 'ready'"),
            ("freshrssPoolAssigned", "SELECT COUNT(*) AS n FROM freshrss_pool WHERE state = 'assigned'"),
            ("sessions", "SELECT COUNT(*) AS n FROM auth_sessions WHERE expires_at > ?"),
        ):
            params = (int(time.time()),) if key == "sessions" else ()
            row = await control.fetch_one(sql, params)
            counts[key] = int(row["n"]) if row else 0
    except Exception:  # noqa: BLE001
        pass

    db = request.app.state.db
    try:
        if db.path.exists():
            for key, table in (
                ("feeds", "search_feeds"),
                ("entriesIndexed", "search_entries"),
                ("libraryItems", "library_items"),
            ):
                row = await db.fetch_one(f"SELECT COUNT(*) AS n FROM {table}", ())
                counts[key] = int(row["n"]) if row else 0
    except Exception:  # noqa: BLE001
        pass
    return counts


@router.get("/system", response_model=None)
async def system_status(request: Request) -> dict[str, object]:
    if await _require_admin(request) is None:
        return _forbid()
    settings = get_lumi_settings()
    service = _get_operations_service(request)
    sqlite_st, freshrss_st, rsshub_st = await asyncio.gather(
        service.sqlite_status(), service.freshrss_status(), service.rsshub_status()
    )

    freshrss_configured = str(freshrss_st.get("status", "unknown")) != "unconfigured"
    rsshub_configured = str(rsshub_st.get("status", "unknown")) != "unconfigured"

    webdav_configured = False
    try:
        webdav_settings = _get_webdav_settings(request)
        doc = await webdav_settings.load()
        webdav_configured = webdav_settings.configured(doc)
    except Exception:  # noqa: BLE001
        webdav_configured = False

    ai_key_present = False
    try:
        ai_key_present = bool(settings.AI_API_KEY.get_secret_value())
    except Exception:  # noqa: BLE001
        ai_key_present = False

    def _bool_service(name: str, configured: bool) -> dict[str, object]:
        checked_at, stale = _probe_freshness(None, time.time())
        return {
            "name": name,
            "configured": configured,
            "status": "configured" if configured else "unconfigured",
            "latencyMs": None,
            "checkedAt": checked_at,
            "stale": stale,
        }

    def _probed_service(
        name: str, configured: bool, probe: dict, default_status: str
    ) -> dict[str, object]:
        checked_at, stale = _probe_freshness(
            probe.get("lastCheckedAt") if isinstance(probe, dict) else None,
            time.time(),
        )
        return {
            "name": name,
            "configured": configured,
            "status": (
                str(probe.get("status", default_status))
                if isinstance(probe, dict)
                else default_status
            ),
            "latencyMs": probe.get("latencyMs") if isinstance(probe, dict) else None,
            "checkedAt": checked_at,
            "stale": stale,
        }

    services = [
        _probed_service("sqlite", True, sqlite_st, "unknown"),
        _probed_service("freshrss", freshrss_configured, freshrss_st, "unknown"),
        _probed_service("rsshub", rsshub_configured, rsshub_st, "unknown"),
        _bool_service("webdav", webdav_configured),
        _bool_service("ai", ai_key_present),
    ]

    tasks = [
        {
            "name": name,
            "enabled": getattr(request.app.state, attr, None) is not None,
            "state": _task_state(getattr(request.app.state, attr, None)),
            "lastRunAt": None,
        }
        for attr, name in _SYSTEM_TASK_SLOTS
    ]

    return {
        "version": settings.LUMIRSS_VERSION,
        "commit": settings.LUMIRSS_COMMIT,
        "python": platform.python_version(),
        "apiVersion": 1,
        "uptimeS": _uptime_seconds(),
        "uptimeCheckedAt": time.strftime("%Y-%m-%dT%H:%M:%S+00:00", time.gmtime()),
        "process": _process_metrics(),
        "counts": await _system_counts(request),
        "services": services,
        "tasks": tasks,
    }


class RegistrationPolicyRequest(BaseModel):
    allowPublicRegistration: bool


class RegistrationPolicyResponse(BaseModel):
    allowPublicRegistration: bool
    updatedAt: str | None = None
    updatedBy: str | None = None


def _registration_policy_response(
    describe: dict[str, object]
) -> RegistrationPolicyResponse:
    updated_at = describe.get("updatedAt")
    return RegistrationPolicyResponse(
        allowPublicRegistration=describe["value"] == "1",
        updatedAt=_iso(int(updated_at)) if isinstance(updated_at, int) else None,
        updatedBy=str(describe["updatedBy"]) if describe.get("updatedBy") else None,
    )


@router.get("/registration-policy", response_model=RegistrationPolicyResponse)
async def get_registration_policy(request: Request) -> RegistrationPolicyResponse:
    if await _require_admin(request) is None:
        return _forbid()  # type: ignore[return-value]
    describe = await InstanceSettingsStore(request.app.state.control_db).describe(
        "allow_public_registration"
    )
    return _registration_policy_response(describe)


@router.put("/registration-policy", response_model=RegistrationPolicyResponse)
async def set_registration_policy(
    body: RegistrationPolicyRequest, request: Request
) -> RegistrationPolicyResponse:
    principal = await _require_admin(request)
    if principal is None:
        return _forbid()  # type: ignore[return-value]
    store = InstanceSettingsStore(request.app.state.control_db)
    before = await store.get_bool("allow_public_registration")
    await store.set(
        "allow_public_registration",
        "1" if body.allowPublicRegistration else "0",
        updated_by=principal["user_id"],
    )
    await _accounts(request).audit(
        actor=principal["user_id"],
        action="registration_policy_change",
        object_type="instance_setting",
        object_id="allow_public_registration",
        detail=f"{before}->{body.allowPublicRegistration}",
    )
    describe = await store.describe("allow_public_registration")
    return _registration_policy_response(describe)
