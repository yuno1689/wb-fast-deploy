//! Web 面板的消息桥：页面 ↔ 插件。
//!
//! 协议是单行 JSON，`t` 是动作名：
//! - 页面 → 插件：`openidea.postMessage` → [`ViewEvent::Message`](openidea_plugin::views::ViewEvent::Message)
//! - 插件 → 页面：`host::post_view_message` → 页面里的 `openidea.onMessage`
//!
//! 关键设计：每次操作只回推一份新状态（`state`），**不重建页面**。
//! 所以面板里的选中行、展开的分组、滚动位置、正在输入的文本都不会被刷新打断——
//! 这是 tree + 弹窗方案做不到的，也是「改成像 easy-deploy 一样」的核心。

use crate::b64;
use crate::output::{CancelFlag, OutputSink};
use crate::process_transport::{ProcessTransport, TerminalAskpass};
use crate::share;
use crate::transfer;
use crate::Main;
use fast_deploy_core::config::{self, stats};
use fast_deploy_core::deploy::{CancelledFn, DeployPlan};
use fast_deploy_core::transport::{ssh_common_args, validate_server};
use fast_deploy_core::{
    Command, CommandSpec, DeployProfile, DeployTransport, LogSink, SshServer, UploadProfile,
};
use openidea_plugin::{host, Error, FileDialog, FileFilter, FileKind, LogLevel};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

/// 面板页面。编译期嵌入 wasm，linked 与打包两种安装方式行为一致。
pub const PAGE: &str = include_str!("../web/index.html");

// ---------------------------------------------------------------- 下行

fn push(view: &str, v: Value) {
    if let Err(e) = host::post_view_message(view, &v.to_string()) {
        host::log(LogLevel::Warn, &format!("[fast-deploy] 页面消息发送失败: {e}"));
    }
}

fn toast(view: &str, level: &str, msg: &str) {
    push(view, json!({ "t": "toast", "level": level, "msg": msg }));
}

/// 把当前配置整份推给页面
fn push_state(m: &Main, view: &str) -> Result<(), Error> {
    let cfg = m.load()?;
    let st = stats(&cfg);
    push(
        view,
        json!({
            "t": "state",
            "servers": cfg.servers,
            "profiles": cfg.profiles,
            "commands": cfg.commands,
            "setting": cfg.setting,
            "stats": {
                "servers": st.servers,
                "profiles": st.profiles,
                "commands": st.commands,
                "groups": st.groups,
            },
        }),
    );
    Ok(())
}

// ---------------------------------------------------------------- 上行

/// 处理一条页面消息。错误尽量转成页面上的提示，不打断会话。
pub fn handle(m: &mut Main, view: &str, text: &str) -> Result<(), Error> {
    let msg: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            toast(view, "error", &format!("消息格式错误：{e}"));
            return Ok(());
        }
    };
    match msg.get("t").and_then(Value::as_str).unwrap_or("") {
        "init" => push_state(m, view),
        "save" => save(m, view, &msg),
        "delete" => delete(m, view, &msg),
        "copy" => copy(m, view, &msg),
        // Easy Deploy 的「复制配置 / 粘贴配置」：Gson JSON，跨机器可用
        "clip-copy" => clip_copy(m, view, &msg),
        // 粘贴：页面弹输入框，用户 Ctrl+V 把 JSON 贴进来（宿主只允许「用户发起的命令」读剪贴板，
        // 页面消息读不到，见 clip_apply 注释）
        "clip-apply" => clip_apply(m, view, &msg),
        "test" => test_conn(m, view, &msg),
        "test-inline" => test_inline(m, view, &msg),
        "deploy" => deploy(m, view, &msg),
        "run-command" => run_command(m, view, &msg),
        "terminal" => terminal(m, view, &msg),
        // 自检：把 ssh 进程的真实返回原样吐到控制台（排查「exit=5 且没有任何输出」用）
        "diag" => diag(m, view, &msg),
        // 系统更新替换了 ssh.exe 之后，宿主会用旧的内容哈希拒绝启动该程序，
        // 表现为 exit=5 且 stdout/stderr 全空。这里一键跳到权限页重新批准。
        "open-perms" => {
            host::open_permissions()?;
            toast(view, "info", "请重新勾选/批准 ssh 与 scp（系统更新后哈希变了）");
            Ok(())
        }
        "pick-file" => pick_file(view, &msg),
        "pick-dir" => pick_dir(view, &msg),
        "browse" => browse(m, view, &msg),
        // 全局导出 / 导入（Easy Deploy 的 ExportAndImportAction）：
        // 导出要用户自定义口令，导入先解密再给只读预览，确认后才写入
        "export" => export(m, view, &msg),
        "import" => import(m, view, &msg),
        "import-apply" => import_apply(m, view),
        // 从 Easy Deploy 一键迁移：读 IDEA 的 deploy-helper-settings.xml
        "migrate-scan" => migrate_scan(view),
        "migrate" => migrate(m, view, &msg),
        "clean" => clean(m, view, &msg),
        other => {
            toast(view, "warn", &format!("未识别的操作：{other}"));
            Ok(())
        }
    }
}

fn entity_data<T: DeserializeOwned>(msg: &Value, what: &str) -> Result<T, Error> {
    serde_json::from_value(msg.get("data").cloned().unwrap_or(Value::Null))
        .map_err(|e| Error::Invalid(format!("{what}数据不合法：{e}")))
}

// ---------------------------------------------------------------- 保存

fn save(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let mut cfg = m.load()?;
    let entity = msg.get("entity").and_then(Value::as_str).unwrap_or("");
    // 「Upload」按钮是「存盘并立刻上传」：保存成功后要用新 id 接着部署
    let mut saved_profile: Option<u32> = None;
    // 页面用它把刚保存的命令自动选进下拉（Easy Deploy 的「+ 新增命令」行为）
    let saved: Option<(&str, u32)>;
    let created = match entity {
        "server" => {
            let mut s: SshServer = entity_data(msg, "服务器")?;
            if s.ip.trim().is_empty() {
                return Err(Error::Invalid("主机地址不能为空".into()));
            }
            if s.username.trim().is_empty() {
                return Err(Error::Invalid("用户名不能为空".into()));
            }
            if s.auth_type.need_password() && s.password.is_empty() {
                return Err(Error::Invalid("认证方式选的是密码，请填写登录密码".into()));
            }
            if !s.auth_type.need_password() && s.pem_private_key.trim().is_empty() {
                return Err(Error::Invalid("认证方式选的是私钥，请填写私钥路径".into()));
            }
            let is_new = s.id == 0;
            if is_new {
                s.id = config::next_id(&cfg.servers);
                s.uid = format!("server-{}-{}", s.id, s.ip);
            }
            saved = Some(("server", s.id));
            config::upsert_server(&mut cfg, s);
            is_new
        }
        "command" => {
            let mut c: Command = entity_data(msg, "命令")?;
            if c.title.trim().is_empty() {
                return Err(Error::Invalid("命令标题不能为空".into()));
            }
            let is_new = c.id == 0;
            if is_new {
                c.id = config::next_id(&cfg.commands);
                c.uid = format!("command-{}", c.id);
            }
            saved = Some(("command", c.id));
            config::upsert_command(&mut cfg, c);
            is_new
        }
        "profile" => {
            let mut p: UploadProfile = entity_data(msg, "上传配置")?;
            if p.name.trim().is_empty() {
                return Err(Error::Invalid("配置名称不能为空".into()));
            }
            if p.file.trim().is_empty() {
                return Err(Error::Invalid("本地文件/目录不能为空".into()));
            }
            if p.location.trim().is_empty() {
                return Err(Error::Invalid("远端目录不能为空".into()));
            }
            if config::find_server(&cfg, p.ssh_id).is_none() {
                return Err(Error::Invalid("请选择这条配置所属的服务器".into()));
            }
            let is_new = p.id == 0;
            if is_new {
                p.id = config::next_id(&cfg.profiles);
                p.uid = format!("profile-{}", p.id);
            }
            saved_profile = Some(p.id);
            saved = Some(("profile", p.id));
            config::upsert_profile(&mut cfg, p);
            is_new
        }
        other => return Err(Error::Invalid(format!("未知实体 {other}"))),
    };
    m.save(&cfg)?;
    push_state(m, view)?;
    if let Some((entity, id)) = saved {
        push(view, json!({ "t": "saved", "entity": entity, "id": id }));
    }
    toast(view, "ok", if created { "已新增" } else { "已保存" });

    // 「Upload」= 存盘 + 立刻部署这一条
    if msg.get("runAfterSave").and_then(Value::as_bool).unwrap_or(false) {
        if let Some(pid) = saved_profile {
            return deploy(m, view, &json!({ "ids": [pid] }));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- 删除 / 复制

fn delete(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
    let mut cfg = m.load()?;
    let note = match msg.get("entity").and_then(Value::as_str).unwrap_or("") {
        "server" => {
            let r = config::remove_server(&mut cfg, id);
            format!(
                "已删除服务器，连带 {} 个上传配置、{} 条命令",
                r.profiles, r.commands
            )
        }
        "command" => {
            let n = config::remove_command(&mut cfg, id);
            if n > 0 {
                format!("已删除命令，并从 {n} 个上传配置里解绑")
            } else {
                "已删除命令".into()
            }
        }
        "profile" => {
            config::remove_profile(&mut cfg, id);
            "已删除上传配置".into()
        }
        other => return Err(Error::Invalid(format!("未知实体 {other}"))),
    };
    m.save(&cfg)?;
    push_state(m, view)?;
    toast(view, "ok", &note);
    Ok(())
}

fn copy(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
    let mut cfg = m.load()?;
    let done = match msg.get("entity").and_then(Value::as_str).unwrap_or("") {
        "server" => config::copy_server(&mut cfg, id).is_some(),
        "command" => config::copy_command(&mut cfg, id).is_some(),
        "profile" => config::copy_profile(&mut cfg, id).is_some(),
        other => return Err(Error::Invalid(format!("未知实体 {other}"))),
    };
    if !done {
        return Err(Error::NotFound("要复制的条目不存在".into()));
    }
    m.save(&cfg)?;
    push_state(m, view)?;
    toast(view, "ok", "已复制一份（名称带「副本」后缀）");
    Ok(())
}

// ---------------------------------------------------------------- 远程操作

fn server_and_proxy(cfg: &fast_deploy_core::AppConfig, sid: u32) -> Option<(SshServer, Option<SshServer>)> {
    let server = config::find_server(cfg, sid)?.clone();
    let proxy = server.proxy.and_then(|p| config::find_server(cfg, p).cloned());
    Some((server, proxy))
}

fn test_conn(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let cfg = m.load()?;
    let targets: Vec<SshServer> = match msg.get("id").and_then(Value::as_u64) {
        Some(id) => config::find_server(&cfg, id as u32).cloned().into_iter().collect(),
        None => cfg.servers.clone(),
    };
    if targets.is_empty() {
        toast(view, "warn", "还没有配置服务器");
        return Ok(());
    }
    let task = host::begin_task("Fast Deploy · 测试连接", true);
    let mut sink = OutputSink::new(Some(&task)).with_view(Some(view));
    let mut ok = 0usize;
    for s in &targets {
        let proxy = s.proxy.and_then(|p| config::find_server(&cfg, p).cloned());
        let t = ProcessTransport::new(proxy);
        match DeployTransport::check_connection(&t, s) {
            Ok(st) if st.success => {
                ok += 1;
                sink.info(&format!("✓ {} 连接成功", s.endpoint()));
            }
            Ok(st) => sink.error(&format!("✗ {} 连接失败：{}", s.endpoint(), st.message)),
            Err(e) => sink.error(&format!("✗ {} 连接失败：{e}", s.endpoint())),
        }
    }
    let summary = format!("连接测试完成：{ok}/{} 成功", targets.len());
    toast(view, if ok == targets.len() { "ok" } else { "error" }, &summary);
    Ok(())
}

/// 主机配置弹窗里的「连接测试」：用表单里**还没保存**的内容连一次
/// （对齐 HostSettingsDialog.testConnect → saveServerInfo(test=true) 的语义）
fn test_inline(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let cfg = m.load()?;
    let mut s: SshServer = entity_data(msg, "服务器")?;
    // 编辑态页面拿不到旧密码时，沿用已存的那份
    if s.password.is_empty() {
        if let Some(old) = config::find_server(&cfg, s.id) {
            s.password = old.password.clone();
        }
    }
    if let Err(e) = validate_server(&s) {
        toast(view, "error", &format!("配置不完整：{e}"));
        return Ok(());
    }
    let proxy = s.proxy.and_then(|p| config::find_server(&cfg, p).cloned());
    let task = host::begin_task("Fast Deploy · 连接测试", false);
    let mut sink = OutputSink::new(Some(&task)).with_view(Some(view));
    let t = ProcessTransport::with_setting(cfg.setting.clone(), proxy);
    match DeployTransport::check_connection(&t, &s) {
        Ok(st) if st.success => {
            sink.info(&format!("✓ {} 连接成功", s.endpoint()));
            toast(view, "ok", "测试成功");
        }
        Ok(st) => {
            let msg = format!("✗ {} 连接失败：{}", s.endpoint(), st.message);
            sink.error(&msg);
            toast(view, "error", &msg);
        }
        Err(e) => {
            let msg = format!("✗ {} 连接失败：{e}", s.endpoint());
            sink.error(&msg);
            toast(view, "error", &msg);
        }
    }
    Ok(())
}

fn browse(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let cfg = m.load()?;
    let sid = msg.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
    let path = msg.get("path").and_then(Value::as_str).unwrap_or("/");
    let Some((server, proxy)) = server_and_proxy(&cfg, sid) else {
        toast(view, "error", "先选一台服务器再浏览目录");
        return Ok(());
    };
    let task = host::begin_task("Fast Deploy · 浏览远端目录", true);
    let mut sink = OutputSink::new(Some(&task)).with_view(Some(view));
    let t = ProcessTransport::new(proxy);
    match DeployTransport::list_dir(&t, &server, path, &mut sink) {
        Ok(entries) => push(
            view,
            json!({ "t": "remote", "path": path, "serverId": sid, "entries": entries }),
        ),
        Err(e) => toast(view, "error", &format!("列目录失败：{e}")),
    }
    Ok(())
}

// ---------------------------------------------------------------- 终端 / 单条命令

/// 在 IDE 里开一个 ssh 终端，直连这台服务器（对应 Actions 里的「终端」）
/// 自检：直接用宿主跑几条探测，把原始输出同时吐到面板控制台和 IDE 日志。
///
/// `exit=5` 且 stdout/stderr 全空时的二分思路：
/// ① `ssh -V`（不联网、不加 env、必定有输出）—— 拿不到内容就说明是宿主执行层，
///    与 ssh 参数、网络、密码都无关；
/// ② 同样带 env 再跑一次 —— 验证 env 通道；
/// ③ 裸连（只留超时和 BatchMode）—— 把「能跑 ssh」和「认证参数」分开；
/// ④ 真实参数 + `-v` —— 看 ssh 究竟走到哪一步。
fn diag(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let conn_only = msg.get("connOnly").and_then(Value::as_bool).unwrap_or(false);
    let cfg = m.load()?;
    let prog = cfg.setting.ssh_program.clone();
    // 面板和 IDE 日志双写：面板刷新丢了，还能在 IDE 日志里翻到
    let log = |s: String| {
        host::log(LogLevel::Info, &format!("[fast-deploy][diag] {s}"));
        push(view, json!({ "t": "log", "line": s, "level": "info" }));
    };

    if !conn_only {
        log("—— 自检 ——".to_string());
        log(format!("ssh 程序：{prog}"));
        log(format!("插件目录：{:?}", host::fs::plugin_dir().map(|p| p.to_string())));

        // ① 最纯粹的探测：不联网、不加 env。ssh -V 把版本号写到 stderr，
        //    这一步也拿不到东西，说明问题在宿主执行层而非 ssh 本身。
        match host::run_process(&prog, &["-V".to_string()], None) {
            Ok(o) => {
                log(format!("① run_process  ssh -V → status={:?}  out={:?}  err={:?}", o.status, o.stdout, o.stderr));
                if o.stdout.trim().is_empty() && o.stderr.trim().is_empty() {
                    log("   ⚠ ssh 连版本号都没吐出来 → 进程在执行前就被宿主拦下了。".to_string());
                    log("   最常见原因：ssh.exe 被 Windows 更新替换，内容哈希和授权记录不一致。".to_string());
                    log("   处理办法：点上方「修复授权」，在权限页里重新批准 ssh 与 scp。".to_string());
                }
            }
            Err(e) => {
                log(format!("① run_process  ssh -V → 宿主报错：{e}"));
                log("   ⚠ 同上：多半是哈希不一致或授权被撤销，点「修复授权」重新批准。".to_string());
            }
        }

        // ② 带 env 跑同一条：验证 env 通道（SDK 说明 env 是追加，同名键会直接报错）
        let cmd = host::Command {
            program: prog.clone(),
            args: vec!["-V".to_string()],
            env: vec![("FAST_DEPLOY_DIAG".to_string(), "1".to_string())],
        };
        match host::run_command(&cmd, None, None) {
            Ok(o) => log(format!("② run_command  ssh -V + env → status={:?}  out={:?}  err={:?}", o.status, o.stdout, o.stderr)),
            Err(e) => log(format!("② run_command  ssh -V + env → 宿主报错：{e}")),
        }
    }

    let Some(server) = cfg.servers.first() else {
        log("没有配置任何主机，跳过连通性探测".to_string());
        return Ok(());
    };

    // ③ 裸连：只留超时和 BatchMode，不涉及密码/askpass
    let bare = vec![
        "-o".to_string(), "StrictHostKeyChecking=accept-new".to_string(),
        "-o".to_string(), format!("ConnectTimeout={}", cfg.setting.connect_timeout.max(1)),
        "-o".to_string(), "BatchMode=yes".to_string(),
        "-p".to_string(), server.port.to_string(),
        "--".to_string(),
        server.target(),
        "true".to_string(),
    ];
    match host::run_process(&prog, &bare, None) {
        Ok(o) => log(format!("③ 裸连 BatchMode → status={:?}  err={}", o.status, full(&o.stderr))),
        Err(e) => log(format!("③ 裸连 BatchMode → 宿主报错：{e}")),
    }

    // ④ 真实参数 + -v，看 ssh 走到哪一步
    let mut args = match ssh_common_args(server, &cfg.setting, None) {
        Ok(a) => a,
        Err(e) => {
            log(format!("④ 主机配置校验失败：{e}"));
            return Ok(());
        }
    };
    let terminator = args.pop(); // 把 `--` 留在位置参数之前
    args.push("-v".to_string());
    if let Some(t) = terminator {
        args.push(t);
    }
    args.push(server.target());
    args.push("true".to_string());
    log(format!("④ 真实参数 -v → 命令：{prog} {}", args.join(" ")));
    match host::run_process(&prog, &args, None) {
        Ok(o) => log(format!(
            "④ 真实参数 -v → status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            o.status,
            full(&o.stdout),
            full(&o.stderr)
        )),
        Err(e) => log(format!("④ 真实参数 -v → 宿主报错：{e}")),
    }

    // ⑤ 认证信息（不打印密码明文）
    log(format!(
        "⑤ 认证：有密码={}  私钥={}  目标={}",
        server.has_password(),
        server.pem_private_key,
        server.target()
    ));
    // ④ 用的是 run_process，不带 askpass 通道：密码认证必然停在
    // `read_passphrase: can't open /dev/tty` → `Permission denied`。
    // 这不是部署失败，只是这条自检路径没有密码入口，说清楚免得被误读。
    if server.has_password() {
        log("   ℹ ④ 走的是不带 askpass 的裸 ssh，密码认证在这里一定失败（read_passphrase 没有 tty）；\
             真实部署会经 SSH_ASKPASS 传密码，请以「上传/命令」的结果为准。"
            .to_string());
    }
    Ok(())
}

/// 保留换行的多行输出，空内容显式标出来（"空"和"没捕获到"是两回事）
fn full(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        return "(空)".to_string();
    }
    let mut cut: String = t.chars().take(4000).collect();
    if t.chars().count() > 4000 {
        cut.push_str("\n…(截断)");
    }
    cut
}

/// 密码终端的宿主命令：ssh 参数不变，环境里挂上自动喂密码的 askpass
fn terminal_session_command(
    server: &SshServer,
    program: &str,
    args: &[String],
) -> Result<host::Command, fast_deploy_core::DeployError> {
    let askpass = TerminalAskpass::prepare(&server.password)?;
    Ok(host::Command {
        program: program.to_string(),
        args: args.to_vec(),
        env: askpass.env(),
    })
}

fn terminal(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let cfg = m.load()?;
    let sid = msg.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
    let Some((server, proxy)) = server_and_proxy(&cfg, sid) else {
        toast(view, "error", "这台服务器已经不存在了");
        return Ok(());
    };
    if let Err(e) = validate_server(&server) {
        toast(view, "error", &format!("{} 配置不完整：{e}", server.endpoint()));
        return Ok(());
    }
    let mut args = match ssh_common_args(&server, &cfg.setting, proxy.as_ref()) {
        Ok(a) => a,
        Err(e) => {
            toast(view, "error", &format!("{} 配置不安全或不完整：{e}", server.endpoint()));
            return Ok(());
        }
    };
    args.push(server.target());
    let title = format!("{}@{}", server.username, server.ip);

    // 密码认证：走 IDE 终端会话 + askpass，点开就是已登录的终端，不用再手输密码
    if server.has_password() {
        match terminal_session_command(&server, &cfg.setting.ssh_program, &args) {
            Ok(cmd) => {
                let key = format!("fast-deploy-term-{}", server.id);
                match host::open_terminal_session(&key, &title, &cmd) {
                    Ok(_) => {
                        toast(view, "ok", &format!("已在终端连接 {title}"));
                        return Ok(());
                    }
                    Err(e) => {
                        // 会话要求窗口里有已信任的项目；开不了就退回普通终端（手动输密码）
                        host::log(
                            LogLevel::Warn,
                            &format!("[fast-deploy] 带密码的终端会话打不开，回退普通终端：{e}"),
                        );
                        match host::open_terminal(&title, &cfg.setting.ssh_program, &args) {
                            Ok(()) => toast(
                                view,
                                "warn",
                                &format!("已打开终端 {title}，但未能自带密码：{e}"),
                            ),
                            Err(e2) => toast(view, "error", &format!("开不了终端：{e2}")),
                        }
                        return Ok(());
                    }
                }
            }
            Err(e) => {
                host::log(LogLevel::Warn, &format!("[fast-deploy] 终端 askpass 准备失败：{e}"));
            }
        }
    }

    match host::open_terminal(&title, &cfg.setting.ssh_program, &args) {
        Ok(()) => toast(view, "ok", &format!("已打开终端 {title}")),
        // 宿主可能没有开通终端权限，或当前窗口没有项目——都不该炸掉面板
        Err(e) => toast(view, "error", &format!("开不了终端：{e}")),
    }
    Ok(())
}

/// 执行一条命令（对应 Actions 里的「命令」）
fn run_command(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let cfg = m.load()?;
    let cid = msg.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
    let Some(cmd) = config::find_command(&cfg, cid) else {
        toast(view, "error", "这条命令已经不存在了");
        return Ok(());
    };
    let cmd = cmd.clone();
    let sid = msg
        .get("serverId")
        .and_then(Value::as_u64)
        .map(|x| x as u32)
        .filter(|x| *x != 0)
        .unwrap_or(cmd.ssh_id);
    let Some((server, proxy)) = server_and_proxy(&cfg, sid) else {
        toast(view, "error", "请先给这条命令指定服务器");
        return Ok(());
    };

    let title = format!("Fast Deploy · {}", cmd.title);
    let task = host::begin_task(&title, true);
    let flag = CancelFlag::default();
    let mut sink = OutputSink::new(Some(&task))
        .with_view(Some(view))
        .with_cancel_flag(flag.clone());
    push(view, json!({ "t": "busy", "on": true, "title": title }));

    let t = ProcessTransport::with_setting(cfg.setting.clone(), proxy).with_cancel_flag(flag);
    let spec = CommandSpec::new(cmd.dir.clone(), cmd.content.clone());
    let outcome = DeployTransport::exec(&t, &server, &spec, &mut sink);
    let want = server.success_command_exit_code;
    match outcome {
        Ok(r) if r.exit_code == want => {
            sink.progress_state("done");
            push(view, json!({ "t": "busy", "on": false }));
            toast(view, "ok", &format!("{} 执行完成", cmd.title));
        }
        Ok(r) => {
            sink.progress_state("failed");
            push(view, json!({ "t": "busy", "on": false }));
            toast(view, "error", &format!("{} 退出码 {}", cmd.title, r.exit_code));
        }
        Err(e) => {
            let state = if e == fast_deploy_core::DeployError::Cancelled { "cancelled" } else { "failed" };
            sink.progress_state(state);
            push(view, json!({ "t": "busy", "on": false }));
            sink.error(&format!("{} 执行失败：{e}", cmd.title));
            toast(view, "error", &format!("{} 执行失败：{e}", cmd.title));
        }
    }
    Ok(())
}

/// 打开宿主原生文件选择器，把选中的路径回填到页面输入框
fn pick_file(view: &str, msg: &Value) -> Result<(), Error> {
    let into = msg.get("into").and_then(Value::as_str).unwrap_or("file");
    let (title, filter) = match into {
        "pem" => ("选择私钥文件", "私钥"),
        "import" => ("选择 Easy Deploy 导出的加密文件", "配置文件"),
        "migrate" => ("选择 deploy-helper-settings.xml", "XML"),
        _ => ("选择要上传的文件", "所有文件"),
    };
    let dialog = FileDialog {
        save: false,
        name: None,
        filters: vec![FileFilter { name: filter.to_string(), extensions: vec![] }],
    };
    match host::pick_file(title, &dialog) {
        Ok(Some(path)) => push(view, json!({ "t": "picked", "path": path, "into": into })),
        Ok(None) => {}
        // 选不到文件不该打断录入，手写路径照样能用
        Err(e) => toast(view, "warn", &format!("打不开文件选择器，直接填路径也可以：{e}")),
    }
    Ok(())
}

// ---------------------------------------------------------------- 复制 / 粘贴配置

/// 「复制配置 / 复制命令」：整条序列化成 Easy Deploy 的 JSON 放进系统剪贴板。
///
/// 与 Java 版 `CopyUploadProfileAction` 等价：`Gson.toJson(obj)` → 剪贴板，
/// **紧凑格式、不弹框、不给编辑入口**。换台机器粘回去即可。
fn clip_copy(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let cfg = m.load()?;
    let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
    let value = match msg.get("entity").and_then(Value::as_str).unwrap_or("") {
        "profile" => {
            let p = config::find_profile(&cfg, id)
                .ok_or_else(|| Error::NotFound("这条上传配置已经不存在了".into()))?;
            share::profile_to_json(p)
        }
        "command" => {
            let c = config::find_command(&cfg, id)
                .ok_or_else(|| Error::NotFound("这条命令已经不存在了".into()))?;
            share::command_to_json(c)
        }
        other => return Err(Error::Invalid(format!("未知实体 {other}"))),
    };
    // Gson 的 toJson 是紧凑格式，这里保持一致
    let text = serde_json::to_string(&value)
        .map_err(|e| Error::Failed(format!("序列化失败：{e}")))?;
    match host::copy_to_clipboard(&text) {
        Ok(()) => toast(view, "ok", "已复制，可在另一台机器上粘贴"),
        Err(e) => {
            // 把宿主给的真实原因带出来：之前一律写成「去设置里授权」，
            // 但权限早就授过了，用户按提示找不到地方可勾。
            host::log(LogLevel::Warn, &format!("[fast-deploy] 写剪贴板失败: {e}"));
            toast(
                view,
                "error",
                &format!("复制失败：{e}（设置 › 插件 › Fast Deploy › 权限 里勾上「剪贴板」）"),
            );
        }
    }
    Ok(())
}

/// 「粘贴配置 / 粘贴命令」：把页面输入框里的 JSON 反序列化，交给「新增」弹窗预填。
///
/// 与 Java 版 `PasteUploadProfileAction` 语义一致（读剪贴板 → 反序列化 → 交给对话框），
/// 但**不在这里读系统剪贴板**：宿主的 `clipboard.read` 只允许「用户发起的命令/视图动作」调用，
/// 声明式 web view 发来的消息一律 `Denied`（实测日志：`clipboard.read (only in a command or
/// view action the user ran)`）。所以页面自己弹一个输入框，用户 Ctrl+V 把 JSON 贴进来，
/// 再把文本发到这里——效果相同，也不受权限限制。
fn clip_apply(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let entity = msg
        .get("entity")
        .and_then(Value::as_str)
        .unwrap_or("profile")
        .to_string();
    let text = msg.get("text").and_then(Value::as_str).unwrap_or("").to_string();
    if text.trim().is_empty() {
        toast(view, "warn", "剪贴板是空的，先复制一条配置");
        return Ok(());
    }
    apply_pasted(m, view, &entity, &text)
}

/// 解析剪贴板/输入框里的单条 JSON，返回可回填给页面的数据。
///
/// 命令面板的「粘贴配置 / 粘贴命令」也用这一份（那边能合法读剪贴板），
/// 保证两条入口的清洗规则完全一致。
pub(crate) fn parse_clip(entity: &str, text: &str) -> Result<Value, Error> {
    let v: Value = serde_json::from_str(text)
        .map_err(|_| Error::Invalid("Json parse error".to_string()))?;
    match entity {
        "profile" => {
            let mut p = share::profile_from_json(&v).map_err(Error::Invalid)?;
            // 换机器粘贴时 sshId 基本对不上，归零让页面提示重选主机
            p.id = 0;
            p.uid.clear();
            Ok(serde_json::to_value(p).map_err(|e| Error::Failed(e.to_string()))?)
        }
        "command" => {
            let mut c = share::command_from_json(&v).map_err(Error::Invalid)?;
            c.id = 0;
            c.uid.clear();
            Ok(serde_json::to_value(c).map_err(|e| Error::Failed(e.to_string()))?)
        }
        other => Err(Error::Invalid(format!("未知实体 {other}"))),
    }
}

/// 解析后的落点：回推给页面，由页面打开「新增」弹窗预填。
fn apply_pasted(m: &mut Main, view: &str, entity: &str, text: &str) -> Result<(), Error> {
    let data = match parse_clip(entity, text) {
        Ok(d) => d,
        Err(Error::Invalid(msg)) => {
            // 文案对齐 Java 版的错误对话框
            toast(view, "error", &msg);
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    // 配置要挂到某台主机上：ssh_id 对不上时归零，页面会提示重选
    let mut data = data;
    if entity == "profile" {
        let cfg = m.load()?;
        let sid = data.get("ssh_id").and_then(Value::as_u64).unwrap_or(0) as u32;
        if config::find_server(&cfg, sid).is_none() {
            data["ssh_id"] = json!(0);
        }
    }
    push(view, json!({ "t": "clip-pasted", "entity": entity, "data": data }));
    Ok(())
}

// ---------------------------------------------------------------- 真机自检

/// 在**真实宿主**里跑一次导入链路自检，结果写进 IDE 日志（`[fast-deploy][selfcheck]`）。
///
/// 触发方式：插件目录里放一个 `.fd-selfcheck.json`（`{"paths":[…],"password":"…"}`），
/// 插件激活时读一次、跑完把它改成 `{"done":true}`，之后不再重复。
///
/// 只读：不写配置、不改任何主机，只回答三个问题——能读哪些目录、这份导出件能不能读、
/// 解出来的主机/命令/配置是多少。给「导入到底能不能用」提供宿主层的证据，而不是渲染图。
pub(crate) fn self_check() {
    let Ok(dir) = host::fs::plugin_dir() else { return };
    let sentinel = format!("{}/.fd-selfcheck.json", dir.trim_end_matches(['/', '\\']));
    let Ok(text) = host::fs::read_file(&sentinel) else { return };
    let Ok(spec) = serde_json::from_str::<Value>(&text) else { return };
    if spec.get("done").and_then(Value::as_bool).unwrap_or(false) {
        return;
    }
    let log = |s: String| host::log(LogLevel::Info, &format!("[fast-deploy][selfcheck] {s}"));

    log(format!("plugin_dir = {dir}"));
    match host::projects() {
        Ok(ps) => {
            log(format!("open projects = {}", ps.len()));
            for p in &ps {
                log(format!("  project root = {:?}", p.root().map_err(|e| e.to_string())));
            }
        }
        Err(e) => log(format!("projects() failed: {e}")),
    }

    let password = spec.get("password").and_then(Value::as_str).unwrap_or("");
    let paths: Vec<String> = spec
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    for p in &paths {
        match read_external_bytes(p) {
            Ok(bytes) => {
                log(format!("read OK   {p} ({} bytes)", bytes.len()));
                match transfer::bundle_from_encrypted(&bytes, password) {
                    Ok(bundle) => {
                        let s = bundle.summary(p);
                        log(format!(
                            "decrypt OK version={} hosts={} commands={} profiles={}",
                            s.version, s.hosts.len(), s.commands, s.profiles
                        ));
                        let mut tmp = fast_deploy_core::AppConfig::default();
                        match transfer::apply_bundle(&mut tmp, &bundle) {
                            Ok(st) => log(format!(
                                "apply OK  servers={} commands={} profiles={}（只写到内存，未落盘）",
                                st.servers, st.commands, st.profiles
                            )),
                            Err(e) => log(format!("apply FAIL {e}")),
                        }
                    }
                    Err(e) => log(format!("decrypt FAIL {e}")),
                }
            }
            Err(e) => log(format!("read FAIL  {p}: {e}")),
        }
    }
    log("DONE".to_string());
    // 插件目录内读写免授权；标记跑过，避免每次激活都重跑
    let _ = host::fs::write_file(&sentinel, r#"{"done":true}"#);
}

/// 选择目录（Easy Deploy 的本地文件字段既能选文件也能选目录）
fn pick_dir(view: &str, msg: &Value) -> Result<(), Error> {
    let into = msg.get("into").and_then(Value::as_str).unwrap_or("file");
    match host::pick_directory("选择要上传的目录", None) {
        Ok(Some(path)) => push(view, json!({ "t": "picked", "path": path, "into": into })),
        Ok(None) => {}
        Err(e) => toast(view, "warn", &format!("打不开目录选择器，直接填路径也可以：{e}")),
    }
    Ok(())
}

// ---------------------------------------------------------------- 部署

fn deploy(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let ids: Vec<u32> = msg
        .get("ids")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_u64()).map(|x| x as u32).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        toast(view, "warn", "先在上传配置列表里选中要部署的条目");
        return Ok(());
    }

    let cfg = m.load()?;
    let mut plans = Vec::new();
    for pid in &ids {
        let Some(p) = config::find_profile(&cfg, *pid) else {
            toast(view, "error", &format!("上传配置 #{pid} 已不存在"));
            return Ok(());
        };
        let dp = DeployProfile::new(true, p.ssh_id, p.id);
        match DeployPlan::build(&dp, &cfg.servers, &cfg.profiles, &cfg.commands) {
            Ok(plan) => plans.push(plan),
            Err(e) => {
                toast(view, "error", &format!("「{}」不可用：{e}", p.name));
                return Ok(());
            }
        }
    }

    let title = format!("Fast Deploy · 部署 {} 个配置", plans.len());
    let task = host::begin_task(&title, true);
    let flag = CancelFlag::default();
    let mut sink = OutputSink::new(Some(&task))
        .with_view(Some(view))
        .with_cancel_flag(flag.clone());
    let cancel_fn = || task.is_cancelled() || flag.get();
    let cancel: &CancelledFn<'_> = &cancel_fn;

    push(view, json!({ "t": "busy", "on": true, "title": title }));

    // 逐个建立传输通道（每台的跳板机不同，不能共用一个实例）
    let mut results: Vec<(String, Result<(), String>)> = Vec::new();
    for plan in &plans {
        sink.info(&format!("—— {} ——", plan.profile.name));
        let t = ProcessTransport::with_setting(cfg.setting.clone(), plan.proxy.clone())
            .with_cancel_flag(flag.clone());
        let r = fast_deploy_core::deploy::execute(&t, plan, &mut sink, Some(cancel));
        match r {
            Ok(_) => results.push((plan.profile.name.clone(), Ok(()))),
            Err(e) => {
                let msg = e.to_string();
                results.push((plan.profile.name.clone(), Err(msg.clone())));
                sink.error(&format!("✗ {msg}"));
                break; // 对齐 easy-deploy：首个失败即停，避免半套配置上线
            }
        }
    }

    let ok = results.iter().filter(|(_, r)| r.is_ok()).count();
    let failed: Vec<String> = results
        .iter()
        .filter_map(|(n, r)| r.as_ref().err().map(|e| format!("{n}: {e}")))
        .collect();
    let cancelled = task.is_cancelled() || flag.get();
    // 失败 / 取消只切状态，保留当前字节百分比，不清零
    sink.progress_state(if cancelled { "cancelled" } else if failed.is_empty() { "done" } else { "failed" });

    push(view, json!({ "t": "busy", "on": false }));
    push_state(m, view)?;

    let summary = if cancelled {
        format!("已取消（完成 {ok}/{}）", plans.len())
    } else if failed.is_empty() {
        format!("部署成功 {ok}/{}", plans.len())
    } else {
        format!("部署失败 {}/{}：{}", failed.len(), plans.len(), failed.join("；"))
    };
    toast(view, if failed.is_empty() && !cancelled { "ok" } else { "error" }, &summary);
    Ok(())
}

// ---------------------------------------------------------------- 全局导出 / 导入 / 迁移

/// 「导出配置」：对齐 `ConfigExportAction`。
///
/// Java 的流程是：问口令（空则提示 "Password is blank" 并中止）→ 写
/// `<默认目录>/EasyDeploy@<version>.json` → 打开所在目录。口令由页面上的密码框传进来，
/// 不进日志、不进导出件。
fn export(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let password = msg.get("password").and_then(Value::as_str).unwrap_or("");
    let cfg = m.load()?;
    let bundle = transfer::bundle_of(&cfg);
    let bytes = match transfer::bundle_to_encrypted(&bundle, password) {
        Ok(b) => b,
        Err(e) => {
            // 对齐 Java 的 Messages.showWarningDialog("Password is blank", title)
            toast(view, "warn", &e);
            return Ok(());
        }
    };
    let name = transfer::export_file_name();

    // 默认目录对齐 Easy Deploy 的 defaultExportImportPath（家目录）；
    // 没授权 fs.write 就退回插件私有目录——那里不需要任何授权。
    let home = format!("~/{name}");
    let path = match host::fs::write_bytes(&home, &bytes) {
        Ok(()) => home,
        Err(e) => {
            host::log(LogLevel::Warn, &format!("[fast-deploy] 写默认导出目录失败，改用插件目录: {e}"));
            let dir = host::fs::plugin_dir()?;
            let fallback = format!("{}/{}", dir.trim_end_matches(['/', '\\']), name);
            host::fs::write_bytes(&fallback, &bytes)?;
            fallback
        }
    };
    // 密文在编辑器里只会显示乱码，打开失败不影响导出本身
    let _ = host::open_location(&path, 0, 0);
    toast(view, "ok", &format!("已导出（加密）：{path}"));
    Ok(())
}

/// 「导入配置」：对齐 `ConfigImportAction`——选文件 → 问口令 → 解密 → 预览。
///
/// 这里只做到「预览」为止，真正写入要等页面确认后发 `import-apply`。
fn import(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let password = msg.get("password").and_then(Value::as_str).unwrap_or("");
    // 页面用 <input type="file"> 自己读出来的文件字节（base64）：任意路径、零授权。
    // 宿主的 fs.read 只能按清单里声明的前缀授权、运行时无法追加，
    // 所以「非固定路径」只能让页面把字节读出来交给插件，而不是插件去读盘。
    let inline = msg.get("data").and_then(Value::as_str).unwrap_or("");
    let file = msg.get("file").and_then(Value::as_str).unwrap_or("").trim();
    let name = msg
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(file);
    let bytes = if !inline.trim().is_empty() {
        match b64::decode(inline) {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => {
                toast(view, "error", "这个文件是空的，换一个试试");
                return Ok(());
            }
            Err(e) => {
                toast(view, "error", &format!("文件内容读坏了：{e}"));
                return Ok(());
            }
        }
    } else if !file.is_empty() {
        match read_external_bytes(file) {
            Ok(b) => b,
            Err(e) => {
                toast(view, "error", &read_denied_hint(&e, file));
                return Ok(());
            }
        }
    } else {
        return Err(Error::Invalid("请选择要导入的导出文件".into()));
    };
    let bundle = match transfer::bundle_from_encrypted(&bytes, password) {
        Ok(b) => b,
        Err(e) => {
            toast(view, "error", &e);
            return Ok(());
        }
    };
    m.set_pending_import(bundle.clone());
    push(view, json!({ "t": "preview", "kind": "import", "summary": bundle.summary(name) }));
    Ok(())
}

/// 预览确认后真正写入（对齐 `ImportExportUtil.importConfig`：追加 + id 重映射）
fn import_apply(m: &mut Main, view: &str) -> Result<(), Error> {
    let Some(bundle) = m.take_pending_import() else {
        toast(view, "error", "预览已过期，请重新导入");
        return Ok(());
    };
    let mut cfg = m.load()?;
    let stat = transfer::apply_bundle(&mut cfg, &bundle).map_err(Error::Failed)?;
    m.save(&cfg)?;
    push_state(m, view)?;

    // 密码不在文件里（Easy Deploy 存在 PasswordSafe），必须说清楚，不能让用户以为迁移是无损的
    let need_password = cfg
        .servers
        .iter()
        .filter(|s| s.auth_type.need_password() && s.password.is_empty())
        .count();
    let mut msg = format!(
        "已导入 {} 台服务器 / {} 条命令 / {} 个上传配置",
        stat.servers, stat.commands, stat.profiles
    );
    if need_password > 0 {
        msg.push_str(&format!("；有 {need_password} 台主机需要重新填写登录密码"));
    }
    toast(view, "ok", &msg);
    Ok(())
}

/// Easy Deploy 的配置目录（三种系统各一个根）
const JETBRAINS_ROOTS: [&str; 3] = [
    "~/.config/JetBrains",
    "~/AppData/Roaming/JetBrains",
    "~/Library/Application Support/JetBrains",
];

/// 扫描 IDEA 配置目录，找 `options/deploy-helper-settings.xml`
fn migrate_scan(view: &str) -> Result<(), Error> {
    let mut files: Vec<String> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    for root in JETBRAINS_ROOTS {
        let entries = match host::fs::read_dir(root) {
            Ok(e) => e,
            Err(Error::Denied(cap)) => {
                denied.push(cap);
                continue;
            }
            // 别的系统上这个目录压根不存在
            Err(_) => continue,
        };
        for entry in entries {
            if entry.kind != FileKind::Directory {
                continue;
            }
            let candidate = format!("{root}/{}/options/deploy-helper-settings.xml", entry.name);
            if host::fs::stat(&candidate).is_ok() {
                files.push(candidate);
            }
        }
    }
    push(view, json!({ "t": "migrate-candidates", "files": files, "denied": denied }));
    Ok(())
}

/// 「从 Easy Deploy 迁移」：读 XML → 解析 → 预览（确认后同样走 `import-apply`）
fn migrate(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let path = msg.get("path").and_then(Value::as_str).unwrap_or("").trim();
    if path.is_empty() {
        return Err(Error::Invalid("请选择 deploy-helper-settings.xml".into()));
    }
    let xml = match host::fs::read_file(path) {
        Ok(t) => t,
        Err(e) => {
            toast(view, "error", &read_denied_hint(&e, path));
            return Ok(());
        }
    };
    let bundle = match transfer::parse_easy_deploy_xml(&xml) {
        Ok(b) => b,
        Err(e) => {
            toast(view, "error", &e);
            return Ok(());
        }
    };
    m.set_pending_import(bundle.clone());
    push(view, json!({ "t": "preview", "kind": "migrate", "summary": bundle.summary(path) }));
    Ok(())
}

/// 读导入用的字节：绝对路径 / `~/` 直接读，裸文件名按插件私有目录解析。
fn read_external_bytes(path: &str) -> Result<Vec<u8>, Error> {
    let bytes = path.as_bytes();
    let looks_absolute =
        path.starts_with('~') || path.starts_with('/') || (bytes.len() > 2 && bytes[1] == b':');
    let target = if looks_absolute {
        path.to_string()
    } else {
        let dir = host::fs::plugin_dir()?;
        format!("{}/{}", dir.trim_end_matches(['/', '\\']), path)
    };
    // 1) 先看是不是落在已打开的项目里：导出件常被放在 <项目>/target 下，
    //    走 project.read 不需要任何 fs 授权（只需要 project.read，那是 required）。
    if let Some(project) = host::project_of(&target) {
        if let Ok(b) = project.read_bytes(&target) {
            return Ok(b);
        }
    }
    // 2) 项目外（家目录、其它盘）：需要 fs.read:<path> 授权
    host::fs::read_bytes(&target)
}

/// 读外部文件被拒时，给一句能照着做的话（而不是把 `fs.read:…` 甩给用户）。
///
/// 宿主的 `fs.read` 是**按路径前缀**授权的，清单里没声明过的前缀一律拒绝；
/// 运行时也没有"申请一次路径"的入口（只有网络有 `net:ask`）。所以走「填路径」时
/// 唯一零授权能读的地方是已打开的项目。导入面板另有「选文件」按钮：内容由页面读，
/// 任何路径都不需要授权——这里直接指向它，别再让用户去权限页找不存在的东西。
fn read_denied_hint(e: &Error, path: &str) -> String {
    match e {
        Error::Denied(cap) => {
            let project = host::projects()
                .ok()
                .and_then(|ps| ps.first().and_then(|p| p.root().ok()));
            match project {
                Some(root) => format!(
                    "读取 {path} 被拒绝：这条路径不在已授权的范围里（宿主的 fs 权限按前缀授权，运行时无法追加）。\
                     两种做法：① 点「配置文件」右边的按钮**选文件**——内容由面板自己读取，任何盘都能导入，不需要授权；\
                     ② 把文件复制到当前项目 {root} 里，再填路径导入。\
                     想永久直读这个目录，只能把「{cap}」写进插件清单。"
                ),
                None => format!(
                    "读取 {path} 被拒绝：这条路径不在已授权的范围里（宿主的 fs 权限按前缀授权，运行时无法追加）。\
                     点「配置文件」右边的按钮**选文件**即可导入任意路径的文件，不需要授权。"
                ),
            }
        }
        other => format!("读取 {path} 失败：{other}"),
    }
}

/// 「清除配置」：对齐 CleanConfigAction，必须手打确认句才执行
fn clean(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let typed = msg.get("confirm").and_then(Value::as_str).unwrap_or("");
    if typed.trim() != "Delete All Configuration" {
        return Err(Error::Invalid(
            "请输入 \"Delete All Configuration\" 确认清除".into(),
        ));
    }
    let mut cfg = m.load()?;
    cfg.servers.clear();
    cfg.profiles.clear();
    cfg.commands.clear();
    m.save(&cfg)?;
    push_state(m, view)?;
    toast(view, "ok", "已清除全部配置");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fast_deploy_core::AuthType;
    use openidea_plugin::mock::MockHost;

    fn host_ready() -> MockHost {
        MockHost::install().with_capabilities(&["storage", "project.read"])
    }

    fn seeded_main() -> (Main, fast_deploy_core::AppConfig) {
        let mut cfg = fast_deploy_core::AppConfig::default();
        cfg.servers = vec![SshServer::new(1, "10.0.0.5", "deploy")];
        let mut p = UploadProfile::new(20, 1, "release");
        p.file = "/local/app.jar".into();
        p.location = "/opt/app".into();
        cfg.profiles = vec![p];
        let m = Main::default();
        config::save_config(&crate::store::HostStore, &cfg).unwrap();
        (m, cfg)
    }

    #[test]
    fn init_pushes_state_with_entities() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        handle(&mut m, "servers", r#"{"t":"init"}"#).unwrap();
        // MockHost 会记录 post_view_message；这里断言不 panic 且配置可再次读出
        assert_eq!(m.load().unwrap().servers.len(), 1);
    }

    #[test]
    fn save_server_assigns_id_and_persists() {
        let _h = host_ready();
        let (_m, _) = seeded_main();
        let mut m = Main::default();
        let payload = json!({
            "t": "save",
            "entity": "server",
            "data": {
                "id": 0, "uid": "", "ip": "10.0.0.9", "port": 22, "username": "root",
                "auth_type": "Password", "pem_private_key": "~/.ssh/id_rsa",
                "proxy": null, "tag": "生产", "description": "新机",
                "success_command_exit_code": 0, "passphrase_secret": null,
                "password": "s3cret"
            }
        });
        handle(&mut m, "servers", &payload.to_string()).unwrap();
        let cfg = m.load().unwrap();
        let added = cfg.servers.iter().find(|s| s.ip == "10.0.0.9").expect("server saved");
        assert_eq!(added.id, 2);
        assert_eq!(added.auth_type, AuthType::Password);
        assert_eq!(added.password, "s3cret");
        assert_eq!(added.tag, "生产");
    }

    #[test]
    fn save_server_rejects_password_auth_without_password() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        let payload = json!({
            "t": "save", "entity": "server",
            "data": {
                "id": 0, "uid": "", "ip": "10.0.0.10", "port": 22, "username": "root",
                "auth_type": "Password", "pem_private_key": "", "proxy": null,
                "tag": "", "description": "", "success_command_exit_code": 0,
                "passphrase_secret": null, "password": ""
            }
        });
        let r = handle(&mut m, "servers", &payload.to_string());
        assert!(matches!(r, Err(Error::Invalid(_))), "got {r:?}");
    }

    #[test]
    fn copy_profile_creates_suffixed_duplicate() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        handle(&mut m, "servers", r#"{"t":"copy","entity":"profile","id":20}"#).unwrap();
        let cfg = m.load().unwrap();
        assert_eq!(cfg.profiles.len(), 2);
        assert!(cfg.profiles.iter().any(|p| p.name.contains("副本")));
    }

    #[test]
    fn delete_server_cascades() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        handle(&mut m, "servers", r#"{"t":"delete","entity":"server","id":1}"#).unwrap();
        let cfg = m.load().unwrap();
        assert!(cfg.servers.is_empty());
        assert!(cfg.profiles.is_empty());
    }

    #[test]
    fn unknown_action_reports_without_failing() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        assert!(handle(&mut m, "servers", r#"{"t":"nope"}"#).is_ok());
    }

    #[test]
    fn malformed_message_reports_without_failing() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        assert!(handle(&mut m, "servers", "not json").is_ok());
    }

    #[test]
    fn deploy_without_selection_is_a_no_op() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        assert!(handle(&mut m, "servers", r#"{"t":"deploy","ids":[]}"#).is_ok());
    }

    #[test]
    fn pick_file_pushes_picked_path_back_to_page() {
        let h = host_ready();
        h.answer_next_prompt(Some(&["C:/tmp/id_rsa.pem"]));
        let mut m = Main::default();
        handle(&mut m, "servers", r#"{"t":"pick-file","into":"pem"}"#).unwrap();
        let picked = h
            .view_messages()
            .into_iter()
            .map(|(_, msg)| msg)
            .find(|msg| msg.contains("\"picked\""));
        let Some(picked) = picked else {
            // 宿主可能拒绝该路径（平台相关），此时应降级成提示而不是报错
            return;
        };
        assert!(picked.contains("\"into\":\"pem\""), "{picked}");
        assert!(picked.contains("id_rsa.pem"), "{picked}");
    }

    #[test]
    fn terminal_and_run_command_on_missing_entities_do_not_fail() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        assert!(handle(&mut m, "servers", r#"{"t":"terminal","id":999}"#).is_ok());
        assert!(
            handle(&mut m, "servers", r#"{"t":"run-command","id":999,"serverId":999}"#).is_ok()
        );
    }

    /// 密码终端的 ssh 命令：askpass 走环境变量，密码不出现在参数与脚本里
    #[test]
    fn terminal_session_command_carries_askpass_env_without_leaking_password() {
        let _h = MockHost::install().with_capabilities(&[
            "storage",
            "project.read",
            "process:ssh",
            "fs.write:/openidea/plugin-data/mock/files",
            "fs.read:/openidea/plugin-data/mock/files",
        ]);
        let mut server = SshServer::new(7, "10.0.0.8", "root");
        server.auth_type = AuthType::Password;
        let password = "p@ss w&rd!%x\"'$";
        server.password = password.into();
        let args = vec!["-o".to_string(), "StrictHostKeyChecking=accept-new".to_string(), "root@10.0.0.8".to_string()];
        let cmd = terminal_session_command(&server, "ssh", &args).expect("应准备好终端命令");
        assert_eq!(cmd.program, "ssh");
        assert_eq!(cmd.args, args, "ssh 参数不应被改写");
        assert!(
            !cmd.args.iter().any(|a| a.contains(password)),
            "密码不能出现在命令行参数里: {:#?}",
            cmd.args
        );
        let env: std::collections::BTreeMap<_, _> = cmd.env.into_iter().collect();
        assert_eq!(env.get("SSH_ASKPASS_REQUIRE").map(String::as_str), Some("force"));
        assert_eq!(env.get("DISPLAY").map(String::as_str), Some(":0"));
        assert!(env.values().all(|v| v != password), "密码不应出现在环境变量里");
        let script = env.get("SSH_ASKPASS").expect("缺少 SSH_ASKPASS");
        assert!(script.ends_with("fast-deploy-term-askpass.cmd"), "{script}");
        let body = host::fs::read_file(script).expect("askpass 脚本应已写入插件目录");
        assert!(body.contains("type \"%~dp0.fast-deploy-term-pwd\""), "{body}");
        assert!(!body.contains(password), "脚本里不能落明文密码: {body}");
        let pwd_path = script.replace("fast-deploy-term-askpass.cmd", ".fast-deploy-term-pwd");
        assert_eq!(
            host::fs::read_file(&pwd_path).expect("终端 askpass 密码文件应存在"),
            password,
            "askpass 需能从插件目录读到登录密码"
        );
    }

    /// 密码认证的主机点「终端」：走 keyed terminal session（进入即带密码登录）
    #[test]
    fn terminal_with_password_opens_terminal_session() {
        let h = MockHost::install().with_capabilities(&[
            "storage",
            "project.read",
            "process:ssh",
            "fs.write:/openidea/plugin-data/mock/files",
        ]);
        let mut cfg = fast_deploy_core::AppConfig::default();
        let mut server = SshServer::new(7, "10.0.0.8", "root");
        server.auth_type = AuthType::Password;
        server.password = "s3cret".into();
        cfg.servers = vec![server];
        config::save_config(&crate::store::HostStore, &cfg).unwrap();
        let mut m = Main::default();
        handle(&mut m, "servers", r#"{"t":"terminal","id":7}"#).unwrap();
        assert!(
            h.finish_terminal("fast-deploy-term-7").is_some(),
            "应通过 open_terminal_session 打开带密码的终端"
        );
    }

    // ---------------------------------------------------------- 复制 / 粘贴

    /// 复制：写系统剪贴板（宿主允许 web 视图写，只有读被限制）。
    #[test]
    fn clip_copy_puts_compact_json_on_the_clipboard() {
        let h = MockHost::install().with_capabilities(&["storage", "project.read", "clipboard"]);
        let (mut m, cfg) = seeded_main();
        let msg = json!({ "t": "clip-copy", "entity": "profile", "id": cfg.profiles[0].id });
        handle(&mut m, "servers", &msg.to_string()).unwrap();
        let text = h.clipboard().expect("剪贴板里应有内容");
        // Gson.toJson 的紧凑格式：不能有换行/缩进
        assert!(!text.contains('\n'), "应为紧凑 JSON：{text}");
        let v: Value = serde_json::from_str(&text).expect("合法 JSON");
        assert_eq!(v["name"], json!(cfg.profiles[0].name));
        assert_eq!(v["location"], json!("/opt/app"));
    }

    /// 粘贴走「页面输入框里的文本」，不再依赖宿主剪贴板（web 视图消息读不到剪贴板）。
    #[test]
    fn clip_apply_pastes_profile_from_textarea_text() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        let cfg = m.load().unwrap();
        let p = cfg.profiles[0].clone();
        let text = serde_json::to_string(&share::profile_to_json(&p)).unwrap();
        let msg = json!({ "t": "clip-apply", "entity": "profile", "text": text });
        handle(&mut m, "servers", &msg.to_string()).unwrap();
        // 配置没被写盘，只是回推给页面预填
        assert_eq!(m.load().unwrap().profiles.len(), cfg.profiles.len());
    }

    #[test]
    fn clip_apply_reports_bad_json_and_keeps_config() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        let before = m.load().unwrap();
        let msg = json!({ "t": "clip-apply", "entity": "profile", "text": "{not json" });
        handle(&mut m, "servers", &msg.to_string()).unwrap();
        assert_eq!(m.load().unwrap().profiles.len(), before.profiles.len());
    }

    /// 命令面板入口用的解析函数：id 归零，未知名实体报 Invalid。
    #[test]
    fn parse_clip_zeroes_id_and_rejects_unknown_entity() {
        let _h = host_ready();
        let (_, cfg) = seeded_main();
        let p = cfg.profiles[0].clone();
        let text = serde_json::to_string(&share::profile_to_json(&p)).unwrap();
        let v = parse_clip("profile", &text).unwrap();
        assert_eq!(v["id"], json!(0));
        assert!(matches!(parse_clip("nope", &text), Err(Error::Invalid(_))));
        assert!(matches!(parse_clip("profile", "x"), Err(Error::Invalid(_))));
    }

    // ---------------------------------------------------------- 全局导出 / 导入 / 迁移

    fn plugin_path(name: &str) -> String {
        let dir = host::fs::plugin_dir().unwrap();
        format!("{}/{}", dir.trim_end_matches(['/', '\\']), name)
    }

    fn messages(h: &MockHost) -> Vec<String> {
        h.view_messages().into_iter().map(|(_, m)| m).collect()
    }

    #[test]
    fn export_without_password_only_warns() {
        let h = host_ready();
        let (mut m, _) = seeded_main();
        // 对齐 Java：空口令提示 "Password is blank" 并中止，不写任何文件
        handle(&mut m, "servers", r#"{"t":"export"}"#).unwrap();
        assert!(messages(&h).iter().any(|m| m.contains("Password is blank")), "{:?}", messages(&h));
    }

    #[test]
    fn export_writes_ciphertext_named_like_easy_deploy() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        handle(&mut m, "servers", r#"{"t":"export","password":"pw"}"#).unwrap();

        // 没有 fs.write 授权时退回插件私有目录
        let bytes = host::fs::read_bytes(&plugin_path(&transfer::export_file_name()))
            .expect("导出件应写进插件目录");
        assert!(!String::from_utf8_lossy(&bytes).contains("hostInfos"), "文件应是纯密文");
        // 用同一个口令能解回来
        let bundle = transfer::bundle_from_encrypted(&bytes, "pw").unwrap();
        assert_eq!(bundle.host_infos.len(), 1);
    }

    #[test]
    fn import_previews_first_then_appends_on_confirm() {
        let h = host_ready();
        let (mut m, _) = seeded_main();
        handle(&mut m, "servers", r#"{"t":"export","password":"pw"}"#).unwrap();
        let path = plugin_path(&transfer::export_file_name());

        let msg = json!({ "t": "import", "password": "pw", "file": path }).to_string();
        handle(&mut m, "servers", &msg).unwrap();
        assert!(messages(&h).iter().any(|m| m.contains("\"preview\"")), "应先推预览");
        assert_eq!(m.load().unwrap().servers.len(), 1, "预览阶段不落盘");

        handle(&mut m, "servers", r#"{"t":"import-apply"}"#).unwrap();
        let cfg = m.load().unwrap();
        // Easy Deploy 的导入是追加：1 台变 2 台
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(cfg.profiles.len(), 2);
        // 密码不在导出件里，导入后为空
        assert!(cfg.servers.iter().all(|s| s.password.is_empty()));
    }

    /// 页面用 <input type="file"> 读到字节后直接发 base64：插件完全不解文件路径，
    /// 所以「任意路径、零授权」这条链路必须在消息层就能跑通。
    #[test]
    fn import_accepts_inline_bytes_without_touching_the_filesystem() {
        let h = host_ready();
        let (mut m, cfg) = seeded_main();
        handle(&mut m, "servers", r#"{"t":"export","password":"pw"}"#).unwrap();
        // 模拟页面：拿到导出件的原始字节（二进制密文），编码成 base64 发过来
        let bundle = transfer::bundle_of(&cfg);
        let encrypted = transfer::bundle_to_encrypted(&bundle, "pw").unwrap();

        let msg = json!({
            "t": "import",
            "name": "EasyDeploy@test.json",
            "data": b64::encode(&encrypted),
            "password": "pw",
        })
        .to_string();
        handle(&mut m, "servers", &msg).unwrap();
        let preview = messages(&h)
            .into_iter()
            .find(|m| m.contains("\"preview\""))
            .expect("应先推预览");
        let pv: Value = serde_json::from_str(&preview).expect("preview json");
        assert_eq!(pv["summary"]["source"], "EasyDeploy@test.json");
        assert_eq!(m.load().unwrap().servers.len(), 1, "预览阶段不落盘");

        handle(&mut m, "servers", r#"{"t":"import-apply"}"#).unwrap();
        assert_eq!(m.load().unwrap().servers.len(), 2);
    }

    #[test]
    fn import_with_wrong_password_keeps_config_untouched() {
        let h = host_ready();
        let (mut m, _) = seeded_main();
        handle(&mut m, "servers", r#"{"t":"export","password":"pw"}"#).unwrap();
        let path = plugin_path(&transfer::export_file_name());

        let msg = json!({ "t": "import", "password": "nope", "file": path }).to_string();
        handle(&mut m, "servers", &msg).unwrap();
        assert!(messages(&h).iter().any(|m| m.contains("解密失败")), "{:?}", messages(&h));
        // 没有预览就没有待写入的数据，确认也不会动配置
        handle(&mut m, "servers", r#"{"t":"import-apply"}"#).unwrap();
        assert_eq!(m.load().unwrap().servers.len(), 1);
    }

    #[test]
    fn import_apply_without_preview_is_a_no_op() {
        let _h = host_ready();
        let (mut m, _) = seeded_main();
        assert!(handle(&mut m, "servers", r#"{"t":"import-apply"}"#).is_ok());
        assert_eq!(m.load().unwrap().servers.len(), 1);
    }

    /// 真实 Easy Deploy 导出件走完整页面链路：`import`（选文件 + 口令）→ 预览 → `import-apply`。
    ///
    /// `FD_REAL_JSON=<EasyDeploy@x.y.z.json> FD_REAL_PASSWORD=<口令> cargo test real_json_import_through_message_bridge -- --nocapture`
    /// 只读真实文件；断言里不打印主机地址与口令。
    #[test]
    fn real_json_import_through_message_bridge() {
        let Ok(path) = std::env::var("FD_REAL_JSON") else { return; };
        let password = std::env::var("FD_REAL_PASSWORD").expect("FD_REAL_PASSWORD");
        let bytes = std::fs::read(&path).expect("read real export");
        let h = host_ready();
        // 真实场景：导出件放在 <项目>/target 下 → 走 project.read，不需要 fs 授权
        let root = path
            .rsplit_once(['/', '\\'])
            .map(|(dir, _)| dir.rsplit_once(['/', '\\']).map(|(up, _)| up.to_string()))
            .flatten()
            .unwrap_or_else(|| "/project".to_string());
        h.set_project_root(Some(&root));
        h.add_file_bytes(&path, &bytes);
        let mut m = Main::default();

        // 1) 页面发来的就是「文件路径 + 口令」这一条消息
        let msg = json!({ "t": "import", "password": password, "file": path }).to_string();
        handle(&mut m, "servers", &msg).unwrap();
        let preview = messages(&h)
            .into_iter()
            .find(|m| m.contains("\"preview\""))
            .unwrap_or_else(|| panic!("应先推只读预览，实际消息：{:?}", messages(&h)));
        let pv: Value = serde_json::from_str(&preview).expect("preview json");
        let summary = &pv["summary"];
        let hosts = summary["hosts"].as_array().expect("hosts").len();
        let commands = summary["commands"].as_u64().unwrap_or(0);
        let profiles = summary["profiles"].as_u64().unwrap_or(0);
        assert!(hosts > 0, "预览里没有主机");
        // 预览阶段绝不能落盘
        assert!(m.load().unwrap().servers.is_empty(), "预览阶段不该写配置");

        // 2) 用户点「导入」→ 追加落盘，登录密码一律为空
        handle(&mut m, "servers", r#"{"t":"import-apply"}"#).unwrap();
        let cfg = m.load().unwrap();
        assert_eq!(cfg.servers.len(), hosts);
        assert_eq!(cfg.commands.len(), commands as usize);
        assert_eq!(cfg.profiles.len(), profiles as usize);
        assert!(cfg.servers.iter().all(|s| s.password.is_empty()), "密码不该随文件导入");
        // 命令必须挂在自己的主机上，不能串号
        for c in &cfg.commands {
            assert!(cfg.servers.iter().any(|s| s.id == c.ssh_id), "命令挂到了不存在的主机");
        }
        println!("REAL_JSON_IMPORT_OK hosts={hosts} commands={commands} profiles={profiles}");
    }

    /// 同一份真实导出件，走「页面选文件 → base64 → 插件」这条零授权链路。
    /// 这条是本机唯一能读任意路径的方式，必须用真文件证明它能解出一样的结果。
    #[test]
    fn real_json_import_by_inline_bytes() {
        let Ok(path) = std::env::var("FD_REAL_JSON") else { return; };
        let password = std::env::var("FD_REAL_PASSWORD").expect("FD_REAL_PASSWORD");
        let bytes = std::fs::read(&path).expect("read real export");
        let h = host_ready();
        // 关键：故意不给任何项目根、也不放文件进 mock fs——插件手上只有 base64
        let mut m = Main::default();
        let msg = json!({
            "t": "import",
            "name": "EasyDeploy@inline.json",
            "data": b64::encode(&bytes),
            "password": password,
        })
        .to_string();
        handle(&mut m, "servers", &msg).unwrap();
        let preview = messages(&h)
            .into_iter()
            .find(|m| m.contains("\"preview\""))
            .unwrap_or_else(|| panic!("应先推只读预览，实际消息：{:?}", messages(&h)));
        let pv: Value = serde_json::from_str(&preview).expect("preview json");
        let summary = &pv["summary"];
        assert_eq!(summary["source"], "EasyDeploy@inline.json");
        let hosts = summary["hosts"].as_array().expect("hosts").len();
        let commands = summary["commands"].as_u64().unwrap_or(0);
        let profiles = summary["profiles"].as_u64().unwrap_or(0);
        assert!(hosts > 0 && commands > 0, "解出来的内容不对：{summary}");

        handle(&mut m, "servers", r#"{"t":"import-apply"}"#).unwrap();
        let cfg = m.load().unwrap();
        assert_eq!(cfg.servers.len(), hosts);
        assert_eq!(cfg.commands.len(), commands as usize);
        assert_eq!(cfg.profiles.len(), profiles as usize);
        println!("REAL_JSON_INLINE_OK hosts={hosts} commands={commands} profiles={profiles}");
    }

    #[test]
    fn migrate_scan_reports_candidates_or_missing_grant() {
        let h = host_ready();
        let mut m = Main::default();
        assert!(handle(&mut m, "servers", r#"{"t":"migrate-scan"}"#).is_ok());
        let msgs = messages(&h);
        assert!(msgs.iter().any(|m| m.contains("migrate-candidates")), "{msgs:?}");
    }

    #[test]
    fn migrate_previews_xml_then_applies() {
        let h = host_ready();
        let (mut m, _) = seeded_main();
        let path = plugin_path("deploy-helper-settings.xml");
        host::fs::write_file(
            &path,
            r#"<application><component name="SimpleDeployConfig">
                 <option name="sshServers"><list>
                   <SshServer>
                     <option name="id" value="5" />
                     <option name="ip" value="192.0.2.30" />
                     <option name="port" value="22" />
                     <option name="username" value="deploy" />
                     <option name="authType" value="1" />
                   </SshServer>
                 </list></option>
                 <option name="uploadProfiles"><list>
                   <UploadProfile>
                     <option name="id" value="9" />
                     <option name="sshId" value="5" />
                     <option name="name" value="from-ed" />
                     <option name="file" value="/local/a.jar" />
                     <option name="location" value="/opt/app" />
                     <option name="selected" value="true" />
                   </UploadProfile>
                 </list></option>
               </component></application>"#,
        )
        .unwrap();

        let msg = json!({ "t": "migrate", "path": path }).to_string();
        handle(&mut m, "servers", &msg).unwrap();
        assert!(messages(&h).iter().any(|m| m.contains("\"preview\"")), "{:?}", messages(&h));

        handle(&mut m, "servers", r#"{"t":"import-apply"}"#).unwrap();
        let cfg = m.load().unwrap();
        assert_eq!(cfg.servers.len(), 2);
        let migrated = cfg.servers.iter().find(|s| s.ip == "192.0.2.30").expect("迁移进来的主机");
        // 密码认证但密码为空：必须由用户重填
        assert!(migrated.auth_type.need_password());
        assert!(migrated.password.is_empty());
        let p = cfg.profiles.iter().find(|p| p.name == "from-ed").expect("迁移进来的配置");
        assert_eq!(p.ssh_id, migrated.id);
        assert!(p.selected, "XML 的 selected 要还原成 isSelected");
    }

    /// 真实验证：FD_REAL_XML 指向本机 deploy-helper-settings.xml 时，
    /// 用真实文件内容走一遍 migrate → preview → import-apply 消息桥。
    #[test]
    fn real_xml_migrate_through_message_bridge() {
        let Ok(path) = std::env::var("FD_REAL_XML") else { return; };
        let xml = std::fs::read_to_string(&path).expect("read real XML");
        let h = host_ready();
        let (mut m, _) = seeded_main();
        let local = plugin_path("real-deploy-helper-settings.xml");
        host::fs::write_file(&local, &xml).unwrap();

        let msg = json!({ "t": "migrate", "path": local }).to_string();
        handle(&mut m, "servers", &msg).unwrap();
        let msgs = messages(&h);
        assert!(msgs.iter().any(|s| s.contains("\"preview\"")), "{msgs:?}");
        assert!(msgs.iter().any(|s| s.contains("\"commands\":22")), "{msgs:?}");
        assert!(msgs.iter().any(|s| s.contains("\"profiles\":9")), "{msgs:?}");

        handle(&mut m, "servers", r#"{"t":"import-apply"}"#).unwrap();
        let cfg = m.load().unwrap();
        assert_eq!(cfg.servers.len(), 5, "原有 1 台 + 迁移 4 台");
        assert_eq!(cfg.commands.len(), 22);
        assert_eq!(cfg.profiles.len(), 10, "原有 1 个 + 迁移 9 个");
        assert!(cfg.servers.iter().all(|s| s.password.is_empty()));

        // 真实验证存证：把真实 XML 解析出的预览摘要与落盘结果写盘，
        // 供 web/index.html 用「真实数据」渲染截图。路径来自环境变量，不入库。
        if let Ok(dump) = std::env::var("FD_DUMP_JSON") {
            let summary = msgs.iter().find(|s| s.contains("\"preview\""))
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .and_then(|v| v.get("summary").cloned())
                .unwrap_or(serde_json::Value::Null);
            let out = serde_json::json!({
                "source": path,
                "summary": summary,
                "servers": cfg.servers,
                "commands": cfg.commands,
                "profiles": cfg.profiles,
            });
            std::fs::write(&dump, serde_json::to_string_pretty(&out).unwrap()).unwrap();
        }
    }
}
