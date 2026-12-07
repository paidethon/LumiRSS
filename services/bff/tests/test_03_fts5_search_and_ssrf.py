"""Suite 03: SQLite FTS5 Trigram Search (>=3 char MATCH + <3 char LIKE fallback) & SSRF Guard."""

from pathlib import Path

import pytest
from fastapi.testclient import TestClient

from lumirss.entryref import encode_entry_ref
from lumirss.feed_preview import (
    InvalidFeedUrl,
    UnsafeFeedUrl,
    ensure_public_address,
    validate_feed_url,
)
from lumirss.main import app
from lumirss.models import EntryDocument, EntryDocumentPage
from lumirss.search_index import SearchIndexService
from lumirss.storage import Database, close_pool


class FakeHarvestAdapter:
    def __init__(self, docs: list[EntryDocument]) -> None:
        self.docs = docs
        self.calls = 0

    async def list_feeds(self) -> list:
        return []

    async def list_entry_documents(
        self, *, continuation: str | None = None, count: int = 100
    ) -> EntryDocumentPage:
        self.calls += 1
        return EntryDocumentPage(documents=self.docs, upstreamContinuation=None)


def _doc(
    item_id: str,
    title: str,
    body: str,
    *,
    read: bool = False,
    starred: bool = False,
    crawled_at: str = "1715000000000",
) -> EntryDocument:
    return EntryDocument(
        item_id=item_id,
        entryRef=encode_entry_ref(item_id),
        feedUrl="https://tech.example.com/feed.xml",
        feedTitle="Tech Weekly",
        title=title,
        author="Lin",
        url=f"https://tech.example.com/{item_id}",
        publishedAt="2026-05-02T08:00:00Z",
        read=read,
        starred=starred,
        contentText=body,
        contentHtml=f"<p>{body}</p>",
        crawledAt=crawled_at,
    )


def test_fts5_trigram_cjk_english_short_fallback_and_library_hits(
    client: TestClient,
) -> None:
    docs = [
        _doc(
            "e1",
            "深入理解人工智能大模型推理优化",
            "本文介绍 KV Cache 与投机采样在现代推理引擎中的工程实践。",
            starred=True,
        ),
        _doc(
            "e2",
            "Building Fast SQLite Applications with TypeScript",
            "Connection pooling and FTS5 trigram indexing eliminate latency.",
            read=True,
        ),
        _doc(
            "e3",
            "AI 前端工程周刊",
            "短词测试样本",
        ),
    ]
    harvest = FakeHarvestAdapter(docs)
    app.state.search_service = SearchIndexService(app.state.db, harvest)

    # Rebuild populates search_entries + FTS5 trigram index
    reb = client.post("/api/v1/search/rebuild")
    assert reb.status_code == 200
    assert reb.json()["entryCount"] == 3

    # Also add a bookmark to verify unified RSS + Library FTS5 search
    bm = client.post(
        "/api/v1/library/bookmarks",
        json={
            "url": "https://sqlite.org/fts5.html",
            "title": "SQLite FTS5 Trigram Official Docs",
            "note": "人工智能检索参考手册",
        },
    )
    assert bm.status_code == 201

    # 1. CJK >= 3 chars hits FTS5 trigram MATCH
    cjk_res = client.get("/api/v1/search?q=人工智能").json()
    assert len(cjk_res["items"]) == 1
    assert cjk_res["items"][0]["entryRef"] == encode_entry_ref("e1")
    assert len(cjk_res["library"]) == 1
    assert "FTS5 Trigram" in cjk_res["library"][0]["title"]

    # 2. English >= 3 chars case-insensitive substring hits FTS5 trigram MATCH
    en_res = client.get("/api/v1/search?q=typescript").json()
    assert len(en_res["items"]) == 1
    assert en_res["items"][0]["entryRef"] == encode_entry_ref("e2")

    # 3. Short < 3 chars ("AI" / "前端") uses parameterized LIKE fallback cleanly
    short_res = client.get("/api/v1/search?q=前端").json()
    assert len(short_res["items"]) == 1
    assert short_res["items"][0]["entryRef"] == encode_entry_ref("e3")

    # 4. Unread filter
    unread_en = client.get("/api/v1/search?q=typescript&state=unread").json()
    assert unread_en["items"] == []

    # 5. Hostile FTS5 punctuation never raises OperationalError
    hostile = client.get('/api/v1/search?q="foo*bar" OR (NEAR/2) -baz:')
    assert hostile.status_code == 200
    assert hostile.json()["items"] == []


@pytest.mark.anyio
async def test_incremental_sync_stops_at_known_watermark(tmp_path: Path) -> None:
    db_path = tmp_path / "search.sqlite"
    db = Database(db_path, schema_kind="user")
    d1 = _doc("k1", "Known Post", "Body one", crawled_at="100")
    adapter = FakeHarvestAdapter([d1])
    svc = SearchIndexService(db, adapter)

    await svc.rebuild()
    status1 = await svc.index_info()
    assert status1["entryCount"] == 1

    # Incremental sync sees same (entry_ref, crawled_at) and finishes cleanly
    await svc.maybe_sync()
    status2 = await svc.index_info()
    assert status2["entryCount"] == 1
    close_pool(db_path)


@pytest.mark.parametrize(
    "bad_ip",
    [
        "127.0.0.1",
        "::1",
        "169.254.169.254",
        "10.0.0.5",
        "192.168.1.1",
        "100.64.0.1",
        "::ffff:10.0.0.1",
    ],
)
def test_ssrf_address_guard_rejects_private_loopback_and_link_local(bad_ip: str) -> None:
    with pytest.raises(UnsafeFeedUrl):
        ensure_public_address(bad_ip)


@pytest.mark.parametrize(
    "bad_url",
    [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "http://user:pass@example.com/feed.xml",
    ],
)
def test_ssrf_url_guard_rejects_non_http_and_embedded_credentials(bad_url: str) -> None:
    with pytest.raises((InvalidFeedUrl, UnsafeFeedUrl)):
        validate_feed_url(bad_url)
