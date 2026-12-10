//! OpenIDEA 宿主存储：把 fast-deploy-core::ConfigStore 适配到 host::storage。

use fast_deploy_core::ConfigStore;
use openidea_plugin::host::storage;

/// 用 OpenIDEA 的 host::storage 实现领域层的 ConfigStore trait。
pub struct HostStore;

impl ConfigStore for HostStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        storage::get(key).map_err(|e| e.to_string())
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        storage::set(key, value).map_err(|e| e.to_string())
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        storage::delete(key).map_err(|e| e.to_string())
    }
    fn keys(&self, prefix: &str) -> Result<Vec<String>, String> {
        storage::keys(prefix).map_err(|e| e.to_string())
    }
}
