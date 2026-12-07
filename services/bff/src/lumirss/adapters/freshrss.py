"""FreshRSSAdapter — translates the FreshRSS Google Reader API into the
minimal LumiRSS models.

All FreshRSS-specific knowledge lives here: ClientLogin, the
``Authorization: GoogleLogin auth=...`` header, the reading-list /
item-contents endpoints, the raw entry JSON shape, and the HTML-to-text
extraction for contentText. Routes never see any of it.
"""

import asyncio
import re
import time
import urllib.parse
from datetime import UTC, datetime
from html.parser import HTMLParser
from typing import Literal

import httpx

from lumirss.config import FreshRSSSettings
from lumirss.entryref import encode_entry_ref
from lumirss.models import (
    EntryDetail,
    EntryDocument,
    EntryDocumentPage,
    EntryListItem,
    EntryPage,
)

EntryView = Literal["all", "unread", "starred"]

# 2026-09 移动端专项 P2/F02/F03：列表级 enrich 常量。
_LIST_SNIPPET_CHARS = 160
_FIRST_IMG_SRC_RE = re.compile(
    r"<img\b[^>]*?\bsrc=[\"']([^\"']+)[\"']", re.IGNORECASE
)
# 标题→订阅 URL 映射缓存窗口（显示级数据，短期陈旧无害）。
_FEED_MAP_TTL_SECONDS = 120.0


def list_snippet_of(content_html: str | None) -> str | None:
    """列表摘要：html_to_text → 压缩空白 → 截断 160 字符（纯文本）。

    Fail-open：上游 HTML 畸形（html_to_text 抛 UpstreamError）或为空时
    返回 None —— 摘要绝不让列表页 500。
    """
    if not content_html:
        return None
    try:
        text = html_to_text(content_html[:8192])
    except AdapterError:
        return None
    collapsed = " ".join(text.split())
    if not collapsed:
        return None
    if len(collapsed) <= _LIST_SNIPPET_CHARS:
        return collapsed
    return collapsed[:_LIST_SNIPPET_CHARS].rstrip() + "…"


def cover_url_of(content_html: str | None) -> str | None:
    """封面图：正文首个 http(s) <img src>（仅元数据，非正文投影）。

    非安全协议（data:/javascript:/相对路径）一律不返回；找不到为 None。
    """
    if not content_html:
        return None
    for match in _FIRST_IMG_SRC_RE.finditer(content_html):
        src = match.group(1)
        if src.startswith(("http://", "https://")):
            return src
    return None


class AdapterError(Exception):
    """Base class for all errors raised by the FreshRSSAdapter."""


class ConfigError(AdapterError):
    """FreshRSS settings are missing or invalid."""


class AuthenticationError(AdapterError):
    """FreshRSS rejected our credentials (ClientLogin returned 401)."""


class UpstreamConnectionError(AdapterError):
    """FreshRSS is unreachable (connection failure or timeout)."""


class UpstreamError(AdapterError):
    """FreshRSS returned an unexpected status or unparseable body."""


# httpx.TransportError 是所有超时/网络/协议传输错误的共同基类
# （ConnectError/ReadError/WriteError/CloseError、ConnectTimeout/ReadTimeout/
# WriteTimeout/PoolTimeout、ProtocolError 等）。AUDIT：此前只列了三个具体
# 子类，遗漏 PoolTimeout/ReadError/WriteTimeout 等会逃逸成裸 500；改为
# 捕获超类，全部稳定映射为 UpstreamConnectionError。
_NETWORK_ERRORS = (httpx.TransportError,)

# reading-list semantics (FreshRSS 1.29.1 source, confirmed by live probe):
# all entries except hidden ones; STATE_ALL when no it/xt filter (read +
# unread); n = max items; r defaults to "d" (newest first). View filters are
# passed upstream as the `it` parameter so FreshRSS does the filtering.
_ENTRY_LIST_LIMIT = 20

# Search-projection harvest page size (0022): larger than the entry list
# pages because the sync walks the whole reading list in bounded chunks.
_DOCUMENT_HARVEST_LIMIT = 50

# FreshRSS state markers (1.29.1 source verified; probe confirmed).
_READ_MARKER = "user/-/state/com.google/read"
_STARRED_MARKER = "user/-/state/com.google/starred"
_UNREAD_FILTER = "user/-/state/com.google/unread"
_STARRED_FILTER = "user/-/state/com.google/starred"

# FreshRSS greader category stream prefix and the default category's DB
# name (FreshRSS_CategoryDAO::DEFAULT_CATEGORY_NAME). Single definition
# shared with the control adapter (freshrss_control) and the OPML
# preview/import; the default-category DB name is a fixed upstream
# constant, not a UI-localized string.
CATEGORY_PREFIX = "user/-/label/"
RESERVED_CATEGORY_LABEL = "Uncategorized"

# view → upstream `it` filter (all = no filter).
_VIEW_FILTERS = {"unread": _UNREAD_FILTER, "starred": _STARRED_FILTER}


def iter_stream_objects(
    payload: dict, source: str, key: str, *, default: list | None = None
):
    """Yield dict items of a greader list response, mapping shape
    anomalies to a stable UpstreamError.

    ``default=None`` keeps strict behavior (a missing key is a protocol
    anomaly, e.g. subscription/list); pass ``default=[]`` where the
    upstream tolerates an absent list (stream/items).
    """
    items = payload.get(key) if default is None else payload.get(key, default)
    if not isinstance(items, list):
        raise UpstreamError(f"FreshRSS {source} '{key}' is not a list.")
    for item in items:
        if not isinstance(item, dict):
            raise UpstreamError(f"FreshRSS {source} item is not an object.")
        yield item


def category_of_first(item: dict) -> tuple[str | None, str | None]:
    """categories[0] = FreshRSS 单分类（greader 模型）→ 稳定 (id, label)。

    FIX-234 明确缺省映射（id 是稳定 key，``user/-/label/<名>``）：

    - id 在、label 缺/空白 → label 回退为 id 的 label 段（与
      tag/list 构造 label 的规则一致）——订阅关系往返保留；
    - label 在、id 缺/形状异常 → id 按 label 段规则合成——同一条
      稳定 key，绝不产生「没有 id 的分类」；
    - label 段为空（``user/-/label/``）→ 不是可用分类 → (None, None)，
      绝不让客户端把空名/缺失值渲染成「undefined」分类。

    形状异常（categories 非 list / 元素非 dict / 两字段都不可用）降级为
    无分类。Shared by the entry adapter's subscription parsing and the
    control adapter's subscription listing — same upstream shape, same
    lenient degradation to "no category".
    """
    categories = item.get("categories")
    if not isinstance(categories, list) or not categories:
        return None, None
    first = categories[0]
    if not isinstance(first, dict):
        return None, None
    raw_id = first.get("id")
    raw_label = first.get("label")
    category_id = raw_id if isinstance(raw_id, str) and raw_id.strip() else None
    category_label = (
        raw_label if isinstance(raw_label, str) and raw_label.strip() else None
    )
    if category_id is not None:
        label_part = category_id.removeprefix(CATEGORY_PREFIX)
        if not label_part.strip():
            return None, None  # 空 label 段：不是可用分类
        if category_label is None:
            category_label = label_part
        return category_id, category_label
    if category_label is not None:
        return f"{CATEGORY_PREFIX}{category_label}", category_label
    return None, None

# Block-level tags that produce a line break in contentText.
_BLOCK_TAGS = frozenset(
    ["p", "div", "br", "li", "ul", "ol", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote", "pre", "tr", "table", "section", "article", "aside", "header", "footer", "nav", "figure", "hr", "dl", "dt", "dd", "form", "fieldset"]
)


class _TextExtractor(HTMLParser):
    """Deterministic HTML-to-text extraction (text-only normalization).

    This is NOT an HTML sanitizer: the goal is that no markup and no
    script/style content survives into the plain-text output.
    """

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self._parts: list[str] = []
        self._skipping_depth = 0  # inside <script>/<style>

    def handle_starttag(self, tag: str, attrs) -> None:  # noqa: ARG002
        if self._skipping_depth:
            return
        if tag in ("script", "style"):
            self._skipping_depth = 1
        elif tag in _BLOCK_TAGS:
            self._parts.append("\n")

    def handle_endtag(self, tag: str) -> None:
        if self._skipping_depth:
            if tag in ("script", "style"):
                self._skipping_depth = 0
            return
        if tag in _BLOCK_TAGS:
            self._parts.append("\n")

    def handle_startendtag(self, tag: str, attrs) -> None:  # noqa: ARG002
        if not self._skipping_depth and tag in _BLOCK_TAGS:
            self._parts.append("\n")

    def handle_data(self, data: str) -> None:
        if not self._skipping_depth:
            self._parts.append(data)

    def text(self) -> str:
        return "".join(self._parts).strip()


def html_to_text(html: str) -> str:
    """Convert untrusted entry HTML into plain text (tags/entities/blocks).

    Standard library only: tags removed, entities decoded, block tags
    become line breaks, script/style content dropped entirely.
    """
    extractor = _TextExtractor()
    try:
        extractor.feed(html)
        extractor.close()
    except Exception as exc:  # malformed HTML must not 500 the whole page
        raise UpstreamError("Entry content could not be converted to text.") from exc
    return extractor.text()


class EntryNotFound(AdapterError):
    """The entry id is well-formed but FreshRSS has no such entry."""


class Feed:
    """Minimal LumiRSS feed model.

    0011: FreshRSS 的 greader subscription/list 为每个 feed 附带一个
    category（{id: "user/-/label/<名>", label}）—— 单分类模型，多分类
    不存在（报告已说明该上游限制）。id 即分类的稳定 key（含未本地化
    的真实名），label 是展示名（可能被 FreshRSS 本地化，如默认分类
    "Uncategorized" → "未分类"）。
    """

    def __init__(
        self,
        title: str,
        feed_url: str,
        category_id: str | None = None,
        category_label: str | None = None,
    ) -> None:
        self.title = title
        self.feed_url = feed_url
        self.category_id = category_id
        self.category_label = category_label

    def __eq__(self, other: object) -> bool:
        return (
            isinstance(other, Feed)
            and self.title == other.title
            and self.feed_url == other.feed_url
            and self.category_id == other.category_id
            and self.category_label == other.category_label
        )

    def __repr__(self) -> str:  # pragma: no cover - debugging aid only
        return (
            f"Feed(title={self.title!r}, feed_url={self.feed_url!r}, "
            f"category_id={self.category_id!r}, category_label={self.category_label!r})"
        )


class FreshRSSSession:
    """Shared credential / token / transport state for FreshRSS adapters.

    Owns the HTTP client reference, the ClientLogin auth token and the write
    action token (all in process memory only). The read path
    (FreshRSSAdapter) and the control plane (FreshRSSControlAdapter, 0013)
    must share ONE session instance so login / action-token state is never
    duplicated or desynchronized between adapters.
    """

    def __init__(self, client: httpx.AsyncClient, settings: FreshRSSSettings) -> None:
        self._client = client
        self._base_url = settings.FRESHRSS_BASE_URL.rstrip("/")
        self._username = settings.FRESHRSS_USERNAME
        self._api_password = settings.FRESHRSS_API_PASSWORD
        self._auth_token: str | None = None
        self._action_token: str | None = None
        self._login_lock = asyncio.Lock()

    async def _authorized_get_json(self, path: str, params: dict[str, str]) -> dict:
        """GET <path> with the auth header; full error mapping; JSON dict."""
        try:
            response = await self._client.get(
                f"{self._base_url}/api/greader.php/{path}",
                params=params,
                headers={"Authorization": f"GoogleLogin auth={await self._get_auth_token()}"},
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        if response.status_code != 200:
            raise UpstreamError(f"FreshRSS {path} returned HTTP {response.status_code}.")
        try:
            payload = response.json()
        except ValueError as exc:
            raise UpstreamError(f"FreshRSS {path} returned invalid JSON.") from exc
        if not isinstance(payload, dict):
            raise UpstreamError(f"FreshRSS {path} JSON has unexpected shape.")
        return payload

    async def _authorized_get_raw(self, path: str) -> httpx.Response:
        """GET <path> with the auth header; returns the RAW response.

        Like _authorized_get_json but without the JSON contract — for
        endpoints whose body is not JSON (0013 Gate 4: the OPML export).
        Only network errors and 401 are mapped here; the caller interprets
        the status and body.
        """
        try:
            response = await self._client.get(
                f"{self._base_url}/api/greader.php/{path}",
                headers={"Authorization": f"GoogleLogin auth={await self._get_auth_token()}"},
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        return response

    async def _authorized_post_form(
        self, path: str, fields: list[tuple[str, str]]
    ) -> httpx.Response:
        """POST <path> as urlencoded form fields with the auth header.

        Returns the RAW response: mutation endpoints disagree on success
        (subscription/edit ignores the action token entirely; rename-tag
        validates it and answers 401 + Google-Bad-Token on garbage), so the
        caller interprets status/body. Only network and 401 are mapped here.
        Repeated form fields need manual urlencoding: httpx 0.28 treats a
        list-of-tuples `data` as a sync stream (RuntimeError).
        """
        try:
            response = await self._client.post(
                f"{self._base_url}/api/greader.php/{path}",
                content=urllib.parse.urlencode(fields),
                headers={
                    "Authorization": f"GoogleLogin auth={await self._get_auth_token()}",
                    "Content-Type": "application/x-www-form-urlencoded",
                },
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        return response

    async def _get_auth_token(self) -> str:
        if self._auth_token is not None:
            return self._auth_token
        async with self._login_lock:
            if self._auth_token is not None:
                return self._auth_token
            try:
                response = await self._client.post(
                    f"{self._base_url}/api/greader.php/accounts/ClientLogin",
                    data={
                        "Email": self._username,
                        "Passwd": self._api_password.get_secret_value(),
                    },
                )
            except _NETWORK_ERRORS as exc:
                raise UpstreamConnectionError(
                    "Could not reach FreshRSS. Is the FreshRSS container running?"
                ) from exc
            if response.status_code == 401:
                raise AuthenticationError(
                    "FreshRSS rejected the credentials. Check FRESHRSS_API_PASSWORD."
                )
            if response.status_code != 200:
                raise UpstreamError(
                    f"FreshRSS ClientLogin returned HTTP {response.status_code}."
                )
            token = self._extract_auth_token(response.text)
            if token is None:
                raise UpstreamError("FreshRSS ClientLogin response missing Auth token.")
            self._auth_token = token
            self._action_token = None
            return token

    async def _get_action_token(self, auth_token: str) -> str:
        """Fetch and cache the write action token (GET /token, memory only)."""
        if self._action_token is not None:
            return self._action_token
        try:
            response = await self._get_action_token_request(auth_token)
        except AuthenticationError:
            # Stale auth token: clear both tokens, re-login once, retry once.
            self._clear_tokens()
            auth_token = await self._get_auth_token()
            response = await self._get_action_token_request(auth_token)
        self._action_token = self._validate_action_token(response)
        return self._action_token

    async def _get_action_token_request(self, auth_token: str) -> httpx.Response:
        try:
            return await self._client.get(
                f"{self._base_url}/api/greader.php/reader/api/0/token",
                headers={"Authorization": f"GoogleLogin auth={auth_token}"},
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc

    @staticmethod
    def _validate_action_token(response: httpx.Response) -> str:
        """Reject values that FreshRSS only accepts as legacy compatibility."""
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        if response.status_code != 200:
            raise UpstreamError(
                f"FreshRSS token endpoint returned HTTP {response.status_code}."
            )
        token = response.text.strip()
        if not token or token == "x":
            raise UpstreamError("FreshRSS returned an unusable action token.")
        return token

    def _clear_tokens(self) -> None:
        """Invalidate both tokens together (they share credential lifetime)."""
        self._auth_token = None
        self._action_token = None

    @staticmethod
    def _extract_auth_token(body: str) -> str | None:
        for line in body.splitlines():
            if line.startswith("Auth="):
                return line[len("Auth="):].strip()
        return None


class FreshRSSAdapter(FreshRSSSession):
    """Read-path adapter (feeds / entries / entry state)."""

    def __init__(self, client: httpx.AsyncClient, settings: FreshRSSSettings) -> None:
        super().__init__(client, settings)
        self._feed_title_to_url: dict[str, str] | None = None
        self._feed_map_at: float = 0.0
        self._feed_map_lock = asyncio.Lock()

    async def _feed_url_map(self) -> dict[str, str]:
        now = time.monotonic()
        if self._feed_title_to_url is not None and now - self._feed_map_at <= _FEED_MAP_TTL_SECONDS:
            return self._feed_title_to_url
        async with self._feed_map_lock:
            now = time.monotonic()
            if self._feed_title_to_url is not None and now - self._feed_map_at <= _FEED_MAP_TTL_SECONDS:
                return self._feed_title_to_url
            try:
                feeds = await self.list_feeds()
                self._feed_title_to_url = {
                    feed.title: feed.feed_url for feed in feeds if feed.title
                }
                self._feed_map_at = now
            except AdapterError:
                return self._feed_title_to_url or {}
            return self._feed_title_to_url

    async def list_feeds(self) -> list[Feed]:
        """Return the LumiRSS feed list, logging in first if needed."""
        token = await self._get_auth_token()
        try:
            response = await self._request_subscription_list(token)
        except AuthenticationError:
            # Token invalidated (e.g. API password changed): re-login once
            # and retry once. No retry framework, no loop.
            self._clear_tokens()
            token = await self._get_auth_token()
            response = await self._request_subscription_list(token)
        return self._parse_subscriptions(response)

    async def list_entries(
        self,
        *,
        view: EntryView = "all",
        feed_url: str | None = None,
        category_id: str | None = None,
        source_type: str | None = None,
        continuation: str | None = None,
    ) -> EntryPage:
        """Return one filtered page of entries, never their bodies.

        Filtering happens upstream: ``view`` becomes FreshRSS's ``it``
        parameter and ``feed_url``/``category_id`` select the feed's own
        stream / the category's label stream, so the returned page is
        already filtered (no post-filtering here). The upstream
        continuation is returned as-is; public cursor semantics belong to
        the route layer.

        0011 scope 扩展（feed_url 与 category_id 互斥，由路由层校验）：
        - ``source_type``：当前唯一合法值 "rss"（全部条目都是 RSS），
          契约上独立于“全部”——未来新增 Email 等来源后此参数才有
          实际过滤行为，现仅校验不额外请求。
        - ``category_id``：greader label stream（user/-/label/<名>）。
          注意 FreshRSS 上游怪癖：默认分类的 label 是本地化名（如
          "未分类"），但 stream 按数据库真名匹配——空结果时回退
          "Uncategorized" 再试一次（仅首页；见 _request_category_stream）。
        """
        token = await self._get_auth_token()
        # P2 enrich：先取（TTL 缓存的）标题→URL 映射再拉 stream ——
        # 顺序保证「最后一个请求是 stream/contents」的既有语义不变，
        # 映射缺失时 fail-open 为空表，不阻塞列表。
        feed_url_map = await self._feed_url_map()
        try:
            payload = await self._request_stream(
                token, view, feed_url, category_id, continuation
            )
        except AuthenticationError:
            self._clear_tokens()
            token = await self._get_auth_token()
            payload = await self._request_stream(
                token, view, feed_url, category_id, continuation
            )
        items: list[EntryListItem] = []
        for item in self._iter_items(payload, "stream/contents"):
            base = self._common_fields(item)
            if base is None:  # no id → cannot be referenced, skip the item
                continue
            content_html = base["content_html"]
            items.append(
                EntryListItem(
                    entryRef=encode_entry_ref(base["item_id"]),
                    title=base["title"],
                    feedTitle=base["feed_title"],
                    author=base["author"],
                    url=base["url"],
                    publishedAt=base["published_at"],
                    read=base["read"],
                    starred=base["starred"],
                    feedUrl=feed_url_map.get(base["feed_title"]),
                    snippet=list_snippet_of(content_html),
                    coverUrl=cover_url_of(content_html),
                )
            )
        return EntryPage(
            items=items,
            upstreamContinuation=self._continuation_of(payload),
        )

    async def list_entry_documents(
        self,
        *,
        continuation: str | None = None,
        limit: int = _DOCUMENT_HARVEST_LIMIT,
    ) -> EntryDocumentPage:
        """Paged harvest of entries WITH plain-text bodies.

        Exists solely to build the derived search projection
        (search_index.py) — FreshRSS stays the RSS-domain source of
        truth, and this read path serves no other feature. Same reading
        list stream as ``list_entries(view="all")`` (newest first), but
        each document carries the html_to_text rendering of the upstream
        content so the projection can be rebuilt without per-entry
        items/contents calls.
        """
        token = await self._get_auth_token()
        try:
            payload = await self._request_stream(
                token, "all", None, None, continuation, limit=limit
            )
        except AuthenticationError:
            self._clear_tokens()
            token = await self._get_auth_token()
            payload = await self._request_stream(
                token, "all", None, None, continuation, limit=limit
            )
        documents: list[EntryDocument] = []
        for item in self._iter_items(payload, "stream/contents"):
            base = self._common_fields(item)
            if base is None:
                continue
            origin = item.get("origin")
            stream_id = (
                origin.get("streamId")
                if isinstance(origin, dict) and isinstance(origin.get("streamId"), str)
                else ""
            )
            feed_url = stream_id.removeprefix("feed/")
            documents.append(
                EntryDocument(
                    item_id=base["item_id"],
                    entryRef=encode_entry_ref(base["item_id"]),
                    feedUrl=feed_url,
                    feedTitle=base["feed_title"],
                    title=base["title"],
                    author=base["author"],
                    url=base["url"],
                    publishedAt=base["published_at"] or "",
                    read=base["read"],
                    starred=base["starred"],
                    contentText=html_to_text(base["content_html"]),
                    # N031/N032/N040：原始 HTML（差异摘要/变体边界）与
                    # FreshRSS 首次收录时刻——仅投影写入路径内部使用。
                    contentHtml=base["content_html"],
                    crawledAt=base["crawled_at"] or "",
                )
            )
        return EntryDocumentPage(
            documents=documents,
            upstreamContinuation=self._continuation_of(payload),
        )

    async def get_entry(self, item_id: str) -> EntryDetail:
        """Return one entry with its body (read-only).

        contentText is the HTML-to-text rendering; contentHtml carries the
        raw upstream HTML (untrusted — see models.EntryDetail). Missing or
        empty upstream HTML is normalized to None. FreshRSS answers a
        missing item with HTTP 200 + empty items (not 404), and this method
        always sends exactly one ``i``.
        """
        token = await self._get_auth_token()
        try:
            payload = await self._request_item_contents(token, item_id)
        except AuthenticationError:
            self._clear_tokens()
            token = await self._get_auth_token()
            payload = await self._request_item_contents(token, item_id)
        items = list(self._iter_items(payload, "items/contents"))
        if not items:
            raise EntryNotFound("FreshRSS has no entry with this id.")
        if len(items) > 1:  # defensive: we asked for exactly one
            raise UpstreamError(
                "FreshRSS items/contents returned more than one item."
            )
        base = self._common_fields(items[0])
        if base is None:
            raise UpstreamError("FreshRSS items/contents item is missing its id.")
        feed_url_map = await self._feed_url_map()
        return EntryDetail(
            entryRef=encode_entry_ref(base["item_id"]),
            title=base["title"],
            feedTitle=base["feed_title"],
            author=base["author"],
            url=base["url"],
            publishedAt=base["published_at"],
            crawledAt=base["crawled_at"],
            read=base["read"],
            starred=base["starred"],
            contentText=html_to_text(base["content_html"]),
            contentHtml=base["content_html"] or None,
            feedUrl=feed_url_map.get(base["feed_title"]),
            enclosure=base["enclosure"],
        )

    async def set_entry_state(
        self,
        item_id: str,
        *,
        read: bool | None = None,
        starred: bool | None = None,
    ) -> None:
        await self.set_entries_state([item_id], read=read, starred=starred)

    async def set_entries_state(
        self,
        item_ids: list[str],
        *,
        read: bool | None = None,
        starred: bool | None = None,
    ) -> None:
        """Set (never toggle) read/starred state for one or more entries in a single batch call."""
        if read is None and starred is None:
            raise ValueError("At least one of read/starred must be provided.")
        if not item_ids:
            return
        auth_token = await self._get_auth_token()
        try:
            action_token = await self._get_action_token(auth_token)
            await self._request_edit_tag(
                auth_token, action_token, item_ids, read=read, starred=starred
            )
        except AuthenticationError:
            self._clear_tokens()
            auth_token = await self._get_auth_token()
            action_token = await self._get_action_token(auth_token)
            await self._request_edit_tag(
                auth_token, action_token, item_ids, read=read, starred=starred
            )

    async def _request_edit_tag(
        self,
        auth_token: str,
        action_token: str,
        item_ids: list[str] | str,
        *,
        read: bool | None,
        starred: bool | None,
    ) -> httpx.Response:
        ids = [item_ids] if isinstance(item_ids, str) else item_ids
        fields: list[tuple[str, str]] = [
            ("T", action_token),
            *(("i", item_id) for item_id in ids),
        ]
        if read is not None:
            fields.append(("a" if read else "r", _READ_MARKER))
        if starred is not None:
            fields.append(("a" if starred else "r", _STARRED_MARKER))
        try:
            response = await self._client.post(
                f"{self._base_url}/api/greader.php/reader/api/0/edit-tag",
                content=urllib.parse.urlencode(fields),
                headers={
                    "Authorization": f"GoogleLogin auth={auth_token}",
                    "Content-Type": "application/x-www-form-urlencoded",
                },
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        if response.status_code != 200:
            raise UpstreamError(
                f"FreshRSS edit-tag returned HTTP {response.status_code}."
            )
        if response.text.strip() != "OK":
            raise UpstreamError("FreshRSS edit-tag returned an unexpected body.")
        return response

    async def _request_subscription_list(self, token: str) -> dict:
        try:
            response = await self._client.get(
                f"{self._base_url}/api/greader.php/reader/api/0/subscription/list",
                params={"output": "json"},
                headers={"Authorization": f"GoogleLogin auth={token}"},
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        if response.status_code != 200:
            raise UpstreamError(
                f"FreshRSS subscription/list returned HTTP {response.status_code}."
            )
        try:
            payload = response.json()
        except ValueError as exc:
            raise UpstreamError("FreshRSS subscription/list returned invalid JSON.") from exc
        if not isinstance(payload, dict) or "subscriptions" not in payload:
            raise UpstreamError("FreshRSS subscription/list JSON has unexpected shape.")
        return payload

    async def _request_stream(
        self,
        token: str,
        view: EntryView,
        feed_url: str | None,
        category_id: str | None,
        continuation: str | None,
        limit: int = _ENTRY_LIST_LIMIT,
    ) -> dict:
        """GET stream/contents (read-only, bounded n=20, filtered upstream).

        0011: category_id 走 greader label stream（s=user/-/label/<名>，
        与 BazQux 兼容形式，已对 FreshRSS 1.29.1 实测）。默认分类的
        本地化名怪癖由 _request_category_stream 处理。
        """
        if feed_url is not None:
            # The feed URL is percent-encoded into the stream path (verified
            # against 1.29.1: the server regex allows '%' and urldecodes).
            stream_path = f"feed/{urllib.parse.quote(feed_url, safe='')}"
        elif category_id is not None:
            return await self._request_category_stream(
                token, view, category_id, continuation
            )
        else:
            stream_path = "reading-list"
        params: dict[str, str] = {"output": "json", "n": str(limit)}
        it_filter = _VIEW_FILTERS.get(view)
        if it_filter is not None:
            params["it"] = it_filter
        if continuation is not None:
            params["c"] = continuation
        return await self._stream_get(token, stream_path, params)

    async def _request_category_stream(
        self,
        token: str,
        view: EntryView,
        category_id: str,
        continuation: str | None,
    ) -> dict:
        """greader label stream（分类过滤，0011）。

        FreshRSS 1.29.1 实测怪癖：subscription/list 返回的默认分类
        label 是 UI 本地化名（如 "未分类"），但 stream 按 DB 真名
        （DEFAULT_CATEGORY_NAME="Uncategorized"）匹配——本地化名查询
        会返回空。首页（无 continuation）结果为空时回退真名重试一次；
        后续页沿用同一解析链（若首页命中了原 label，后续页原样查询
        不会为空，不会触发 fallback）。已知边界：同名自建空分类可能
        误回退到默认分类内容（FreshRSS UNIQUE(name) 下同名真分类无法
        与默认分类共存，风险极低）。
        """
        label = category_id.removeprefix(CATEGORY_PREFIX)
        stream_path = f"{CATEGORY_PREFIX}{urllib.parse.quote(label, safe='')}"
        params: dict[str, str] = {"output": "json", "n": str(_ENTRY_LIST_LIMIT)}
        it_filter = _VIEW_FILTERS.get(view)
        if it_filter is not None:
            params["it"] = it_filter
        if continuation is not None:
            params["c"] = continuation
        payload = await self._stream_get(token, stream_path, params)
        if (
            continuation is None
            and not payload.get("items")
            and label != RESERVED_CATEGORY_LABEL
        ):
            fallback_path = CATEGORY_PREFIX + RESERVED_CATEGORY_LABEL
            retry = await self._stream_get(token, fallback_path, params)
            if retry.get("items"):
                return retry
        return payload

    async def _stream_get(
        self, token: str, stream_path: str, params: dict[str, str]
    ) -> dict:
        """GET /stream/contents/<path> with shared error handling."""
        try:
            response = await self._client.get(
                f"{self._base_url}/api/greader.php/reader/api/0/stream/contents/{stream_path}",
                params=params,
                headers={"Authorization": f"GoogleLogin auth={token}"},
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        if response.status_code != 200:
            raise UpstreamError(
                f"FreshRSS stream/contents returned HTTP {response.status_code}."
            )
        try:
            payload = response.json()
        except ValueError as exc:
            raise UpstreamError("FreshRSS stream/contents returned invalid JSON.") from exc
        if not isinstance(payload, dict):
            raise UpstreamError("FreshRSS stream/contents JSON has unexpected shape.")
        return payload

    async def _request_item_contents(self, token: str, item_id: str) -> dict:
        """POST stream/items/contents with exactly one ``i`` (read-only)."""
        try:
            response = await self._client.post(
                f"{self._base_url}/api/greader.php/reader/api/0/stream/items/contents",
                data={"i": item_id},
                headers={"Authorization": f"GoogleLogin auth={token}"},
            )
        except _NETWORK_ERRORS as exc:
            raise UpstreamConnectionError(
                "Could not reach FreshRSS. Is the FreshRSS container running?"
            ) from exc
        if response.status_code == 401:
            raise AuthenticationError("FreshRSS session token rejected.")
        if response.status_code != 200:
            raise UpstreamError(
                f"FreshRSS items/contents returned HTTP {response.status_code}."
            )
        try:
            payload = response.json()
        except ValueError as exc:
            raise UpstreamError("FreshRSS items/contents returned invalid JSON.") from exc
        if not isinstance(payload, dict):
            raise UpstreamError("FreshRSS items/contents JSON has unexpected shape.")
        return payload

    @staticmethod
    def _continuation_of(payload: dict) -> str | None:
        continuation = payload.get("continuation")
        if isinstance(continuation, str) and continuation:
            # Lumi 的 opaque cursor 只能封装数字串 continuation（encode_cursor
            # 的不变量）。FreshRSS 若返回非数字 continuation 属上游协议异常：
            # 映射为稳定的 UpstreamError（502），而不是让 encode_cursor 抛
            # 未处理的 ValueError 变成裸 500。
            if not continuation.isdigit():
                raise UpstreamError("FreshRSS returned a malformed continuation token.")
            return continuation
        return None

    @staticmethod
    def _iter_items(payload: dict, source: str):
        return iter_stream_objects(payload, source, "items", default=[])

    @staticmethod
    def _common_fields(item: dict) -> dict | None:
        """Normalize the fields shared by list and detail items.

        Returns None when the item has no usable id (it cannot be
        referenced at all); every other missing field is tolerated.

        FIX-232：条目 ID 全链路是无损字符串。上游把短形 ID 发成 JSON
        number（int）时，Python 整数解析天然精确（无 JavaScript number
        的 2^53 精度损失），转成十进制字符串保真；JSON float（JS double
        形状，精度已损）绝不转换成数字串——那会臆造一个可能指向错误
        条目的 ID，按形状异常跳过。
        """
        item_id = FreshRSSAdapter._entry_id_of(item)
        if item_id is None:
            return None
        title = item.get("title")
        title = title if isinstance(title, str) else ""
        origin = item.get("origin")
        feed_title = (
            origin.get("title")
            if isinstance(origin, dict) and isinstance(origin.get("title"), str)
            else ""
        )
        author = item.get("author")
        author = author if isinstance(author, str) and author else None
        alternate = item.get("alternate")
        url = None
        if isinstance(alternate, list) and alternate:
            first = alternate[0]
            if isinstance(first, dict) and isinstance(first.get("href"), str):
                # FIX-233：相对 href 按 feed 来源基址解析（xml:base 语义），
                # 绝不把相对路径透传给客户端（否则点击落到 LumiRSS 自身）。
                url = FreshRSSAdapter._resolved_link_of(first["href"], item)
        published = item.get("published")
        published_at = None
        if isinstance(published, int) and not isinstance(published, bool) and published >= 0:
            published_at = (
                datetime.fromtimestamp(published, tz=UTC)
                .strftime("%Y-%m-%dT%H:%M:%SZ")
            )
        # F30 溯源：crawlTimestampMsec = FreshRSS 首次收录时刻（毫秒）。
        # 与 published（发布时间）严格区分；缺失保持 None（前端显示未知）。
        crawl_msec = item.get("crawlTimestampMsec")
        crawled_at = None
        if isinstance(crawl_msec, str) and crawl_msec.isdigit():
            crawled_at = (
                datetime.fromtimestamp(int(crawl_msec) / 1000, tz=UTC)
                .strftime("%Y-%m-%dT%H:%M:%SZ")
            )
        elif isinstance(crawl_msec, int) and not isinstance(crawl_msec, bool) and crawl_msec >= 0:
            crawled_at = datetime.fromtimestamp(crawl_msec / 1000, tz=UTC).strftime(
                "%Y-%m-%dT%H:%M:%SZ"
            )
        categories = item.get("categories")
        categories = categories if isinstance(categories, list) else []
        # F011：enclosure 原样透传（仅取 str href + 可选 str type；
        # 形状异常的元素丢弃，绝不构造 URL）。
        raw_enclosures = item.get("enclosure")
        enclosure = []
        if isinstance(raw_enclosures, list):
            for element in raw_enclosures:
                if not isinstance(element, dict):
                    continue
                href = element.get("href")
                if not isinstance(href, str) or not href:
                    continue
                kind = element.get("type")
                enclosure.append(
                    {"href": href, "type": kind if isinstance(kind, str) else None}
                )
        return {
            "item_id": item_id,
            "title": title,
            "feed_title": feed_title,
            "author": author,
            "url": url,
            "published_at": published_at,
            "crawled_at": crawled_at,
            "read": _READ_MARKER in categories,
            "starred": _STARRED_MARKER in categories,
            "content_html": FreshRSSAdapter._content_html_of(item),
            "enclosure": enclosure,
        }

    @staticmethod
    def _entry_id_of(item: dict) -> str | None:
        """The upstream entry id as an exact, lossless string (FIX-232).

        - str: kept verbatim (long-form ``tag:google.com,…item/<16-hex>``
          and decimal short form both pass through untouched);
        - int (JSON number): Python parses big integers exactly, so the
          decimal rendering is lossless — no 2^53 float semantics anywhere;
        - float / bool / anything else: the id shape is unusable. A float
          may already have lost digits (JavaScript-number serialization);
          converting it to a string would fabricate an id that can address
          the WRONG entry, so the item is skipped instead.
        """
        raw = item.get("id")
        if isinstance(raw, bool):
            return None
        if isinstance(raw, str):
            return raw or None
        if isinstance(raw, int):
            return str(raw)
        return None

    @staticmethod
    def _resolved_link_of(href: str, item: dict) -> str | None:
        """One entry link, resolved to an absolute URL (FIX-233).

        Absolute hrefs (https/http/mailto/…) pass through untouched. A
        relative href is resolved against the feed-origin base:
        ``origin.htmlUrl`` first, then the ``origin.streamId`` feed URL —
        both only when absolute http(s). Without a usable base the link
        degrades to None: emitting a Lumi-relative path would make the
        click land on LumiRSS itself instead of the source.
        """
        if urllib.parse.urlsplit(href.strip()).scheme:
            return href
        base = FreshRSSAdapter._entry_base_url_of(item)
        if base is None:
            return None
        return urllib.parse.urljoin(base, href.strip())

    @staticmethod
    def _entry_base_url_of(item: dict) -> str | None:
        """The entry's feed-origin base URL (absolute http(s)) or None."""
        origin = item.get("origin")
        if not isinstance(origin, dict):
            return None
        html_url = origin.get("htmlUrl")
        if isinstance(html_url, str) and FreshRSSAdapter._is_absolute_http_url(
            html_url
        ):
            return html_url
        stream_id = origin.get("streamId")
        if isinstance(stream_id, str):
            feed_url = stream_id.removeprefix("feed/")
            if FreshRSSAdapter._is_absolute_http_url(feed_url):
                return feed_url
        return None

    @staticmethod
    def _is_absolute_http_url(url: str) -> bool:
        parts = urllib.parse.urlsplit(url)
        return parts.scheme in ("http", "https") and bool(parts.netloc)

    @staticmethod
    def _content_html_of(item: dict) -> str:
        summary = item.get("summary")
        if isinstance(summary, dict) and isinstance(summary.get("content"), str):
            return summary["content"]
        return ""

    @staticmethod
    def _parse_subscriptions(payload: dict) -> list[Feed]:
        feeds: list[Feed] = []
        for item in payload.get("subscriptions", []):
            title = item.get("title")
            url = item.get("url")
            if not isinstance(title, str) or not isinstance(url, str):
                raise UpstreamError(
                    "FreshRSS subscription entry missing 'title' or 'url'."
                )
            # 0011: categories[0] = FreshRSS 单分类（greader 模型）。
            # 形状异常时降级为无分类（前端归入「未分组」），不阻断列表。
            category_id, category_label = category_of_first(item)
            feeds.append(
                Feed(
                    title=title,
                    feed_url=url,
                    category_id=category_id,
                    category_label=category_label,
                )
            )
        return feeds
