use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

use crate::error::LumiResult;

/// Stores API keys and sync credentials in a dedicated `0600` JSON file outside
/// SQLite databases, event logs, and portable backups.
pub struct SecretVault {
    path: PathBuf,
    lock: Mutex<()>,
}

impl SecretVault {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn put(&self, key: &str, secret: &str) -> LumiResult<()> {
        let _guard = self.lock.lock();
        let mut map = self.read_map_unlocked()?;
        map.insert(key.to_string(), secret.to_string());
        self.write_map_unlocked(&map)
    }

    pub fn get(&self, key: &str) -> LumiResult<Option<String>> {
        let _guard = self.lock.lock();
        let map = self.read_map_unlocked()?;
        Ok(map.get(key).cloned())
    }

    pub fn remove(&self, key: &str) -> LumiResult<bool> {
        let _guard = self.lock.lock();
        let mut map = self.read_map_unlocked()?;
        let existed = map.remove(key).is_some();
        self.write_map_unlocked(&map)?;
        Ok(existed)
    }

    fn read_map_unlocked(&self) -> LumiResult<BTreeMap<String, String>> {
        if !self.path.exists() {
            return Ok(BTreeMap::new());
        }
        let raw = fs::read_to_string(&self.path)?;
        if raw.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        Ok(serde_json::from_str(&raw)?)
    }

    fn write_map_unlocked(&self, map: &BTreeMap<String, String>) -> LumiResult<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = self.path.with_extension("json.tmp");
        let serialized = serde_json::to_string_pretty(map)?;
        fs::write(&tmp_path, serialized)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }
}
