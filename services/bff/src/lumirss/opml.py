"""OPML support — bounded XML parsing, preview, merge-import, and export."""

from dataclasses import dataclass, field
from xml.sax.saxutils import quoteattr

import defusedxml.ElementTree as SafeET

from lumirss.adapters.freshrss import (
    CATEGORY_PREFIX,
    RESERVED_CATEGORY_LABEL,
    AdapterError,
    AuthenticationError,
    UpstreamConnectionError,
)
from lumirss.adapters.freshrss_control import (
    FeedRejectedError,
    FreshRSSControlAdapter,
    InvalidCategoryLabel,
    InvalidFeedUrl,
)

MAX_OPML_BYTES = 2 * 1024 * 1024
MAX_OPML_FEEDS = 500
MAX_OPML_DEPTH = 8


class OpmlInvalid(AdapterError):
    """The file is not a well-formed OPML document."""


class OpmlTooLarge(AdapterError):
    """The uploaded OPML exceeds the size limit."""


class OpmlTooManyFeeds(AdapterError):
    """The OPML carries more feed outlines than the import limit allows."""


@dataclass
class OpmlEntry:
    title: str
    feed_url: str
    category_label: str | None = None
    html_url: str | None = None


@dataclass
class ParsedOpml:
    entries: list[OpmlEntry] = field(default_factory=list)
    invalid_entries: int = 0
    invalid_items: list[OpmlEntry] = field(default_factory=list)
    file_duplicates: list[OpmlEntry] = field(default_factory=list)

    @property
    def duplicate_count(self) -> int:
        return len(self.file_duplicates)


def _is_usable_feed_url(url: str) -> bool:
    try:
        FreshRSSControlAdapter._validate_feed_url(url)
    except InvalidFeedUrl:
        return False
    return True


def parse_opml(data: bytes) -> ParsedOpml:
    if len(data) > MAX_OPML_BYTES:
        raise OpmlTooLarge("OPML file exceeds the 2 MiB limit.")
    try:
        root = SafeET.fromstring(data)
    except Exception as exc:
        raise OpmlInvalid("The file is not well-formed XML.") from exc
    if root.tag != "opml":
        raise OpmlInvalid("The file is not an OPML document (missing <opml> root).")
    body = root.find("body")
    if body is None:
        raise OpmlInvalid("OPML document has no <body>.")

    parsed = ParsedOpml()
    feed_outlines = 0

    def walk(element, category: str | None, depth: int) -> None:
        nonlocal feed_outlines
        if depth > MAX_OPML_DEPTH:
            raise OpmlInvalid("OPML outline nesting is too deep.")
        for outline in element.findall("outline"):
            xml_url = outline.get("xmlUrl")
            if xml_url is not None:
                feed_outlines += 1
                if feed_outlines > MAX_OPML_FEEDS:
                    raise OpmlTooManyFeeds("OPML carries more than 500 feed outlines.")
                title = (outline.get("text") or outline.get("title") or "").strip()
                if not _is_usable_feed_url(xml_url):
                    parsed.invalid_entries += 1
                    parsed.invalid_items.append(
                        OpmlEntry(title=title, feed_url=xml_url, category_label=category)
                    )
                    continue
                html_url = (outline.get("htmlUrl") or "").strip() or None
                parsed.entries.append(
                    OpmlEntry(
                        title=title,
                        feed_url=xml_url,
                        category_label=category,
                        html_url=html_url,
                    )
                )
            else:
                label = (outline.get("text") or outline.get("title") or "").strip()
                walk(
                    outline,
                    category if category is not None else (label or None),
                    depth + 1,
                )

    walk(body, None, 0)

    seen: set[str] = set()
    deduped: list[OpmlEntry] = []
    for entry in parsed.entries:
        if entry.feed_url in seen:
            parsed.file_duplicates.append(entry)
        else:
            seen.add(entry.feed_url)
            deduped.append(entry)
    parsed.entries = deduped
    return parsed


def _failure_type(exc: AdapterError) -> str:
    if isinstance(exc, FeedRejectedError):
        return "feed_rejected"
    if isinstance(exc, UpstreamConnectionError):
        return "connection_error"
    if isinstance(exc, AuthenticationError):
        return "authentication_error"
    return "upstream_error"


class OpmlService:
    """Preview (non-mutating), merge-import, and selected OPML export."""

    def __init__(self, control: FreshRSSControlAdapter) -> None:
        self._control = control

    def _build_items(
        self, parsed: ParsedOpml, existing_urls: set[str]
    ) -> list[dict[str, object]]:
        items: list[dict[str, object]] = []
        index = 0
        for entry in parsed.entries:
            is_duplicate = entry.feed_url in existing_urls
            note = None
            if is_duplicate:
                status = "duplicate"
                note = "已订阅（或在文件内重复），导入时跳过"
            elif (entry.category_label or "").strip() == RESERVED_CATEGORY_LABEL:
                status = "category_conflict"
                note = f"分类「{entry.category_label}」为保留字，将落入默认分类"
            else:
                status = "new"
            items.append(
                {
                    "index": index,
                    "title": entry.title,
                    "xmlUrl": entry.feed_url,
                    "category": entry.category_label,
                    "status": status,
                    "note": note,
                }
            )
            index += 1
        for entry in parsed.file_duplicates:
            items.append(
                {
                    "index": index,
                    "title": entry.title,
                    "xmlUrl": entry.feed_url,
                    "category": entry.category_label,
                    "status": "duplicate",
                    "note": "已订阅（或在文件内重复），导入时跳过",
                }
            )
            index += 1
        for entry in parsed.invalid_items:
            items.append(
                {
                    "index": index,
                    "title": entry.title,
                    "xmlUrl": entry.feed_url,
                    "category": entry.category_label,
                    "status": "invalid",
                    "note": "无效的 http(s) RSS 地址",
                }
            )
            index += 1
        return items

    @staticmethod
    def _parse_selected(raw: str | None) -> set[int] | None:
        if raw is None or not raw.strip():
            return None
        selected: set[int] = set()
        for part in raw.split(","):
            part = part.strip()
            if not part:
                continue
            val = int(part)
            if val < 0:
                raise ValueError("negative index")
            selected.add(val)
        return selected

    async def preview(self, data: bytes) -> dict[str, object]:
        parsed = parse_opml(data)
        subscriptions = await self._control.list_subscriptions()
        existing_urls = {s.feed_url for s in subscriptions}
        items = self._build_items(parsed, existing_urls)
        new_count = sum(
            1 for item in items if item["status"] in ("new", "category_conflict")
        )
        duplicate_count = sum(1 for item in items if item["status"] == "duplicate")
        categories_map: dict[str, int] = {}
        for entry in parsed.entries:
            if entry.feed_url in existing_urls:
                continue
            key = entry.category_label or ""
            categories_map[key] = categories_map.get(key, 0) + 1
        return {
            "total": len(items),
            "new": new_count,
            "duplicates": duplicate_count,
            "invalid": parsed.invalid_entries,
            "categories": [
                {"label": k or None, "newCount": v}
                for k, v in sorted(categories_map.items())
            ],
            "items": items,
        }

    async def import_opml(
        self, data: bytes, selected: set[int] | None = None
    ) -> dict[str, object]:
        parsed = parse_opml(data)
        subscriptions = await self._control.list_subscriptions()
        existing_urls = {s.feed_url for s in subscriptions}
        categories = await self._control.list_categories()
        label_to_id = {c.label: c.id for c in categories}

        added: list[dict[str, object]] = []
        skipped: list[dict[str, object]] = []
        failed: list[dict[str, object]] = []

        for idx, entry in enumerate(parsed.entries):
            if selected is not None and idx not in selected:
                skipped.append({"feedUrl": entry.feed_url, "reason": "unselected"})
                continue
            if entry.feed_url in existing_urls:
                skipped.append({"feedUrl": entry.feed_url, "reason": "duplicate"})
                continue
            try:
                created = await self._control.subscribe(
                    entry.feed_url, title=entry.title or None
                )
            except AdapterError as exc:
                failed.append(
                    {"feedUrl": entry.feed_url, "error": _failure_type(exc)}
                )
                continue
            existing_urls.add(entry.feed_url)
            cat_label = (entry.category_label or "").strip() or None
            cat_applied = False
            if cat_label and cat_label != RESERVED_CATEGORY_LABEL:
                try:
                    clean_label = FreshRSSControlAdapter._validated_label(cat_label)
                    target_id = label_to_id.get(clean_label)
                    if target_id is None:
                        await self._control.move_to_new_category(
                            created.stream_id, clean_label
                        )
                        label_to_id[clean_label] = f"{CATEGORY_PREFIX}{clean_label}"
                    else:
                        await self._control.move_category(created.stream_id, target_id)
                    cat_applied = True
                except (InvalidCategoryLabel, AdapterError):
                    cat_applied = False
            added.append(
                {
                    "feedUrl": entry.feed_url,
                    "title": created.title,
                    "categoryLabel": cat_label,
                    "categoryApplied": cat_applied,
                }
            )

        for entry in parsed.file_duplicates:
            skipped.append({"feedUrl": entry.feed_url, "reason": "duplicate"})

        return {
            "added": added,
            "skipped": skipped,
            "failed": failed,
            "invalid": parsed.invalid_entries,
        }

    async def export_selected(
        self,
        subscription_refs: list[str] | None = None,
        category_ids: list[str] | None = None,
    ) -> bytes:
        from lumirss.subscriptionref import (
            InvalidSubscriptionReference,
            decode_subscription_ref,
        )

        subscriptions = await self._control.list_subscriptions()
        ref_set = set(subscription_refs or [])
        category_set = set(category_ids or [])
        selected = [
            s
            for s in subscriptions
            if (not ref_set and not category_set)
            or (s.subscription_ref in ref_set if ref_set else False)
            or (
                s.category_id in category_set
                if category_set and s.category_id is not None
                else False
            )
        ]
        for ref in ref_set:
            try:
                decode_subscription_ref(ref)
            except InvalidSubscriptionReference as exc:
                raise OpmlInvalid(f"无效的 subscriptionRef：{ref}") from exc
            if not any(s.subscription_ref == ref for s in subscriptions):
                raise OpmlInvalid(f"subscriptionRef 不存在：{ref}")

        grouped: dict[str, list[object]] = {}
        ungrouped: list[object] = []
        labels: dict[str, str] = {}
        for sub in selected:
            if sub.category_id is not None and sub.category_label:
                labels[sub.category_id] = sub.category_label
                grouped.setdefault(sub.category_id, []).append(sub)
            else:
                ungrouped.append(sub)

        def feed_line(sub: object) -> str:
            title = getattr(sub, "title", "") or getattr(sub, "feed_url", "")
            url = getattr(sub, "feed_url", "")
            return f"    <outline text={quoteattr(title)} xmlUrl={quoteattr(url)} />"

        lines = [
            '<?xml version="1.0" encoding="UTF-8"?>',
            '<opml version="2.0">',
            "  <head><title>LumiRSS subscriptions</title></head>",
            "  <body>",
        ]
        for cat_id in sorted(grouped):
            lines.append(f"  <outline text={quoteattr(labels[cat_id])}>")
            for sub in grouped[cat_id]:
                lines.append(feed_line(sub))
            lines.append("  </outline>")
        for sub in ungrouped:
            lines.append(feed_line(sub))
        lines.append("  </body>")
        lines.append("</opml>")
        return ("\n".join(lines) + "\n").encode("utf-8")
