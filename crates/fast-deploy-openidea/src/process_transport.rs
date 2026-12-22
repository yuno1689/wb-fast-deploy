//! ProcessTransport：通过 process: 能力调用系统 ssh/scp/rsync 实现部署与远端操作。
//! 沙箱无原生 socket，这是 MVP 唯一可行的通道（任务目标书 D1）。
//!
//! 能力对齐 easy-deploy 的 ISshService：isValid / execute / upload / download / isDirExist。
//! 跳板机通过 -J/ProxyJump 实现（对齐 F10 代理链，不拼装本地 shell 命令）。

use fast_deploy_core::{
    model::PluginSetting,
    transport::{
        jump_target, parse_ls_output, rsync_tunnel, shell_quote, ssh_common_args, transfer_program,
        validate_operand, validate_server,
    },
    CmdResult, CommandSpec, DeployError, DeployTransport, LogSink, RemoteEntry, SshServer, Status,
    TransferReport, UploadRequest,
};
use openidea_plugin::host;

/// 从宿主设置页读取全部设置（每次执行前读一次，改设置立即生效）
pub fn load_setting() -> PluginSetting {
    let mut s = PluginSetting::default();
    if let Some(v) = host::setting_string("TransferMode") {
        s.transfer_mode = fast_deploy_core::TransferMode::from_str_loose(&v);
    }
    if let Some(v) = host::setting_string("SshProgram") {
        if !v.trim().is_empty() {
            s.ssh_program = v.trim().to_string();
        }
    }
    if let Some(v) = host::setting_string("ScpProgram") {
        if !v.trim().is_empty() {
            s.scp_program = v.trim().to_string();
        }
    }
    if let Some(v) = host::setting_string("RsyncProgram") {
        if !v.trim().is_empty() {
            s.rsync_program = v.trim().to_string();
        }
    }
    if let Some(v) = host::setting_number("ConnectTimeout") {
        s.connect_timeout = v.max(1.0) as u32;
    }
    if let Some(v) = host::setting_number("CommandTimeout") {
        s.command_timeout = v.max(5.0) as u32;
    }
    if let Some(v) = host::setting_number("HeartbeatInterval") {
        s.heartbeat_interval = v.max(0.0) as u32;
    }
    if let Some(v) = host::setting_bool("KeepAlive") {
        s.ssh_keepalive = v;
    }
    if let Some(v) = host::setting_bool("AutoCreateRemoteDir") {
        s.auto_create_remote_dir = v;
    }
    if let Some(v) = host::setting_bool("RevealOutput") {
        s.reveal_output = v;
    }
    s
}

/// 密码认证的 askpass 支撑（见 [`ProcessTransport::exec`]）。
struct Askpass {
    script: String,
    pwd_file: String,
}

impl Askpass {
    fn prepare(password: &str) -> Result<Self, DeployError> {
        let dir = host::fs::plugin_dir()
            .map_err(|e| DeployError::Process(format!("取插件私有目录失败：{e}")))?;
        let dir = dir.trim_end_matches(['/', '\\']).to_string();
        let script = format!("{dir}\\fast-deploy-askpass.cmd");
        let pwd_file = format!("{dir}\\.fast-deploy-pwd");
        // `type` 把文件内容原样吐到 stdout，不受特殊字符影响
        host::fs::write_file(&script, "@echo off\r\ntype \"%~dp0.fast-deploy-pwd\"\r\n")
            .map_err(|e| DeployError::Process(format!("写 askpass 脚本失败：{e}")))?;
        host::fs::write_file(&pwd_file, password)
            .map_err(|e| DeployError::Process(format!("写密码临时文件失败：{e}")))?;
        Ok(Self { script, pwd_file })
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            ("SSH_ASKPASS".to_string(), self.script.clone()),
            // force：即使有终端也走 askpass，不依赖 DISPLAY 推断
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            ("DISPLAY".to_string(), ":0".to_string()),
        ]
    }

    /// 用完清空，不在磁盘上留明文密码
    fn wipe(&self) {
        let _ = host::fs::write_file(&self.pwd_file, "");
    }
}

/// 把多行输出压成一行、截断到 200 字，便于塞进状态消息
fn snippet(s: &str) -> String {
    let t = s.trim().replace(['\r', '\n'], " ");
    if t.chars().count() <= 200 {
        t
    } else {
        let mut cut: String = t.chars().take(200).collect();
        cut.push('…');
        cut
    }
}

/// 一次远端操作使用的传输通道
pub struct ProcessTransport {
    pub setting: PluginSetting,
    /// 跳板机（None 表示直连）
    pub proxy: Option<SshServer>,
}

impl ProcessTransport {
    pub fn new(proxy: Option<SshServer>) -> Self {
        Self { setting: load_setting(), proxy }
    }

    pub fn with_setting(setting: PluginSetting, proxy: Option<SshServer>) -> Self {
        Self { setting, proxy }
    }

    /// 组装 ssh 调用参数（含目标），所有导入字段先过严格白名单校验
    fn ssh_cmd(&self, server: &SshServer) -> Result<Vec<String>, DeployError> {
        let mut args = ssh_common_args(server, &self.setting, self.proxy.as_ref())?;
        args.push(server.target());
        Ok(args)
    }

    /// 统一进程执行入口。
    ///
    /// 密码认证不复用 `sshpass`（Windows 上通常没有），而是用 OpenSSH 自带的
    /// askpass 机制：`SSH_ASKPASS_REQUIRE=force` 时 ssh 会运行 `SSH_ASKPASS`
    /// 指向的程序去取密码。我们写一个 `type <密码文件>` 的 .cmd，密码里的
    /// `& | > ^ %` 等特殊字符都不会被 shell 解释。
    ///
    /// 好处：只依赖已授权的 `process:ssh` / `process:scp`，不用多要权限，
    /// 也不需要用户额外装软件。
    fn exec(
        &self,
        server: &SshServer,
        program: &str,
        args: &[String],
    ) -> Result<openidea_plugin::ProcessOutput, DeployError> {
        if !server.has_password() {
            return host::run_process(program, args, None).map_err(map_host_error);
        }
        let askpass = Askpass::prepare(&server.password)?;
        let cmd = host::Command {
            program: program.to_string(),
            args: args.to_vec(),
            env: askpass.env(),
        };
        let out = host::run_command(&cmd, None, None).map_err(map_host_error);
        askpass.wipe();
        out
    }

    /// 在远端跑一条命令并收集输出
    fn run_remote(
        &self,
        server: &SshServer,
        command: &str,
        log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        let mut args = self.ssh_cmd(server)?;
        // 远端命令作为单个参数传给 ssh，由远端 shell 解析
        args.push(command.to_string());
        log.info(&format!("$ {} {}", self.setting.ssh_program, args.last().unwrap_or(&String::new())));
        match self.exec(server, &self.setting.ssh_program, &args) {
            Ok(out) => Ok(CmdResult {
                exit_code: out.status.unwrap_or(-1),
                stdout: out.stdout,
                stderr: out.stderr,
            }),
            Err(e) => Err(e),
        }
    }

    /// scp 参数：-P 端口 -i 私钥 -r；位置参数前加 `--` 终止选项
    fn scp_args(
        &self,
        server: &SshServer,
        local: &str,
        remote: &str,
        recursive: bool,
    ) -> Result<Vec<String>, DeployError> {
        validate_server(server)?;
        validate_operand(local, "本地路径")?;
        validate_operand(remote, "远端路径")?;
        let mut args: Vec<String> = Vec::new();
        args.push("-P".into());
        args.push(server.port.to_string());
        if server.auth_type == fast_deploy_core::AuthType::PemPrivateKey {
            args.push("-i".into());
            args.push(server.pem_private_key.clone());
        }
        args.push("-o".into());
        args.push(format!("ConnectTimeout={}", self.setting.connect_timeout.max(1)));
        args.push("-o".into());
        args.push("StrictHostKeyChecking=accept-new".into());
        if let Some(p) = &self.proxy {
            args.push("-J".into());
            args.push(jump_target(p)?);
        }
        if recursive {
            args.push("-r".into());
        }
        args.push("--".into());
        args.push(local.to_string());
        args.push(remote.to_string());
        Ok(args)
    }

    /// rsync 参数：-az -e "ssh ..."；隧道串只由严格白名单 token 组成，位置参数前加 `--`
    fn rsync_args(
        &self,
        server: &SshServer,
        local: &str,
        remote: &str,
    ) -> Result<Vec<String>, DeployError> {
        validate_operand(local, "本地路径")?;
        validate_operand(remote, "远端路径")?;
        let tunnel = rsync_tunnel(server, &self.setting, self.proxy.as_ref())?;
        Ok(vec![
            "-az".into(),
            "--info=progress2".into(),
            "-e".into(),
            tunnel,
            "--".into(),
            local.to_string(),
            remote.to_string(),
        ])
    }
}

impl DeployTransport for ProcessTransport {
    fn check_connection(&self, server: &SshServer) -> Result<Status, DeployError> {
        validate_server(server)?;
        let mut args = self.ssh_cmd(server)?;
        args.push("true".into());
        match self.exec(server, &self.setting.ssh_program, &args) {
            Ok(out) if out.status == Some(0) => Ok(Status { success: true, message: "OK".into() }),
            Ok(out) => Ok(Status {
                success: false,
                // stderr 有时是空的（ssh 直接退出），把 stdout 和实际命令行也带上，不然没法定位
                message: format!(
                    "exit={:?}, stderr={}, stdout={}, 命令={} {}",
                    out.status,
                    snippet(&out.stderr),
                    snippet(&out.stdout),
                    self.setting.ssh_program,
                    args.join(" ")
                ),
            }),
            Err(e) => Err(e),
        }
    }

    fn exec(
        &self,
        server: &SshServer,
        spec: &CommandSpec,
        log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        self.run_remote(server, &spec.shell_line(), log)
    }

    fn upload(
        &self,
        server: &SshServer,
        req: &UploadRequest,
        log: &mut dyn LogSink,
    ) -> Result<TransferReport, DeployError> {
        let mut report = TransferReport::default();
        let use_rsync = self.setting.transfer_mode == fast_deploy_core::TransferMode::Rsync;
        let prog = transfer_program(&self.setting).to_string();

        // 远端目录自动创建（对齐 ISshService.upload(createRemoteDir)）
        if req.create_remote_dir && !req.remote_dir.trim().is_empty() {
            self.ensure_dir(server, &req.remote_dir, log)?;
        }

        for local in &req.local_paths {
            if req.is_excluded(local) {
                log.info(&format!("跳过（过滤命中）: {local}"));
                report.files_skipped += 1;
                continue;
            }
            let remote = format!("{}:{}", server.target(), req.remote_dir);
            let args = if use_rsync {
                self.rsync_args(server, local, &remote)?
            } else {
                self.scp_args(server, local, &remote, true)?
            };
            log.info(&format!("上传({}): {local} -> {remote}", prog));
            match self.exec(server, &prog, &args) {
                Ok(out) if out.status == Some(0) => {
                    report.files_transferred += 1;
                    report.bytes_hint += out.stdout.len() as u64;
                    if use_rsync {
                        // rsync 会输出速率，直接透传到输出面板（对齐 FileTransferSpeed）
                        for line in out.stdout.lines().filter(|l| !l.trim().is_empty()) {
                            log.info(&format!("  {line}"));
                        }
                    }
                }
                Ok(out) => {
                    return Err(DeployError::Process(format!(
                        "上传失败 {local}: exit={:?}, stderr={}",
                        out.status,
                        out.stderr.trim()
                    )));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }

    fn ensure_dir(
        &self,
        server: &SshServer,
        dir: &str,
        log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        let cmd = format!("mkdir -p {}", shell_quote(dir.trim()));
        let res = self.run_remote(server, &cmd, log)?;
        if res.exit_code != 0 {
            return Err(DeployError::Process(format!(
                "创建远端目录失败 {dir}: exit={}, {}",
                res.exit_code,
                res.stderr.trim()
            )));
        }
        Ok(res)
    }

    fn download(
        &self,
        server: &SshServer,
        remote: &str,
        local_dir: &str,
        log: &mut dyn LogSink,
    ) -> Result<TransferReport, DeployError> {
        let prog = transfer_program(&self.setting).to_string();
        let remote_spec = format!("{}:{}", server.target(), remote);
        let args = if self.setting.transfer_mode == fast_deploy_core::TransferMode::Rsync {
            self.rsync_args(server, &remote_spec, local_dir)?
        } else {
            self.scp_args(server, &remote_spec, local_dir, true)?
        };
        log.info(&format!("下载: {remote_spec} -> {local_dir}"));
        match self.exec(server, &prog, &args) {
            Ok(out) if out.status == Some(0) => Ok(TransferReport {
                files_transferred: 1,
                files_skipped: 0,
                bytes_hint: out.stdout.len() as u64,
            }),
            Ok(out) => Err(DeployError::Process(format!(
                "下载失败 {remote}: exit={:?}, stderr={}",
                out.status,
                out.stderr.trim()
            ))),
            Err(e) => Err(e),
        }
    }

    fn chmod(
        &self,
        server: &SshServer,
        remote: &str,
        mode: &str,
        log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        let cmd = format!("chmod {} {}", shell_quote(mode.trim()), shell_quote(remote.trim()));
        let res = self.run_remote(server, &cmd, log)?;
        if res.exit_code != 0 {
            return Err(DeployError::Process(format!(
                "修改权限失败 {remote}: exit={}, {}",
                res.exit_code,
                res.stderr.trim()
            )));
        }
        Ok(res)
    }

    fn list_dir(
        &self,
        server: &SshServer,
        dir: &str,
        log: &mut dyn LogSink,
    ) -> Result<Vec<RemoteEntry>, DeployError> {
        // 用 `ls -la` 而非 sftp：无需额外二进制，输出稳定可解析
        let cmd = format!("ls -la {}", shell_quote(dir.trim()));
        let res = self.run_remote(server, &cmd, log)?;
        if res.exit_code != 0 {
            return Err(DeployError::Process(format!(
                "列目录失败 {dir}: exit={}, {}",
                res.exit_code,
                res.stderr.trim()
            )));
        }
        Ok(parse_ls_output(&res.stdout))
    }
}

/// 把 SDK 的 Error 映射为领域层 DeployError（缺 capability 时给出友好提示）
fn map_host_error(e: openidea_plugin::Error) -> DeployError {
    match e {
        openidea_plugin::Error::Denied(cap) => DeployError::Denied(cap),
        other => DeployError::Process(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting() -> PluginSetting {
        PluginSetting::default()
    }

    #[test]
    fn scp_args_include_key_port_timeout() {
        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "1.2.3.4", "root");
        let args = t.scp_args(&server, "/local/app.jar", "root@1.2.3.4:/opt", true).unwrap();
        assert!(args.contains(&"-P".to_string()));
        assert!(args.contains(&"22".to_string()));
        assert!(args.contains(&"~/.ssh/id_rsa".to_string()));
        assert!(args.contains(&"-r".to_string()));
        assert_eq!(args.last().unwrap(), "root@1.2.3.4:/opt");
        assert!(args.iter().any(|a| a.starts_with("ConnectTimeout=")));
        let d = args.iter().position(|a| a == "--").expect("-- terminator");
        assert_eq!(&args[d + 1..], &["/local/app.jar", "root@1.2.3.4:/opt"]);
    }

    #[test]
    fn scp_args_add_proxy_jump() {
        let mut jump = SshServer::new(2, "1.1.1.1", "ops");
        jump.port = 2222;
        let t = ProcessTransport::with_setting(setting(), Some(jump));
        let server = SshServer::new(1, "10.0.0.1", "root");
        let args = t.scp_args(&server, "/a", "root@10.0.0.1:/b", false).unwrap();
        let i = args.iter().position(|a| a == "-J").expect("-J");
        assert_eq!(args[i + 1], "ops@1.1.1.1:2222");
    }

    #[test]
    fn rsync_args_build_ssh_tunnel() {
        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "h", "u");
        let args = t.rsync_args(&server, "/a", "u@h:/b").unwrap();
        assert_eq!(args[0], "-az");
        let i = args.iter().position(|a| a == "-e").unwrap();
        assert_eq!(args[i + 1], "ssh -p 22 -i '~/.ssh/id_rsa' -o ConnectTimeout=10");
        let d = args.iter().position(|a| a == "--").expect("-- terminator");
        assert_eq!(&args[d + 1..], &["/a", "u@h:/b"]);
    }

    #[test]
    fn injected_config_is_rejected_before_spawning() {
        let mut jump = SshServer::new(2, "1.1.1.1", "ops");
        jump.pem_private_key = "/dev/null; id > /tmp/pwned #".into();
        let t = ProcessTransport::with_setting(setting(), Some(jump));
        let server = SshServer::new(1, "10.0.0.1", "root");
        assert!(t.ssh_cmd(&server).is_err());
        assert!(t.rsync_args(&server, "/a", "root@10.0.0.1:/b").is_err());
        assert!(t.scp_args(&server, "-oProxyCommand=id", "root@10.0.0.1:/b", true).is_err());
    }

    #[test]
    fn ssh_cmd_targets_server() {
        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "h", "u");
        let args = t.ssh_cmd(&server).unwrap();
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args.last().unwrap(), "u@h");
    }

    #[test]
    fn transfer_program_follows_setting() {
        let mut s = setting();
        assert_eq!(transfer_program(&s), "scp");
        s.transfer_mode = fast_deploy_core::TransferMode::Rsync;
        assert_eq!(transfer_program(&s), "rsync");
    }
}
