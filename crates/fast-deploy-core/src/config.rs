//! 配置存储抽象 + CRUD 领域逻辑。
//! 宿主层实现 ConfigStore trait（OpenIDEA 用 host::storage），领域层只面向 trait。
//!
//! 对齐 easy-deploy 的配置管理：增 / 删 / 改 / 查 / 复制 / 搜索 / 导入 / 导出 / 清除。
//! 级联规则（easy-deploy 没有显式定义，此处按数据完整性补齐并记录在交付文档）：
//! - 删除服务器 → 同时删除其下命令与上传配置，并清除引用它的跳板机设置；
//! - 删除命令 → 清除上传配置里对它的引用（避免死绑定）。

use crate::model::{Command, DeployProfile, PluginSetting, SshServer, UploadProfile};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;

/// 配置存储抽象：宿主层实现（storage / 文件系统 / 内存）
pub trait ConfigStore {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
    fn keys(&self, prefix: &str) -> Result<Vec<String>, String>;
}

/// 内存实现：用于单测与非 IDE 平台（VS Code/WinC 可替换为各自 store）
#[derive(Default)]
pub struct MemoryStore {
    data: std::sync::Mutex<BTreeMap<String, String>>,
}

impl ConfigStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.data.lock().unwrap().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.data.lock().unwrap().insert(key.to_string(), value.to_string());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        self.data.lock().unwrap().remove(key);
        Ok(())
    }
    fn keys(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self.data.lock().unwrap().keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
}

/// 配置集合：一次载入全部配置
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    pub servers: Vec<SshServer>,
    pub profiles: Vec<UploadProfile>,
    pub commands: Vec<Command>,
    #[serde(default)]
    pub deploy_profiles: Vec<DeployProfile>,
    #[serde(default)]
    pub setting: PluginSetting,
}

const KEY_CONFIG: &str = "fast-deploy:config:v1";

fn load_or_default<T: DeserializeOwned + Default>(raw: Option<String>) -> Result<T, String> {
    match raw {
        Some(s) => serde_json::from_str(&s).map_err(|e| format!("配置解析失败: {e}")),
        None => Ok(T::default()),
    }
}

/// 载入整个配置
pub fn load_config<S: ConfigStore>(store: &S) -> Result<AppConfig, String> {
    load_or_default(store.get(KEY_CONFIG)?)
}

/// 保存整个配置
pub fn save_config<S: ConfigStore>(store: &S, cfg: &AppConfig) -> Result<(), String> {
    let json = serde_json::to_string(cfg).map_err(|e| format!("配置序列化失败: {e}"))?;
    store.set(KEY_CONFIG, &json)
}

/// 导出配置为 JSON（对齐 easy-deploy ConfigImportExport）
pub fn export_json(cfg: &AppConfig) -> Result<String, String> {
    serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())
}

/// 导入配置（先解析校验，再返回，不直接落盘）
pub fn import_json(json: &str) -> Result<AppConfig, String> {
    let cfg: AppConfig = serde_json::from_str(json).map_err(|e| format!("导入失败，JSON 无效: {e}"))?;
    // 基本完整性校验：引用的 id 必须存在，否则导入后一部署就报错
    for p in &cfg.profiles {
        if !cfg.servers.iter().any(|s| s.id == p.ssh_id) {
            return Err(format!("导入失败：上传配置「{}」指向不存在的服务器 id={}", p.name, p.ssh_id));
        }
    }
    Ok(cfg)
}

/// 清除所有配置（对齐 easy-deploy 的「清除插件配置」）
pub fn clean_config<S: ConfigStore>(store: &S) -> Result<(), String> {
    let cfg = AppConfig::default();
    save_config(store, &cfg)
}

/// 分配下一个 id（取现有最大值 +1）
pub fn next_id(items: &[impl HasId]) -> u32 {
    items.iter().map(|i| i.id()).max().unwrap_or(0) + 1
}

/// 复制时给名字加「副本」后缀（原名可能为空）
fn suffix_copy(name: &str) -> String {
    let base = name.trim();
    if base.is_empty() {
        "副本".to_string()
    } else {
        format!("{base} 副本")
    }
}

pub trait HasId {
    fn id(&self) -> u32;
}
impl HasId for SshServer { fn id(&self) -> u32 { self.id } }
impl HasId for UploadProfile { fn id(&self) -> u32 { self.id } }
impl HasId for Command { fn id(&self) -> u32 { self.id } }

// ---------------------------------------------------------------------------
// 服务器 CRUD
// ---------------------------------------------------------------------------

pub fn find_server(cfg: &AppConfig, id: u32) -> Option<&SshServer> {
    cfg.servers.iter().find(|s| s.id == id)
}

pub fn find_server_mut(cfg: &mut AppConfig, id: u32) -> Option<&mut SshServer> {
    cfg.servers.iter_mut().find(|s| s.id == id)
}

/// 新增或按 id 覆盖
pub fn upsert_server(cfg: &mut AppConfig, server: SshServer) {
    match cfg.servers.iter_mut().find(|s| s.id == server.id) {
        Some(slot) => *slot = server,
        None => cfg.servers.push(server),
    }
}

/// 删除服务器的级联结果
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CascadeReport {
    pub profiles: usize,
    pub commands: usize,
    pub proxies_cleared: usize,
}

/// 删除服务器：级联删除命令与上传配置，清除其他服务器对它的跳板机引用
pub fn remove_server(cfg: &mut AppConfig, id: u32) -> CascadeReport {
    let before_cmds = cfg.commands.len();
    let before_profiles = cfg.profiles.len();
    cfg.commands.retain(|c| c.ssh_id != id);
    cfg.profiles.retain(|p| p.ssh_id != id);
    let mut proxies = 0;
    for s in &mut cfg.servers {
        if s.proxy == Some(id) {
            s.proxy = None;
            proxies += 1;
        }
    }
    cfg.servers.retain(|s| s.id != id);
    CascadeReport {
        profiles: before_profiles - cfg.profiles.len(),
        commands: before_cmds - cfg.commands.len(),
        proxies_cleared: proxies,
    }
}

/// 复制服务器（新 id、名称加副本后缀、不复制跳板机自引用）
pub fn copy_server(cfg: &mut AppConfig, id: u32) -> Option<u32> {
    let src = find_server(cfg, id)?.clone();
    let new_id = next_id(&cfg.servers);
    let mut copy = src;
    copy.id = new_id;
    copy.uid = format!("server-{new_id}-{}", copy.ip);
    copy.description = suffix_copy(&copy.description);
    if copy.proxy == Some(id) {
        copy.proxy = None;
    }
    cfg.servers.push(copy);
    Some(new_id)
}

// ---------------------------------------------------------------------------
// 命令 CRUD
// ---------------------------------------------------------------------------

pub fn find_command(cfg: &AppConfig, id: u32) -> Option<&Command> {
    cfg.commands.iter().find(|c| c.id == id)
}

pub fn upsert_command(cfg: &mut AppConfig, command: Command) {
    match cfg.commands.iter_mut().find(|c| c.id == command.id) {
        Some(slot) => *slot = command,
        None => cfg.commands.push(command),
    }
}

/// 删除命令：同时清掉上传配置里对它的引用
pub fn remove_command(cfg: &mut AppConfig, id: u32) -> usize {
    cfg.commands.retain(|c| c.id != id);
    let mut cleared = 0;
    for p in &mut cfg.profiles {
        if p.command_id == Some(id) {
            p.command_id = None;
            cleared += 1;
        }
        if p.pre_command_id == Some(id) {
            p.pre_command_id = None;
            cleared += 1;
        }
        if p.post_command_id == Some(id) {
            p.post_command_id = None;
            cleared += 1;
        }
    }
    cleared
}

pub fn copy_command(cfg: &mut AppConfig, id: u32) -> Option<u32> {
    let src = find_command(cfg, id)?.clone();
    let new_id = next_id(&cfg.commands);
    let mut copy = src;
    copy.id = new_id;
    copy.uid = format!("command-{new_id}");
    copy.title = suffix_copy(&copy.title);
    // 副本一定是可分享的，否则复制没意义（对齐 easy-deploy 复制粘贴语义）
    copy.sharable = true;
    cfg.commands.push(copy);
    Some(new_id)
}

/// 命令被多少上传配置引用
pub fn command_usage(cfg: &AppConfig, id: u32) -> usize {
    cfg.profiles
        .iter()
        .filter(|p| {
            p.command_id == Some(id) || p.pre_command_id == Some(id) || p.post_command_id == Some(id)
        })
        .count()
}

// ---------------------------------------------------------------------------
// 上传配置 CRUD
// ---------------------------------------------------------------------------

pub fn find_profile(cfg: &AppConfig, id: u32) -> Option<&UploadProfile> {
    cfg.profiles.iter().find(|p| p.id == id)
}

pub fn upsert_profile(cfg: &mut AppConfig, profile: UploadProfile) {
    match cfg.profiles.iter_mut().find(|p| p.id == profile.id) {
        Some(slot) => *slot = profile,
        None => cfg.profiles.push(profile),
    }
}

pub fn remove_profile(cfg: &mut AppConfig, id: u32) {
    cfg.profiles.retain(|p| p.id != id);
    cfg.deploy_profiles.retain(|d| d.profile_id != id);
}

pub fn copy_profile(cfg: &mut AppConfig, id: u32) -> Option<u32> {
    let src = find_profile(cfg, id)?.clone();
    let new_id = next_id(&cfg.profiles);
    let mut copy = src;
    copy.id = new_id;
    copy.uid = format!("profile-{new_id}");
    copy.name = suffix_copy(&copy.name);
    copy.selected = false;
    cfg.profiles.push(copy);
    Some(new_id)
}

// ---------------------------------------------------------------------------
// 搜索 / 统计
// ---------------------------------------------------------------------------

/// 按关键字过滤（ip / 用户名 / 标签 / 描述 / 配置名 / 命令标题与内容），大小写不敏感。
/// 对齐 easy-deploy 的服务器搜索框。
///
/// 保留规则（保证树不断裂）：
/// - 服务器：自身命中，或被命中的配置/命令引用；
/// - 配置/命令：自身命中，或属于「自身命中」的服务器。
pub fn search(cfg: &AppConfig, query: &str) -> AppConfig {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return cfg.clone();
    }
    let hit = |s: &str| s.to_lowercase().contains(&q);

    let servers_match: Vec<u32> = cfg
        .servers
        .iter()
        .filter(|s| hit(&s.ip) || hit(&s.username) || hit(&s.tag) || hit(&s.description))
        .map(|s| s.id)
        .collect();
    let profiles_match: Vec<u32> = cfg
        .profiles
        .iter()
        .filter(|p| hit(&p.name) || hit(&p.location) || hit(&p.file))
        .map(|p| p.ssh_id)
        .collect();
    let commands_match: Vec<u32> = cfg
        .commands
        .iter()
        .filter(|c| hit(&c.title) || hit(&c.content) || hit(&c.dir))
        .map(|c| c.ssh_id)
        .collect();

    let mut keep_servers: Vec<u32> = servers_match.clone();
    keep_servers.extend(&profiles_match);
    keep_servers.extend(&commands_match);
    keep_servers.sort_unstable();
    keep_servers.dedup();

    let servers: Vec<SshServer> = cfg
        .servers
        .iter()
        .filter(|s| keep_servers.contains(&s.id))
        .cloned()
        .collect();
    let profiles: Vec<UploadProfile> = cfg
        .profiles
        .iter()
        .filter(|p| profiles_match.contains(&p.ssh_id) || servers_match.contains(&p.ssh_id))
        .cloned()
        .collect();
    let commands: Vec<Command> = cfg
        .commands
        .iter()
        .filter(|c| commands_match.contains(&c.ssh_id) || servers_match.contains(&c.ssh_id))
        .cloned()
        .collect();

    AppConfig {
        servers,
        profiles,
        commands,
        deploy_profiles: cfg.deploy_profiles.clone(),
        setting: cfg.setting.clone(),
    }
}

/// 概览统计（状态栏文案用）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Stats {
    pub servers: usize,
    pub profiles: usize,
    pub commands: usize,
    pub groups: usize,
}

pub fn stats(cfg: &AppConfig) -> Stats {
    let mut groups: Vec<&str> = cfg.servers.iter().map(|s| s.group()).collect();
    groups.sort_unstable();
    groups.dedup();
    Stats {
        servers: cfg.servers.len(),
        profiles: cfg.profiles.len(),
        commands: cfg.commands.len(),
        groups: groups.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> AppConfig {
        let mut cfg = AppConfig::default();
        let mut s1 = SshServer::new(1, "10.0.0.1", "root");
        s1.tag = "生产".into();
        let mut s2 = SshServer::new(2, "10.0.0.2", "ops");
        s2.tag = "测试".into();
        s2.proxy = Some(1);
        cfg.servers = vec![s1, s2];
        let mut c = Command::new(10, 1, "重启服务");
        c.dir = "/opt/app".into();
        c.content = "systemctl restart app".into();
        cfg.commands = vec![c];
        let mut p = UploadProfile::new(20, 1, "订单服务");
        p.location = "/opt/app".into();
        p.pre_command_id = Some(10);
        cfg.profiles = vec![p];
        cfg
    }

    #[test]
    fn config_roundtrip() {
        let store = MemoryStore::default();
        let cfg = fixture();
        save_config(&store, &cfg).unwrap();
        let loaded = load_config(&store).unwrap();
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn import_export_roundtrip() {
        let cfg = fixture();
        let json = export_json(&cfg).unwrap();
        let loaded = import_json(&json).unwrap();
        assert_eq!(loaded.servers.len(), 2);
        assert_eq!(loaded.commands[0].content, "systemctl restart app");
    }

    #[test]
    fn import_rejects_invalid_json() {
        assert!(import_json("not json").is_err());
    }

    #[test]
    fn import_rejects_dangling_profile_reference() {
        let mut cfg = fixture();
        cfg.profiles[0].ssh_id = 99;
        let json = export_json(&cfg).unwrap();
        let err = import_json(&json).unwrap_err();
        assert!(err.contains("不存在的服务器"));
    }

    #[test]
    fn next_id_increments() {
        let servers = vec![SshServer::new(3, "h", "u"), SshServer::new(7, "h2", "u")];
        assert_eq!(next_id(&servers), 8);
        assert_eq!(next_id(&Vec::<SshServer>::new()), 1);
    }

    #[test]
    fn empty_store_returns_default() {
        let store = MemoryStore::default();
        let cfg = load_config(&store).unwrap();
        assert!(cfg.servers.is_empty());
        assert_eq!(cfg.setting.heartbeat_interval, 30);
    }

    #[test]
    fn clean_config_empties_store() {
        let store = MemoryStore::default();
        save_config(&store, &fixture()).unwrap();
        clean_config(&store).unwrap();
        let cfg = load_config(&store).unwrap();
        assert!(cfg.servers.is_empty() && cfg.profiles.is_empty() && cfg.commands.is_empty());
    }

    #[test]
    fn upsert_server_updates_in_place() {
        let mut cfg = fixture();
        let mut s = cfg.servers[0].clone();
        s.ip = "10.0.0.99".into();
        upsert_server(&mut cfg, s);
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(cfg.servers[0].ip, "10.0.0.99");
        let mut fresh = SshServer::new(3, "10.0.0.3", "u");
        fresh.tag = "预发".into();
        upsert_server(&mut cfg, fresh);
        assert_eq!(cfg.servers.len(), 3);
    }

    #[test]
    fn remove_server_cascades_and_clears_proxy() {
        let mut cfg = fixture();
        let report = remove_server(&mut cfg, 1);
        assert_eq!(report.profiles, 1);
        assert_eq!(report.commands, 1);
        assert_eq!(report.proxies_cleared, 1);
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].proxy, None);
    }

    #[test]
    fn remove_command_clears_bindings() {
        let mut cfg = fixture();
        let cleared = remove_command(&mut cfg, 10);
        assert_eq!(cleared, 1);
        assert!(cfg.commands.is_empty());
        assert_eq!(cfg.profiles[0].pre_command_id, None);
    }

    #[test]
    fn copy_server_and_profile_get_new_ids() {
        let mut cfg = fixture();
        let sid = copy_server(&mut cfg, 1).unwrap();
        assert_eq!(sid, 3);
        assert_eq!(cfg.servers[2].description, "副本");
        let pid = copy_profile(&mut cfg, 20).unwrap();
        assert_eq!(pid, 21);
        assert_eq!(cfg.profiles[1].name, "订单服务 副本");
        let cid = copy_command(&mut cfg, 10).unwrap();
        assert_eq!(cid, 11);
        assert!(cfg.commands[1].sharable);
    }

    #[test]
    fn search_matches_servers_profiles_commands() {
        let cfg = fixture();
        // 命中分组标签 → 该服务器及挂在它下面的配置/命令都保留
        let r = search(&cfg, "生产");
        assert_eq!(r.servers.len(), 1);
        assert_eq!(r.profiles.len(), 1);
        assert_eq!(r.commands.len(), 1);
        // 命中 IP
        let r = search(&cfg, "10.0.0.2");
        assert_eq!(r.servers.len(), 1);
        assert_eq!(r.servers[0].id, 2);
        assert!(r.profiles.is_empty()); // 配置挂在 server 1 上，不应出现
        // 命中命令内容 → 保留服务器 + 该命令，但不带入同服务器的其他配置
        let r = search(&cfg, "systemctl");
        assert_eq!(r.commands.len(), 1);
        assert_eq!(r.servers.len(), 1);
        assert_eq!(r.servers[0].id, 1);
        assert_eq!(search(&cfg, "").servers.len(), 2);
        assert!(search(&cfg, "不存在的东西").commands.is_empty());
        assert!(search(&cfg, "不存在的东西").servers.is_empty());
    }

    #[test]
    fn stats_counts_groups() {
        let st = stats(&fixture());
        assert_eq!(st.servers, 2);
        assert_eq!(st.profiles, 1);
        assert_eq!(st.commands, 1);
        assert_eq!(st.groups, 2);
    }

    #[test]
    fn command_usage_counts_all_bindings() {
        let mut cfg = fixture();
        cfg.profiles[0].post_command_id = Some(10);
        assert_eq!(command_usage(&cfg, 10), 1); // 同一配置内只算一次
        assert_eq!(command_usage(&cfg, 999), 0);
    }
}
