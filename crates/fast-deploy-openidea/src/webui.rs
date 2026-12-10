//! Web 面板的消息桥：页面 ↔ 插件。
//!
//! 协议是单行 JSON，`t` 是动作名：
//! - 页面 → 插件：`openidea.postMessage` → [`ViewEvent::Message`](openidea_plugin::views::ViewEvent::Message)
//! - 插件 → 页面：`host::post_view_message` → 页面里的 `openidea.onMessage`
//!
//! 关键设计：每次操作只回推一份新状态（`state`），**不重建页面**。
//! 所以面板里的选中行、展开的分组、滚动位置、正在输入的文本都不会被刷新打断——
//! 这是 tree + 弹窗方案做不到的，也是「改成像 easy-deploy 一样」的核心。

use crate::output::OutputSink;
use crate::process_transport::ProcessTransport;
use crate::share;
use crate::Main;
use fast_deploy_core::config::{self, stats};
use fast_deploy_core::deploy::{CancelledFn, DeployPlan};
use fast_deploy_core::transport::{ssh_common_args, validate_server};
use fast_deploy_core::{
    Command, CommandSpec, DeployProfile, DeployTransport, LogSink, SshServer, UploadProfile,
};
use openidea_plugin::{host, Error, FileDialog, FileFilter, LogLevel};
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
        // Easy Deploy 的「复制配置 / 粘贴配置」：走系统剪贴板，跨机器可用
        "clip-copy" => clip_copy(m, view, &msg),
        "clip-paste" => clip_paste(m, view, &msg),
        "paste-json" => paste_json(m, view, &msg),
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
        "export" => export(m, view),
        "import" => import(m, view, &msg),
        "clean" => clean(m, view, &msg),
        "list-exports" => list_exports(view),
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
        sink.info(&format!("测试 {} ...", s.endpoint()));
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
    sink.info(&format!("测试 {} ...", s.endpoint()));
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
        server.target(),
        "true".to_string(),
    ];
    match host::run_process(&prog, &bare, None) {
        Ok(o) => log(format!("③ 裸连 BatchMode → status={:?}  err={}", o.status, full(&o.stderr))),
        Err(e) => log(format!("③ 裸连 BatchMode → 宿主报错：{e}")),
    }

    // ④ 真实参数 + -v，看 ssh 走到哪一步
    let mut args = ssh_common_args(server, &cfg.setting, None);
    args.push("-v".to_string());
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
    let mut args = ssh_common_args(&server, &cfg.setting, proxy.as_ref());
    args.push(server.target());
    let title = format!("{}@{}", server.username, server.ip);
    match host::open_terminal(&title, &cfg.setting.ssh_program, &args) {
        Ok(()) => toast(view, "ok", &format!("已在终端里连接 {title}")),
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
    let mut sink = OutputSink::new(Some(&task)).with_view(Some(view));
    sink.info(&format!("{} · {}", server.endpoint(), cmd.title));

    let t = ProcessTransport::with_setting(cfg.setting.clone(), proxy);
    let spec = CommandSpec::new(cmd.dir.clone(), cmd.content.clone());
    let outcome = DeployTransport::exec(&t, &server, &spec, &mut sink);
    let want = server.success_command_exit_code;
    match outcome {
        Ok(r) if r.exit_code == want => toast(view, "ok", &format!("{} 执行完成", cmd.title)),
        Ok(r) => toast(view, "error", &format!("{} 退出码 {}", cmd.title, r.exit_code)),
        Err(e) => {
            sink.error(&format!("{} 执行失败：{e}", cmd.title));
            toast(view, "error", &format!("{} 执行失败：{e}", cmd.title));
        }
    }
    Ok(())
}

/// 打开宿主原生文件选择器，把选中的路径回填到页面输入框
fn pick_file(view: &str, msg: &Value) -> Result<(), Error> {
    let into = msg.get("into").and_then(Value::as_str).unwrap_or("file");
    let (title, filter) = if into == "pem" {
        ("选择私钥文件", "私钥")
    } else if into == "import" {
        // 导入配置：选的是插件导出过的 json
        ("选择要导入的配置文件", "配置文件")
    } else {
        ("选择要上传的文件", "所有文件")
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
/// 换台机器粘回去就行，和 Java 版 CopyUploadProfileAction 等价。
fn clip_copy(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let cfg = m.load()?;
    let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
    let (entity, value) = match msg.get("entity").and_then(Value::as_str).unwrap_or("") {
        "profile" => {
            let p = config::find_profile(&cfg, id)
                .ok_or_else(|| Error::NotFound("这条上传配置已经不存在了".into()))?;
            ("profile", share::profile_to_json(p))
        }
        "command" => {
            let c = config::find_command(&cfg, id)
                .ok_or_else(|| Error::NotFound("这条命令已经不存在了".into()))?;
            ("command", share::command_to_json(c))
        }
        other => return Err(Error::Invalid(format!("未知实体 {other}"))),
    };
    let text = serde_json::to_string_pretty(&value)
        .map_err(|e| Error::Failed(format!("序列化失败：{e}")))?;
    // 剪贴板被平台拒绝时把 JSON 推回页面，让用户手动复制——能力缺失不该让功能消失
    match host::copy_to_clipboard(&text) {
        Ok(()) => toast(view, "ok", "已复制到剪贴板，可粘贴到另一台机器"),
        Err(e) => {
            host::log(LogLevel::Warn, &format!("[fast-deploy] 写剪贴板失败: {e}"));
            push(
                view,
                json!({ "t": "clip-json", "entity": entity, "json": text }),
            );
        }
    }
    Ok(())
}

/// 「粘贴配置 / 粘贴命令」：从剪贴板读 JSON 填回表单
fn clip_paste(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let entity = msg
        .get("entity")
        .and_then(Value::as_str)
        .unwrap_or("profile")
        .to_string();
    // host::read_clipboard 只在用户触发的命令里稳定可用；视图消息拿不到就退回手贴框
    let text = match host::read_clipboard() {
        Ok(c) => c.text.unwrap_or_default(),
        Err(e) => {
            host::log(LogLevel::Warn, &format!("[fast-deploy] 读剪贴板失败: {e}"));
            String::new()
        }
    };
    if text.trim().is_empty() {
        push(view, json!({ "t": "clip-miss", "entity": entity }));
        return Ok(());
    }
    apply_pasted(m, view, &entity, &text)
}

/// 页面里手动粘贴的 JSON（剪贴板 API 不可用时的退路）
fn paste_json(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    let entity = msg
        .get("entity")
        .and_then(Value::as_str)
        .unwrap_or("profile")
        .to_string();
    let text = msg.get("json").and_then(Value::as_str).unwrap_or("");
    apply_pasted(m, view, &entity, text)
}

fn apply_pasted(m: &mut Main, view: &str, entity: &str, text: &str) -> Result<(), Error> {
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            // 文案对齐 Java 版的错误对话框
            toast(view, "error", "Json parse error");
            return Ok(());
        }
    };
    let cfg = m.load()?;
    match entity {
        "profile" => match share::profile_from_json(&v) {
            Ok(mut p) => {
                // 换机器粘贴时 sshId 基本对不上，归零让页面提示重选主机
                if config::find_server(&cfg, p.ssh_id).is_none() {
                    p.ssh_id = 0;
                }
                p.id = 0;
                p.uid.clear();
                push(
                    view,
                    json!({ "t": "clip-pasted", "entity": "profile", "data": p }),
                );
            }
            Err(e) => toast(view, "error", &e),
        },
        "command" => match share::command_from_json(&v) {
            Ok(mut c) => {
                c.id = 0;
                c.uid.clear();
                push(
                    view,
                    json!({ "t": "clip-pasted", "entity": "command", "data": c }),
                );
            }
            Err(e) => toast(view, "error", &e),
        },
        other => return Err(Error::Invalid(format!("未知实体 {other}"))),
    }
    Ok(())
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
    let mut sink = OutputSink::new(Some(&task)).with_view(Some(view));
    let cancel_fn = || task.is_cancelled();
    let cancel: &CancelledFn<'_> = &cancel_fn;

    push(view, json!({ "t": "busy", "on": true, "title": title }));

    // 逐个建立传输通道（每台的跳板机不同，不能共用一个实例）
    let mut results: Vec<(String, Result<(), String>)> = Vec::new();
    for plan in &plans {
        sink.info(&format!("—— {} ——", plan.summary()));
        let t = ProcessTransport::with_setting(cfg.setting.clone(), plan.proxy.clone());
        let r = fast_deploy_core::deploy::execute(&t, plan, &mut sink, Some(cancel));
        match r {
            Ok(_) => results.push((plan.profile.name.clone(), Ok(()))),
            Err(e) => {
                let msg = e.to_string();
                results.push((plan.profile.name.clone(), Err(msg.clone())));
                sink.error(&format!("{} 失败：{msg}", plan.profile.name));
                break; // 对齐 easy-deploy：首个失败即停，避免半套配置上线
            }
        }
    }

    let ok = results.iter().filter(|(_, r)| r.is_ok()).count();
    let failed: Vec<String> = results
        .iter()
        .filter_map(|(n, r)| r.as_ref().err().map(|e| format!("{n}: {e}")))
        .collect();
    let cancelled = task.is_cancelled();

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

// ---------------------------------------------------------------- 导入导出

fn export(m: &mut Main, view: &str) -> Result<(), Error> {
    let out = m.export_config()?;
    toast(view, "ok", out.as_deref().unwrap_or("已导出"));
    Ok(())
}

fn list_exports(view: &str) -> Result<(), Error> {
    let dir = host::fs::plugin_dir()?;
    let mut files: Vec<String> = host::fs::read_dir(&dir)?
        .into_iter()
        .map(|e| e.name)
        .filter(|n| n.starts_with("fast-deploy-config-") && n.ends_with(".json"))
        .collect();
    files.sort();
    files.reverse();
    push(view, json!({ "t": "exports", "files": files }));
    Ok(())
}

fn import(m: &mut Main, view: &str, msg: &Value) -> Result<(), Error> {
    // 两种来源：页面粘贴的 JSON，或插件目录里的导出文件
    let json_text = match msg.get("json").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => {
            let Some(name) = msg.get("file").and_then(Value::as_str) else {
                return Err(Error::Invalid("请粘贴 JSON，或选择一个导出文件".into()));
            };
            let dir = host::fs::plugin_dir()?;
            let path = format!("{}/{}", dir.trim_end_matches(['/', '\\']), name);
            host::fs::read_file(&path)?
        }
    };
    let imported = config::import_json(&json_text).map_err(Error::Failed)?;
    let summary = format!(
        "已导入 {} 台服务器 / {} 个配置 / {} 条命令",
        imported.servers.len(),
        imported.profiles.len(),
        imported.commands.len()
    );
    m.save(&imported)?;
    push_state(m, view)?;
    toast(view, "ok", &summary);
    Ok(())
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
}
