//! 领域模型：逐字段对齐 easy-deploy 源码取证结果（见任务目标书 §2.2 / REA 复核报告 §3）。
//! 所有类型可序列化，供 storage 持久化；敏感字段只存 secret 引用名，不存明文。
//!
//! 兼容性约定：新增字段一律加 `#[serde(default)]`，旧版本配置可无损读取（v1 -> v2 升级路径）。

use serde::{Deserialize, Serialize};

/// 认证方式：对齐 easy-deploy enums/AuthType（1=密码, 2=私钥）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AuthType {
    /// 密码认证（process 模式无 TTY，无法交互输入；保留供 Agent 模式使用）
    #[default]
    Password = 1,
    /// 私钥认证（process 模式主推）
    PemPrivateKey = 2,
}

impl AuthType {
    pub fn from_code(code: i32) -> Self {
        match code {
            2 => AuthType::PemPrivateKey,
            _ => AuthType::Password,
        }
    }
    pub fn code(self) -> i32 {
        self as i32
    }
    /// 对齐 easy-deploy SshServer.needPassword()
    pub fn need_password(self) -> bool {
        matches!(self, AuthType::Password)
    }
    /// 下拉选项（UI 层用）
    pub fn label(self) -> &'static str {
        match self {
            AuthType::Password => "密码",
            AuthType::PemPrivateKey => "私钥",
        }
    }
}

/// 服务器配置：对齐 easy-deploy ssh/SshServer.java。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SshServer {
    pub id: u32,
    pub uid: String,
    pub ip: String,
    pub port: u16,
    pub username: String,
    pub auth_type: AuthType,
    /// 私钥文件路径（默认 ~/.ssh/id_rsa）。明文路径可存，密钥内容绝不存。
    pub pem_private_key: String,
    /// 跳板机 id（对齐 proxy 字段）：Some 时 ssh 加 `-J`，对齐 F10 代理链
    #[serde(default)]
    pub proxy: Option<u32>,
    pub tag: String,
    pub description: String,
    /// 判定命令成功的退出码，默认 0（对齐 successCommandExitCode）
    pub success_command_exit_code: i32,
    /// 私钥 passphrase 的 secret 名（对齐 easy-deploy passphrase）。
    /// 只存名字，值由 host::secret_set 保管；process 模式无法消费，Agent 模式使用。
    #[serde(default)]
    pub passphrase_secret: Option<String>,
    /// 登录密码（对齐 easy-deploy SshServer.password）。
    /// 只存在插件私有 storage 里，导出配置时脱敏；进程模式经 sshpass/plink 消费。
    #[serde(default)]
    pub password: String,
}

impl SshServer {
    pub fn new(id: u32, ip: impl Into<String>, username: impl Into<String>) -> Self {
        let ip = ip.into();
        Self {
            uid: format!("server-{id}-{ip}"),
            id,
            ip,
            port: 22,
            username: username.into(),
            auth_type: AuthType::PemPrivateKey,
            pem_private_key: "~/.ssh/id_rsa".into(),
            proxy: None,
            tag: String::new(),
            description: String::new(),
            success_command_exit_code: 0,
            passphrase_secret: None,
            password: String::new(),
        }
    }
    /// 对齐 SshServer.isCommandSuccess(int)
    pub fn is_command_success(&self, exit_code: i32) -> bool {
        exit_code == self.success_command_exit_code
    }
    /// `user@ip`，供 ssh/scp/rsync 目标串使用
    pub fn target(&self) -> String {
        format!("{}@{}", self.username, self.ip)
    }
    /// `user@ip:port`，用于树视图与提示文案
    pub fn endpoint(&self) -> String {
        format!("{}@{}:{}", self.username, self.ip, self.port)
    }
    /// 分组名（空 tag 归入「未分组」）
    pub fn group(&self) -> &str {
        let t = self.tag.trim();
        if t.is_empty() {
            "未分组"
        } else {
            t
        }
    }
    /// 展示名：优先 description，其次 ip
    pub fn display(&self) -> String {
        let d = self.description.trim();
        if d.is_empty() {
            self.endpoint()
        } else {
            format!("{d} ({})", self.endpoint())
        }
    }
    pub fn has_secret_passphrase(&self) -> bool {
        self.passphrase_secret.as_ref().map(|s| !s.trim().is_empty()).unwrap_or(false)
    }
    /// 是否配了可用密码（密码认证方式 + 非空密码）
    pub fn has_password(&self) -> bool {
        self.auth_type.need_password() && !self.password.is_empty()
    }
}

/// 命令配置：对齐 easy-deploy model/Command.java。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub id: u32,
    pub uid: String,
    pub ssh_id: u32,
    pub title: String,
    /// 工作目录
    pub dir: String,
    /// 命令内容（可多行）
    pub content: String,
    /// 是否可分享（对齐 sharable）
    pub sharable: bool,
}

impl Command {
    pub fn new(id: u32, ssh_id: u32, title: impl Into<String>) -> Self {
        Self {
            uid: format!("command-{id}"),
            id,
            ssh_id,
            title: title.into(),
            dir: String::new(),
            content: String::new(),
            sharable: false,
        }
    }
    /// 对齐 Command.generateCmdLine()：cd {dir}; {content}
    /// override_dir 非空时替换工作目录（对齐 useUploadPath）
    pub fn generate_cmd_line(&self, override_dir: Option<&str>) -> String {
        let working_dir = match override_dir {
            Some(d) if !d.trim().is_empty() => d,
            _ => &self.dir,
        };
        format!("cd {}; {}", working_dir, self.content)
    }
    /// 一行摘要（树视图 / 选择器用）
    pub fn summary(&self) -> String {
        let first = self.content.lines().next().unwrap_or("").trim();
        let more = if self.content.lines().count() > 1 { " …" } else { "" };
        format!("{first}{more}")
    }
}

/// 上传配置：对齐 easy-deploy model/UploadProfile.java。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadProfile {
    pub id: u32,
    pub uid: String,
    pub name: String,
    pub ssh_id: u32,
    /// 本地路径，多个用 '\n' 分隔（对齐 Constant.LOCAL_FILE_SEPARATOR）
    pub file: String,
    /// 上传时排除的后缀名（对齐 exclude 字段，注意是后缀过滤非 glob）
    pub exclude: String,
    /// 排除/包含模式（对齐 easy-deploy RegexFileFilter；支持 glob：*.log、target/**）
    #[serde(default)]
    pub pattern: String,
    /// 远端目标目录
    pub location: String,
    pub command_id: Option<u32>,
    pub pre_command_id: Option<u32>,
    pub post_command_id: Option<u32>,
    /// 是否用上传路径作为命令执行目录
    pub use_upload_path: bool,
    /// 上传前是否在远端 mkdir -p（对齐 1.3.4.1 修复的「远程目录自动创建」）
    #[serde(default = "default_true")]
    pub create_remote_dir: bool,
    pub selected: bool,
}

fn default_true() -> bool {
    true
}

impl UploadProfile {
    pub fn new(id: u32, ssh_id: u32, name: impl Into<String>) -> Self {
        Self {
            uid: format!("profile-{id}"),
            id,
            name: name.into(),
            ssh_id,
            file: String::new(),
            exclude: String::new(),
            pattern: String::new(),
            location: String::new(),
            command_id: None,
            pre_command_id: None,
            post_command_id: None,
            use_upload_path: false,
            create_remote_dir: true,
            selected: false,
        }
    }
    /// 按 '\n' 拆分多路径，过滤空行
    pub fn local_paths(&self) -> Vec<String> {
        self.file
            .split('\n')
            .map(|s| s.trim())
            // Easy Deploy 允许单项写成「路径::1」，表示这一项按正则匹配文件名。
            // 我们只取路径部分（`::` 不会出现在 Windows/Unix 路径里），
            // 正则标记不能当文件名传给 scp，否则会传一个叫 `app::1` 的怪文件。
            .map(|s| s.split("::").next().unwrap_or(s).trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
    /// 是否配置了前后置/主命令（树视图展示用）
    pub fn command_hint(&self) -> String {
        let mut parts = Vec::new();
        if self.pre_command_id.is_some() {
            parts.push("前置");
        }
        if self.command_id.is_some() {
            parts.push("主");
        }
        if self.post_command_id.is_some() {
            parts.push("后置");
        }
        if parts.is_empty() {
            "无命令".into()
        } else {
            parts.join("+")
        }
    }
}

/// 部署配置：对齐 easy-deploy model/DeployProfile.java，序列化为 active@sshId@profileId。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeployProfile {
    pub active: bool,
    pub ssh_id: u32,
    pub profile_id: u32,
}

impl DeployProfile {
    pub fn new(active: bool, ssh_id: u32, profile_id: u32) -> Self {
        Self { active, ssh_id, profile_id }
    }
    /// 对齐 DeployProfile.toString()
    pub fn serialize(&self) -> String {
        format!(
            "{}@{}@{}",
            if self.active { 1 } else { 0 },
            self.ssh_id,
            self.profile_id
        )
    }
    /// 对齐 DeployProfile.resolveProfile()：兼容 "sshId@profileId"（默认 active=1）
    pub fn parse(s: &str) -> Result<Self, String> {
        let parts: Vec<&str> = s.split('@').collect();
        match parts.len() {
            2 => Ok(Self::new(
                true,
                parts[0].parse().map_err(|_| "invalid sshId")?,
                parts[1].parse().map_err(|_| "invalid profileId")?,
            )),
            3 => Ok(Self::new(
                parts[0].parse::<i32>().map_err(|_| "invalid active")? == 1,
                parts[1].parse().map_err(|_| "invalid sshId")?,
                parts[2].parse().map_err(|_| "invalid profileId")?,
            )),
            _ => Err(format!("expected 'active@sshId@profileId' or 'sshId@profileId', got {s:?}")),
        }
    }
}

/// 全局设置：对齐 easy-deploy model/PluginSetting.java。
/// 值来自宿主设置页（host::setting_*），此处只是类型化视图，便于纯函数测试。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginSetting {
    pub transfer_mode: TransferMode,
    pub heartbeat_interval: u32,
    pub ssh_keepalive: bool,
    /// 传输工具程序名，由 process: capability 授权
    pub ssh_program: String,
    pub scp_program: String,
    pub rsync_program: String,
    /// 连接超时（秒），对齐 ConnectTimeout
    pub connect_timeout: u32,
    /// 单条命令超时（秒），超过后由宿主杀掉进程
    pub command_timeout: u32,
    /// 上传前自动创建远端目录（对齐 1.3.4.1）
    pub auto_create_remote_dir: bool,
    /// 部署时自动弹出输出面板
    pub reveal_output: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TransferMode {
    #[default]
    Scp = 1,
    Rsync = 2,
}

impl TransferMode {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "rsync" => TransferMode::Rsync,
            _ => TransferMode::Scp,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            TransferMode::Scp => "scp",
            TransferMode::Rsync => "rsync",
        }
    }
}

impl Default for PluginSetting {
    fn default() -> Self {
        Self {
            transfer_mode: TransferMode::Scp,
            heartbeat_interval: 30,
            ssh_keepalive: true,
            ssh_program: "ssh".into(),
            scp_program: "scp".into(),
            rsync_program: "rsync".into(),
            connect_timeout: 10,
            command_timeout: 60,
            auto_create_remote_dir: true,
            reveal_output: true,
        }
    }
}

impl PluginSetting {
    /// 取传输程序名（对齐 transport_program）
    pub fn transfer_program(&self) -> &str {
        match self.transfer_mode {
            TransferMode::Scp => &self.scp_program,
            TransferMode::Rsync => &self.rsync_program,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_type_roundtrip() {
        assert_eq!(AuthType::from_code(1), AuthType::Password);
        assert_eq!(AuthType::from_code(2), AuthType::PemPrivateKey);
        assert_eq!(AuthType::from_code(99).code(), 1); // 未知视作密码，对齐 needPassword(null)
        assert!(AuthType::Password.need_password());
        assert!(!AuthType::PemPrivateKey.need_password());
    }

    #[test]
    fn command_generate_line_and_override() {
        let mut cmd = Command::new(1, 1, "t");
        cmd.dir = "/home/app".into();
        cmd.content = "systemctl restart app".into();
        assert_eq!(cmd.generate_cmd_line(None), "cd /home/app; systemctl restart app");
        assert_eq!(cmd.generate_cmd_line(Some("/upload")), "cd /upload; systemctl restart app");
        assert_eq!(cmd.generate_cmd_line(Some("  ")), "cd /home/app; systemctl restart app");
    }

    #[test]
    fn upload_profile_multi_paths() {
        let mut p = UploadProfile::new(1, 1, "p");
        p.file = "/a/target/app.jar\n  /b/conf \n\n".into();
        assert_eq!(p.local_paths(), vec!["/a/target/app.jar", "/b/conf"]);
        assert!(p.create_remote_dir);
        assert_eq!(p.command_hint(), "无命令");
    }

    #[test]
    fn deploy_profile_serialize_and_parse() {
        let p = DeployProfile::new(true, 2, 3);
        assert_eq!(p.serialize(), "1@2@3");
        assert_eq!(DeployProfile::parse("1@2@3").unwrap(), p);
        assert_eq!(DeployProfile::parse("2@3").unwrap(), DeployProfile::new(true, 2, 3));
        assert!(DeployProfile::parse("bad").is_err());
    }

    #[test]
    fn server_success_exit_code_and_group() {
        let mut s = SshServer::new(1, "10.0.0.1", "root");
        assert!(s.is_command_success(0));
        assert!(!s.is_command_success(1));
        s.success_command_exit_code = 127; // 某些服务器约定
        assert!(s.is_command_success(127));
        assert_eq!(s.target(), "root@10.0.0.1");
        assert_eq!(s.endpoint(), "root@10.0.0.1:22");
        assert_eq!(s.group(), "未分组");
        s.tag = " 生产 ".into();
        assert_eq!(s.group(), "生产");
        assert_eq!(s.display(), "root@10.0.0.1:22");
        s.description = "订单服务".into();
        assert_eq!(s.display(), "订单服务 (root@10.0.0.1:22)");
    }

    #[test]
    fn old_config_without_new_fields_still_loads() {
        // v1 配置文件（无 pattern / create_remote_dir / passphrase_secret）
        let v1 = r#"{"id":1,"uid":"server-1-h","ip":"h","port":22,"username":"u",
            "auth_type":"PemPrivateKey","pem_private_key":"~/.ssh/id_rsa","proxy":null,
            "tag":"","description":"","success_command_exit_code":0}"#;
        let s: SshServer = serde_json::from_str(v1).unwrap();
        assert!(s.passphrase_secret.is_none());

        let p1 = r#"{"id":1,"uid":"profile-1","name":"p","ssh_id":1,"file":"/a","exclude":"",
            "location":"/opt","command_id":null,"pre_command_id":null,"post_command_id":null,
            "use_upload_path":false,"selected":false}"#;
        let p: UploadProfile = serde_json::from_str(p1).unwrap();
        assert_eq!(p.pattern, "");
        assert!(p.create_remote_dir); // 缺省为 true，保持旧行为
    }

    #[test]
    fn setting_transfer_program_switches() {
        let mut s = PluginSetting::default();
        assert_eq!(s.transfer_program(), "scp");
        s.transfer_mode = TransferMode::Rsync;
        assert_eq!(s.transfer_program(), "rsync");
        assert_eq!(TransferMode::from_str_loose("RSYNC"), TransferMode::Rsync);
        assert_eq!(TransferMode::from_str_loose("scp"), TransferMode::Scp);
        assert_eq!(TransferMode::from_str_loose("whatever"), TransferMode::Scp);
    }
}
