"""Suite 04: On-Demand AI Cache, Bookmarks, Sanitized Web Clips, Portable Settings & Backup."""

import time
from pathlib import Path

import pytest
from fastapi.testclient import TestClient

from lumirss.ai_profiles import PurposeAiSettings
from lumirss.ai_settings import AiSettingsStore
from lumirss.ai_summary import SummaryService
from lumirss.ai_translation_segments import SegmentTranslationService
from lumirss.article_sanitize import sanitize_html
from lumirss.clip_fetch import ExtractedPage
from lumirss.entryref import encode_entry_ref
from lumirss.main import app
from lumirss.models import EntryDetail


class _FakeAiProvider:
    def __init__(self) -> None:
        self.calls: list[str] = []

    async def summarize(self, *, text: str, language: str) -> str:
        self.calls.append(f"summarize:{language}:{text[:30]}")
        return "这是按需生成的精炼中文摘要。"

    async def complete(self, *, messages: list[dict[str, str]]) -> str:
        prompt = messages[-1]["content"] if messages else ""
        self.calls.append(prompt)
        return "<<<BLOCK 0>>>\n第一段中文译文\n<<<BLOCK 1>>>\n第二段中文译文"


class _SingleEntryAdapter:
    async def get_entry(self, item_id: str) -> EntryDetail:
        return EntryDetail(
            entryRef=encode_entry_ref(item_id),
            title="Deep Dive into Clean Software Architecture",
            feedTitle="Engineering Notes",
            url="https://eng.example.com/clean-arch",
            publishedAt="2026-05-03T12:00:00Z",
            read=False,
            starred=False,
            contentText="First paragraph about boundaries.\n\nSecond paragraph about simplicity.",
            contentHtml="<p>First paragraph about boundaries.</p><p>Second paragraph about simplicity.</p>",
        )


def test_on_demand_ai_summary_and_segment_translation_caching(
    client: TestClient,
) -> None:
    # Configure AI settings & write-only API key; verify key NEVER leaks back
    put_cfg = client.put(
        "/api/v1/settings/ai",
        json={
            "baseUrl": "https://api.openai.com/v1",
            "model": "gpt-4o-mini",
            "summaryLanguage": "zh-CN",
            "translationLanguage": "zh-CN",
            "translationEngine": "ai",
        },
    )
    assert put_cfg.status_code == 200
    put_key = client.put(
        "/api/v1/settings/ai/key", json={"value": "sk-super-secret-never-echo"}
    )
    assert put_key.status_code == 204

    view = client.get("/api/v1/settings/ai")
    assert view.status_code == 200
    assert "sk-super-secret-never-echo" not in view.text
    assert view.json()["defaultKeyConfigured"] is True

    fake_provider = _FakeAiProvider()
    adapter = _SingleEntryAdapter()
    app.state.freshrss_adapter = adapter

    ai_store = AiSettingsStore(app.state.db)
    from lumirss.ai_profiles import AiProfileStore

    profile_store = AiProfileStore(app.state.db, app.state.secrets_store)

    async def fake_factory(base_url: str, model: str):
        return fake_provider

    app.state.summary_service = SummaryService(
        db=app.state.db,
        adapter=adapter,
        settings_store=PurposeAiSettings(ai_store, profile_store, "summary"),
        provider_factory=fake_factory,
    )
    app.state.segment_translation_service = SegmentTranslationService(
        db=app.state.db,
        settings_store=PurposeAiSettings(ai_store, profile_store, "translation"),
        provider_factory=fake_factory,
    )

    ref = encode_entry_ref("ai-item-1")

    # GET summary NEVER triggers provider
    get_initial = client.get(f"/api/v1/entries/{ref}/summary").json()
    assert get_initial["status"] == "not_generated"
    assert len(fake_provider.calls) == 0

    # POST summary generates once and caches
    gen1 = client.post(f"/api/v1/entries/{ref}/summary", json={}).json()
    assert gen1["status"] == "success"
    assert gen1["summary"] == "这是按需生成的精炼中文摘要。"
    assert len(fake_provider.calls) == 1

    # Second GET & POST return cached summary with 0 extra provider calls
    get_cached = client.get(f"/api/v1/entries/{ref}/summary").json()
    assert get_cached["status"] == "success"
    assert get_cached["cached"] is True
    assert len(fake_provider.calls) == 1

    # Segment translation lookup -> not_generated, then generate -> cached
    blocks = [
        {"index": 0, "text": "First paragraph about boundaries."},
        {"index": 1, "text": "Second paragraph about simplicity."},
    ]
    lookup0 = client.post(
        f"/api/v1/entries/{ref}/translation/segments/lookup",
        json={"blocks": blocks},
    ).json()
    assert all(s["status"] == "not_generated" for s in lookup0["segments"])

    seg_gen = client.post(
        f"/api/v1/entries/{ref}/translation/segments/generate",
        json={"blocks": blocks},
    ).json()
    assert seg_gen["segments"][0]["status"] == "success"

    calls_after_gen = len(fake_provider.calls)
    lookup1 = client.post(
        f"/api/v1/entries/{ref}/translation/segments/lookup",
        json={"blocks": blocks},
    ).json()
    assert all(s["status"] == "success" and s["cached"] is True for s in lookup1["segments"])
    assert len(fake_provider.calls) == calls_after_gen


def test_bookmarks_sanitized_clips_portable_settings_and_backup_restore(
    client: TestClient, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    freshrss_dir = tmp_path / "freshrss-data"
    (freshrss_dir / "users").mkdir(parents=True)
    (freshrss_dir / "config.php").write_text("<?php return ['db' => ['type' => 'sqlite']];", encoding="utf-8")
    monkeypatch.setenv("FRESHRSS_DATA_DIR", str(freshrss_dir))
    # 1. Bookmarks CRUD + Netscape HTML import/export
    created = client.post(
        "/api/v1/library/bookmarks",
        json={
            "url": "https://folo.is",
            "title": "Folo Inspiration",
            "note": "Clean 3-pane design",
        },
    )
    assert created.status_code == 201
    bm_ref = created.json()["ref"]
    uuid = bm_ref.removeprefix("library:")

    exported = client.get("/api/v1/library/bookmarks/export.html")
    assert exported.status_code == 200
    assert "https://folo.is" in exported.text

    imported = client.post(
        "/api/v1/library/bookmarks/import",
        content=b'<DL><p><DT><A HREF="https://example.org/new">Imported Link</A></DL>',
        headers={"Content-Type": "text/html; charset=utf-8"},
    )
    assert imported.status_code == 200
    assert imported.json()["imported"] == 1

    patched_bm = client.patch(
        f"/api/v1/library/bookmarks/{uuid}",
        json={"title": "Updated Title", "note": "Updated note"},
    )
    assert patched_bm.status_code == 200
    assert patched_bm.json()["title"] == "Updated Title"

    # 2. Sanitized Web Clip storage strips XSS payloads server-side
    raw_dirty = '<p>Safe text</p><script>alert("xss")</script><img src="https://article.example.com/a.png" onerror="evil()">'

    async def _mock_fetch_extract_sanitize(url: str) -> ExtractedPage:
        return ExtractedPage(
            url=url,
            final_url=url,
            title="Clipped Article",
            byline="Author X",
            content_html=sanitize_html(raw_dirty, base_url=url),
            content_text="Safe text",
        )

    import lumirss.routers.clips as clips_router

    monkeypatch.setattr(clips_router, "fetch_extract_sanitize", _mock_fetch_extract_sanitize)

    clip_res = client.post(
        "/api/v1/library/clips",
        json={"url": "https://article.example.com/1"},
    )
    assert clip_res.status_code == 201
    clip_html = clip_res.json()["contentHtml"]
    assert "<script" not in clip_html.lower()
    assert "onerror" not in clip_html.lower()
    assert "Safe text" in clip_html

    # 3. Portable settings default Folo accent + PATCH revision increment
    s0 = client.get("/api/v1/settings").json()
    assert s0["accentColor"] == "#ff5c00"
    s1 = client.patch(
        "/api/v1/settings",
        json={"themeMode": "dark", "readerFontSize": 19},
    )
    assert s1.status_code == 200
    assert s1.json()["themeMode"] == "dark"
    assert s1.json()["revision"] > s0["revision"]

    # 4. Local Backup creation, checksum verification & Restore preview/execute
    backup_job = client.post("/api/v1/backups", json={"target": "local"})
    assert backup_job.status_code in (200, 201, 202)
    job_id = backup_job.json()["id"]

    succeeded = None
    for _ in range(40):
        jobs = client.get("/api/v1/backups").json()
        cur = next(j for j in jobs if j["id"] == job_id)
        if cur["status"] in ("succeeded", "failed"):
            succeeded = cur
            break
        time.sleep(0.05)
    assert succeeded is not None
    assert succeeded["status"] == "succeeded"

    verify = client.post(
        "/api/v1/backups/verify", json={"source": "local", "jobId": job_id}
    )
    assert verify.status_code == 200
    assert verify.json()["ok"] is True

    preview = client.post(
        "/api/v1/restore/preview", json={"source": "local", "jobId": job_id}
    )
    assert preview.status_code == 200
    session_id = preview.json()["restoreSessionId"]

    restored = client.post(
        "/api/v1/restore",
        json={
            "restoreSessionId": session_id,
            "confirmation": "RESTORE",
            "decisions": {"lumi.sqlite": "overwrite"},
        },
    )
    assert restored.status_code == 200
    assert restored.json()["lumiRestored"] is True
