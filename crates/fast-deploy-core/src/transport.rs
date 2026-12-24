//! 传输层抽象：领域层只依赖此 trait，不关心底层是 ssh 进程还是 HTTP Agent。
//! 这是预留 VS Code / WinC / Agent 模式的关键接口（任务目标书 D1）。

use crate::filter::FilterSpec;
use crate::model::{AuthType, PluginSetting, SshServer, TransferMode, UploadProfile};

/// 领域层错误类型
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeployError {
    Denied(String),        // capability 未授权
    Process(String),       // 外部程序执行失败
    Config(String),        // 配置错误
    Cancelled,             // 用户取消
    Io(String),            // 文件/路径问题
    Unsupported(String),   // 当前传输通道不支持该操作
}

impl std::fmt::Display for DeployError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeployError::Denied(c) => write!(f, "缺少权限：{c}（请在 设置 › 插件 中授权）"),
            DeployError::Process(m) => write!(f, "命令执行失败：{m}"),
            DeployError::Config(m) => write!(f, "配置错误：{m}"),
            DeployError::Cancelled => write!(f, "已取消"),
            DeployError::Io(m) => write!(f, "文件错误：{m}"),
            DeployError::Unsupported(m) => write!(f, "当前模式不支持：{m}"),
        }
    }
}

/// 命令执行规格
#[derive(Debug, Clone, PartialEq)]
pub struct CommandSpec {
    pub dir: String,
    pub content: String,
}

impl CommandSpec {
    pub fn new(dir: impl Into<String>, content: impl Into<String>) -> Self {
        Self { dir: dir.into(), content: content.into() }
    }
    /// 生成 shell 命令：cd {dir}; {content}（dir 为空时只跑 content；dir 含空格时自动加引号）
    pub fn shell_line(&self) -> String {
        if self.dir.trim().is_empty() {
            self.content.clone()
        } else {
            format!("cd {}; {}", shell_quote(self.dir.trim()), self.content)
        }
    }
}

/// 远端 shell 参数转义：只在必要时加单引号，避免把正常路径变成带引号的怪东西。
/// 单引号内部的字面量用 `'\''` 拼接，符合 POSIX sh 语义。
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let needs = s
        .chars()
        .any(|c| c.is_whitespace() || "'\"$&|;<>()`*?[]{}!#~\\".contains(c));
    if !needs {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// 上传请求
#[derive(Debug, Clone, PartialEq)]
pub struct UploadRequest {
    pub local_paths: Vec<String>,
    pub remote_dir: String,
    pub filter: FilterSpec,
    /// 上传前是否先在远端 mkdir -p
    pub create_remote_dir: bool,
}

impl UploadRequest {
    /// 从 UploadProfile 构建请求，自动拆分多路径与解析过滤规则
    pub fn from_profile(profile: &UploadProfile) -> Self {
        Self {
            local_paths: profile.local_paths(),
            remote_dir: profile.location.clone(),
            filter: FilterSpec::parse(&profile.exclude, &profile.pattern),
            create_remote_dir: profile.create_remote_dir,
        }
    }
    /// 某个本地路径是否被排除
    pub fn is_excluded(&self, path: &str) -> bool {
        self.filter.is_excluded(path)
    }
}

/// 命令执行结果
#[derive(Debug, Clone, PartialEq)]
pub struct CmdResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdResult {
    pub fn ok_empty() -> Self {
        Self { exit_code: 0, stdout: String::new(), stderr: String::new() }
    }
}

/// 连接测试结果
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub success: bool,
    pub message: String,
}

/// 传输报告
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransferReport {
    pub files_transferred: u32,
    pub files_skipped: u32,
    pub bytes_hint: u64,
}

/// 远端目录项（远程文件浏览用，对齐 easy-deploy SFTP 面板的数据源）
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// rwxr-xr-x 形式
    pub mode: String,
}

impl RemoteEntry {
    /// 是否是 "." / ".." 这类伪目录项
    pub fn is_dot(&self) -> bool {
        self.name == "." || self.name == ".."
    }
}

/// 日志输出 sink：宿主层实现（IDE 通知/输出面板 + webview 实时消息）
pub trait LogSink {
    fn info(&mut self, msg: &str);
    fn error(&mut self, msg: &str);

    /// 字节级进度（done/total）；宿主实现会同步推进任务行百分比，默认忽略
    fn progress(&mut self, _done: u64, _total: Option<u64>, _message: &str) {}

    /// 可原地刷新的进度行：同一 `id` 的多次推进在 UI 中合并为一条动态行。
    /// 默认退化为「普通日志 + 进度上报」，不改变未适配宿主的既有行为。
    fn progress_row(&mut self, _id: &str, done: u64, total: Option<u64>, message: &str) {
        self.info(message);
        self.progress(done, total, message);
    }

    /// 进度终态：`done` / `failed` / `cancelled`。必须保留当前百分比，不清零
    fn progress_state(&mut self, _state: &str) {}

    /// 心跳：长时间无输出时续期宿主任务预算，默认忽略
    fn heartbeat(&mut self) {}
}

/// 空日志 sink，用于测试
#[derive(Default)]
pub struct NoopLog;
impl LogSink for NoopLog {
    fn info(&mut self, _msg: &str) {}
    fn error(&mut self, _msg: &str) {}
}

/// 部署传输抽象。领域层只面向此 trait 编程。
/// 前 3 个方法是 MVP 必需；后 4 个是 easy-deploy 的 ISshService 能力补齐，
/// 不支持的通道返回 `Unsupported`（便于 VS Code/WinC/Agent 分阶段实现）。
pub trait DeployTransport {
    /// 测试服务器连通性
    fn check_connection(&self, server: &SshServer) -> Result<Status, DeployError>;
    /// 执行远程命令
    fn exec(
        &self,
        server: &SshServer,
        spec: &CommandSpec,
        log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError>;
    /// 上传文件或目录
    fn upload(
        &self,
        server: &SshServer,
        req: &UploadRequest,
        log: &mut dyn LogSink,
    ) -> Result<TransferReport, DeployError>;

    /// 对齐 ISshService.isDirExist + upload(createRemoteDir)：确保远端目录存在
    fn ensure_dir(
        &self,
        _server: &SshServer,
        _dir: &str,
        _log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        Err(DeployError::Unsupported("ensure_dir".into()))
    }

    /// 对齐 ISshService.download：从远端拉取文件/目录
    fn download(
        &self,
        _server: &SshServer,
        _remote: &str,
        _local_dir: &str,
        _log: &mut dyn LogSink,
    ) -> Result<TransferReport, DeployError> {
        Err(DeployError::Unsupported("download".into()))
    }

    /// 对齐 SFTP 面板的「修改权限」
    fn chmod(
        &self,
        _server: &SshServer,
        _remote: &str,
        _mode: &str,
        _log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        Err(DeployError::Unsupported("chmod".into()))
    }

    /// 对齐 SFTP 面板的目录浏览
    fn list_dir(
        &self,
        _server: &SshServer,
        _dir: &str,
        _log: &mut dyn LogSink,
    ) -> Result<Vec<RemoteEntry>, DeployError> {
        Err(DeployError::Unsupported("list_dir".into()))
    }
}

/// 根据 setting 选择传输程序名（纯函数便于测试）
pub fn transfer_program(setting: &PluginSetting) -> &str {
    match setting.transfer_mode {
        TransferMode::Scp => &setting.scp_program,
        TransferMode::Rsync => &setting.rsync_program,
    }
}

/// 构建 ssh 公共参数（对齐 easy-deploy：私钥认证 + 跳板机 + 超时）
/// - 私钥：`-i <key>`
/// - 跳板机：`-J user@ip:port`（对齐 F10 代理链，`proxy` 字段指向同配置内的另一台服务器）
/// - keepalive：`-o ServerAliveInterval=N`
pub fn ssh_common_args(server: &SshServer, setting: &PluginSetting, proxy: Option<&SshServer>) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    match server.auth_type {
        AuthType::PemPrivateKey => {
            args.push("-o".into());
            args.push("BatchMode=yes".into()); // 禁止交互式询问，避免无 TTY 时挂死
            args.push("-o".into());
            args.push("StrictHostKeyChecking=accept-new".into());
            args.push("-i".into());
            args.push(expand_tilde(&server.pem_private_key));
        }
        AuthType::Password => {
            // 密码认证：不设 BatchMode（BatchMode 会禁用密码提示，askpass 就拿不到机会），
            // 限定只走密码/键盘交互，避免先尝试公钥再失败重试。
            args.push("-o".into());
            args.push("StrictHostKeyChecking=accept-new".into());
            args.push("-o".into());
            args.push("PreferredAuthentications=password,keyboard-interactive".into());
            args.push("-o".into());
            args.push("PubkeyAuthentication=no".into());
            args.push("-o".into());
            args.push("NumberOfPasswordPrompts=1".into());
            args.push("-o".into());
            args.push("PasswordAuthentication=yes".into());
        }
    }
    args.push("-o".into());
    args.push(format!("ConnectTimeout={}", setting.connect_timeout.max(1)));
    if setting.ssh_keepalive && setting.heartbeat_interval > 0 {
        args.push("-o".into());
        args.push(format!("ServerAliveInterval={}", setting.heartbeat_interval));
    }
    if let Some(p) = proxy {
        let mut jump = p.target();
        if p.port != 22 {
            jump = format!("{jump}:{}", p.port);
        }
        if p.auth_type == AuthType::PemPrivateKey && !p.pem_private_key.trim().is_empty() {
            // ProxyJump 的私钥通过 -o ProxyJump 无法单独指定，改用 ProxyCommand 兼容写法
            args.push("-o".into());
            args.push(format!(
                "ProxyCommand=ssh -W %h:%p -i {} -p {} -o BatchMode=yes {}",
                expand_tilde(&p.pem_private_key),
                if p.port == 22 { 22 } else { p.port },
                jump
            ));
        } else {
            args.push("-J".into());
            args.push(jump);
        }
    }
    args.push("-p".into());
    args.push(server.port.to_string());
    args
}

/// 展开 ~ 前缀（进程在宿主侧运行，ssh 自身也会展开；此处仅在拼接 ProxyCommand 时用）
pub fn expand_tilde(path: &str) -> String {
    // 沙箱无法读取宿主 HOME，保留 ~ 交给 ssh 自己展开（OpenSSH 支持）
    path.to_string()
}

/// 校验服务器配置是否足以建立连接
pub fn validate_server(server: &SshServer) -> Result<(), DeployError> {
    if server.ip.trim().is_empty() {
        return Err(DeployError::Config("主机地址不能为空".into()));
    }
    if server.username.trim().is_empty() {
        return Err(DeployError::Config("用户名不能为空".into()));
    }
    if server.port == 0 {
        return Err(DeployError::Config("端口无效".into()));
    }
    match server.auth_type {
        AuthType::Password => {
            if server.password.is_empty() {
                return Err(DeployError::Config(
                    "密码认证需要在服务器配置里填写登录密码".into(),
                ));
            }
        }
        AuthType::PemPrivateKey => {
            if server.pem_private_key.trim().is_empty() {
                return Err(DeployError::Config("私钥路径不能为空".into()));
            }
        }
    }
    Ok(())
}

/// 解析 `ls -la` / `sftp` 风格输出为目录项（纯函数，便于单测）
/// 兼容两种行：
/// - `drwxr-xr-x 2 root root 4096 Jan  1 10:00 conf`
/// - `-rw-r--r-- 1 root root 1024 Jan  1 10:00 app.jar`
pub fn parse_ls_output(text: &str) -> Vec<RemoteEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with("total ") {
            continue;
        }
        let mut it = line.split_whitespace();
        let Some(mode) = it.next() else { continue };
        if mode.len() < 10 {
            continue;
        }
        let is_dir = mode.starts_with('d');
        let is_link = mode.starts_with('l');
        // 字段顺序：mode links owner group size month day time name
        let _links = it.next();
        let _owner = it.next();
        let _group = it.next();
        let Some(size) = it.next() else { continue };
        let _ = it.next(); // 月
        let _ = it.next(); // 日
        let _ = it.next(); // 时间/年
        let name: Vec<&str> = it.collect();
        if name.is_empty() {
            continue;
        }
        let mut name = name.join(" ");
        if is_link {
            // `link -> target`，取链接名
            if let Some((link, _)) = name.split_once(" -> ") {
                name = link.to_string();
            }
        }
        out.push(RemoteEntry {
            name,
            is_dir,
            size: size.parse().unwrap_or(0),
            mode: mode.to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_request_filters_by_suffix() {
        let mut p = UploadProfile::new(1, 1, "p");
        p.file = "/a/app.jar\n/b/*.log".into();
        p.exclude = "log".into();
        let req = UploadRequest::from_profile(&p);
        assert!(!req.is_excluded("/a/app.jar"));
        assert!(req.is_excluded("/b/debug.log"));
    }

    #[test]
    fn upload_request_filters_by_pattern() {
        let mut p = UploadProfile::new(1, 1, "p");
        p.pattern = "node_modules, **/tmp/*".into();
        let req = UploadRequest::from_profile(&p);
        assert!(req.is_excluded("web/node_modules/x.js"));
        assert!(req.is_excluded("a/tmp/cache.dat"));
        assert!(!req.is_excluded("web/src/main.js"));
    }

    #[test]
    fn validate_server_requires_private_key() {
        let mut s = SshServer::new(1, "1.2.3.4", "root");
        assert!(validate_server(&s).is_ok());
        s.auth_type = AuthType::Password;
        let err = validate_server(&s).unwrap_err();
        assert!(matches!(err, DeployError::Config(_)));
        s.auth_type = AuthType::PemPrivateKey;
        s.pem_private_key = "  ".into();
        assert!(validate_server(&s).is_err());
        s.pem_private_key = "~/.ssh/id_rsa".into();
        s.port = 0;
        assert!(validate_server(&s).is_err());
    }

    #[test]
    fn command_spec_shell_line() {
        assert_eq!(CommandSpec::new("/opt/app", "ls -la").shell_line(), "cd /opt/app; ls -la");
        assert_eq!(CommandSpec::new("", "ls").shell_line(), "ls");
        // 含空格的目录必须加引号，否则 cd 会拆成两个参数
        assert_eq!(
            CommandSpec::new("/opt/my app", "ls").shell_line(),
            "cd '/opt/my app'; ls"
        );
    }

    #[test]
    fn shell_quote_only_when_needed() {
        assert_eq!(shell_quote("/opt/app"), "/opt/app");
        assert_eq!(shell_quote("my dir"), "'my dir'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn ssh_args_include_timeout_keepalive_and_proxy() {
        let s = SshServer::new(1, "10.0.0.9", "deploy");
        let mut setting = PluginSetting::default();
        setting.connect_timeout = 7;
        let args = ssh_common_args(&s, &setting, None);
        assert!(args.contains(&"ConnectTimeout=7".to_string()));
        assert!(args.contains(&"ServerAliveInterval=30".to_string()));
        assert!(args.contains(&"10.0.0.9".to_string()) == false); // target 由调用方追加
        assert!(args.contains(&"22".to_string()));

        let mut jump = SshServer::new(2, "1.1.1.1", "ops");
        jump.port = 2222;
        jump.pem_private_key = "~/.ssh/jump".into();
        let args = ssh_common_args(&s, &setting, Some(&jump));
        let proxy = args.iter().find(|a| a.starts_with("ProxyCommand=")).expect("proxy command");
        assert!(proxy.contains("ops@1.1.1.1"));
        assert!(proxy.contains("~/.ssh/jump"));
    }

    #[test]
    fn ssh_args_skip_key_for_password_auth() {
        let mut s = SshServer::new(1, "h", "u");
        s.auth_type = AuthType::Password;
        let args = ssh_common_args(&s, &PluginSetting::default(), None);
        assert!(!args.contains(&"-i".to_string()));
        assert!(args.contains(&"-o".to_string()));
    }

    #[test]
    fn parse_ls_handles_dirs_files_and_links() {
        let text = "\
total 12
drwxr-xr-x 2 root root 4096 Jan  1 10:00 conf
-rw-r--r-- 1 root root 1024 Jan  1 10:00 app.jar
lrwxrwxrwx 1 root root    5 Jan  1 10:00 current -> releases/1
";
        let items = parse_ls_output(text);
        assert_eq!(items.len(), 3);
        assert!(items[0].is_dir);
        assert_eq!(items[0].name, "conf");
        assert_eq!(items[1].size, 1024);
        assert_eq!(items[2].name, "current");
    }

    #[test]
    fn default_trait_methods_report_unsupported() {
        struct Minimal;
        impl DeployTransport for Minimal {
            fn check_connection(&self, _s: &SshServer) -> Result<Status, DeployError> {
                Ok(Status { success: true, message: "OK".into() })
            }
            fn exec(&self, _s: &SshServer, _c: &CommandSpec, _l: &mut dyn LogSink) -> Result<CmdResult, DeployError> {
                Ok(CmdResult::ok_empty())
            }
            fn upload(&self, _s: &SshServer, _r: &UploadRequest, _l: &mut dyn LogSink) -> Result<TransferReport, DeployError> {
                Ok(TransferReport::default())
            }
        }
        let t = Minimal;
        let s = SshServer::new(1, "h", "u");
        let mut log = NoopLog;
        assert!(matches!(t.list_dir(&s, "/", &mut log), Err(DeployError::Unsupported(_))));
        assert!(matches!(t.download(&s, "/a", "/b", &mut log), Err(DeployError::Unsupported(_))));
        assert!(matches!(t.chmod(&s, "/a", "755", &mut log), Err(DeployError::Unsupported(_))));
        assert!(matches!(t.ensure_dir(&s, "/a", &mut log), Err(DeployError::Unsupported(_))));
    }

    #[test]
    fn filter_spec_from_profile_is_shared() {
        let mut p = UploadProfile::new(1, 1, "p");
        p.exclude = "log".into();
        p.pattern = "*.tmp".into();
        let req = UploadRequest::from_profile(&p);
        assert!(req.filter.is_excluded("a/b.log"));
        assert!(req.filter.is_excluded("c.tmp"));
        assert!(!req.filter.is_excluded("d.jar"));
    }

    #[test]
    fn transfer_program_follows_mode() {
        let mut setting = PluginSetting::default();
        assert_eq!(transfer_program(&setting), "scp");
        setting.transfer_mode = TransferMode::Rsync;
        assert_eq!(transfer_program(&setting), "rsync");
    }

    #[test]
    fn unused_filter_helper_still_exported() {
        assert!(crate::filter::glob_match("a*", "abc"));
    }
}
