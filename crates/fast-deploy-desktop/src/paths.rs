//! 桌面端路径约定：配置、日志统一落在 `%APPDATA%\fast-deploy\`。
//! 与插件版**物理隔离**，避免两边同时写同一份文件互相覆盖。

use std::path::PathBuf;

/// 应用数据目录：优先 `%APPDATA%\fast-deploy`，取不到时退到可执行文件同级。
pub fn app_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join("fast-deploy");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("fast-deploy-data")
}

pub fn config_file() -> PathBuf {
    app_dir().join("store.json")
}

pub fn log_dir() -> PathBuf {
    app_dir().join("logs")
}
