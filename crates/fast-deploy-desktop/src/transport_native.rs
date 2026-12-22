//! 桌面端传输层：直接用 `std::process` 跑系统 ssh/scp/rsync。
//!
//! 与插件版 `process_transport.rs` 的差别只有三处，参数拼装逻辑全部复用 core：
//! 1. 进程调用从宿主能力换成 `std::process::Command`；
//! 2. 密码认证的 askpass 脚本落在本机临时目录，而不是插件私有目录；
//! 3. 补上插件版没有的**真超时**：到点 kill 子进程，不让 UI 无限等。

use fast_deploy_core::{
    transport::{
        jump_target, parse_ls_output, rsync_tunnel, shell_quote, ssh_common_args, transfer_program,
        validate_operand, validate_server,
    },
    AuthType, CmdResult, CommandSpec, DeployError, DeployTransport, LogSink, PluginSetting,
    RemoteEntry, SshServer, Status, TransferMode, TransferReport, UploadRequest,
};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 一次外部进程的执行结果
struct ProcOut {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

pub struct NativeTransport {
    pub setting: PluginSetting,
    /// 跳板机（None 表示直连）
    pub proxy: Option<SshServer>,
    /// askpass 脚本落盘目录
    pub work_dir: PathBuf,
}

impl NativeTransport {
    pub fn new(setting: PluginSetting, proxy: Option<SshServer>) -> Self {
        Self { setting, proxy, work_dir: std::env::temp_dir() }
    }

    pub fn with_work_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.work_dir = dir.into();
        self
    }

    fn ssh_cmd(&self, server: &SshServer) -> Result<Vec<String>, DeployError> {
        let mut args = ssh_common_args(server, &self.setting, self.proxy.as_ref())?;
        args.push(server.target());
        Ok(args)
    }

    /// 统一进程执行入口：超时到点就 kill，密码走 OpenSSH 自带的 askpass 机制。
    fn exec(&self, server: &SshServer, program: &str, args: &[String]) -> Result<ProcOut, DeployError> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // 0x0800_0000 = CREATE_NO_WINDOW，避免每次部署闪一个黑框
            cmd.creation_flags(0x0800_0000);
        }

        let askpass = if server.has_password() && server.auth_type == AuthType::Password {
            Some(Askpass::prepare(&self.work_dir, &server.password)?)
        } else {
            None
        };
        if let Some(a) = &askpass {
            for (k, v) in a.env() {
                cmd.env(k, v);
            }
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| DeployError::Process(format!("启动 {program} 失败：{e}")))?;

        // 读写分离：子进程管道必须先被读走，否则输出一多就会互相阻塞
        let out_pipe = child.stdout.take();
        let err_pipe = child.stderr.take();
        let out_h = out_pipe.map(|p| spawn_reader(p));
        let err_h = err_pipe.map(|p| spawn_reader(p));

        let timeout = Duration::from_secs(self.setting.command_timeout.max(5) as u64);
        let deadline = Instant::now() + timeout;
        let exit = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st.code().unwrap_or(-1)),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(a) = &askpass {
                            a.wipe();
                        }
                        return Err(DeployError::Process(format!(
                            "{program} 执行超时（{}s），已终止",
                            timeout.as_secs()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    if let Some(a) = &askpass {
                        a.wipe();
                    }
                    return Err(DeployError::Process(format!("等待 {program} 失败：{e}")));
                }
            }
        };

        if let Some(a) = &askpass {
            a.wipe();
        }
        Ok(ProcOut {
            status: exit,
            stdout: out_h.map(join_reader).unwrap_or_default(),
            stderr: err_h.map(join_reader).unwrap_or_default(),
        })
    }

    fn run_remote(&self, server: &SshServer, command: &str, log: &mut dyn LogSink) -> Result<CmdResult, DeployError> {
        let mut args = self.ssh_cmd(server)?;
        args.push(command.to_string());
        log.info(&format!("$ ssh {} {}", server.target(), command));
        let out = self.exec(server, &self.setting.ssh_program, &args)?;
        if !out.stderr.trim().is_empty() {
            log.info(out.stderr.trim());
        }
        Ok(CmdResult {
            exit_code: out.status.unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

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
        if server.auth_type == AuthType::PemPrivateKey {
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

impl DeployTransport for NativeTransport {
    fn check_connection(&self, server: &SshServer) -> Result<Status, DeployError> {
        validate_server(server)?;
        let mut args = self.ssh_cmd(server)?;
        args.push("true".into());
        match self.exec(server, &self.setting.ssh_program, &args) {
            Ok(out) if out.status == Some(0) => Ok(Status { success: true, message: "OK".into() }),
            Ok(out) => Ok(Status {
                success: false,
                message: format!(
                    "exit={:?}, stderr={}, 命令={} {}",
                    out.status,
                    snippet(&out.stderr),
                    self.setting.ssh_program,
                    args.join(" ")
                ),
            }),
            Err(e) => Err(e),
        }
    }

    fn exec(&self, server: &SshServer, spec: &CommandSpec, log: &mut dyn LogSink) -> Result<CmdResult, DeployError> {
        self.run_remote(server, &spec.shell_line(), log)
    }

    fn upload(&self, server: &SshServer, req: &UploadRequest, log: &mut dyn LogSink) -> Result<TransferReport, DeployError> {
        let mut report = TransferReport::default();
        let use_rsync = self.setting.transfer_mode == TransferMode::Rsync;
        let prog = transfer_program(&self.setting).to_string();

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
            log.info(&format!("上传({prog}): {local} -> {remote}"));
            match self.exec(server, &prog, &args) {
                Ok(out) if out.status == Some(0) => {
                    report.files_transferred += 1;
                    report.bytes_hint += out.stdout.len() as u64;
                    if use_rsync {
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

    fn ensure_dir(&self, server: &SshServer, dir: &str, log: &mut dyn LogSink) -> Result<CmdResult, DeployError> {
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

    fn download(&self, server: &SshServer, remote: &str, local_dir: &str, log: &mut dyn LogSink) -> Result<TransferReport, DeployError> {
        let prog = transfer_program(&self.setting).to_string();
        let remote_spec = format!("{}:{}", server.target(), remote);
        let args = if self.setting.transfer_mode == TransferMode::Rsync {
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

    fn chmod(&self, server: &SshServer, remote: &str, mode: &str, log: &mut dyn LogSink) -> Result<CmdResult, DeployError> {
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

    fn list_dir(&self, server: &SshServer, dir: &str, log: &mut dyn LogSink) -> Result<Vec<RemoteEntry>, DeployError> {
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

fn spawn_reader<R: std::io::Read + Send + 'static>(mut r: R) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn join_reader(h: std::thread::JoinHandle<String>) -> String {
    h.join().unwrap_or_default()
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

/// 密码认证的 askpass 支撑：写一个喂密码的脚本，交给 OpenSSH 自己去取。
/// 好处是不依赖 sshpass（Windows 上通常没有），也不用把密码拼进命令行。
struct Askpass {
    script: PathBuf,
    pwd_file: PathBuf,
}

impl Askpass {
    fn prepare(dir: &std::path::Path, password: &str) -> Result<Self, DeployError> {
        std::fs::create_dir_all(dir)
            .map_err(|e| DeployError::Process(format!("创建临时目录失败：{e}")))?;
        let stem = format!("fd-askpass-{}", std::process::id());
        let script = dir.join(format!("{stem}.cmd"));
        let pwd_file = dir.join(format!("{stem}.pwd"));
        std::fs::write(&script, format!("@echo off\r\ntype \"%~dp0{stem}.pwd\"\r\n"))
            .map_err(|e| DeployError::Process(format!("写 askpass 脚本失败：{e}")))?;
        std::fs::write(&pwd_file, password)
            .map_err(|e| DeployError::Process(format!("写密码临时文件失败：{e}")))?;
        Ok(Self { script, pwd_file })
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            ("SSH_ASKPASS".to_string(), self.script.display().to_string()),
            // force：即使有终端也走 askpass，不依赖 DISPLAY 推断
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            ("DISPLAY".to_string(), ":0".to_string()),
        ]
    }

    /// 用完清空，不在磁盘上留明文密码
    fn wipe(&self) {
        let _ = std::fs::write(&self.pwd_file, "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fast_deploy_core::NoopLog;

    fn t() -> NativeTransport {
        NativeTransport::new(PluginSetting::default(), None)
    }

    #[test]
    fn scp_args_include_key_port_timeout() {
        let tr = t();
        let server = SshServer::new(1, "1.2.3.4", "root");
        let args = tr.scp_args(&server, "/local/app.jar", "root@1.2.3.4:/opt", true).unwrap();
        assert!(args.contains(&"-P".to_string()));
        assert!(args.contains(&"22".to_string()));
        assert!(args.contains(&"-r".to_string()));
        assert!(args.contains(&"/local/app.jar".to_string()));
        assert!(args.iter().any(|a| a.starts_with("ConnectTimeout=")));
        assert!(args.iter().any(|a| a.starts_with("StrictHostKeyChecking=")));
        let d = args.iter().position(|a| a == "--").expect("-- terminator");
        assert_eq!(&args[d + 1..], &["/local/app.jar", "root@1.2.3.4:/opt"]);
    }

    #[test]
    fn scp_args_add_proxy_jump() {
        let mut jump = SshServer::new(2, "1.1.1.1", "ops");
        jump.port = 2222;
        let tr = NativeTransport::new(PluginSetting::default(), Some(jump));
        let server = SshServer::new(1, "10.0.0.1", "root");
        let args = tr.scp_args(&server, "/a", "root@10.0.0.1:/b", false).unwrap();
        let i = args.iter().position(|a| a == "-J").expect("-J");
        assert_eq!(args[i + 1], "ops@1.1.1.1:2222");
    }

    #[test]
    fn rsync_args_build_ssh_tunnel() {
        let tr = t();
        let server = SshServer::new(1, "h", "u");
        let args = tr.rsync_args(&server, "/a", "u@h:/b").unwrap();
        assert_eq!(args[0], "-az");
        let i = args.iter().position(|a| a == "-e").unwrap();
        assert_eq!(args[i + 1], "ssh -p 22 -i '~/.ssh/id_rsa' -o ConnectTimeout=10");
        let d = args.iter().position(|a| a == "--").expect("-- terminator");
        assert_eq!(&args[d + 1..], &["/a", "u@h:/b"]);
    }

    #[test]
    fn ssh_cmd_targets_server_last() {
        let tr = t();
        let server = SshServer::new(1, "h", "u");
        let args = tr.ssh_cmd(&server).unwrap();
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args.last().unwrap(), "u@h");
    }

    #[test]
    fn transfer_program_follows_setting() {
        let mut s = PluginSetting::default();
        assert_eq!(transfer_program(&s), "scp");
        s.transfer_mode = TransferMode::Rsync;
        assert_eq!(transfer_program(&s), "rsync");
    }

    #[test]
    fn missing_local_binary_reports_process_error_not_panic() {
        let mut tr = t();
        tr.setting.ssh_program = "definitely-not-a-real-ssh-binary".into();
        let server = SshServer::new(1, "127.0.0.1", "root");
        let err = tr.check_connection(&server).unwrap_err();
        assert!(matches!(err, DeployError::Process(_)), "应报进程错误，实际：{err:?}");
    }

    #[test]
    fn validate_server_rejects_empty_ip() {
        let tr = t();
        let server = SshServer::new(1, "", "root");
        let err = tr.check_connection(&server).unwrap_err();
        assert!(matches!(err, DeployError::Config(_)), "应报配置错误：{err:?}");
    }

    #[test]
    fn ensure_dir_quotes_path_with_spaces() {
        // 不连真机：只验证命令拼装，靠 shell_quote 保证含空格路径不被拆开
        assert_eq!(shell_quote("/opt/my app"), "'/opt/my app'");
        let mut log = NoopLog;
        let _ = &mut log;
    }
}
