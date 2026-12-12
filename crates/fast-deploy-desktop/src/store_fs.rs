//! 桌面端配置仓储：把 `fast-deploy-core::ConfigStore` 落到本地文件。
//!
//! 存一个 JSON 映射（key → 原始 JSON 文本），键与插件版一致（`fast-deploy:config:v1`），
//! 这样 core 的 `load_config` / `save_config` / `clean_config` 无需任何改动即可复用。

use fast_deploy_core::ConfigStore;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// 默认位置：`%APPDATA%\fast-deploy\store.json`
    pub fn at_default() -> Self {
        Self::new(crate::paths::config_file())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 文件不存在或内容损坏都退回空表：配置坏了可以重建，进程不能因此起不来。
    fn read_map(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// 先写临时文件再 rename：避免写一半断电留下半个 JSON 把配置全废掉。
    fn write_map(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败 {}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(map).map_err(|e| format!("序列化失败: {e}"))?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("写临时文件失败 {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("替换配置文件失败 {}: {e}", self.path.display()))
    }
}

impl ConfigStore for FileStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.read_map().get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let mut map = self.read_map();
        map.insert(key.to_string(), value.to_string());
        self.write_map(&map)
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        let mut map = self.read_map();
        map.remove(key);
        self.write_map(&map)
    }

    fn keys(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .read_map()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fast_deploy_core::{config, SshServer};

    /// 每个测试独立目录，避免并发互相踩
    fn tmp_store(tag: &str) -> (FileStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("fd-store-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (FileStore::new(dir.join("store.json")), dir)
    }

    #[test]
    fn write_then_read_back_same_value() {
        let (store, dir) = tmp_store("rw");
        store.set("a", "1").unwrap();
        store.set("b", "2").unwrap();
        assert_eq!(store.get("a").unwrap().as_deref(), Some("1"));
        assert_eq!(store.keys("").unwrap(), vec!["a".to_string(), "b".to_string()]);
        store.delete("a").unwrap();
        assert_eq!(store.get("a").unwrap(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn roundtrip_app_config_through_core() {
        let (store, dir) = tmp_store("rt");
        let mut cfg = fast_deploy_core::AppConfig::default();
        cfg.servers.push(SshServer::new(1, "10.1.2.3", "root"));
        config::save_config(&store, &cfg).unwrap();
        let back = config::load_config(&store).unwrap();
        assert_eq!(back.servers.len(), 1);
        assert_eq!(back.servers[0].ip, "10.1.2.3");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_file_falls_back_to_empty_not_panic() {
        let (store, dir) = tmp_store("corrupt");
        std::fs::write(store.path(), "{ 这不是 json").unwrap();
        assert_eq!(store.get("x").unwrap(), None);
        // 损坏后仍可正常写入并恢复
        store.set("x", "ok").unwrap();
        assert_eq!(store.get("x").unwrap().as_deref(), Some("ok"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_dir_is_created_on_write() {
        let dir = std::env::temp_dir().join(format!("fd-store-{}-deep", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = FileStore::new(dir.join("a").join("b").join("store.json"));
        store.set("k", "v").unwrap();
        assert!(store.path().exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
