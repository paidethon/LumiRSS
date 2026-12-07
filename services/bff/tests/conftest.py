"""Shared test isolation for the LumiRSS BFF suite."""

import os
import tempfile

import pytest

from lumirss.storage import close_all_pools

for _var in (
    "FRESHRSS_BASE_URL",
    "FRESHRSS_USERNAME",
    "FRESHRSS_API_PASSWORD",
    "FRESHRSS_PUBLIC_URL",
):
    os.environ.setdefault(_var, "")
os.environ.setdefault("LUMIRSS_AUTH_MODE", "basic")


@pytest.fixture(autouse=True)
def _hermetic_db_path(
    tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch
):
    monkeypatch.setenv(
        "LUMIRSS_DB_PATH", str(tmp_path_factory.mktemp("lumi-db") / "lumi.sqlite")
    )
    monkeypatch.setenv("FRESHRSS_DATA_DIR", "")
    monkeypatch.setenv("LUMIRSS_SEARCH_SYNC_INTERVAL", "0")
    yield
    close_all_pools()


@pytest.fixture(autouse=True)
def _reset_middleware_caches() -> None:
    import lumirss.middleware as middleware

    middleware._rate_windows.clear()
    middleware._login_failures.clear()
    middleware._implicit_owner_cache.clear()


@pytest.fixture()
def client(monkeypatch: pytest.MonkeyPatch):
    """TestClient backed by an isolated temporary control + per-user SQLite directory."""
    from fastapi.testclient import TestClient

    from lumirss.main import app

    tmp = tempfile.TemporaryDirectory()
    monkeypatch.setenv("LUMIRSS_DB_PATH", f"{tmp.name}/lumi.sqlite")
    try:
        with TestClient(app) as test_client:
            yield test_client
    finally:
        close_all_pools()
        tmp.cleanup()
