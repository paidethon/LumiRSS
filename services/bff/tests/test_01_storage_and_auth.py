"""Suite 01: Pooled SQLite WAL storage, Control/User schema separation & Multi-Account Auth."""

import asyncio
from pathlib import Path

import pyotp
import pytest
from fastapi.testclient import TestClient

from lumirss.accounts_store import hash_password
from lumirss.main import app
from lumirss.storage import Database, close_pool


@pytest.mark.anyio
async def test_pooled_database_and_separated_schemas(tmp_path: Path) -> None:
    control_path = tmp_path / "control.sqlite"
    user_path = tmp_path / "user.sqlite"

    control_db = Database(control_path, schema_kind="control")
    user_db = Database(user_path, schema_kind="user")

    await control_db.migrate()
    await user_db.migrate()

    control_tables = {
        r["name"]
        for r in await control_db.fetch_all(
            "SELECT name FROM sqlite_master WHERE type='table'"
        )
    }
    user_tables = {
        r["name"]
        for r in await user_db.fetch_all(
            "SELECT name FROM sqlite_master WHERE type='table'"
        )
    }

    assert "users" in control_tables
    assert "auth_sessions" in control_tables
    assert "invites" in control_tables
    assert "read_later_items" not in control_tables
    assert "library_bookmarks" not in control_tables

    assert "read_later_items" in user_tables
    assert "library_bookmarks" in user_tables
    assert "search_entries" in user_tables
    assert "search_entries_fts" in user_tables
    assert "users" not in user_tables

    with user_db.checkout_connection() as conn:
        cur = conn.execute("PRAGMA journal_mode")
        mode = cur.fetchone()[0].lower()
        assert mode in ("wal", "memory")

    close_pool(control_path)
    close_pool(user_path)


def test_session_auth_invite_activation_totp_and_account_isolation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("LUMIRSS_DB_PATH", str(tmp_path / "lumi.sqlite"))
    monkeypatch.setenv("LUMIRSS_AUTH_MODE", "session")

    with TestClient(app, base_url="https://testserver") as owner_client:
        asyncio.run(
            app.state.accounts.set_password_hash(
                str(app.state.owner_id), hash_password("OwnerStrongPass!123")
            )
        )
        # Unauthenticated probe returns session mode + authenticated=False
        s0 = owner_client.get("/api/v1/auth/session")
        assert s0.status_code == 200
        assert s0.json()["mode"] == "session"
        assert s0.json()["authenticated"] is False

        # Unauthenticated API call returns 401 session_required
        unauth_res = owner_client.get("/api/v1/library/bookmarks")
        assert unauth_res.status_code == 401
        assert unauth_res.json()["error"]["type"] == "session_required"

        # Owner login
        login_res = owner_client.post(
            "/api/v1/auth/login",
            json={"username": "owner", "password": "OwnerStrongPass!123"},
        )
        assert login_res.status_code == 200
        assert login_res.json()["authenticated"] is True

        s1 = owner_client.get("/api/v1/auth/session").json()
        assert s1["authenticated"] is True
        assert s1["username"] == "owner"
        assert s1["role"] == "owner"

        # Owner creates a bookmark in owner's private user DB
        bm = owner_client.post(
            "/api/v1/library/bookmarks",
            json={"url": "https://owner.example.com", "title": "Owner Secret", "note": ""},
        )
        assert bm.status_code == 201

        # Public registration is disabled by default -> 403
        with TestClient(app, base_url="https://testserver") as anon:
            pol = anon.get("/api/v1/auth/registration-policy")
            assert pol.status_code == 200
            assert pol.json()["allowPublicRegistration"] is False
            reg_blocked = anon.post(
                "/api/v1/auth/register",
                json={"username": "intruder", "password": "StrongPassword!123"},
            )
            assert reg_blocked.status_code == 403

        # Owner creates a one-time signup invite
        inv_res = owner_client.post(
            "/api/v1/admin/invites",
            json={"label": "Alice Invite", "ttlHours": 24, "kind": "signup"},
        )
        assert inv_res.status_code in (200, 201)
        invite_token = inv_res.json()["token"]

        # Alice activates her own isolated account
        with TestClient(app, base_url="https://testserver") as alice_client:
            preview = alice_client.get(
                f"/api/v1/auth/activation-preview?token={invite_token}"
            )
            assert preview.status_code == 200
            assert preview.json()["valid"] is True

            act = alice_client.post(
                "/api/v1/auth/activate",
                json={
                    "token": invite_token,
                    "username": "alice",
                    "password": "AliceStrongPassword!99",
                    "displayName": "Alice",
                },
            )
            assert act.status_code == 200
            assert act.json()["authenticated"] is True

            # Strict per-user DB isolation: Alice NEVER sees Owner's bookmark
            alice_bms = alice_client.get("/api/v1/library/bookmarks").json()
            assert alice_bms["items"] == []

            # Member cannot access /api/v1/admin/*
            assert alice_client.get("/api/v1/admin/users").status_code == 403

            # Alice enables TOTP 2FA
            setup = alice_client.post("/api/v1/auth/totp/setup").json()
            totp = pyotp.TOTP(setup["secret"])
            enable = alice_client.post(
                "/api/v1/auth/totp/enable", json={"code": totp.now()}
            )
            assert enable.status_code == 200
            recovery_codes = enable.json()["recoveryCodes"]
            assert len(recovery_codes) >= 6

            # Logout and re-login with second factor (recovery code avoids TOTP same-step replay rejection)
            alice_client.post("/api/v1/auth/logout")
            step1 = alice_client.post(
                "/api/v1/auth/login",
                json={"username": "alice", "password": "AliceStrongPassword!99"},
            )
            assert step1.status_code == 200
            assert step1.json()["totpRequired"] is True
            pending = step1.json()["pendingToken"]

            step2 = alice_client.post(
                "/api/v1/auth/totp/verify",
                json={"pendingToken": pending, "code": recovery_codes[0]},
            )
            assert step2.status_code == 200
            assert step2.json()["authenticated"] is True

        # Admin step-up token required for sensitive user pause
        users = owner_client.get("/api/v1/admin/users").json()
        alice_id = next(u["id"] for u in users if u["username"] == "alice")
        no_step_up = owner_client.post(f"/api/v1/admin/users/{alice_id}/pause")
        assert no_step_up.status_code == 403
        assert no_step_up.json()["error"]["type"] == "step_up_required"

        minted = owner_client.post(
            "/api/v1/admin/users",  # verify wrong method doesn't mint
        )
        assert minted.status_code in (404, 405)

        step_up = owner_client.post(
            "/api/v1/admin/step-up",
            json={
                "password": "OwnerStrongPass!123",
                "operation": "user_paused",
                "targetUserId": alice_id,
            },
        )
        assert step_up.status_code == 200
        token = step_up.json()["token"]

        paused = owner_client.post(
            f"/api/v1/admin/users/{alice_id}/pause",
            headers={"X-Lumi-Step-Up": token},
        )
        assert paused.status_code == 200
        assert paused.json()["status"] == "paused"
