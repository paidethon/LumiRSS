"""Suite 02: RSS Entries, Non-Mutating Detail, Set-Semantics State, Batch Read & Read-Later."""

from dataclasses import dataclass

from fastapi.testclient import TestClient

from lumirss.entryref import encode_entry_ref
from lumirss.main import app
from lumirss.models import EntryDetail, EntryListItem, EntryPage


@dataclass
class _FakeFeed:
    title: str
    feed_url: str
    category_id: str | None = None
    category_label: str | None = None


class FakeFreshRSSAdapter:
    def __init__(self) -> None:
        self.state: dict[str, dict[str, bool]] = {
            "item-1": {"read": False, "starred": False},
            "item-2": {"read": False, "starred": True},
            "item-3": {"read": False, "starred": False},
        }
        self.batch_calls: list[tuple[list[str], bool | None]] = []

    async def list_feeds(self) -> list[_FakeFeed]:
        return [
            _FakeFeed(
                title="Lumi Engineering",
                feed_url="https://blog.example.com/rss.xml",
                category_id="user/-/label/Tech",
                category_label="Tech",
            )
        ]

    async def list_entries(
        self,
        *,
        view: str = "all",
        feed_url: str | None = None,
        category_id: str | None = None,
        source_type: str | None = None,
        continuation: str | None = None,
    ) -> EntryPage:
        items = []
        for idx, item_id in enumerate(("item-1", "item-2", "item-3"), start=1):
            st = self.state[item_id]
            if view == "unread" and st["read"]:
                continue
            if view == "starred" and not st["starred"]:
                continue
            items.append(
                EntryListItem(
                    entryRef=encode_entry_ref(item_id),
                    title=f"Article {idx}" if idx != 3 else "Sponsored Ad Post",
                    feedTitle="Lumi Engineering",
                    feedUrl="https://blog.example.com/rss.xml",
                    author="Ada",
                    url=f"https://blog.example.com/p/{idx}",
                    publishedAt="2026-05-01T10:00:00Z",
                    snippet=f"Summary snippet {idx}",
                    read=st["read"],
                    starred=st["starred"],
                )
            )
        return EntryPage(items=items, upstreamContinuation=None)

    async def get_entry(self, item_id: str) -> EntryDetail:
        st = self.state[item_id]
        return EntryDetail(
            entryRef=encode_entry_ref(item_id),
            title=f"Detail {item_id}",
            feedTitle="Lumi Engineering",
            feedUrl="https://blog.example.com/rss.xml",
            author="Ada",
            url=f"https://blog.example.com/{item_id}",
            publishedAt="2026-05-01T10:00:00Z",
            read=st["read"],
            starred=st["starred"],
            contentText="Hello clean Folo reader.",
            contentHtml="<p>Hello clean Folo reader.</p>",
        )

    async def set_entry_state(
        self, item_id: str, *, read: bool | None = None, starred: bool | None = None
    ) -> None:
        if read is not None:
            self.state[item_id]["read"] = read
        if starred is not None:
            self.state[item_id]["starred"] = starred

    async def set_entries_state(
        self,
        item_ids: list[str],
        *,
        read: bool | None = None,
        starred: bool | None = None,
    ) -> None:
        self.batch_calls.append((list(item_ids), read))
        for iid in item_ids:
            if iid in self.state:
                if read is not None:
                    self.state[iid]["read"] = read
                if starred is not None:
                    self.state[iid]["starred"] = starred


def test_entries_filter_non_mutating_detail_and_batch_mark_read(
    client: TestClient,
) -> None:
    fake = FakeFreshRSSAdapter()
    app.state.freshrss_adapter = fake

    # Feeds endpoint
    feeds = client.get("/api/v1/feeds")
    assert feeds.status_code == 200
    assert feeds.json()[0]["title"] == "Lumi Engineering"

    # Timeline list
    res = client.get("/api/v1/entries?view=all")
    assert res.status_code == 200
    assert len(res.json()["items"]) == 3

    # Add keyword mute rule on feed -> hides "Sponsored Ad Post"
    rule_res = client.post(
        "/api/v1/feed-filter-rules",
        json={
            "feedUrl": "https://blog.example.com/rss.xml",
            "field": "title",
            "op": "contains",
            "value": "Sponsored",
            "enabled": True,
        },
    )
    assert rule_res.status_code == 201

    filtered = client.get("/api/v1/entries?view=all").json()
    assert len(filtered["items"]) == 2
    assert filtered["filteredCount"] == 1

    # Opening entry detail MUST NEVER auto-mark as read
    ref1 = encode_entry_ref("item-1")
    detail = client.get(f"/api/v1/entries/{ref1}")
    assert detail.status_code == 200
    assert detail.json()["read"] is False
    assert fake.state["item-1"]["read"] is False

    # Set-semantics state update (idempotent boolean, never toggle)
    patch = client.patch(
        f"/api/v1/entries/{ref1}/state", json={"starred": True}
    )
    assert patch.status_code == 204
    assert fake.state["item-1"]["starred"] is True
    assert fake.state["item-1"]["read"] is False

    # Batch mark-read uses single upstream call
    ref2 = encode_entry_ref("item-2")
    batch = client.post(
        "/api/v1/entries/mark-read",
        json={"entryRefs": [ref1, ref2, ref1], "read": True},
    )
    assert batch.status_code == 200
    assert batch.json()["updated"] == 2
    assert len(fake.batch_calls) == 1
    assert fake.state["item-1"]["read"] is True
    assert fake.state["item-2"]["read"] is True


def test_read_later_queue_lifecycle(client: TestClient) -> None:
    fake = FakeFreshRSSAdapter()
    app.state.freshrss_adapter = fake

    ref1 = encode_entry_ref("item-1")
    ref2 = encode_entry_ref("item-2")

    put1 = client.put(
        f"/api/v1/read-later/{ref1}",
        json={
            "title": "Article 1",
            "feedTitle": "Lumi Engineering",
            "snippet": "Read this tonight",
        },
    )
    assert put1.status_code == 200
    assert put1.json()["entryRef"] == ref1

    put2 = client.put(
        f"/api/v1/read-later/{ref2}",
        json={"title": "Article 2", "feedTitle": "Lumi Engineering"},
    )
    assert put2.status_code == 200

    refs = client.get("/api/v1/read-later/refs").json()["refs"]
    assert set(refs) == {ref1, ref2}

    listed = client.get("/api/v1/read-later?order=newest").json()
    assert len(listed["items"]) == 2

    deleted = client.delete(f"/api/v1/read-later/{ref1}")
    assert deleted.status_code == 204

    refs_after = client.get("/api/v1/read-later/refs").json()["refs"]
    assert refs_after == [ref2]
