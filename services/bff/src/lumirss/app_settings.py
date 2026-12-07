"""Portable Lumi app & reader settings (SSOT for Web settings-meta codegen).

Design constraints:
- ``lumi.sqlite`` stores ONE JSON document (``app.settings``) containing only
  explicitly saved user overrides.
- Strictly validated via Pydantic (``extra="forbid"``, ``allow_inf_nan=False``,
  ``strict=True``). No secrets or RSS content may ever live here.
"""

import hashlib
import json
import re
from typing import Literal, NamedTuple

from pydantic import BaseModel, ConfigDict, field_validator

from lumirss.storage import Database
from lumirss.util import utc_now as _utc_now

SETTINGS_SCHEMA_VERSION = 1
STORAGE_KEY = "app.settings"


class AppSettingsConflict(Exception):
    """A PATCH carried a baseRevision that no longer matches the stored document."""


class InvalidAppSettings(Exception):
    """A settings value failed allow-list validation (message is browser-safe)."""


THEME_MODES = ("system", "light", "dark")
UI_FONT_STACKS = ("default", "sans", "serif", "mono")
UI_FONT_SIZES = (15, 16, 18, 20)
READER_BACKGROUNDS = ("follow", "sepia", "warm", "paper", "mint", "custom")
READER_IMAGE_MODES = ("all", "grayscale", "hidden")
READER_TEXT_INDENTS = ("off", "2em")
READER_CHINESE_CONVERSIONS = ("off", "s2t", "t2s", "tw", "hk")
READER_CODE_HIGHLIGHTS = ("auto", "off")
READER_CODE_THEMES = (
    "auto",
    "github-light",
    "github-dark",
    "vitesse-light",
    "vitesse-dark",
)
GLASS_EFFECTS = ("auto", "on", "off")
LIST_DENSITIES = ("compact", "standard", "comfortable")
LIST_TIME_FORMATS = ("relative", "absolute")
TIMELINE_ORDERS = ("newest", "oldest")

_NUMERIC_RANGES: dict[str, tuple[float, float, float]] = {
    "readerFontSize": (12.0, 28.0, 1.0),
    "readerLineHeight": (1.2, 2.4, 0.05),
    "readerParagraphSpacing": (0.0, 2.0, 0.05),
    "readerContentWidth": (560.0, 1080.0, 20.0),
    "readerPageMargin": (12.0, 64.0, 4.0),
}

_HEX_COLOR_RE = r"^#[0-9a-fA-F]{6}$"

_READER_FONT_FAMILY_VALUES: tuple[str, ...] = (
    "system",
    "sans",
    "serif",
    "mono",
    "source-han-sans",
    "source-han-serif",
    "lxgw-wenkai",
    "zhuque-fangsong",
    "zcool-xiaowei",
    "ma-shan-zheng",
    "source-sans-3",
    "source-serif-4",
)
ReaderFontFamilyValue = Literal[tuple(_READER_FONT_FAMILY_VALUES)]  # type: ignore[valid-type]

_INT_BOUNDS: dict[str, tuple[int, int]] = {
    "sidebarWidth": (200, 340),
    "timelineWidth": (320, 520),
}


class PortableSettings(BaseModel):
    """Complete portable settings document (schema version 1)."""

    model_config = ConfigDict(extra="forbid", allow_inf_nan=False, strict=True)

    schemaVersion: Literal[1] = 1

    # Appearance
    themeMode: Literal["system", "light", "dark"] = "system"
    accentColor: str = "#ff5c00"
    uiFontStack: Literal["default", "sans", "serif", "mono"] = "default"
    uiFontSize: Literal[15, 16, 18, 20] = 16
    reduceMotion: bool = False
    glassEffect: Literal["auto", "on", "off"] = "auto"

    # Reader typography & reading aids
    readerFontFamily: ReaderFontFamilyValue = "system"
    readerFontSize: float = 17.0
    readerLineHeight: float = 1.8
    readerParagraphSpacing: float = 0.85
    readerContentWidth: float = 720.0
    readerPageMargin: float = 32.0
    readerBackground: Literal["follow", "sepia", "warm", "paper", "mint", "custom"] = "follow"
    readerBackgroundCustom: str = "#eef7ee"
    readerJustify: bool = False
    readerImageMode: Literal["all", "grayscale", "hidden"] = "all"
    readerTextIndent: Literal["off", "2em"] = "off"
    readerChineseConversion: Literal["off", "s2t", "t2s", "tw", "hk"] = "off"
    readerShowReadingTime: bool = True
    readerShowReadingProgress: bool = True
    readerCodeHighlight: Literal["auto", "off"] = "auto"
    readerCodeTheme: Literal[
        "auto", "github-light", "github-dark", "vitesse-light", "vitesse-dark"
    ] = "auto"
    readerCodeWrap: bool = False
    readerAutoMarkRead: bool = False
    scrollMarkUnread: bool = False
    translationLinkedScroll: bool = True

    # Timeline & list display
    listDensity: Literal["compact", "standard", "comfortable"] = "standard"
    listShowSnippet: bool = True
    listShowCover: bool = True
    listTimeFormat: Literal["relative", "absolute"] = "relative"
    dimRead: bool = True
    groupByDate: bool = False
    unreadOnly: bool = False
    timelineOrder: Literal["newest", "oldest"] = "newest"
    readLaterSort: Literal["newest", "oldest"] = "newest"
    searchHighlightMatches: bool = True

    # 3-pane Folo shell layout
    sidebarWidth: int = 240
    sidebarCollapsed: bool = False
    timelineWidth: int = 380
    timelineCollapsed: bool = False

    @field_validator(*_INT_BOUNDS, mode="before")
    @classmethod
    def _bounded_int(cls, value: object, info) -> int:
        minimum, maximum = _INT_BOUNDS[info.field_name]
        if isinstance(value, bool):
            raise ValueError("must be an integer, not a boolean")
        if isinstance(value, float):
            if value != value or value in (float("inf"), float("-inf")):
                raise ValueError("must be finite")
            value = round(value)
        if not isinstance(value, int):
            raise ValueError("must be an integer")
        return min(maximum, max(minimum, value))

    @field_validator("accentColor", "readerBackgroundCustom")
    @classmethod
    def _hex_color(cls, value: str) -> str:
        if re.fullmatch(_HEX_COLOR_RE, value) is None:
            raise ValueError("must be a #RRGGBB hex color")
        return value.lower()

    @field_validator(
        "readerFontSize",
        "readerLineHeight",
        "readerParagraphSpacing",
        "readerContentWidth",
        "readerPageMargin",
    )
    @classmethod
    def _bounded_number(cls, value: float, info) -> float:
        minimum, maximum, step = _NUMERIC_RANGES[info.field_name]
        if value < minimum or value > maximum:
            raise ValueError(f"must be between {minimum:g} and {maximum:g}")
        steps = round((value - minimum) / step)
        normalized = minimum + steps * step
        normalized = min(maximum, max(minimum, normalized))
        return round(normalized, 3)


class PortableSettingsPatch(BaseModel):
    """PATCH /api/v1/settings body — every field optional, strict."""

    model_config = ConfigDict(extra="forbid", allow_inf_nan=False, strict=True)

    themeMode: Literal["system", "light", "dark"] | None = None
    accentColor: str | None = None
    uiFontStack: Literal["default", "sans", "serif", "mono"] | None = None
    uiFontSize: Literal[15, 16, 18, 20] | None = None
    reduceMotion: bool | None = None
    glassEffect: Literal["auto", "on", "off"] | None = None

    readerFontFamily: ReaderFontFamilyValue | None = None
    readerFontSize: float | None = None
    readerLineHeight: float | None = None
    readerParagraphSpacing: float | None = None
    readerContentWidth: float | None = None
    readerPageMargin: float | None = None
    readerBackground: Literal["follow", "sepia", "warm", "paper", "mint", "custom"] | None = None
    readerBackgroundCustom: str | None = None
    readerJustify: bool | None = None
    readerImageMode: Literal["all", "grayscale", "hidden"] | None = None
    readerTextIndent: Literal["off", "2em"] | None = None
    readerChineseConversion: Literal["off", "s2t", "t2s", "tw", "hk"] | None = None
    readerShowReadingTime: bool | None = None
    readerShowReadingProgress: bool | None = None
    readerCodeHighlight: Literal["auto", "off"] | None = None
    readerCodeTheme: Literal[
        "auto", "github-light", "github-dark", "vitesse-light", "vitesse-dark"
    ] | None = None
    readerCodeWrap: bool | None = None
    readerAutoMarkRead: bool | None = None
    scrollMarkUnread: bool | None = None
    translationLinkedScroll: bool | None = None

    listDensity: Literal["compact", "standard", "comfortable"] | None = None
    listShowSnippet: bool | None = None
    listShowCover: bool | None = None
    listTimeFormat: Literal["relative", "absolute"] | None = None
    dimRead: bool | None = None
    groupByDate: bool | None = None
    unreadOnly: bool | None = None
    timelineOrder: Literal["newest", "oldest"] | None = None
    readLaterSort: Literal["newest", "oldest"] | None = None
    searchHighlightMatches: bool | None = None

    sidebarWidth: int | None = None
    sidebarCollapsed: bool | None = None
    timelineWidth: int | None = None
    timelineCollapsed: bool | None = None

    @field_validator(*_INT_BOUNDS, mode="before")
    @classmethod
    def _bounded_int(cls, value: object, info) -> object:
        if value is None:
            return None
        return PortableSettings._bounded_int(value, info)

    @field_validator("accentColor", "readerBackgroundCustom")
    @classmethod
    def _hex_color(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return PortableSettings._hex_color(value)

    @field_validator(
        "readerFontSize",
        "readerLineHeight",
        "readerParagraphSpacing",
        "readerContentWidth",
        "readerPageMargin",
        mode="before",
    )
    @classmethod
    def _strict_number(cls, value: object) -> float | None:
        if value is None:
            return None
        if isinstance(value, bool):
            raise ValueError("must be a number, not a boolean")
        if isinstance(value, int):
            return float(value)
        if isinstance(value, float):
            return value
        raise ValueError("must be a number")


def defaults() -> PortableSettings:
    return PortableSettings()


class SavedSettings(NamedTuple):
    document: PortableSettings
    stored_keys: list[str]


_ALLOWED_STORAGE_KEYS = frozenset(PortableSettings.model_fields)


class AppSettingsStore:
    """Typed access to portable settings over ``lumi_settings``."""

    def __init__(self, db: Database) -> None:
        self._db = db

    async def load_raw(
        self,
    ) -> tuple[PortableSettings, bool, dict[str, object] | None]:
        await self._db.migrate()
        row = await self._db.fetch_one(
            "SELECT value FROM lumi_settings WHERE key = ?", (STORAGE_KEY,)
        )
        if row is None:
            return defaults(), False, None
        try:
            raw = json.loads(row["value"])
        except json.JSONDecodeError:
            return defaults(), True, {}
        if not isinstance(raw, dict):
            return defaults(), True, {}
        filtered = {k: v for k, v in raw.items() if k in _ALLOWED_STORAGE_KEYS}
        try:
            document = PortableSettings.model_validate(filtered)
        except ValueError:
            return defaults(), True, {}
        return document, True, filtered

    async def load(self) -> tuple[PortableSettings, bool]:
        document, stored, _ = await self.load_raw()
        return document, stored

    async def save(self, patch: PortableSettingsPatch) -> SavedSettings:
        current, _, raw = await self.load_raw()
        patch_values = patch.model_dump(exclude_unset=True)
        merged = PortableSettings.model_validate({**current.model_dump(), **patch_values})
        overrides: dict[str, object] = {**(raw if raw else {}), **patch_values}
        await self._db.execute(
            "INSERT INTO lumi_settings (key, value, updated_at) "
            "VALUES (?, ?, ?) "
            "ON CONFLICT(key) DO UPDATE SET value = excluded.value, "
            "updated_at = excluded.updated_at",
            (STORAGE_KEY, json.dumps(overrides), _utc_now()),
        )
        return SavedSettings(merged, sorted(overrides))

    async def reset(self) -> PortableSettings:
        await self._db.migrate()
        await self._db.execute(
            "DELETE FROM lumi_settings WHERE key = ?", (STORAGE_KEY,)
        )
        return defaults()

    async def document_revision(self) -> int:
        await self._db.migrate()
        row = await self._db.fetch_one(
            "SELECT value FROM lumi_settings WHERE key = ?", (STORAGE_KEY,)
        )
        if row is None:
            return 0
        return revision_from_value(row["value"])


def revision_from_value(value: object) -> int:
    if value is None:
        return 0
    digest = hashlib.sha256(str(value).encode("utf-8")).digest()
    return int.from_bytes(digest[:6], "big")
