//! ProcessTransport：通过 process: 能力调用系统 ssh/scp/rsync 实现部署与远端操作。
//! 沙箱无原生 socket，这是 MVP 唯一可行的通道（任务目标书 D1）。
//!
//! 能力对齐 easy-deploy 的 ISshService：isValid / execute / upload / download / isDirExist。
//! 跳板机通过 -J/ProxyJump 实现（对齐 F10 代理链，不拼装本地 shell 命令）。
//!
//! 实时输出：所有带日志的进程调用都走 `start_stream` + `wait(120ms)` 流式泵，
//! 每读到完整行立刻经 `LogSink` 推到 IDE 输出面板与 webview；上传按字节推进任务行百分比：
//! - 大文件（≥ 1 MiB）单独成步，启动传输后轮询远端 `stat -c %s`，日志打印文本进度条；
//! - 小文件分批上传，每批起止各打印一条进度条；
//! - 失败 / 取消调用 `progress_state` 保留当前百分比，并杀掉子进程。
//!
//! 安全：所有导入字段先过白名单校验，位置参数前加 `--`，不使用 `ProxyCommand` 字符串插值。

use std::time::{Duration, Instant};

use fast_deploy_core::{
    model::PluginSetting,
    progress::{self, LocalFile, UploadStep},
    transport::{
        jump_target, parse_ls_output, rsync_tunnel, shell_quote, ssh_common_args, validate_operand,
        validate_server,
    },
    CmdResult, CommandSpec, DeployError, DeployTransport, LogSink, RemoteEntry, SshServer, Status,
    TransferReport, UploadRequest,
};
use openidea_plugin::host::{self, Command as HostCommand, ProcessOptions};

use crate::output::CancelFlag;
use crate::progress_upload;

const STREAM_WAIT_MS: u32 = 120;
const REMOTE_POLL_MS: u64 = 250;
const STREAM_OPTIONS: ProcessOptions = ProcessOptions {
    max_output_bytes: Some(128 << 20),
    buffer_bytes: Some(256 << 10),
};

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

/// 密码认证的 askpass 支撑（见 [`ProcessTransport::make_command`]）。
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

/// 终端会话用的 askpass：终端里的 ssh 会长期存活，不能像部署那样「进程结束即 wipe」
/// 临时密码文件，因此脚本与密码文件按终端会话单独存放。
/// 沿用部署已验证的 `type` 输出（原样字节，不受 cmd 对 `&`/`%`/`!` 的特殊处理影响）。
pub struct TerminalAskpass {
    script: String,
}

impl TerminalAskpass {
    pub fn prepare(password: &str) -> Result<Self, DeployError> {
        let dir = host::fs::plugin_dir()
            .map_err(|e| DeployError::Process(format!("取插件私有目录失败：{e}")))?;
        let dir = dir.trim_end_matches(['/', '\\']).to_string();
        let script = format!("{dir}\\fast-deploy-term-askpass.cmd");
        let pwd_file = format!("{dir}\\.fast-deploy-term-pwd");
        host::fs::write_file(&script, "@echo off\r\ntype \"%~dp0.fast-deploy-term-pwd\"\r\n")
            .map_err(|e| DeployError::Process(format!("写终端 askpass 脚本失败：{e}")))?;
        host::fs::write_file(&pwd_file, password)
            .map_err(|e| DeployError::Process(format!("写终端密码临时文件失败：{e}")))?;
        Ok(Self { script })
    }

    pub fn env(&self) -> Vec<(String, String)> {
        vec![
            ("SSH_ASKPASS".to_string(), self.script.clone()),
            // force：终端里有 tty 也走 askpass，自动喂密码、不弹交互提示
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            ("DISPLAY".to_string(), ":0".to_string()),
        ]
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

/// 远端命令的可读回显：`$ ssh root@host 'cd /dir; cmd'`（多行压成 `;` 连接）
fn ssh_display(server: &SshServer, command: &str) -> String {
    format!("$ ssh {} {}", server.target(), shell_quote(&flatten_command(command)))
}

/// 把多行命令压成一行（展示用）
fn flatten_command(command: &str) -> String {
    command
        .replace("\r\n", "\n")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ; ")
}

/// 把 incremental chunk 按行拆开，完整行立刻推给 LogSink（实时输出的关键）
fn drain_lines(
    chunk: &str,
    buf: &mut String,
    prefix: &str,
    log: &mut dyn LogSink,
    collect: &mut String,
) {
    if chunk.is_empty() {
        return;
    }
    collect.push_str(chunk);
    buf.push_str(chunk);
    while let Some(pos) = buf.find('\n') {
        let line: String = buf.drain(..=pos).collect();
        let line = line.trim_end_matches(['\r', '\n']);
        if !line.trim().is_empty() {
            log.info(&format!("{prefix}{line}"));
        }
    }
}

fn flush_line(buf: &mut String, prefix: &str, log: &mut dyn LogSink) {
    let rest = std::mem::take(buf);
    let line = rest.trim_end_matches(['\r', '\n']);
    if !line.trim().is_empty() {
        log.info(&format!("{prefix}{line}"));
    }
}

fn join_remote(dir: &str, rel: &str) -> String {
    let d = dir.trim_end_matches('/');
    let r = rel.trim_start_matches('/');
    if r.is_empty() {
        d.to_string()
    } else {
        format!("{d}/{r}")
    }
}

/// 一次远端操作使用的传输通道
pub struct ProcessTransport {
    pub setting: PluginSetting,
    /// 跳板机（None 表示直连）
    pub proxy: Option<SshServer>,
    /// 与 OutputSink 共享的宿主取消信号
    cancel_flag: Option<CancelFlag>,
}

impl ProcessTransport {
    pub fn new(proxy: Option<SshServer>) -> Self {
        Self { setting: load_setting(), proxy, cancel_flag: None }
    }

    pub fn with_setting(setting: PluginSetting, proxy: Option<SshServer>) -> Self {
        Self { setting, proxy, cancel_flag: None }
    }

    pub fn with_cancel_flag(mut self, flag: CancelFlag) -> Self {
        self.cancel_flag = Some(flag);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_flag.as_ref().map(|f| f.get()).unwrap_or(false)
    }

    /// 组装 ssh 调用参数（含目标），所有导入字段先过严格白名单校验
    fn ssh_cmd(&self, server: &SshServer) -> Result<Vec<String>, DeployError> {
        let mut args = ssh_common_args(server, &self.setting, self.proxy.as_ref())?;
        args.push(server.target());
        Ok(args)
    }

    /// 统一构造宿主命令：密码认证不复用 sshpass，而是用 OpenSSH 自带的 askpass 机制
    /// `SSH_ASKPASS_REQUIRE=force` 时 ssh 会运行 `SSH_ASKPASS` 指向的程序取密码。
    /// 返回值第二项是 askpass 临时文件句柄，**进程结束后必须 wipe()**。
    fn make_command(
        &self,
        server: &SshServer,
        program: &str,
        args: &[String],
    ) -> Result<(HostCommand, Option<Askpass>), DeployError> {
        if !server.has_password() {
            return Ok((
                HostCommand { program: program.to_string(), args: args.to_vec(), env: Vec::new() },
                None,
            ));
        }
        let askpass = Askpass::prepare(&server.password)?;
        let cmd = HostCommand {
            program: program.to_string(),
            args: args.to_vec(),
            env: askpass.env(),
        };
        Ok((cmd, Some(askpass)))
    }

    /// 流式执行：每读到一行立刻推给 LogSink，同时响应取消与任务预算续期
    fn exec_stream(
        &self,
        server: &SshServer,
        program: &str,
        args: &[String],
        log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        self.exec_stream_inner(server, program, args, Some(log))
    }

    /// 静默流式执行：不把子进程输出写日志，只收进 CmdResult（失败时用于报错）
    fn exec_stream_quiet(
        &self,
        server: &SshServer,
        program: &str,
        args: &[String],
    ) -> Result<CmdResult, DeployError> {
        self.exec_stream_inner(server, program, args, None)
    }

    fn exec_stream_inner(
        &self,
        server: &SshServer,
        program: &str,
        args: &[String],
        mut log: Option<&mut dyn LogSink>,
    ) -> Result<CmdResult, DeployError> {
        let (cmd, askpass) = self.make_command(server, program, args)?;
        let child = match host::start_stream(&cmd, None, Some(STREAM_OPTIONS)) {
            Ok(c) => c,
            Err(e) => {
                if let Some(a) = &askpass {
                    a.wipe();
                }
                return Err(map_host_error(e));
            }
        };
        let mut stdout = String::new();
        let mut stderr = String::new();
        let mut out_buf = String::new();
        let mut err_buf = String::new();
        let mut ticks = 0u32;
        let status = loop {
            let chunk = match child.wait(STREAM_WAIT_MS) {
                Ok(c) => c,
                Err(e) => {
                    let _ = child.kill();
                    if let Some(a) = &askpass {
                        a.wipe();
                    }
                    return Err(map_host_error(e));
                }
            };
            if let Some(l) = log.as_deref_mut() {
                drain_lines(&chunk.stdout, &mut out_buf, "", l, &mut stdout);
                drain_lines(&chunk.stderr, &mut err_buf, "  ", l, &mut stderr);
            } else {
                stdout.push_str(&chunk.stdout);
                stderr.push_str(&chunk.stderr);
            }
            if self.is_cancelled() {
                let _ = child.kill();
                if let Some(a) = &askpass {
                    a.wipe();
                }
                return Err(DeployError::Cancelled);
            }
            if let Some(code) = chunk.status {
                if let Some(l) = log.as_deref_mut() {
                    flush_line(&mut out_buf, "", l);
                    flush_line(&mut err_buf, "  ", l);
                }
                break code;
            }
            ticks += 1;
            if ticks % 8 == 0 {
                if let Some(l) = log.as_deref_mut() {
                    l.heartbeat();
                }
            }
        };
        if let Some(a) = &askpass {
            a.wipe();
        }
        Ok(CmdResult { exit_code: status, stdout, stderr })
    }

    /// 轮询远端文件当前字节数（大文件进度条来源）
    fn remote_size(&self, server: &SshServer, remote_path: &str) -> Option<u64> {
        let q = shell_quote(remote_path);
        let cmd_line = format!("stat -c %s {q} 2>/dev/null || wc -c < {q} 2>/dev/null");
        let mut args = self.ssh_cmd(server).ok()?;
        args.push(cmd_line);
        let (cmd, askpass) = self.make_command(server, &self.setting.ssh_program, &args).ok()?;
        let out = host::run_command(&cmd, None, None).ok();
        if let Some(a) = &askpass {
            a.wipe();
        }
        let out = out?;
        if out.status != Some(0) {
            return None;
        }
        out.stdout.trim().lines().last()?.trim().parse::<u64>().ok()
    }

    /// 在远端跑一条命令并收集输出（日志只回显可读命令与命令自身输出）
    fn run_remote(
        &self,
        server: &SshServer,
        command: &str,
        log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        let mut args = self.ssh_cmd(server)?;
        args.push(command.to_string());
        log.info(&ssh_display(server, command));
        self.exec_stream(server, &self.setting.ssh_program, &args, log)
    }

    /// 静默在远端跑一条命令（建目录等内部动作成功不刷屏，失败由调用方报 stderr）
    fn run_remote_quiet(
        &self,
        server: &SshServer,
        command: &str,
    ) -> Result<CmdResult, DeployError> {
        let mut args = self.ssh_cmd(server)?;
        args.push(command.to_string());
        self.exec_stream_quiet(server, &self.setting.ssh_program, &args)
    }

    /// 上传命令的可读回显：隐藏 `-o ...`/`-O -v` 等内部参数
    fn transfer_display(
        &self,
        server: &SshServer,
        local: &str,
        remote: &str,
        recursive: bool,
        use_rsync: bool,
    ) -> String {
        let mut s = String::from("$ ");
        if use_rsync {
            s.push_str(&self.setting.rsync_program);
        } else {
            s.push_str(&self.setting.scp_program);
            if server.port != 22 {
                s.push_str(&format!(" -P {}", server.port));
            }
            if recursive {
                s.push_str(" -r");
            }
        }
        let local = if local.chars().any(char::is_whitespace) {
            format!("\"{local}\"")
        } else {
            local.to_string()
        };
        s.push(' ');
        s.push_str(&local);
        s.push(' ');
        s.push_str(&format!("{}:{}", server.target(), remote));
        s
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

    fn transfer_args(
        &self,
        server: &SshServer,
        local: &str,
        remote: &str,
        recursive: bool,
        use_rsync: bool,
    ) -> Result<(String, Vec<String>), DeployError> {
        if use_rsync {
            Ok((self.setting.rsync_program.clone(), self.rsync_args(server, local, remote)?))
        } else {
            Ok((
                self.setting.scp_program.clone(),
                self.scp_args(server, local, remote, recursive)?,
            ))
        }
    }

    /// 大文件单独成步：启动传输 + 轮询远端大小 + 打印文本进度条 + 按字节推进任务行
    fn upload_large(
        &self,
        server: &SshServer,
        req: &UploadRequest,
        file: &LocalFile,
        use_rsync: bool,
        log: &mut dyn LogSink,
    ) -> Result<u64, DeployError> {
        let local_size = file.size.ok_or_else(|| {
            DeployError::Io(format!("大文件 {} 大小未知，无法计算进度", file.path))
        })?;
        let remote = join_remote(&req.remote_dir, &file.rel);
        let remote_spec = format!("{}:{}", server.target(), remote);
        if let Some((parent, _)) = remote.rsplit_once('/') {
            if !parent.is_empty() {
                self.ensure_dir(server, parent, log)?;
            }
        }
        let (prog, args) = self.transfer_args(server, &file.path, &remote_spec, false, use_rsync)?;
        log.info(&self.transfer_display(server, &file.path, &remote, false, use_rsync));
        // 该文件的所有进度更新共用一行（webview 原地刷新，IDE 面板只写开始/终态）
        let row_id = format!("up:{}", file.rel);
        let (cmd, askpass) = self.make_command(server, &prog, &args)?;
        let child = match host::start_stream(&cmd, None, Some(STREAM_OPTIONS)) {
            Ok(c) => c,
            Err(e) => {
                if let Some(a) = &askpass {
                    a.wipe();
                }
                return Err(map_host_error(e));
            }
        };

        let start = Instant::now();
        // 首轮立即轮询一次远端大小，保证短传输也能拿到真实字节进度
        let mut last_poll = start.checked_sub(Duration::from_millis(REMOTE_POLL_MS)).unwrap_or(start);
        // 传输进程自身的输出不刷进日志（进度由下面的动态行统一表达），仅留存用于失败报错
        let mut stdout_all = String::new();
        let mut stderr_all = String::new();
        let mut ticks = 0u32;
        let status = loop {
            let chunk = match child.wait(STREAM_WAIT_MS) {
                Ok(c) => c,
                Err(e) => {
                    let _ = child.kill();
                    if let Some(a) = &askpass {
                        a.wipe();
                    }
                    return Err(map_host_error(e));
                }
            };
            stdout_all.push_str(&chunk.stdout);
            stderr_all.push_str(&chunk.stderr);
            if self.is_cancelled() {
                let _ = child.kill();
                if let Some(a) = &askpass {
                    a.wipe();
                }
                let done = self.remote_size(server, &remote).unwrap_or(0).min(local_size);
                let line = progress::progress_line(
                    done,
                    Some(local_size),
                    None,
                    &format!("{} 已取消", file.name),
                );
                log.progress_row(&row_id, done, Some(local_size), &line);
                log.progress_state("cancelled");
                return Err(DeployError::Cancelled);
            }
            let now = Instant::now();
            if now.duration_since(last_poll) >= Duration::from_millis(REMOTE_POLL_MS) {
                if let Some(remote_bytes) = self.remote_size(server, &remote) {
                    let done = remote_bytes.min(local_size);
                    let elapsed = now.duration_since(start).as_secs_f64();
                    let speed = (elapsed > 0.05).then(|| done as f64 / elapsed);
                    let line = progress::progress_line(done, Some(local_size), speed, &file.name);
                    // 同一 row 原地刷新：日志区始终只有一条动态进度行，任务行同步推进
                    log.progress_row(&row_id, done, Some(local_size), &line);
                }
                last_poll = now;
            }
            // 轮询远端大小期间用户点了停止：立刻中断并保留已上报的字节进度
            if self.is_cancelled() {
                let _ = child.kill();
                if let Some(a) = &askpass {
                    a.wipe();
                }
                let done = self.remote_size(server, &remote).unwrap_or(0).min(local_size);
                let line = progress::progress_line(
                    done,
                    Some(local_size),
                    None,
                    &format!("{} 已取消", file.name),
                );
                log.progress_row(&row_id, done, Some(local_size), &line);
                log.progress_state("cancelled");
                return Err(DeployError::Cancelled);
            }
            ticks += 1;
            if ticks % 8 == 0 {
                log.heartbeat();
            }
            if let Some(code) = chunk.status {
                break code;
            }
        };
        if let Some(a) = &askpass {
            a.wipe();
        }
        if status != 0 {
            let done = self.remote_size(server, &remote).unwrap_or(0).min(local_size);
            let line = progress::progress_line(
                done,
                Some(local_size),
                None,
                &format!("{} 上传失败", file.name),
            );
            log.progress_row(&row_id, done, Some(local_size), &line);
            log.progress_state("failed");
            let detail = if stderr_all.trim().is_empty() { &stdout_all } else { &stderr_all };
            return Err(DeployError::Process(format!(
                "上传失败 {}: exit={:?}, stderr={}",
                file.path,
                status,
                snippet(detail)
            )));
        }
        let line = progress::progress_line(local_size, Some(local_size), None, &file.name);
        log.progress_row(&row_id, local_size, Some(local_size), &line);
        log.progress_state("done");
        Ok(local_size)
    }

    /// 小文件分批上传：每批起止各打印一条进度条
    fn upload_small_batch(
        &self,
        server: &SshServer,
        req: &UploadRequest,
        batch: &[LocalFile],
        index: usize,
        total_batches: usize,
        use_rsync: bool,
        log: &mut dyn LogSink,
    ) -> Result<u64, DeployError> {
        let batch_bytes = progress::total_bytes(batch);
        let label = format!("小文件批次 {index}/{total_batches} · {} 个文件", batch.len());
        let start_line = progress::progress_line(0, batch_bytes, None, &format!("{label} · 开始"));
        let start_id = format!("batch:{index}:start");
        let end_id = format!("batch:{index}:end");
        log.progress_row(&start_id, 0, batch_bytes, &start_line);

        let mut done = 0u64;
        let mut last_parent = String::new();
        for file in batch {
            let remote = join_remote(&req.remote_dir, &file.rel);
            let remote_spec = format!("{}:{}", server.target(), remote);
            if let Some((parent, _)) = remote.rsplit_once('/') {
                if !parent.is_empty() && parent != last_parent {
                    self.ensure_dir(server, parent, log)?;
                    last_parent = parent.to_string();
                }
            }
            let (prog, args) = self.transfer_args(server, &file.path, &remote_spec, false, use_rsync)?;
            log.info(&self.transfer_display(server, &file.path, &remote, false, use_rsync));
            let res = self.exec_stream_quiet(server, &prog, &args);
            match res {
                Ok(out) if out.exit_code == 0 => {
                    done += file.size.unwrap_or(0);
                    let line = progress::progress_line(
                        done,
                        batch_bytes,
                        None,
                        &format!("{label} · {}", file.name),
                    );
                    log.progress(done, batch_bytes, &line);
                }
                Ok(out) => {
                    let line = progress::progress_line(
                        done,
                        batch_bytes,
                        None,
                        &format!("{label} · {} 失败", file.name),
                    );
                    log.progress_row(&end_id, done, batch_bytes, &line);
                    log.progress_state("failed");
                    return Err(DeployError::Process(format!(
                        "上传失败 {}: exit={}, stderr={}",
                        file.path,
                        out.exit_code,
                        snippet(&out.stderr)
                    )));
                }
                Err(DeployError::Cancelled) => {
                    let line = progress::progress_line(
                        done,
                        batch_bytes,
                        None,
                        &format!("{label} · 已取消"),
                    );
                    log.progress_row(&end_id, done, batch_bytes, &line);
                    log.progress_state("cancelled");
                    return Err(DeployError::Cancelled);
                }
                Err(e) => {
                    log.progress_state("failed");
                    return Err(e);
                }
            }
        }
        let end_line = progress::progress_line(done, batch_bytes, None, &format!("{label} · 完成"));
        log.progress_row(&end_id, done, batch_bytes, &end_line);
        log.progress_state("done");
        Ok(done)
    }

    /// 单文件大小未知时的实时进度：用 `scp -O -v` 传输，从 stderr 的
    /// `Sending file modes: C0644 <bytes> <name>` 取到真实本地大小，
    /// 再轮询远端 `stat -c %s` 推进百分比；失败/取消保留当前进度。
    /// 返回 `Fallback` 表示协议握手阶段未拿到大小（如客户端不支持 `-O`），可安全重试标准 scp。
    fn upload_unknown_single(
        &self,
        server: &SshServer,
        req: &UploadRequest,
        file: &LocalFile,
        local_path: &str,
        log: &mut dyn LogSink,
    ) -> Result<SingleUpload, DeployError> {
        let remote = join_remote(&req.remote_dir, &file.rel);
        let remote_spec = format!("{}:{}", server.target(), remote);
        let label = file.name.clone();
        let row_id = format!("up:{}", file.rel);
        let (prog, base_args) = self.transfer_args(server, local_path, &remote_spec, false, false)?;
        let mut args: Vec<String> = vec!["-O".into(), "-v".into()];
        args.extend(base_args);
        // 内部用 `scp -O -v` 探测大小，日志只显示可读命令
        log.info(&self.transfer_display(server, local_path, &remote, false, false));
        let (cmd, askpass) = self.make_command(server, &prog, &args)?;
        let child = match host::start_stream(&cmd, None, Some(STREAM_OPTIONS)) {
            Ok(c) => c,
            Err(e) => {
                if let Some(a) = &askpass {
                    a.wipe();
                }
                return Err(map_host_error(e));
            }
        };

        let start = Instant::now();
        let mut last_poll = start;
        let mut local_size: Option<u64> = None;
        let mut out_buf = String::new();
        let mut err_buf = String::new();
        let mut stderr_all = String::new();
        let mut ticks = 0u32;
        let status = loop {
            let chunk = match child.wait(STREAM_WAIT_MS) {
                Ok(c) => c,
                Err(e) => {
                    let _ = child.kill();
                    if let Some(a) = &askpass {
                        a.wipe();
                    }
                    return Err(map_host_error(e));
                }
            };
            drain_lines(&chunk.stdout, &mut out_buf, "", log, &mut String::new());
            if !chunk.stderr.is_empty() {
                stderr_all.push_str(&chunk.stderr);
                err_buf.push_str(&chunk.stderr);
                while let Some(pos) = err_buf.find('\n') {
                    let raw: String = err_buf.drain(..=pos).collect();
                    let line = raw.trim_end_matches(['\r', '\n']);
                    if let Some(sz) = parse_scp_sent_size(line) {
                        if local_size.is_none() && sz > 0 {
                            local_size = Some(sz);
                            let l = progress::progress_line(0, Some(sz), None, &format!("{label} · 开始"));
                            log.progress_row(&row_id, 0, Some(sz), &l);
                            last_poll = start
                                .checked_sub(Duration::from_millis(REMOTE_POLL_MS))
                                .unwrap_or(start);
                        }
                    } else if !is_scp_verbose_noise(line) && !line.trim().is_empty() {
                        log.info(&format!("  {line}"));
                    }
                }
            }
            if self.is_cancelled() {
                let _ = child.kill();
                if let Some(a) = &askpass {
                    a.wipe();
                }
                if let Some(total) = local_size {
                    let done = self.remote_size(server, &remote).unwrap_or(0).min(total);
                    let l = progress::progress_line(done, Some(total), None, &format!("{label} · 已取消"));
                    log.progress_row(&row_id, done, Some(total), &l);
                }
                log.progress_state("cancelled");
                return Err(DeployError::Cancelled);
            }
            let now = Instant::now();
            if let Some(total) = local_size {
                if now.duration_since(last_poll) >= Duration::from_millis(REMOTE_POLL_MS) {
                    if let Some(remote_bytes) = self.remote_size(server, &remote) {
                        let done = remote_bytes.min(total);
                        let elapsed = now.duration_since(start).as_secs_f64();
                        let speed = (elapsed > 0.05).then(|| done as f64 / elapsed);
                        let line = progress::progress_line(done, Some(total), speed, &file.name);
                        log.progress_row(&row_id, done, Some(total), &line);
                    }
                    last_poll = now;
                }
            }
            ticks += 1;
            if ticks % 8 == 0 {
                log.heartbeat();
            }
            if let Some(code) = chunk.status {
                flush_line(&mut out_buf, "", log);
                break code;
            }
        };
        // 进程退出后把 stderr 剩余内容也处理掉（尾行可能没带换行）
        if !err_buf.trim().is_empty() {
            let rest = std::mem::take(&mut err_buf);
            let line = rest.trim_end_matches(['\r', '\n']);
            if let Some(sz) = parse_scp_sent_size(line) {
                if local_size.is_none() && sz > 0 {
                    local_size = Some(sz);
                }
            } else if !is_scp_verbose_noise(line) {
                log.info(&format!("  {line}"));
            }
        } else {
            err_buf.clear();
        }
        if let Some(a) = &askpass {
            a.wipe();
        }
        match local_size {
            Some(total) => {
                if status != 0 {
                    let done = self.remote_size(server, &remote).unwrap_or(0).min(total);
                    let l = progress::progress_line(done, Some(total), None, &format!("{label} · 上传失败"));
                    log.progress_row(&row_id, done, Some(total), &l);
                    log.progress_state("failed");
                    return Err(DeployError::Process(format!(
                        "上传失败 {local_path}: exit={status:?}, stderr={}",
                        snippet(&stderr_all)
                    )));
                }
                let l = progress::progress_line(total, Some(total), None, &format!("{label} · 完成"));
                log.progress_row(&row_id, total, Some(total), &l);
                log.progress_state("done");
                Ok(SingleUpload::Done(total))
            }
            None => {
                if status == 0 {
                    // 极少数情况（如旧版行为差异）已传完但没解析到大小：按未知总量如实收尾
                    let start_line = progress::progress_line(0, None, None, &format!("{label} · 开始"));
                    let end_line = progress::progress_line(0, None, None, &format!("{label} · 完成"));
                    log.progress_row(&row_id, 0, None, &start_line);
                    log.progress_row(&row_id, 0, None, &end_line);
                    log.progress_state("done");
                    Ok(SingleUpload::Done(0))
                } else {
                    Ok(SingleUpload::Fallback(format!(
                        "exit={status:?}, stderr={}",
                        snippet(&stderr_all)
                    )))
                }
            }
        }
    }

    /// 本地文件大小未知时的降级路径：保留原有按路径整体上传，但改为流式输出 + 起止进度条
    fn upload_paths_streaming(
        &self,
        server: &SshServer,
        paths: &[String],
        req: &UploadRequest,
        use_rsync: bool,
        log: &mut dyn LogSink,
    ) -> Result<u64, DeployError> {
        let mut transferred = 0u64;
        for (i, local) in paths.iter().enumerate() {
            let remote = format!("{}:{}", server.target(), req.remote_dir);
            let (prog, args) = self.transfer_args(server, local, &remote, true, use_rsync)?;
            let label = format!("上传 {}/{} · {}", i + 1, paths.len(), progress_upload_label(local));
            let start_id = format!("stream:{i}:start");
            let end_id = format!("stream:{i}:end");
            let start_line = progress::progress_line(0, None, None, &format!("{label} · 开始"));
            log.progress_row(&start_id, 0, None, &start_line);
            log.info(&self.transfer_display(server, local, &req.remote_dir, true, use_rsync));
            match self.exec_stream_quiet(server, &prog, &args) {
                Ok(out) if out.exit_code == 0 => {
                    let end_line = progress::progress_line(0, None, None, &format!("{label} · 完成"));
                    log.progress_row(&end_id, 0, None, &end_line);
                    log.progress_state("done");
                    transferred += 1;
                }
                Ok(out) => {
                    let fail_line = progress::progress_line(0, None, None, &format!("{label} · 上传失败"));
                    log.progress_row(&end_id, 0, None, &fail_line);
                    log.progress_state("failed");
                    return Err(DeployError::Process(format!(
                        "上传失败 {local}: exit={}, stderr={}",
                        out.exit_code,
                        snippet(&out.stderr)
                    )));
                }
                Err(DeployError::Cancelled) => {
                    let cancel_line = progress::progress_line(0, None, None, &format!("{label} · 已取消"));
                    log.progress_row(&end_id, 0, None, &cancel_line);
                    log.progress_state("cancelled");
                    return Err(DeployError::Cancelled);
                }
                Err(e) => {
                    let fail_line = progress::progress_line(0, None, None, &format!("{label} · 上传失败"));
                    log.progress_row(&end_id, 0, None, &fail_line);
                    log.progress_state("failed");
                    return Err(e);
                }
            }
        }
        Ok(transferred)
    }

    /// 阻塞式调用（仅用于短连接测试，实时输出路径见 `exec_stream`）
    fn exec_blocking(
        &self,
        server: &SshServer,
        program: &str,
        args: &[String],
    ) -> Result<openidea_plugin::ProcessOutput, DeployError> {
        let (cmd, askpass) = self.make_command(server, program, args)?;
        let out = host::run_command(&cmd, None, None).map_err(map_host_error);
        if let Some(a) = &askpass {
            a.wipe();
        }
        out
    }
}

/// 单文件未知大小的上传结果
enum SingleUpload {
    /// 已传完并拿到本地字节数
    Done(u64),
    /// `-O -v` 握手阶段没拿到大小，可回退标准 scp
    Fallback(String),
}

/// 从 `scp -O -v` 的 stderr 中解析本地文件大小：
/// `Sending file modes: C0644 29912345 app.jar`
fn parse_scp_sent_size(line: &str) -> Option<u64> {
    let idx = line.find("Sending file modes:")?;
    let rest = line[idx + "Sending file modes:".len()..].trim_start();
    let mut it = rest.split_whitespace();
    let _mode = it.next()?;
    it.next()?.parse::<u64>().ok()
}

/// scp -v 的调试行与协议握手行，不进用户日志（避免刷屏）。
/// Windows OpenSSH 的调试行带 `C://Windows//System32//OpenSSH//scp.exe: debug1: ...` 前缀，
/// 因此按「包含 `debugN:`」判断而不只看行首。
fn is_scp_verbose_noise(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("OpenSSH_")
        || t.starts_with("Authenticated to ")
        || t.starts_with("Authenticating to ")
        || t.starts_with("Connection established")
        || t.starts_with("Entering interactive session")
        || t.starts_with("remote software version")
        || t.starts_with("Local version")
        || t.starts_with("Executing:")
        || t.starts_with("Sending file modes:")
        || t.starts_with("Sink: C0")
        || t.starts_with("File mtime ")
        || t.starts_with("Sending file timestamps:")
        || t.starts_with("Transferred: sent ")
        || t.starts_with("Bytes per second:")
        || has_debug_token(t)
}

/// `debug:` / `debug1:` / `debug2:` / `debug3:`（可能在 `scp.exe:` 前缀之后）
fn has_debug_token(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || c == ':')
        .any(|tok| tok == "debug" || (tok.starts_with("debug") && tok[5..].chars().all(|c| c.is_ascii_digit()) && tok.len() > 5))
}

fn progress_upload_label(path: &str) -> String {
    path.replace('\\', "/").rsplit('/').next().unwrap_or(path).to_string()
}

impl DeployTransport for ProcessTransport {
    fn check_connection(&self, server: &SshServer) -> Result<Status, DeployError> {
        validate_server(server)?;
        let mut args = self.ssh_cmd(server)?;
        args.push("true".into());
        match self.exec_blocking(server, &self.setting.ssh_program, &args) {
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

        // 远端目录自动创建（对齐 ISshService.upload(createRemoteDir)）
        if req.create_remote_dir && !req.remote_dir.trim().is_empty() {
            self.ensure_dir(server, &req.remote_dir, log)?;
        }

        let mut paths: Vec<String> = Vec::new();
        for local in &req.local_paths {
            if req.is_excluded(local) {
                log.info(&format!("跳过（过滤命中）: {local}"));
                report.files_skipped += 1;
                continue;
            }
            paths.push(local.clone());
        }
        if paths.is_empty() {
            return Ok(report);
        }

        // 枚举本地文件与大小；全部已知时按「大文件单步 + 小文件分批」推进字节进度
        let mut files: Vec<LocalFile> = Vec::new();
        let mut trace: Vec<String> = Vec::new();
        for p in &paths {
            let (fs, mut why) = progress_upload::enumerate_local_traced(p, &req.filter);
            files.extend(fs);
            trace.append(&mut why);
        }
        let total = progress::total_bytes(&files);
        if total.is_none() {
            // 诊断信息只进 IDE 日志（不刷用户控制台）：未知总量仍按真实情况显示
            let unknown: Vec<&str> = files
                .iter()
                .filter(|f| f.size.is_none())
                .map(|f| f.path.as_str())
                .collect();
            host::log(
                openidea_plugin::LogLevel::Info,
                &format!(
                    "[fast-deploy] 本地大小不可读: {}；降级原因: {}",
                    unknown.join(", "),
                    if trace.is_empty() { "无".to_string() } else { trace.join(" | ") }
                ),
            );
        }
        match total {
            Some(_) => {
                let steps = progress::plan_upload(&files);
                let total_batches = steps.iter().filter(|s| matches!(s, UploadStep::SmallBatch(_))).count();
                let mut batch_no = 0usize;
                report.files_transferred = files.len() as u32;
                for step in steps {
                    match step {
                        UploadStep::Large(f) => {
                            report.bytes_hint += self.upload_large(server, req, &f, use_rsync, log)?;
                        }
                        UploadStep::SmallBatch(batch) => {
                            batch_no += 1;
                            report.bytes_hint += self.upload_small_batch(
                                server, req, &batch, batch_no, total_batches, use_rsync, log,
                            )?;
                        }
                    }
                }
            }
            None => {
                // 单文件且大小未知：scp 旧协议会在传输前把本地文件大小写进 stderr
                // （`Sending file modes: C0644 <bytes> <name>`），据此拿到真实总量后再按字节推进。
                // 其他情况（多路径 / 目录 / rsync 模式）保持未知总量流式上传，不伪造百分比。
                if !use_rsync && paths.len() == 1 && files.len() == 1 && files[0].size.is_none() {
                    match self.upload_unknown_single(
                        server, req, &files[0], &paths[0], log,
                    )? {
                        SingleUpload::Done(bytes) => {
                            report.files_transferred = 1;
                            report.bytes_hint = bytes;
                            return Ok(report);
                        }
                        SingleUpload::Fallback(_reason) => {
                            // 静默回退标准 scp 上传（下面会正常打印可读命令与进度）
                        }
                    }
                }
                report.files_transferred = self.upload_paths_streaming(
                    server, &paths, req, use_rsync, log,
                )? as u32;
            }
        }
        Ok(report)
    }

    fn ensure_dir(
        &self,
        server: &SshServer,
        dir: &str,
        _log: &mut dyn LogSink,
    ) -> Result<CmdResult, DeployError> {
        // 内部动作：成功不刷屏，失败带 stderr 报错
        let cmd = format!("mkdir -p {}", shell_quote(dir.trim()));
        let res = self.run_remote_quiet(server, &cmd)?;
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
        let remote_spec = format!("{}:{}", server.target(), remote);
        let (prog, args) = self.transfer_args(server, &remote_spec, local_dir, true, self.setting.transfer_mode == fast_deploy_core::TransferMode::Rsync)?;
        log.info(&format!("下载: {remote_spec} -> {local_dir}"));
        match self.exec_stream(server, &prog, &args, log) {
            Ok(out) if out.exit_code == 0 => Ok(TransferReport {
                files_transferred: 1,
                files_skipped: 0,
                bytes_hint: out.stdout.len() as u64,
            }),
            Ok(out) => Err(DeployError::Process(format!(
                "下载失败 {remote}: exit={}, stderr={}",
                out.exit_code,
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
    use fast_deploy_core::transport::transfer_program;
    use openidea_plugin::mock::MockHost;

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
    fn ssh_cmd_targets_server() {
        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "h", "u");
        let args = t.ssh_cmd(&server).unwrap();
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args.last().unwrap(), "u@h");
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
    fn transfer_program_follows_setting() {
        let mut s = setting();
        assert_eq!(transfer_program(&s), "scp");
        s.transfer_mode = fast_deploy_core::TransferMode::Rsync;
        assert_eq!(transfer_program(&s), "rsync");
    }

    #[test]
    fn upload_large_step_and_small_batches_report_byte_progress() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        #[derive(Default)]
        struct Capture {
            lines: Vec<String>,
            progress: Vec<(u64, Option<u64>)>,
            states: Vec<String>,
        }
        impl LogSink for Capture {
            fn info(&mut self, msg: &str) { self.lines.push(msg.to_string()); }
            fn error(&mut self, msg: &str) { self.lines.push(msg.to_string()); }
            fn progress(&mut self, done: u64, total: Option<u64>, _message: &str) {
                self.progress.push((done, total));
            }
            fn progress_state(&mut self, state: &str) { self.states.push(state.to_string()); }
        }

        let mock = MockHost::install()
            .with_capabilities(&["process:ssh", "process:scp", "fs.read:/build"]);
        let big_size = 1500 * 1024;
        mock.add_external_file("/build/app.jar", &"x".repeat(big_size));
        let mut paths = vec!["/build/app.jar".to_string()];
        for i in 0..3 {
            let p = format!("/build/s{i}.txt");
            mock.add_external_file(&p, "hi");
            paths.push(p);
        }
        let polls = Arc::new(AtomicUsize::new(0));
        let polls2 = polls.clone();
        mock.on_process("ssh", move |args, _| {
            if args.iter().any(|a| a.starts_with("stat -c %s")) {
                let n = polls2.fetch_add(1, Ordering::SeqCst);
                let bytes = if n == 0 { 700 * 1024 } else { big_size };
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: bytes.to_string(),
                    stderr: String::new(),
                })
            } else {
                Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        });

        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "1.2.3.4", "root");
        let req = UploadRequest {
            local_paths: paths,
            remote_dir: "/opt/app".into(),
            filter: fast_deploy_core::FilterSpec::default(),
            create_remote_dir: false,
        };
        let mut log = Capture::default();
        let report = t.upload(&server, &req, &mut log).unwrap();
        assert_eq!(report.files_transferred, 4);
        assert!(report.bytes_hint >= 1500 * 1024, "bytes_hint={}", report.bytes_hint);
        assert!(
            log.lines.iter().any(|l| l.starts_with('[') && l.contains("MB / 1.5 MB") && l.contains("app.jar")),
            "large file progress line missing: {:#?}",
            log.lines
        );
        assert!(
            log.lines.iter().any(|l| l.starts_with("$ scp /build/app.jar root@1.2.3.4:/opt/app/app.jar")),
            "缺少可读的上传命令: {:#?}",
            log.lines
        );
        assert!(
            !log.lines.iter().any(|l| l.contains("大文件单独成步") || l.contains("本地大小不可读")),
            "不应出现内部诊断行: {:#?}",
            log.lines
        );
        assert!(log.lines.iter().any(|l| l.contains("小文件批次") && l.contains("开始")));
        assert!(log.lines.iter().any(|l| l.contains("小文件批次") && l.contains("完成")));
        assert!(log.progress.iter().any(|(d, total)| *d > 0 && *total == Some(big_size as u64)));
        assert!(log.states.contains(&"done".to_string()));
    }

    #[test]
    fn upload_project_file_without_fs_grant_reports_byte_progress() {
        struct Capture {
            lines: Vec<String>,
            progress: Vec<(u64, Option<u64>)>,
            states: Vec<String>,
        }
        impl LogSink for Capture {
            fn info(&mut self, msg: &str) { self.lines.push(msg.to_string()); }
            fn error(&mut self, msg: &str) { self.lines.push(msg.to_string()); }
            fn progress(&mut self, done: u64, total: Option<u64>, _message: &str) {
                self.progress.push((done, total));
            }
            fn progress_state(&mut self, state: &str) { self.states.push(state.to_string()); }
        }

        // 只给 project.read + process:ssh / process:scp，不给 fs.read：
        // 模拟用户在 OpenIDEA 里直接部署项目内构建产物（如 target/*.jar）的真实环境
        let mock = MockHost::install()
            .with_capabilities(&["project.read", "process:ssh", "process:scp"]);
        mock.set_project_root(Some("D:/work/bluebull"));
        let big_size = 1500 * 1024;
        let jar = "D:/work/bluebull/package/cu_bluebull/target/app.jar";
        mock.add_file(jar, &"x".repeat(big_size));
        mock.on_process("ssh", |args, _| {
            let stdout = if args.iter().any(|a| a.starts_with("stat -c %s")) {
                (700 * 1024).to_string()
            } else {
                String::new()
            };
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout, stderr: String::new() })
        });

        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "1.2.3.4", "root");
        let req = UploadRequest {
            local_paths: vec![jar.into()],
            remote_dir: "/opt/app".into(),
            filter: fast_deploy_core::FilterSpec::default(),
            create_remote_dir: false,
        };
        let mut log = Capture { lines: Vec::new(), progress: Vec::new(), states: Vec::new() };
        let report = t.upload(&server, &req, &mut log).unwrap();
        assert_eq!(report.files_transferred, 1);
        assert!(
            log.lines.iter().any(|l| l.starts_with("$ scp ") && l.contains("app.jar")),
            "缺少可读的 scp 命令: {:#?}",
            log.lines
        );
        assert!(
            log.lines.iter().any(|l| l.starts_with('[') && l.contains("MB / 1.5 MB") && l.contains("app.jar")),
            "大文件进度条缺失: {:#?}",
            log.lines
        );
        assert!(log.progress.iter().any(|(d, total)| *d == 700 * 1024 && *total == Some(big_size as u64)));
        assert!(log.states.contains(&"done".to_string()));
    }

    #[test]
    fn parse_scp_sent_size_reads_legacy_protocol_line() {
        assert_eq!(parse_scp_sent_size("Sending file modes: C0644 29912345 app.jar"), Some(29912345));
        assert_eq!(parse_scp_sent_size("Sending file modes: C0600 0 a b.jar"), Some(0));
        assert_eq!(parse_scp_sent_size("debug1: Sending file modes: C0644 123 x"), Some(123));
        assert_eq!(parse_scp_sent_size("debug1: Connecting to host"), None);
        assert_eq!(parse_scp_sent_size("Sending file modes: C0644 abc x"), None);
    }

    #[test]
    fn scp_verbose_noise_is_hidden() {
        assert!(is_scp_verbose_noise("debug1: Sending subsystem: sftp"));
        assert!(is_scp_verbose_noise("Executing: program ssh ..."));
        assert!(is_scp_verbose_noise("Sending file modes: C0644 123 app.jar"));
        // Windows OpenSSH 的 stderr 前缀与握手/统计行（真机日志里出现过）
        assert!(is_scp_verbose_noise("OpenSSH_for_Windows_9.5p2, LibreSSL 3.8.2"));
        assert!(is_scp_verbose_noise("Authenticated to 120.25.249.130 ([120.25.249.130]:22) using \"password\"."));
        assert!(is_scp_verbose_noise("C:\\Windows\\System32\\OpenSSH\\scp.exe: debug1: fd 4 clearing O_NONBLOCK"));
        assert!(is_scp_verbose_noise("Sink: C0666 63428332 bluebull-drop-shipping.jar"));
        assert!(is_scp_verbose_noise("Transferred: sent 63506248, received 14908 bytes, in 4.5 seconds"));
        assert!(is_scp_verbose_noise("Bytes per second: sent 14271068.8, received 3350.1"));
        assert!(!is_scp_verbose_noise("scp: /opt/app/x.jar: Permission denied"));
        assert!(!is_scp_verbose_noise("still executing show_progress_debug"));
    }

    #[test]
    fn upload_large_uses_single_row_id_for_all_progress_updates() {
        struct Rows(Vec<(String, u64)>);
        impl LogSink for Rows {
            fn info(&mut self, _msg: &str) {}
            fn error(&mut self, _msg: &str) {}
            fn progress(&mut self, done: u64, _total: Option<u64>, _msg: &str) {
                self.0.push((String::new(), done));
            }
            fn progress_row(&mut self, id: &str, done: u64, _total: Option<u64>, _msg: &str) {
                self.0.push((id.to_string(), done));
            }
            fn progress_state(&mut self, _state: &str) {}
        }
        let mock = MockHost::install()
            .with_capabilities(&["process:ssh", "process:scp", "fs.read:/build"]);
        let big_size = 1500 * 1024;
        mock.add_external_file("/build/app.jar", &"x".repeat(big_size));
        let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polls2 = polls.clone();
        mock.on_process("ssh", move |args, _| {
            let stdout = if args.iter().any(|a| a.starts_with("stat -c %s")) {
                let n = polls2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 { (700 * 1024).to_string() } else { big_size.to_string() }
            } else {
                String::new()
            };
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout, stderr: String::new() })
        });
        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "1.2.3.4", "root");
        let req = UploadRequest {
            local_paths: vec!["/build/app.jar".into()],
            remote_dir: "/opt/app".into(),
            filter: fast_deploy_core::FilterSpec::default(),
            create_remote_dir: false,
        };
        let mut log = Rows(Vec::new());
        t.upload(&server, &req, &mut log).unwrap();
        let ids: std::collections::BTreeSet<&str> =
            log.0.iter().filter(|(id, _)| !id.is_empty()).map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids.len(), 1, "同一步骤应共用一行: {:#?}", log.0);
        assert_eq!(ids.iter().next().unwrap(), &"up:app.jar");
        // 不再逐条写普通日志行（只通过 progress_row 原地刷新同一行）
        assert!(log.0.iter().all(|(id, _)| !id.is_empty()), "应全部走 progress_row: {:#?}", log.0);
        let rows: Vec<u64> = log.0.iter().filter(|(id, _)| id == "up:app.jar").map(|(_, d)| *d).collect();
        assert!(rows.contains(&(700 * 1024)) && rows.contains(&(big_size as u64)), "{rows:?}");
    }

    #[test]
    fn unknown_size_upload_logs_readable_command_without_internal_diagnostics() {
        struct Capture(Vec<String>);
        impl LogSink for Capture {
            fn info(&mut self, msg: &str) { self.0.push(msg.to_string()); }
            fn error(&mut self, msg: &str) { self.0.push(msg.to_string()); }
        }
        // 不授予 fs.read / process:rsync，也没有打开的项目：模拟真机降级场景
        let _mock = MockHost::install().with_capabilities(&["process:ssh", "process:scp"]);
        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "1.2.3.4", "root");
        let req = UploadRequest {
            local_paths: vec!["D:/work/bluebull/package/app.jar".into()],
            remote_dir: "/opt/app".into(),
            filter: fast_deploy_core::FilterSpec::default(),
            create_remote_dir: false,
        };
        let mut log = Capture(Vec::new());
        let report = t.upload(&server, &req, &mut log).unwrap();
        assert_eq!(report.files_transferred, 1);
        // 内部仍走 `scp -O -v` 探测大小，但日志只显示可读命令（不出现 -O -v / 诊断串）
        assert_eq!(
            log.0.iter().find(|l| l.starts_with("$ scp")).map(String::as_str),
            Some("$ scp D:/work/bluebull/package/app.jar root@1.2.3.4:/opt/app/app.jar"),
            "{:#?}",
            log.0
        );
        assert!(
            !log.0.iter().any(|l| l.contains("本地大小不可读")
                || l.contains("降级原因")
                || l.contains("-O -v")
                || l.contains("回退标准")),
            "不应输出内部诊断: {:#?}",
            log.0
        );
    }

    #[test]
    fn readable_commands_hide_internal_flags() {
        let t = ProcessTransport::with_setting(setting(), None);
        let server = SshServer::new(1, "1.2.3.4", "root");
        assert_eq!(
            t.transfer_display(&server, "D:/build/app.jar", "/usr/app/app.jar", false, false),
            "$ scp D:/build/app.jar root@1.2.3.4:/usr/app/app.jar"
        );
        assert_eq!(
            t.transfer_display(&server, "D:/build", "/usr/app", true, false),
            "$ scp -r D:/build root@1.2.3.4:/usr/app"
        );
        assert_eq!(
            ssh_display(&server, "cd /usr/app; systemctl restart app"),
            "$ ssh root@1.2.3.4 'cd /usr/app; systemctl restart app'"
        );
        assert_eq!(
            ssh_display(&server, "cd /usr/app\nsystemctl stop app\nsystemctl start app"),
            "$ ssh root@1.2.3.4 'cd /usr/app ; systemctl stop app ; systemctl start app'"
        );
    }

    #[test]
    fn upload_cancel_keeps_reported_progress() {
        #[derive(Default)]
        struct Capture {
            progress: Vec<(u64, Option<u64>)>,
            states: Vec<String>,
        }
        impl LogSink for Capture {
            fn info(&mut self, _msg: &str) {}
            fn error(&mut self, _msg: &str) {}
            fn progress(&mut self, done: u64, total: Option<u64>, _message: &str) {
                self.progress.push((done, total));
            }
            fn progress_state(&mut self, state: &str) { self.states.push(state.to_string()); }
        }

        let mock = MockHost::install()
            .with_capabilities(&["process:ssh", "process:scp", "fs.read:/build"]);
        let big_size = 1500 * 1024;
        mock.add_external_file("/build/app.jar", &"x".repeat(big_size));
        let flag = CancelFlag::default();
        let flag_in_ssh = flag.clone();
        mock.on_process("ssh", move |args, _| {
            if args.iter().any(|a| a.starts_with("stat -c %s")) {
                let bytes = 700 * 1024;
                flag_in_ssh.set();
                return Ok(openidea_plugin::ProcessOutput {
                    status: Some(0),
                    stdout: bytes.to_string(),
                    stderr: String::new(),
                });
            }
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        });

        let t = ProcessTransport::with_setting(setting(), None).with_cancel_flag(flag);
        let server = SshServer::new(1, "1.2.3.4", "root");
        let req = UploadRequest {
            local_paths: vec!["/build/app.jar".into()],
            remote_dir: "/opt/app".into(),
            filter: fast_deploy_core::FilterSpec::default(),
            create_remote_dir: false,
        };
        let mut log = Capture::default();
        assert_eq!(t.upload(&server, &req, &mut log), Err(DeployError::Cancelled));
        assert_eq!(log.states, vec!["cancelled".to_string()]);
        assert!(log.progress.iter().any(|(d, total)| *d == 700 * 1024 && *total == Some(big_size as u64)));
    }

    #[test]
    fn drain_lines_emits_complete_lines_immediately() {
        struct Collect(Vec<String>);
        impl LogSink for Collect {
            fn info(&mut self, msg: &str) { self.0.push(msg.to_string()); }
            fn error(&mut self, msg: &str) { self.0.push(msg.to_string()); }
        }
        let mut c = Collect(Vec::new());
        let mut buf = String::new();
        let mut all = String::new();
        drain_lines("hello\nwor", &mut buf, "", &mut c, &mut all);
        assert_eq!(c.0, vec!["hello"]);
        drain_lines("ld\n", &mut buf, "", &mut c, &mut all);
        assert_eq!(c.0, vec!["hello", "world"]);
        assert_eq!(all, "hello\nworld\n");
    }
}
