"""Connection and storage settings for the LumiRSS BFF (with fast caching)."""

import os
import urllib.parse
from pathlib import Path
from typing import Literal

from pydantic import SecretStr, field_validator
from pydantic_settings import BaseSettings, SettingsConfigDict

_DEFAULT_LUMI_DATA_DIR = Path(__file__).resolve().parents[2] / "data"


class FreshRSSSettings(BaseSettings):
    """FreshRSS connection settings (validated lazily on first adapter build)."""

    model_config = SettingsConfigDict(env_file=".env", extra="ignore")

    FRESHRSS_BASE_URL: str = ""
    FRESHRSS_USERNAME: str = ""
    FRESHRSS_API_PASSWORD: SecretStr = SecretStr("")
    FRESHRSS_PUBLIC_URL: str = ""

    @field_validator("FRESHRSS_BASE_URL", "FRESHRSS_USERNAME")
    @classmethod
    def must_not_be_blank(cls, value: str) -> str:
        if not value.strip():
            raise ValueError("must not be empty")
        return value

    @field_validator("FRESHRSS_API_PASSWORD")
    @classmethod
    def must_not_be_blank_secret(cls, value: SecretStr) -> SecretStr:
        if not value.get_secret_value().strip():
            raise ValueError("must not be empty")
        return value

    @field_validator("FRESHRSS_PUBLIC_URL")
    @classmethod
    def must_be_safe_public_url(cls, value: str) -> str:
        clean = value.strip()
        if not clean:
            return ""
        parts = urllib.parse.urlsplit(clean)
        if parts.scheme not in ("http", "https") or not parts.netloc:
            raise ValueError("must be an absolute http(s) URL")
        if parts.username or parts.password or parts.query or parts.fragment:
            raise ValueError("must not carry credentials, a query or a fragment")
        return clean.rstrip("/")


def _validate_service_base_url(value: str, name: str) -> str:
    clean = value.strip()
    if not clean:
        return ""
    parts = urllib.parse.urlsplit(clean)
    if parts.scheme not in ("http", "https") or not parts.netloc:
        raise ValueError(f"{name} must be an absolute http(s) URL")
    if parts.username or parts.password or parts.query or parts.fragment:
        raise ValueError(f"{name} must not carry credentials, a query or a fragment")
    if parts.path not in ("", "/"):
        raise ValueError(f"{name} must not carry a path (host root only)")
    return clean.rstrip("/")


class RssHubSettings(BaseSettings):
    """RSSHub connection settings."""

    model_config = SettingsConfigDict(env_file=".env", extra="ignore")

    RSSHUB_BASE_URL: str = ""
    RSSHUB_FRESHRSS_BASE_URL: str = ""

    @field_validator("RSSHUB_BASE_URL")
    @classmethod
    def must_be_valid_base(cls, value: str) -> str:
        return _validate_service_base_url(value, "RSSHUB_BASE_URL")

    @field_validator("RSSHUB_FRESHRSS_BASE_URL")
    @classmethod
    def must_be_valid_freshrss_base(cls, value: str) -> str:
        return _validate_service_base_url(value, "RSSHUB_FRESHRSS_BASE_URL")

    @property
    def freshrss_base_url(self) -> str:
        return self.RSSHUB_FRESHRSS_BASE_URL or self.RSSHUB_BASE_URL


class LumiSettings(BaseSettings):
    """Lumi-owned state, auth, and AI settings."""

    model_config = SettingsConfigDict(env_file=".env", extra="ignore")

    LUMIRSS_DB_PATH: str = str(_DEFAULT_LUMI_DATA_DIR / "lumi.sqlite")
    LUMIRSS_DATA_DIR: str = ""
    FRESHRSS_DATA_DIR: str = ""
    LUMIRSS_VERSION: str = "3.0.0"
    LUMIRSS_COMMIT: str = ""
    AI_API_KEY: SecretStr = SecretStr("")
    LUMIRSS_INTERNAL_TOKEN: SecretStr = SecretStr("")
    LUMIRSS_SEARCH_SYNC_INTERVAL: float = 60.0
    LUMIRSS_AUTH_MODE: Literal["basic", "session"] = "basic"
    LUMIRSS_TRUSTED_PROXY_NETWORKS: str = ""
    LUMIRSS_SESSION_MAX_AGE_DAYS: int = 180
    LUMIRSS_SESSION_SECURE_COOKIES: bool = True
    LUMIRSS_PUBLIC_ORIGIN: str = ""
    LUMIRSS_PUBLIC_URL: str = ""
    LUMIRSS_ACCESS_LOG: Literal["json", "off"] = "json"
    LUMIRSS_FETCH_ALLOW_PRIVATE_HOSTS: str = ""
    LUMIRSS_DEACTIVATION_GRACE_DAYS: int = 14

    @field_validator("LUMIRSS_PUBLIC_URL")
    @classmethod
    def _sane_public_url(cls, value: str) -> str:
        clean = value.strip()
        if not clean:
            return ""
        parts = urllib.parse.urlsplit(clean)
        if parts.scheme not in ("http", "https") or not parts.netloc:
            raise ValueError("must be an absolute http(s) URL")
        if parts.username or parts.password or parts.query or parts.fragment:
            raise ValueError("must not carry credentials, a query or a fragment")
        return clean.rstrip("/")

    @field_validator("LUMIRSS_SESSION_MAX_AGE_DAYS")
    @classmethod
    def _sane_session_age(cls, value: int) -> int:
        if not 1 <= value <= 3650:
            raise ValueError("must be between 1 and 3650 days")
        return value

    @field_validator("LUMIRSS_SEARCH_SYNC_INTERVAL")
    @classmethod
    def _sane_search_interval(cls, value: float) -> float:
        if value < 0:
            raise ValueError("must be 0 (disabled) or a positive number of seconds")
        return value

    @field_validator("LUMIRSS_DEACTIVATION_GRACE_DAYS")
    @classmethod
    def _sane_deactivation_grace(cls, value: int) -> int:
        if not 1 <= value <= 365:
            raise ValueError("deactivation grace period must be 1..365 days")
        return value

    @property
    def ai_configured(self) -> bool:
        return bool(self.AI_API_KEY.get_secret_value().strip())

    @property
    def data_dir(self) -> Path:
        if self.LUMIRSS_DATA_DIR.strip():
            return Path(self.LUMIRSS_DATA_DIR).expanduser()
        return Path(self.LUMIRSS_DB_PATH).expanduser().parent

    @property
    def secrets_path(self) -> Path:
        return self.data_dir / "secrets.json"

    @property
    def local_backups_dir(self) -> Path:
        return self.data_dir / "backups"

    @property
    def restore_staging_dir(self) -> Path:
        return self.data_dir / "restore-staging"


_ENV_KEYS = tuple(LumiSettings.model_fields.keys())
_cached_key: tuple[object, ...] | None = None
_cached_settings: LumiSettings | None = None


def get_lumi_settings() -> LumiSettings:
    """Fast cached settings accessor that automatically invalidates if env changes."""
    global _cached_key, _cached_settings
    env_file = Path(".env")
    try:
        mtime = env_file.stat().st_mtime_ns if env_file.exists() else None
    except OSError:
        mtime = None
    snapshot = (mtime, *(os.environ.get(k) for k in _ENV_KEYS))
    if _cached_settings is not None and _cached_key == snapshot:
        return _cached_settings
    instance = LumiSettings()
    _cached_key = snapshot
    _cached_settings = instance
    return instance
