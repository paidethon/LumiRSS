"""Server-side secret store (0600 JSON file, write-only, lock-serialized)."""

import contextlib
import json
import os
import tempfile
import threading
from pathlib import Path

_locks_guard = threading.Lock()
_file_locks: dict[Path, threading.Lock] = {}


def _lock_for(path: Path) -> threading.Lock:
    resolved = path.resolve()
    with _locks_guard:
        lock = _file_locks.get(resolved)
        if lock is None:
            lock = threading.Lock()
            _file_locks[resolved] = lock
        return lock


class SecretsStoreError(Exception):
    """The secret store file exists but cannot be read or written."""


class SecretsStore:
    """Small JSON-file secret store (single file, 0600)."""

    def __init__(self, path: str | Path) -> None:
        self._path = Path(path)

    @property
    def path(self) -> Path:
        return self._path

    def _load(self) -> dict[str, str]:
        if not self._path.exists():
            return {}
        try:
            raw = self._path.read_text(encoding="utf-8")
        except OSError as exc:
            raise SecretsStoreError("Could not read the secret store.") from exc
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError as exc:
            raise SecretsStoreError("The secret store is corrupt.") from exc
        if not isinstance(parsed, dict) or any(
            not isinstance(k, str) or not isinstance(v, str)
            for k, v in parsed.items()
        ):
            raise SecretsStoreError("The secret store has an invalid shape.")
        return parsed

    def _save(self, values: dict[str, str]) -> None:
        try:
            self._path.parent.mkdir(parents=True, exist_ok=True)
        except OSError as exc:
            raise SecretsStoreError("Could not create the secret store directory.") from exc
        fd, tmp_name = tempfile.mkstemp(
            prefix=".secrets-", dir=str(self._path.parent)
        )
        try:
            with contextlib.suppress(AttributeError, OSError):
                os.fchmod(fd, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                json.dump(values, handle, ensure_ascii=False, sort_keys=True)
                handle.write("\n")
            os.replace(tmp_name, self._path)
        except OSError as exc:
            with contextlib.suppress(OSError):
                os.unlink(tmp_name)
            raise SecretsStoreError("Could not write the secret store.") from exc
        with contextlib.suppress(OSError):
            os.chmod(self._path, 0o600)

    def get(self, key: str) -> str | None:
        return self._load().get(key)

    def configured(self, key: str) -> bool:
        value = self._load().get(key)
        return value is not None and value.strip() != ""

    def configured_map(self, keys: list[str]) -> dict[str, bool]:
        values = self._load()
        return {
            key: values.get(key) is not None and values.get(key, "").strip() != ""
            for key in keys
        }

    def set(self, key: str, value: str) -> None:
        if not value.strip():
            raise ValueError("secret value must not be blank")
        with _lock_for(self._path):
            values = self._load()
            values[key] = value
            self._save(values)

    def delete(self, key: str) -> bool:
        with _lock_for(self._path):
            values = self._load()
            if key not in values:
                return False
            del values[key]
            self._save(values)
            return True
