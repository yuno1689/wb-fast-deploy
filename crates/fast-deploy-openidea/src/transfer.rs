//! 与 Easy Deploy 的配置互通：全局导出 / 全局导入 / 一键迁移。
//!
//! Easy Deploy 有三条互通通道，本模块负责第 2、3 条（第 1 条单条复制粘贴见 `share.rs`）：
//!
//! 1. 单条复制 / 粘贴：系统剪贴板里的 Gson JSON（字段名见 `share.rs`）。
//! 2. 全局导出 / 导入：`EasyDeploy@<version>.json`，**用用户自定义口令加密**。
//! 3. 一键迁移：直接读 IDEA 的 `deploy-helper-settings.xml`（未加密，但**不含登录密码**）。
//!
//! # 为什么加密要逐位对齐
//!
//! 导出的 `.json` 是纯密文（无 header、无 salt），算法在 Easy Deploy 的
//! `EncryptionUtil` 里写死：
//!
//! - 算法：`AES/CBC/PKCS5Padding`（PKCS5 对 AES 等价于 PKCS7）
//! - 密钥：`SHA-1(口令 UTF-8)` 取前 **16 字节**（即 AES-128）
//! - IV：**固定值** `776FA302D5F475520C2845DE4E569F5F`
//!
//! 任何一处不一致都会导致双向都读不出来，所以下面用测试向量锁死（见 `mod tests`）。
//!
//! # 导入语义（对齐 `ImportExportUtil.importConfig`）
//!
//! Easy Deploy 的导入是**追加**，不是覆盖，也不做去重：
//!
//! - 每台主机拿 `maxSshServerId() + 1` 的新 id；
//! - 命令拿 `maxCommandId() + 1` 的新 id，并挂到新主机上；
//! - 上传配置拿 `maxUploadProfileId() + 1` 的新 id，命令引用按 `commandIdMap` 换成本机 id；
//! - 全部导入完再统一把跳板机（proxy）按 `sshIdMap` 重映射，映射不到就置空。
//!
//! 重复导入同一个文件会得到重复主机——这是 Easy Deploy 的行为，V1 照抄。
//!
//! # 密码去哪了
//!
//! Easy Deploy 的登录密码存在 IDEA 的 PasswordSafe 里，**既不在导出文件里，也不在
//! `deploy-helper-settings.xml` 里**（`SshServer.getPassword()` 标了 `@Transient`）。
//! 所以导出件里的 `password` 字段恒为空串，导入 / 迁移后必须由用户重新填写——
//! 这是格式决定的事实，任何「无损迁移密码」的说法都是错的。

use aes::Aes128;
use cbc::cipher::{
    block_padding::Pkcs7, generic_array::GenericArray, BlockDecryptMut, BlockEncryptMut, KeyIvInit,
};
use sha1::{Digest, Sha1};

type Enc = cbc::Encryptor<Aes128>;
type Dec = cbc::Decryptor<Aes128>;

/// Easy Deploy 的固定 IV（对应 `EncryptionUtil.CBC_SALT_DATA`）。
///
/// 注意：这是硬编码的“盐”，本身不提供额外安全性，但必须逐字节一致才能互通。
const IV: [u8; 16] = [
    119, 111, 163, 2, 213, 244, 117, 82, 12, 40, 69, 222, 78, 86, 159, 95,
];

/// 密钥 = `SHA-1(口令)` 的前 16 字节。
fn key_from_password(password: &str) -> [u8; 16] {
    let mut h = Sha1::new();
    h.update(password.as_bytes());
    let digest = h.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    key
}

/// 按 Easy Deploy 的口径加密。空口令直接报错——它原本也不允许空口令导出。
pub fn encrypt(plain: &[u8], password: &str) -> Result<Vec<u8>, String> {
    if password.trim().is_empty() {
        return Err("Password is blank".to_string());
    }
    let key = key_from_password(password);
    let out = Enc::new(GenericArray::from_slice(&key), GenericArray::from_slice(&IV))
        .encrypt_padded_vec_mut::<Pkcs7>(plain);
    Ok(out)
}

/// 解密 Easy Deploy 导出的文件内容。
///
/// 口令错或文件不是它导出的，都会在去填充时失败——这两种情况对用户是同一件事，
/// 所以合并成一句可执行的提示，不再区分（Java 侧只在 `bad key` 时补一句「检查密码」）。
pub fn decrypt(cipher: &[u8], password: &str) -> Result<Vec<u8>, String> {
    if password.trim().is_empty() {
        return Err("Password is blank".to_string());
    }
    let key = key_from_password(password);
    Dec::new(GenericArray::from_slice(&key), GenericArray::from_slice(&IV))
        .decrypt_padded_vec_mut::<Pkcs7>(cipher)
        .map_err(|_| "解密失败：密码不对，或该文件不是 Easy Deploy 导出的".to_string())
}

// ---------------------------------------------------------------- 全局导出 / 导入结构

use fast_deploy_core::{AppConfig, AuthType, Command, SshServer, UploadProfile};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::share;

/// Easy Deploy 的 `ConfigImportExport`：导出文件的根结构。
///
/// 按「主机」分组——每台主机下面挂它自己的命令与上传配置，而不是三个平行列表。
/// 这样导入时能按 sshId 重新挂接，不会串到别的主机上。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Bundle {
    #[serde(default)]
    pub options: Options,
    #[serde(default)]
    pub version: String,
    /// Gson 不输出 null：导出时没勾 serverTags，这个键就整个不存在。
    #[serde(default, rename = "serverTags", skip_serializing_if = "Option::is_none")]
    pub server_tags: Option<Vec<String>>,
    #[serde(default, rename = "hostInfos")]
    pub host_infos: Vec<HostInfo>,
}

/// 导出范围（Easy Deploy 的 `ExportOptions`）
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Options {
    pub command: bool,
    #[serde(rename = "uploadProfile")]
    pub upload_profile: bool,
    #[serde(rename = "serverTags")]
    pub server_tags: bool,
}

impl Default for Options {
    fn default() -> Self {
        // 对齐 ImportExportUtil.allExport()：Easy Deploy 没配过导出选项时就是全导
        Self { command: true, upload_profile: true, server_tags: true }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct HostInfo {
    #[serde(default)]
    pub server: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<Value>>,
    #[serde(default, rename = "uploadProfiles", skip_serializing_if = "Option::is_none")]
    pub upload_profiles: Option<Vec<Value>>,
}

fn sv(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn iv(v: &Value, k: &str) -> i64 {
    v.get(k)
        .and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0)
}

/// `SshServer` → Easy Deploy 的 JSON。
///
/// **密码永远写空串**：Easy Deploy 的 `password` 是个废弃字段（真密码在 PasswordSafe），
/// 它导出的文件里这一项也是空的。我们同理——导出件里出现明文密码是不可接受的。
pub fn server_to_json(s: &SshServer) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), s.id.into());
    m.insert("uid".into(), s.uid.clone().into());
    m.insert("ip".into(), s.ip.clone().into());
    m.insert("port".into(), s.port.into());
    m.insert("username".into(), s.username.clone().into());
    m.insert("password".into(), String::new().into());
    m.insert("tag".into(), s.tag.clone().into());
    m.insert("description".into(), s.description.clone().into());
    // Gson 省略 null：proxy 为空时整个键不出现
    if let Some(p) = s.proxy {
        m.insert("proxy".into(), p.into());
    }
    m.insert("authType".into(), s.auth_type.code().into());
    m.insert("pemPrivateKey".into(), s.pem_private_key.clone().into());
    // 我们自己的扩展字段：Easy Deploy 的 Gson 反序列化时会忽略未知键
    m.insert("successCommandExitCode".into(), s.success_command_exit_code.into());
    Value::Object(m)
}

/// Easy Deploy 的 JSON → `SshServer`。
///
/// 读不到密码（文件里本来就没有），统一置空，由用户在界面上重填。
pub fn server_from_json(v: &Value) -> Result<SshServer, String> {
    let ip = sv(v, "ip");
    if ip.trim().is_empty() {
        return Err("服务器缺少 ip 字段".into());
    }
    let mut s = SshServer::new(iv(v, "id").max(0) as u32, ip, sv(v, "username"));
    s.uid = sv(v, "uid");
    let port = iv(v, "port");
    if port > 0 {
        s.port = port as u16;
    }
    s.auth_type = AuthType::from_code(iv(v, "authType") as i32);
    s.pem_private_key = sv(v, "pemPrivateKey");
    let proxy = iv(v, "proxy");
    s.proxy = if proxy > 0 { Some(proxy as u32) } else { None };
    s.tag = sv(v, "tag");
    s.description = sv(v, "description");
    if let Some(code) = v.get("successCommandExitCode").and_then(Value::as_i64) {
        s.success_command_exit_code = code as i32;
    }
    // 文件里即使带了 password（Easy Deploy 的废弃字段）也不采信：
    // 真密码在 PasswordSafe 里，导出件里的值要么是空串，要么是历史残留。
    s.password = String::new();
    Ok(s)
}

/// 把本插件配置整理成 Easy Deploy 的导出结构（按主机分组）。
///
/// 对齐 `ImportExportUtil.exportBaseOnOptions`：服务器永远导出，命令 / 上传配置 / 标签
/// 按 `options` 决定；没勾的项在 JSON 里整个键不存在（而不是空数组）。
pub fn bundle_of(cfg: &AppConfig) -> Bundle {
    bundle_of_options(cfg, Options::default())
}

pub fn bundle_of_options(cfg: &AppConfig, options: Options) -> Bundle {
    let mut host_infos = Vec::with_capacity(cfg.servers.len());

    for server in &cfg.servers {
        let commands = if options.command {
            Some(
                cfg.commands
                    .iter()
                    .filter(|c| c.ssh_id == server.id)
                    .map(share::command_to_json)
                    .collect(),
            )
        } else {
            None
        };
        let upload_profiles = if options.upload_profile {
            Some(
                cfg.profiles
                    .iter()
                    .filter(|p| p.ssh_id == server.id)
                    .map(share::profile_to_json)
                    .collect(),
            )
        } else {
            None
        };
        host_infos.push(HostInfo {
            server: server_to_json(server),
            commands,
            upload_profiles,
        });
    }

    let server_tags = options.server_tags.then(|| {
        let mut tags: Vec<String> = Vec::new();
        for s in &cfg.servers {
            if !s.tag.trim().is_empty() && !tags.contains(&s.tag) {
                tags.push(s.tag.clone());
            }
        }
        tags
    });

    Bundle {
        options,
        version: env!("CARGO_PKG_VERSION").to_string(),
        server_tags,
        host_infos,
    }
}

/// 导出文件名：`EasyDeploy@<version>.json`（对齐 `ConfigExportAction`）。
pub fn export_file_name() -> String {
    format!("EasyDeploy@{}.json", env!("CARGO_PKG_VERSION"))
}

/// 导入统计，用于给用户一句人话回执
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Imported {
    pub servers: usize,
    pub commands: usize,
    pub profiles: usize,
    /// 跳板机引用被重映射成功的条数
    pub proxies: usize,
}

fn max_id(ids: impl Iterator<Item = u32>, empty: u32) -> u32 {
    ids.max().unwrap_or(empty)
}

/// 把 Easy Deploy 的结构合并进现有配置。
///
/// 严格照抄 `ImportExportUtil.importConfig`：
/// - **不去重、不覆盖**，一律追加并分配新 id；
/// - 命令与上传配置挂到新主机 id 上；
/// - 上传配置里的命令引用按 `commandIdMap` 换成本机 id；
/// - 全部导入完成后统一重映射跳板机。
///
/// 唯一有意偏离 Java 的地方：Java 只重映射 `commandId`，`preCommandId` / `postCommandId`
/// 原样保留。照抄这个行为会让导入的配置指向本机**别的**命令（`DeployPlan` 按 id 全局查命令），
/// 等于在目标服务器上执行一条不相干的命令。这里三个引用一并重映射，映射不到就置空。
pub fn apply_bundle(cfg: &mut AppConfig, bundle: &Bundle) -> Result<Imported, String> {
    if bundle.host_infos.is_empty() {
        return Err("文件里没有任何主机，可能选错了文件".into());
    }
    let mut stat = Imported::default();
    // (旧 id, 新 id)
    let mut ssh_map: Vec<(u32, u32)> = Vec::new();
    let mut cmd_map: Vec<(u32, u32)> = Vec::new();
    let mut new_server_ids: Vec<u32> = Vec::new();

    for host in &bundle.host_infos {
        let mut server = server_from_json(&host.server)?;
        let old_ssh_id = server.id;
        // Java: ConfigHelper.maxSshServerId() + 1（空列表时 orElse(0)）
        let new_ssh_id = max_id(cfg.servers.iter().map(|s| s.id), 0) + 1;
        server.id = new_ssh_id;
        if server.uid.trim().is_empty() {
            server.uid = format!("server-{new_ssh_id}-{}", server.ip);
        }
        server.password = String::new();
        cfg.servers.push(server);
        stat.servers += 1;
        ssh_map.push((old_ssh_id, new_ssh_id));
        new_server_ids.push(new_ssh_id);

        if bundle.options.command {
            for cv in host.commands.iter().flatten() {
                let mut c: Command = share::command_from_json(cv)?;
                let old_cmd_id = c.id;
                // Java: ConfigHelper.maxCommandId() + 1（空列表时 orElse(0)）
                let new_cmd_id = max_id(cfg.commands.iter().map(|x| x.id), 0) + 1;
                c.id = new_cmd_id;
                c.ssh_id = new_ssh_id;
                if c.uid.trim().is_empty() {
                    c.uid = format!("command-{new_cmd_id}");
                }
                cfg.commands.push(c);
                stat.commands += 1;
                cmd_map.push((old_cmd_id, new_cmd_id));
            }
        }

        if bundle.options.upload_profile {
            for pv in host.upload_profiles.iter().flatten() {
                let mut p: UploadProfile = share::profile_from_json(pv)?;
                // Java: ConfigHelper.maxUploadProfileId() + 1，空列表时 orElse(1) → 第一个 id 是 2
                p.id = max_id(cfg.profiles.iter().map(|x| x.id), 1) + 1;
                p.ssh_id = new_ssh_id;
                if p.uid.trim().is_empty() {
                    p.uid = format!("profile-{}", p.id);
                }
                // 外部文件里的命令 id 是导出机器的编号，这里换成本机的
                p.command_id = remap(&cmd_map, p.command_id);
                p.pre_command_id = remap(&cmd_map, p.pre_command_id);
                p.post_command_id = remap(&cmd_map, p.post_command_id);
                cfg.profiles.push(p);
                stat.profiles += 1;
            }
        }
    }

    // Java: sshIdMap.forEach(...) —— 跳板机统一在最后重映射，映射不到置空
    for id in new_server_ids {
        let Some(s) = cfg.servers.iter_mut().find(|s| s.id == id) else { continue };
        if let Some(old_proxy) = s.proxy {
            s.proxy = remap(&ssh_map, Some(old_proxy));
            if s.proxy.is_some() {
                stat.proxies += 1;
            }
        }
    }

    Ok(stat)
}

/// 旧 id → 新 id；映射不到（命令没被导入）就置空，避免指向本机别的命令。
fn remap(map: &[(u32, u32)], old: Option<u32>) -> Option<u32> {
    let old = old?;
    map.iter().find(|(o, _)| *o == old).map(|(_, n)| *n)
}

// ---------------------------------------------------------------- 预览

/// 导入前的只读预览（对齐 Easy Deploy 的 `ImportConfigPreviewDialog`：
/// 先让人看一眼内容，确认了才真正写入）。
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HostSummary {
    pub ip: String,
    pub port: u16,
    pub username: String,
    pub tag: String,
    pub description: String,
    pub commands: usize,
    pub profiles: usize,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BundleSummary {
    /// 数据来源（文件路径 / 「Easy Deploy 导出文件」）
    pub source: String,
    pub version: String,
    pub hosts: Vec<HostSummary>,
    pub commands: usize,
    pub profiles: usize,
}

impl Bundle {
    /// 只统计真正会被导入的部分（尊重 `options`）
    pub fn summary(&self, source: &str) -> BundleSummary {
        let mut hosts = Vec::with_capacity(self.host_infos.len());
        let mut commands = 0usize;
        let mut profiles = 0usize;
        for h in &self.host_infos {
            let n_cmd = if self.options.command {
                h.commands.as_ref().map(|v| v.len()).unwrap_or(0)
            } else {
                0
            };
            let n_prof = if self.options.upload_profile {
                h.upload_profiles.as_ref().map(|v| v.len()).unwrap_or(0)
            } else {
                0
            };
            commands += n_cmd;
            profiles += n_prof;
            let port = iv(&h.server, "port");
            hosts.push(HostSummary {
                ip: sv(&h.server, "ip"),
                port: if port > 0 { port as u16 } else { 22 },
                username: sv(&h.server, "username"),
                tag: sv(&h.server, "tag"),
                description: sv(&h.server, "description"),
                commands: n_cmd,
                profiles: n_prof,
            });
        }
        BundleSummary {
            source: source.to_string(),
            version: self.version.clone(),
            hosts,
            commands,
            profiles,
        }
    }
}

// ---------------------------------------------------------------- 从 Easy Deploy 直接迁移

/// 解析 IDEA 的 `deploy-helper-settings.xml` —— Easy Deploy 的原生配置文件。
///
/// 文件形如：
/// ```xml
/// <application>
///   <component name="SimpleDeployConfig">
///     <option name="sshServers"><list>
///       <SshServer><option name="ip" value="192.0.2.10" /></SshServer>
///     </list></option>
///     <option name="commands"><list>
///       <Command><option name="title" value="重启" /></Command>
///     </list></option>
///     <option name="uploadProfiles"><list>
///       <UploadProfile><option name="file" value="/opt/a.jar" /></UploadProfile>
///     </list></option>
///     <option name="serverTags"><list>
///       <option value="Default" />
///     </list></option>
///   </component>
/// </application>
/// ```
///
/// 与剪贴板 JSON 有两处不同，迁移时必须注意：
/// - boolean 字段名是 `selected`（IntelliJ 的 XmlSerializer 去掉 `is` 前缀），JSON 里是 `isSelected`；
/// - **XML 里没有 password**：`SshServer.getPassword()` 标了 `@Transient`，真密码在
///   IDEA 的 PasswordSafe 加密库里。所以迁移过来必须让用户重填密码，这是格式决定的事实。
pub fn parse_easy_deploy_xml(xml: &str) -> Result<Bundle, String> {
    use quick_xml::events::{BytesStart, Event};
    use quick_xml::Reader;

    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Server,
        Command,
        Profile,
    }

    fn elem_name(e: &BytesStart<'_>) -> String {
        let q = e.name();
        String::from_utf8_lossy(q.as_ref()).to_string()
    }

    /// 取 `name` / `value` 两个属性，并完成 XML 实体反转义（命令里常出现 &amp; &lt;）
    fn name_value(e: &BytesStart<'_>) -> (String, Option<String>) {
        let mut n = String::new();
        let mut v = None;
        for a in e.attributes().flatten() {
            let val = a.unescape_value().map(|c| c.into_owned()).unwrap_or_default();
            match a.key.as_ref() {
                b"name" => n = val,
                b"value" => v = Some(val),
                _ => {}
            }
        }
        (n, v)
    }

    /// XML 里所有属性值都是字符串，而 `share` 的解析只认真正的数字 / 布尔。
    /// 按**字段名**还原类型：命令内容、标题这类自由文本保持字符串，
    /// 否则内容写成 `123` 的命令会被当成数字而丢掉。
    fn typed(key: &str, val: String) -> Value {
        const NUMERIC: [&str; 9] = [
            "id",
            "sshId",
            "port",
            "proxy",
            "authType",
            "commandId",
            "preCommandId",
            "postCommandId",
            "successCommandExitCode",
        ];
        const BOOLEAN: [&str; 4] = ["selected", "isSelected", "useUploadPath", "sharable"];
        if NUMERIC.contains(&key) {
            if let Ok(n) = val.trim().parse::<i64>() {
                return Value::from(n);
            }
        }
        if BOOLEAN.contains(&key) {
            match val.trim() {
                "true" => return Value::Bool(true),
                "false" => return Value::Bool(false),
                _ => {}
            }
        }
        Value::String(val)
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut servers: Vec<Value> = Vec::new();
    let mut commands: Vec<Value> = Vec::new();
    let mut profiles: Vec<Value> = Vec::new();
    let mut tags: Vec<String> = Vec::new();

    // 正在收集的实体（SshServer / Command / UploadProfile 内部的 option 都往这里塞）
    let mut cur: Option<(Kind, Map<String, Value>)> = None;
    let mut stack: Vec<String> = Vec::new();
    // 进入 <option name="serverTags"> 容器时的栈深，用来判断何时离开
    let mut tags_at: Option<usize> = None;

    /// 把一条 `<option name=… value=…>` 收进当前实体，或收进标签列表
    fn collect(
        n: String,
        val: String,
        cur: &mut Option<(Kind, Map<String, Value>)>,
        tags: &mut Vec<String>,
        tags_at: Option<usize>,
    ) {
        if let Some((_, map)) = cur.as_mut() {
            let v = typed(&n, val);
            map.insert(n, v);
        } else if tags_at.is_some() {
            // <option value="Default" /> —— 标签列表里只有 value
            tags.push(val);
        }
    }

    loop {
        match reader.read_event() {
            Err(e) => return Err(format!("XML 解析失败：{e}")),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let name = elem_name(&e);
                stack.push(name.clone());
                match name.as_str() {
                    "SshServer" => cur = Some((Kind::Server, Map::new())),
                    "Command" => cur = Some((Kind::Command, Map::new())),
                    "UploadProfile" => cur = Some((Kind::Profile, Map::new())),
                    "option" => {
                        let (n, v) = name_value(&e);
                        match v {
                            // 没有 value 属性的 option 是容器；serverTags 就是这种
                            None => {
                                if n == "serverTags" {
                                    tags_at = Some(stack.len());
                                }
                            }
                            // 写成 <option …></option> 的写法也要收下，别丢数据
                            Some(val) => collect(n, val, &mut cur, &mut tags, tags_at),
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if elem_name(&e) == "option" {
                    let (n, v) = name_value(&e);
                    if let Some(val) = v {
                        collect(n, val, &mut cur, &mut tags, tags_at);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                match name.as_str() {
                    "SshServer" | "Command" | "UploadProfile" => {
                        if let Some((kind, map)) = cur.take() {
                            let v = Value::Object(map);
                            match kind {
                                Kind::Server => servers.push(v),
                                Kind::Command => commands.push(v),
                                Kind::Profile => profiles.push(v),
                            }
                        }
                    }
                    "option" => {
                        if let Some(d) = tags_at {
                            if stack.len() == d {
                                tags_at = None;
                            }
                        }
                    }
                    _ => {}
                }
                stack.pop();
            }
            Ok(_) => {}
        }
    }

    if servers.is_empty() && commands.is_empty() && profiles.is_empty() {
        return Err(
            "这个文件里没有 Easy Deploy 的配置（应包含 SshServer / Command / UploadProfile 节点）".into(),
        );
    }

    // 按 sshId 把命令和上传配置挂到各自主机下
    let mut host_infos = Vec::with_capacity(servers.len());
    for s in servers {
        let sid = iv(&s, "id");
        let cmds: Vec<Value> = commands
            .iter()
            .filter(|c| iv(c, "sshId") == sid)
            .cloned()
            .collect();
        let profs: Vec<Value> = profiles
            .iter()
            .filter(|p| iv(p, "sshId") == sid)
            .map(profile_from_xml)
            .collect();
        host_infos.push(HostInfo {
            server: s,
            commands: Some(cmds),
            upload_profiles: Some(profs),
        });
    }

    Ok(Bundle {
        options: Options::default(),
        version: "easy-deploy/xml".to_string(),
        server_tags: if tags.is_empty() { None } else { Some(tags) },
        host_infos,
    })
}

/// XML 用 `selected`，JSON 用 `isSelected`；统一成后者，后续只维护一套解析。
fn profile_from_xml(v: &Value) -> Value {
    let mut m = match v.as_object() {
        Some(o) => o.clone(),
        None => return v.clone(),
    };
    if let Some(sel) = m.remove("selected") {
        m.insert("isSelected".into(), sel);
    }
    Value::Object(m)
}

/// 导出为加密文件内容（字节）。
///
/// 明文用 **pretty printing**（对齐 `GsonBuilder().setPrettyPrinting()`），
/// 这样两边互相导入时文件内容风格一致。
pub fn bundle_to_encrypted(bundle: &Bundle, password: &str) -> Result<Vec<u8>, String> {
    let json = serde_json::to_string_pretty(bundle).map_err(|e| format!("序列化失败：{e}"))?;
    encrypt(json.as_bytes(), password)
}

/// 解密并解析导入文件
pub fn bundle_from_encrypted(bytes: &[u8], password: &str) -> Result<Bundle, String> {
    let plain = decrypt(bytes, password)?;
    let text = String::from_utf8(plain).map_err(|_| "解密后不是文本，文件可能已损坏".to_string())?;
    parse_bundle_json(&text)
}

/// 解析明文 JSON（Easy Deploy 未加密的导出 / 调试用）
pub fn parse_bundle_json(text: &str) -> Result<Bundle, String> {
    let v: Value = serde_json::from_str(text.trim()).map_err(|e| format!("不是合法 JSON：{e}"))?;
    if v.get("hostInfos").is_some() {
        return serde_json::from_value(v).map_err(|e| format!("结构不符合 Easy Deploy 导出格式：{e}"));
    }
    Err("缺少 hostInfos 字段，不是 Easy Deploy 的导出文件（单条配置请用「粘贴配置」）".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 由 openssl 按 Java `EncryptionUtil` 的口径生成，锁死算法参数。
    ///
    /// `printf '{"name":"abc","id":7}' | openssl enc -aes-128-cbc \
    ///    -K 7288edd0fc3ffcbe93a0cf06e3568e28 -iv 776FA302D5F475520C2845DE4E569F5F`
    const VEC_PASSWORD: &str = "test123";
    const VEC_PLAIN: &str = r#"{"name":"abc","id":7}"#;
    const VEC_CIPHER_HEX: &str =
        "b6f2583c6761eb4adbd0408e1cccc1acfb9f1175fdee51bc97d1f782f7f0cfa3";

    fn hex_to_bytes(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn bytes_to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn seeded() -> AppConfig {
        let mut cfg = AppConfig::default();
        let mut s1 = SshServer::new(1, "192.0.2.10", "deploy");
        s1.tag = "生产".into();
        s1.password = "绝不能出现在导出件里".into();
        let mut s2 = SshServer::new(2, "192.0.2.11", "deploy");
        s2.proxy = Some(1);
        cfg.servers = vec![s1, s2];

        let mut c = Command::new(10, 1, "重启");
        c.dir = "/opt/app".into();
        c.content = "systemctl restart app".into();
        cfg.commands = vec![c];

        let mut p = UploadProfile::new(20, 1, "release");
        p.file = "/local/app.jar".into();
        p.location = "/opt/app".into();
        p.pre_command_id = Some(10);
        p.post_command_id = Some(10);
        cfg.profiles = vec![p];
        cfg
    }

    #[test]
    fn key_derivation_matches_java() {
        // SHA-1("test123") 前 16 字节
        assert_eq!(bytes_to_hex(&key_from_password("test123")), "7288edd0fc3ffcbe93a0cf06e3568e28");
    }

    #[test]
    fn encrypt_matches_easy_deploy_ciphertext() {
        let ct = encrypt(VEC_PLAIN.as_bytes(), VEC_PASSWORD).unwrap();
        assert_eq!(bytes_to_hex(&ct), VEC_CIPHER_HEX);
        // 21 字节明文按 PKCS7 补到 32
        assert_eq!(ct.len(), 32);
    }

    #[test]
    fn decrypt_easy_deploy_ciphertext() {
        let pt = decrypt(&hex_to_bytes(VEC_CIPHER_HEX), VEC_PASSWORD).unwrap();
        assert_eq!(String::from_utf8(pt).unwrap(), VEC_PLAIN);
    }

    #[test]
    fn round_trip_any_password() {
        let msg = "中文内容也要能往返 ✅".as_bytes();
        for pwd in ["a", "P@ssw0rd!", "很长的口令用于测试"] {
            let ct = encrypt(msg, pwd).unwrap();
            assert_eq!(decrypt(&ct, pwd).unwrap(), msg);
        }
    }

    #[test]
    fn wrong_password_fails_cleanly() {
        let ct = encrypt(VEC_PLAIN.as_bytes(), VEC_PASSWORD).unwrap();
        let err = decrypt(&ct, "wrong-password").unwrap_err();
        assert!(err.contains("解密失败"), "unexpected: {err}");
    }

    #[test]
    fn blank_password_rejected() {
        // Java: StringUtils.isBlank(password) → "Password is blank"
        assert_eq!(encrypt(b"x", "").unwrap_err(), "Password is blank");
        assert_eq!(encrypt(b"x", "   ").unwrap_err(), "Password is blank");
        assert_eq!(decrypt(b"x", "").unwrap_err(), "Password is blank");
    }

    #[test]
    fn export_file_name_matches_easy_deploy() {
        assert_eq!(export_file_name(), format!("EasyDeploy@{}.json", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn export_never_carries_the_login_password() {
        let cfg = seeded();
        let bundle = bundle_of(&cfg);
        let json = serde_json::to_string(&bundle).unwrap();
        assert!(!json.contains("绝不能出现在导出件里"), "导出件泄露了登录密码: {json}");
        // Java 的废弃 password 字段保留形状，但恒为空串
        let server = &bundle.host_infos[0].server;
        assert_eq!(server.get("password").and_then(Value::as_str), Some(""));
    }

    #[test]
    fn export_groups_commands_and_profiles_under_their_host() {
        let bundle = bundle_of(&seeded());
        assert_eq!(bundle.host_infos.len(), 2);
        let h1 = &bundle.host_infos[0];
        assert_eq!(h1.commands.as_ref().unwrap().len(), 1);
        assert_eq!(h1.upload_profiles.as_ref().unwrap().len(), 1);
        let h2 = &bundle.host_infos[1];
        assert!(h2.commands.as_ref().unwrap().is_empty());
        assert!(h2.upload_profiles.as_ref().unwrap().is_empty());
        // 标签按 options 决定是否出现
        assert_eq!(bundle.server_tags.as_deref(), Some(&["生产".to_string()][..]));
    }

    #[test]
    fn export_honours_options_like_java() {
        let cfg = seeded();
        let bundle = bundle_of_options(
            &cfg,
            Options { command: false, upload_profile: false, server_tags: false },
        );
        // Gson 省略 null：没勾的项整个键不存在
        assert!(bundle.host_infos[0].commands.is_none());
        assert!(bundle.host_infos[0].upload_profiles.is_none());
        assert!(bundle.server_tags.is_none());
        let v: Value = serde_json::from_str(&serde_json::to_string(&bundle).unwrap()).unwrap();
        // 顶层 serverTags 与主机下的 commands / uploadProfiles 都不该出现
        // （options.serverTags 是导出选项，仍然在）
        assert!(v.get("serverTags").is_none(), "{v}");
        assert!(v["hostInfos"][0].get("commands").is_none(), "{v}");
        assert!(v["hostInfos"][0].get("uploadProfiles").is_none(), "{v}");
    }

    #[test]
    fn import_appends_with_new_ids_and_remaps_references() {
        let mut cfg = seeded();
        let bundle = bundle_of(&seeded());
        let stat = apply_bundle(&mut cfg, &bundle).unwrap();

        // 追加而不是去重：服务器从 2 台变 4 台
        assert_eq!(stat.servers, 2);
        assert_eq!(cfg.servers.len(), 4);
        assert_eq!(stat.commands, 1);
        assert_eq!(stat.profiles, 1);

        // 新主机 id = max + 1
        assert_eq!(cfg.servers[2].id, 3);
        assert_eq!(cfg.servers[3].id, 4);

        // 新命令挂到新主机上，id 也是新的
        let new_cmd = cfg.commands.last().unwrap();
        assert_eq!(new_cmd.id, 11);
        assert_eq!(new_cmd.ssh_id, 3);

        // 上传配置的命令引用换成本机 id（Java 只换 commandId，这里三个都换）
        let new_profile = cfg.profiles.last().unwrap();
        assert_eq!(new_profile.ssh_id, 3);
        assert_eq!(new_profile.pre_command_id, Some(11));
        assert_eq!(new_profile.post_command_id, Some(11));

        // 跳板机按 sshIdMap 重映射：原 proxy=1 → 新 id 3
        assert_eq!(cfg.servers[3].proxy, Some(3));
        assert_eq!(stat.proxies, 1);
    }

    #[test]
    fn import_drops_references_it_cannot_remap() {
        let mut cfg = AppConfig::default();
        let bundle = parse_bundle_json(
            r#"{
              "options": {"command": false, "uploadProfile": true, "serverTags": true},
              "version": "1.0",
              "hostInfos": [{
                "server": {"id": 7, "ip": "192.0.2.20", "port": 22, "username": "deploy"},
                "uploadProfiles": [{
                  "name": "p", "sshId": 7, "file": "/a.jar", "location": "/opt",
                  "preCommandId": 99, "postCommandId": 98
                }]
              }]
            }"#,
        )
        .unwrap();
        let stat = apply_bundle(&mut cfg, &bundle).unwrap();
        assert_eq!(stat.commands, 0, "options.command=false 时不导入命令");
        let p = &cfg.profiles[0];
        // 命令没导入，引用必须置空，而不是指向本机别的命令
        assert_eq!(p.pre_command_id, None);
        assert_eq!(p.post_command_id, None);
        // Java 的 maxUploadProfileId() 空列表 orElse(1) → 第一个 id 是 2
        assert_eq!(p.id, 2);
    }

    #[test]
    fn import_twice_creates_duplicates_like_java() {
        let mut cfg = seeded();
        let bundle = bundle_of(&seeded());
        apply_bundle(&mut cfg, &bundle).unwrap();
        apply_bundle(&mut cfg, &bundle).unwrap();
        assert_eq!(cfg.servers.len(), 6, "Easy Deploy 的导入不去重");
    }

    #[test]
    fn encrypted_export_round_trips_through_import() {
        let bundle = bundle_of(&seeded());
        let bytes = bundle_to_encrypted(&bundle, "P@ssw0rd!").unwrap();
        // 文件是纯密文：没有 header，JSON 也不该出现
        assert!(!String::from_utf8_lossy(&bytes).contains("hostInfos"));

        let back = bundle_from_encrypted(&bytes, "P@ssw0rd!").unwrap();
        assert_eq!(back.host_infos.len(), 2);
        assert_eq!(back.summary("x"), bundle.summary("x"));
    }

    #[test]
    fn encrypted_import_rejects_wrong_password() {
        let bytes = bundle_to_encrypted(&bundle_of(&seeded()), "right").unwrap();
        let err = bundle_from_encrypted(&bytes, "wrong").unwrap_err();
        assert!(err.contains("解密失败"), "{err}");
    }

    #[test]
    fn parse_rejects_json_that_is_not_an_export() {
        let err = parse_bundle_json(r#"{"servers":[]}"#).unwrap_err();
        assert!(err.contains("hostInfos"), "{err}");
        let err = parse_bundle_json("not json").unwrap_err();
        assert!(err.contains("不是合法 JSON"), "{err}");
    }

    #[test]
    fn summary_counts_only_what_will_be_imported() {
        let bundle = bundle_of(&seeded());
        let s = bundle.summary("test");
        assert_eq!(s.hosts.len(), 2);
        assert_eq!(s.commands, 1);
        assert_eq!(s.profiles, 1);
        assert_eq!(s.hosts[0].ip, "192.0.2.10");
        assert_eq!(s.hosts[0].username, "deploy");
    }

    const SAMPLE_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<application>
  <component name="SimpleDeployConfig">
    <option name="sshServers">
      <list>
        <SshServer>
          <option name="id" value="1" />
          <option name="uid" value="u-1" />
          <option name="ip" value="192.0.2.10" />
          <option name="port" value="22" />
          <option name="username" value="deploy" />
          <option name="tag" value="生产" />
          <option name="description" value="订单服务" />
          <option name="authType" value="2" />
          <option name="pemPrivateKey" value="~/.ssh/id_rsa" />
        </SshServer>
        <SshServer>
          <option name="id" value="2" />
          <option name="ip" value="192.0.2.11" />
          <option name="port" value="2222" />
          <option name="username" value="deploy" />
          <option name="proxy" value="1" />
          <option name="authType" value="1" />
        </SshServer>
      </list>
    </option>
    <option name="commands">
      <list>
        <Command>
          <option name="id" value="10" />
          <option name="sshId" value="1" />
          <option name="title" value="重启 &amp; 清理" />
          <option name="dir" value="/opt/app" />
          <option name="content" value="systemctl restart app &amp;&amp; rm -f /tmp/a.log" />
          <option name="sharable" value="true" />
        </Command>
      </list>
    </option>
    <option name="uploadProfiles">
      <list>
        <UploadProfile>
          <option name="id" value="20" />
          <option name="sshId" value="1" />
          <option name="name" value="release" />
          <option name="file" value="/local/app.jar" />
          <option name="exclude" value="log;tmp" />
          <option name="location" value="/opt/app" />
          <option name="preCommandId" value="10" />
          <option name="postCommandId" value="10" />
          <option name="selected" value="true" />
          <option name="useUploadPath" value="true" />
        </UploadProfile>
      </list>
    </option>
    <option name="serverTags">
      <list>
        <option value="Default" />
        <option value="生产" />
      </list>
    </option>
  </component>
</application>"#;

    #[test]
    fn xml_migration_groups_entities_under_hosts() {
        let bundle = parse_easy_deploy_xml(SAMPLE_XML).unwrap();
        assert_eq!(bundle.host_infos.len(), 2);
        assert_eq!(bundle.server_tags.as_deref(), Some(&["Default".to_string(), "生产".to_string()][..]));

        let h1 = &bundle.host_infos[0];
        assert_eq!(sv(&h1.server, "ip"), "192.0.2.10");
        assert_eq!(h1.commands.as_ref().unwrap().len(), 1);
        assert_eq!(h1.upload_profiles.as_ref().unwrap().len(), 1);
        // 主机 2 没有命令 / 配置
        assert!(bundle.host_infos[1].commands.as_ref().unwrap().is_empty());
        // XML 实体要反转义
        assert_eq!(sv(&h1.commands.as_ref().unwrap()[0], "title"), "重启 & 清理");
    }

    #[test]
    fn xml_migration_keeps_selected_flag_and_drops_password() {
        let bundle = parse_easy_deploy_xml(SAMPLE_XML).unwrap();
        let mut cfg = AppConfig::default();
        let stat = apply_bundle(&mut cfg, &bundle).unwrap();
        assert_eq!((stat.servers, stat.commands, stat.profiles), (2, 1, 1));

        let p = &cfg.profiles[0];
        // XML 的 selected → JSON 的 isSelected
        assert!(p.selected);
        assert!(p.use_upload_path);
        assert_eq!(p.exclude, "log;tmp");
        assert_eq!(p.pre_command_id, Some(1));
        assert_eq!(p.post_command_id, Some(1));

        // 密码不在 XML 里，迁移后必须为空，等用户重填
        assert!(cfg.servers.iter().all(|s| s.password.is_empty()));
        // 跳板机映射：原 proxy=1 → 新 id 1
        assert_eq!(cfg.servers[1].proxy, Some(1));
        assert_eq!(cfg.servers[1].port, 2222);
    }

    #[test]
    fn xml_without_easy_deploy_nodes_is_rejected() {
        let err = parse_easy_deploy_xml("<application><component name=\"Other\"/></application>").unwrap_err();
        assert!(err.contains("SshServer"), "{err}");
    }

    /// 临时真实验证： FD_REAL_XML=<本机 deploy-helper-settings.xml> cargo test ...
    /// 只读真实文件，断言里不写入任何主机/账号/口令内容。
    #[test]
    fn real_xml_smoke() {
        let Ok(path) = std::env::var("FD_REAL_XML") else { return; };
        let xml = std::fs::read_to_string(&path).expect("read real XML");
        let bundle = parse_easy_deploy_xml(&xml).expect("parse real XML");
        let summary = bundle.summary(&path);
        assert!(!summary.hosts.is_empty(), "no hosts parsed");
        let mut cfg = AppConfig::default();
        let imported = apply_bundle(&mut cfg, &bundle).expect("apply real XML");
        assert_eq!(imported.servers, summary.hosts.len());
        assert_eq!(imported.commands, summary.commands);
        assert_eq!(imported.profiles, summary.profiles);
        for s in &cfg.servers {
            assert!(s.password.is_empty(), "login password must not be imported");
        }
        println!(
            "REAL_XML_OK hosts={} commands={} profiles={}",
            summary.hosts.len(), summary.commands, summary.profiles
        );
    }

    /// 临时真实验证：导入 Easy Deploy 自己导出的加密件。
    /// `FD_REAL_JSON=<EasyDeploy@x.y.z.json> FD_REAL_PASSWORD=123 cargo test real_json_smoke -- --nocapture`
    /// 只读真实文件；口令与主机信息只在环境变量/内存里，不进断言文案。
    #[test]
    fn real_json_smoke() {
        let Ok(path) = std::env::var("FD_REAL_JSON") else { return; };
        let password = std::env::var("FD_REAL_PASSWORD").expect("FD_REAL_PASSWORD");
        let bytes = std::fs::read(&path).expect("read real export");

        // 1) 解密：口令错会在这里失败
        let plain = decrypt(&bytes, &password).expect("decrypt real export");
        let text = String::from_utf8(plain).expect("plaintext is UTF-8");
        assert!(text.contains("hostInfos"), "not an Easy Deploy export");
        println!("REAL_JSON_PLAIN_LEN={}", text.len());

        // 2) 解析 + 统计
        let bundle = parse_bundle_json(&text).expect("parse real export");
        let summary = bundle.summary(&path);
        println!(
            "REAL_JSON_OK version={} hosts={} commands={} profiles={}",
            summary.version, summary.hosts.len(), summary.commands, summary.profiles
        );
        for h in &summary.hosts {
            println!(
                "  host {}@{}:{} tag={:?} cmds={} profiles={}",
                h.username, h.ip, h.port, h.tag, h.commands, h.profiles
            );
        }

        // 3) 落到空配置：id 重新编号，登录密码不随文件带过来
        let mut cfg = AppConfig::default();
        let imported = apply_bundle(&mut cfg, &bundle).expect("apply real export");
        assert_eq!(imported.servers, summary.hosts.len());
        assert_eq!(imported.commands, summary.commands);
        assert_eq!(imported.profiles, summary.profiles);
        for s in &cfg.servers {
            assert!(s.password.is_empty(), "login password must not be imported");
        }

        // 4) 导出往返：同一份 bundle 重新加密 → 再解密 → 结构不变
        let again = bundle_to_encrypted(&bundle, &password).expect("re-encrypt");
        let round = bundle_from_encrypted(&again, &password).expect("re-decrypt");
        assert_eq!(round.host_infos.len(), bundle.host_infos.len());
        assert_eq!(round.summary("round").commands, summary.commands);

        // 5) 口令必须真的起作用：换一个口令解不开
        assert!(decrypt(&bytes, "not-the-password").is_err(), "wrong password must fail");
        println!("REAL_JSON_ROUNDTRIP_OK");
    }
}
