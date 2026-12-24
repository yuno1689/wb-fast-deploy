//! Fast Deploy — OpenIDEA 一键部署插件适配器。
//! 领域逻辑在 fast-deploy-core；本文件只做宿主交互（命令、视图、存储、进程、任务）。
//!
//! 命令面（对齐 easy-deploy 的 40 个 Action，按平台能力裁剪后 21 个）：
//! 服务器 add/edit/delete/copy/test、命令 add/edit/delete/copy、
//! 配置 add/edit/delete/copy、部署（单选/多选/按选中项）、
//! 日志 show/clear、配置 export/import/clean、搜索、远端文件浏览、刷新。

mod b64;
mod output;
mod process_transport;
mod progress_upload;
mod share;
mod store;
mod transfer;
mod ui;
mod view;
mod webui;

use fast_deploy_core::config::{self, find_command, find_profile};
use fast_deploy_core::deploy::{CancelledFn, DeployPlan};
use fast_deploy_core::{AppConfig, DeployError, DeployProfile, DeployTransport, LogSink, SshServer};
use openidea_plugin::{
    host, Error, Invocation, NotificationLevel, Plugin,
    views::{Body, View, ViewEvent, Viewport, Views},
    register_plugin,
};
use std::cell::RefCell;

use output::{CancelFlag, OutputSink, CHANNEL};
use process_transport::ProcessTransport;
use store::HostStore;

/// 工具窗口 id（plugin.toml 中声明）
pub const VIEW_ID: &str = "servers";

/// 视图选中项 key
#[derive(Default)]
pub struct Main {
    selected: RefCell<Option<String>>,
    /// 树搜索关键字（空 = 不过滤）
    query: RefCell<String>,
    /// 导入 / 迁移预览通过后暂存的配置包，等页面发 `import-apply` 再落盘
    pending_import: RefCell<Option<transfer::Bundle>>,
}

impl Main {
    pub(crate) fn load(&self) -> Result<AppConfig, Error> {
        config::load_config(&HostStore).map_err(Error::Failed)
    }

    pub(crate) fn save(&self, cfg: &AppConfig) -> Result<(), Error> {
        config::save_config(&HostStore, cfg).map_err(Error::Failed)
    }

    pub(crate) fn set_pending_import(&self, bundle: transfer::Bundle) {
        *self.pending_import.borrow_mut() = Some(bundle);
    }

    pub(crate) fn take_pending_import(&self) -> Option<transfer::Bundle> {
        self.pending_import.borrow_mut().take()
    }

    pub(crate) fn selected_key(&self) -> Option<String> {
        self.selected.borrow().clone()
    }

    pub(crate) fn set_selected(&self, key: Option<String>) {
        *self.selected.borrow_mut() = key;
    }

    /// 删除后清理失效的选中项
    pub(crate) fn clear_selection_if(&self, key: &str) {
        let mut sel = self.selected.borrow_mut();
        if sel.as_deref() == Some(key) {
            *sel = None;
        }
    }

    /// 树的选中项操作（编辑/删除/部署）
    pub(crate) fn dispatch_node_action(
        &mut self,
        action: &str,
        node: view::Node,
        ctx: &Invocation,
    ) -> Result<Option<String>, Error> {
        let node_label = node.label();
        match (action, node) {
            ("edit", view::Node::Server(id)) => self.flow_server(Some(id)),
            ("edit", view::Node::Profile(id)) => self.flow_profile(Some(id)),
            ("edit", view::Node::Command(id)) => self.flow_command(Some(id)),
            ("edit", view::Node::Group(_)) => {
                Err(Error::Invalid("分组是自动聚合出来的，请选中其中的服务器再编辑".into()))
            }
            ("delete", view::Node::Server(id)) => self.flow_delete_server(id),
            ("delete", view::Node::Profile(id)) => self.flow_delete_profile(id),
            ("delete", view::Node::Command(id)) => self.flow_delete_command(id),
            ("delete", view::Node::Group(_)) => Err(Error::Invalid("分组不能删除".into())),
            ("deploy", view::Node::Profile(id)) => {
                let cfg = self.load()?;
                let p = find_profile(&cfg, id).ok_or_else(|| Error::NotFound("配置".into()))?;
                self.deploy(vec![DeployProfile::new(true, p.ssh_id, p.id)])
            }
            ("deploy", view::Node::Server(id)) => {
                let cfg = self.load()?;
                let dps: Vec<DeployProfile> = cfg
                    .profiles
                    .iter()
                    .filter(|p| p.ssh_id == id)
                    .map(|p| DeployProfile::new(true, p.ssh_id, p.id))
                    .collect();
                if dps.is_empty() {
                    return Err(Error::Invalid("该服务器下没有上传配置".into()));
                }
                self.deploy(dps)
            }
            ("deploy", view::Node::Group(_)) => Err(Error::Invalid("请选中服务器或其下的配置".into())),
            _ => {
                let _ = ctx;
                Err(Error::Invalid(format!(
                    "不支持对「{node_label}」执行 {action}"
                )))
            }
        }
    }

    // -----------------------------------------------------------------
    // 部署
    // -----------------------------------------------------------------

    /// 执行一组部署计划：一个可取消的宿主任务 + 独立输出面板
    fn deploy(&mut self, targets: Vec<DeployProfile>) -> Result<Option<String>, Error> {
        let cfg = self.load()?;
        if targets.is_empty() {
            return Err(Error::Failed("请先添加上传配置".into()));
        }
        let mut plans: Vec<DeployPlan> = Vec::new();
        for dp in &targets {
            plans.push(
                DeployPlan::build(dp, &cfg.servers, &cfg.profiles, &cfg.commands)
                    .map_err(deploy_error_to_sdk)?,
            );
        }

        let setting = process_transport::load_setting();
        let title = if plans.len() == 1 {
            format!("部署 {}", plans[0].profile.name)
        } else {
            format!("部署 {} 个配置", plans.len())
        };

        // 任务 = 进度条 + 取消按钮（OpenIDEA 的「停止」入口）
        let task = host::begin_task(&title, true);
        if setting.reveal_output {
            let _ = host::output_reveal(CHANNEL);
        }
        output::banner(&title);
        let flag = CancelFlag::default();
        let mut sink = OutputSink::new(Some(&task)).with_cancel_flag(flag.clone());

        let cancel_fn = || task.is_cancelled() || flag.get();
        let cancel: &CancelledFn<'_> = &cancel_fn;

        let mut ok_count = 0usize;
        let mut failures: Vec<String> = Vec::new();
        let mut cancelled = false;

        for plan in &plans {
            sink.info(&format!("—— {} ——", plan.profile.name));
            let transport = ProcessTransport::with_setting(setting.clone(), plan.proxy.clone())
                .with_cancel_flag(flag.clone());
            match fast_deploy_core::deploy::execute(&transport, plan, &mut sink, Some(cancel)) {
                Ok(_) => {
                    ok_count += 1;
                }
                Err(DeployError::Cancelled) => {
                    cancelled = true;
                    sink.error("已被用户取消");
                    break;
                }
                Err(e) => {
                    sink.error(&format!("✗ {e}"));
                    failures.push(format!("{}: {e}", plan.profile.name));
                    break; // 任一失败即停，避免半截状态继续下发
                }
            }
        }

        let total = plans.len();
        if cancelled || !failures.is_empty() {
            // 失败 / 取消保留上传阶段的字节进度，不用配置计数覆盖掉百分比
            sink.progress_state(if cancelled { "cancelled" } else { "failed" });
        } else {
            task.report(ok_count as u32, Some(total as u32), Some("完成"));
            sink.progress_state("done");
        }

        if cancelled {
            host::notify(NotificationLevel::Info, "Fast Deploy", "部署已取消");
            return Ok(Some(format!("部署已取消（完成 {ok_count}/{total}）")));
        }
        if !failures.is_empty() {
            // 失败时把输出面板最后几行带进通知，避免用户还要自己翻面板
            let tail = sink.tail(3);
            host::notify(
                NotificationLevel::Error,
                "Fast Deploy 部署失败",
                &format!("{}\n{tail}", failures.join("; ")),
            );
            return Err(Error::Failed(format!(
                "部署失败 {}（输出面板有完整日志）",
                failures.join("; ")
            )));
        }

        host::notify(
            NotificationLevel::Info,
            "Fast Deploy",
            &format!("✓ 部署成功：{ok_count}/{total} 个配置"),
        );
        Ok(Some(format!(
            "部署成功：{ok_count}/{total} 个配置（日志 {} 行，见 Fast Deploy 输出面板）",
            sink.lines().len()
        )))
    }

    // -----------------------------------------------------------------
    // 其它命令
    // -----------------------------------------------------------------

    fn test_connection(&self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let _ = ctx;
        let cfg = self.load()?;
        let server = self.ask_server(&cfg, "选择要测试的服务器")?;
        self.test_one(&cfg, &server)
    }

    fn test_one(&self, cfg: &AppConfig, server: &SshServer) -> Result<Option<String>, Error> {
        let proxy = server
            .proxy
            .and_then(|pid| cfg.servers.iter().find(|s| s.id == pid).cloned());
        let task = host::begin_task(&format!("测试连接 {}", server.endpoint()), true);
        let transport = ProcessTransport::new(proxy);
        let mut sink = OutputSink::new(Some(&task));
        match fast_deploy_core::transport::DeployTransport::check_connection(&transport, server) {
            Ok(st) if st.success => {
                sink.info(&format!("✓ {} 连接成功", server.endpoint()));
                task.report(1, Some(1), Some("成功"));
                Ok(Some(format!("✓ 连接 {} 成功", server.target())))
            }
            Ok(st) => {
                sink.error(&format!("✗ {} 连接失败: {}", server.endpoint(), st.message));
                task.report(1, Some(1), Some("失败"));
                Err(Error::Failed(format!("连接失败: {}", st.message)))
            }
            Err(e) => Err(deploy_error_to_sdk(e)),
        }
    }

    fn search(&self) -> Result<Option<String>, Error> {
        let cur = self.query.borrow().clone();
        let q = ui::ask("搜索（IP / 用户 / 标签 / 配置名 / 命令）", Some(&cur))?;
        *self.query.borrow_mut() = q.clone();
        host::refresh_view(VIEW_ID);
        Ok(Some(if q.trim().is_empty() {
            "已清除搜索".into()
        } else {
            format!("搜索：{q}")
        }))
    }

    fn show_log(&self) -> Result<Option<String>, Error> {
        host::output_reveal(CHANNEL)?;
        Ok(Some("已打开 Fast Deploy 输出面板".into()))
    }

    fn clear_log(&self) -> Result<Option<String>, Error> {
        host::output_clear(CHANNEL)?;
        Ok(Some("已清空 Fast Deploy 输出面板".into()))
    }

    /// 配置管理入口（导出 / 导入 / 从 Easy Deploy 迁移）。
    ///
    /// 口令必须在面板的密码框里输——命令面板只有明文输入框，导出件的口令不该以明文形式
    /// 出现在 IDE 的输入框里，所以这里统一把动作转交给面板弹窗。
    fn open_config_dialog(&self, which: &str, label: &str) -> Result<Option<String>, Error> {
        host::reveal_view(VIEW_ID)?;
        let msg = serde_json::json!({ "t": "open-dialog", "which": which }).to_string();
        if host::post_view_message(VIEW_ID, &msg).is_err() {
            return Err(Error::Failed(format!(
                "请先打开 Fast Deploy 面板，在「配置管理」里{label}"
            )));
        }
        Ok(Some(format!("已在面板里打开「{label}」")))
    }

    /// 命令面板里的「粘贴配置 / 粘贴命令」。
    ///
    /// 宿主的 `clipboard.read` 只对**用户发起的命令**放行（web view 消息一律 Denied），
    /// 所以真正能读系统剪贴板的只有这里；解析完再回推给面板，由页面打开「新增」弹窗预填。
    fn paste_from_clipboard(&self, entity: &str) -> Result<Option<String>, Error> {
        let content = host::read_clipboard().map_err(|e| {
            Error::Failed(format!(
                "读不到剪贴板：{e}。面板里的「粘贴」按钮走 Ctrl+V 输入框，不依赖这个权限。"
            ))
        })?;
        let text = content.text.unwrap_or_default();
        if text.trim().is_empty() {
            return Err(Error::Failed("剪贴板是空的，先复制一条配置".into()));
        }
        let data = webui::parse_clip(entity, &text)?;
        host::reveal_view(VIEW_ID)?;
        let msg = serde_json::json!({ "t": "clip-pasted", "entity": entity, "data": data }).to_string();
        if host::post_view_message(VIEW_ID, &msg).is_err() {
            return Err(Error::Failed("请先打开 Fast Deploy 面板再粘贴".into()));
        }
        Ok(Some("已粘贴，确认后点 OK 保存".into()))
    }

    fn clean_config(&self) -> Result<Option<String>, Error> {
        let cfg = self.load()?;
        if !ui::ask_confirm(
            "清除全部配置？",
            &format!(
                "将删除 {} 台服务器、{} 个上传配置、{} 条命令，不可撤销。",
                cfg.servers.len(),
                cfg.profiles.len(),
                cfg.commands.len()
            ),
        )? {
            return Ok(None);
        }
        if !ui::ask_confirm("再次确认", "这是最后一次确认，清除后只能靠导出文件恢复。")? {
            return Ok(None);
        }
        config::clean_config(&HostStore).map_err(Error::Failed)?;
        self.set_selected(None);
        host::refresh_view(VIEW_ID);
        Ok(Some("已清除全部配置".into()))
    }

    /// 远端文件浏览（SFTP 面板的等价简化版：列目录 / 进入 / 下载 / 改权限）
    fn remote_browse(&self) -> Result<Option<String>, Error> {
        let cfg = self.load()?;
        let server = self.ask_server(&cfg, "选择服务器查看远端文件")?;
        let proxy = server
            .proxy
            .and_then(|pid| cfg.servers.iter().find(|s| s.id == pid).cloned());
        let transport = ProcessTransport::new(proxy);

        let default_dir = cfg
            .profiles
            .iter()
            .find(|p| p.ssh_id == server.id)
            .map(|p| p.location.clone())
            .unwrap_or_else(|| "/".to_string());
        let mut dir = ui::ask("远端目录", Some(&default_dir))?;
        let task = host::begin_task(&format!("浏览 {}", server.endpoint()), true);
        let mut sink = OutputSink::new(Some(&task));

        for _ in 0..50 {
            let entries = fast_deploy_core::transport::DeployTransport::list_dir(
                &transport, &server, &dir, &mut sink,
            )
            .map_err(deploy_error_to_sdk)?;
            sink.info(&format!("{dir}: {} 项", entries.len()));
            let mut items: Vec<(String, String, String)> = Vec::new();
            if dir != "/" {
                items.push(("__up__".to_string(), "..".to_string(), "上级目录".to_string()));
            }
            for e in entries.iter().filter(|e| !e.is_dot()) {
                items.push((
                    if e.is_dir { format!("d:{}", e.name) } else { format!("f:{}", e.name) },
                    if e.is_dir { format!("{}/", e.name) } else { e.name.clone() },
                    format!("{} · {} B", e.mode, e.size),
                ));
            }
            if items.is_empty() {
                return Ok(Some(format!("{dir} 是空目录")));
            }
            let key = ui::pick_one(&format!("{}  ({})", server.endpoint(), dir), items)?;
            if key == "__up__" {
                dir = parent_dir(&dir);
                continue;
            }
            let (kind, name) = key.split_once(':').unwrap_or(("f", ""));
            let remote = join_remote(&dir, name);
            if kind == "d" {
                let act = ui::pick_one(
                    "操作",
                    vec![
                        ("enter".to_string(), "进入目录".to_string(), String::new()),
                        ("chmod".to_string(), "修改权限".to_string(), "chmod".to_string()),
                        ("none".to_string(), "返回".to_string(), String::new()),
                    ],
                )?;
                match act.as_str() {
                    "enter" => dir = remote,
                    "chmod" => {
                        let mode = ui::ask("权限（如 755）", Some("755"))?;
                        transport.chmod(&server, &remote, &mode, &mut sink).map_err(deploy_error_to_sdk)?;
                        host::notify(NotificationLevel::Info, "Fast Deploy", &format!("已设置 {remote} 为 {mode}"));
                    }
                    _ => return Ok(Some("已退出远端浏览".into())),
                }
            } else {
                let act = ui::pick_one(
                    "操作",
                    vec![
                        ("download".to_string(), "下载到本地".to_string(), String::new()),
                        ("chmod".to_string(), "修改权限".to_string(), String::new()),
                        ("none".to_string(), "返回".to_string(), String::new()),
                    ],
                )?;
                match act.as_str() {
                    "download" => {
                        let local = host::pick_directory("选择本地保存目录", None)?
                            .ok_or(Error::Cancelled)?;
                        let report = transport
                            .download(&server, &remote, &local, &mut sink)
                            .map_err(deploy_error_to_sdk)?;
                        host::notify(
                            NotificationLevel::Info,
                            "Fast Deploy",
                            &format!("已下载 {} 个文件到 {local}", report.files_transferred),
                        );
                        return Ok(Some(format!("已下载 {remote} -> {local}")));
                    }
                    "chmod" => {
                        let mode = ui::ask("权限（如 644）", Some("644"))?;
                        transport.chmod(&server, &remote, &mode, &mut sink).map_err(deploy_error_to_sdk)?;
                        host::notify(NotificationLevel::Info, "Fast Deploy", &format!("已设置 {remote} 为 {mode}"));
                    }
                    _ => return Ok(Some("已退出远端浏览".into())),
                }
            }
        }
        Ok(Some("浏览结束".into()))
    }

    /// 工具栏「更多」菜单：把低频命令收进二级菜单
    pub(crate) fn more_menu(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let items = vec![
            ("add-command".to_string(), "添加命令".to_string(), "前置/后置/主命令".to_string()),
            ("test-connection".to_string(), "测试连接".to_string(), String::new()),
            ("remote-browse".to_string(), "浏览远端文件".to_string(), "列目录 / 下载 / 改权限".to_string()),
            ("export-config".to_string(), "导出配置".to_string(), "加密导出为 EasyDeploy@版本.json".to_string()),
            ("import-config".to_string(), "导入配置".to_string(), "选文件 + 口令 + 预览".to_string()),
            ("migrate-easy-deploy".to_string(), "从 Easy Deploy 迁移".to_string(), "读 deploy-helper-settings.xml".to_string()),
            ("clean-config".to_string(), "清除全部配置".to_string(), "危险操作".to_string()),
            ("open-settings".to_string(), "打开插件设置".to_string(), String::new()),
            ("clear-search".to_string(), "清除搜索".to_string(), String::new()),
            ("clear-log".to_string(), "清空输出面板".to_string(), String::new()),
        ];
        let cmd = ui::pick_one("更多操作", items)?;
        self.exec(&cmd, ctx)
    }

    /// 命令分发（视图按钮与命令面板共用）
    pub(crate) fn exec(&mut self, id: &str, ctx: &Invocation) -> Result<Option<String>, Error> {
        match id {
            // 服务器
            "add-server" => self.flow_server(None),
            "edit-server" => {
                let cfg = self.load()?;
                let s = self.ask_server(&cfg, "选择要编辑的服务器")?;
                self.flow_server(Some(s.id))
            }
            "delete-server" => {
                let cfg = self.load()?;
                let s = self.ask_server(&cfg, "选择要删除的服务器")?;
                self.flow_delete_server(s.id)
            }
            "copy-server" => {
                let cfg = self.load()?;
                let s = self.ask_server(&cfg, "选择要复制的服务器")?;
                let mut cfg = cfg;
                let new_id = config::copy_server(&mut cfg, s.id)
                    .ok_or_else(|| Error::NotFound("服务器".into()))?;
                self.save(&cfg)?;
                host::refresh_view(VIEW_ID);
                Ok(Some(format!("已复制为 id={new_id}（请编辑修正 IP/端口）")))
            }
            "test-connection" => self.test_connection(ctx),

            // 命令
            "add-command" => self.flow_command(None),
            "edit-command" => {
                let cfg = self.load()?;
                if cfg.commands.is_empty() {
                    return Err(Error::Failed("还没有命令，请先添加".into()));
                }
                let items: Vec<(String, String, String)> = cfg
                    .commands
                    .iter()
                    .map(|c| (c.id.to_string(), c.title.clone(), c.summary()))
                    .collect();
                let key = ui::pick_one("选择要编辑的命令", items)?;
                self.flow_command(key.parse().ok())
            }
            "delete-command" => {
                let cfg = self.load()?;
                if cfg.commands.is_empty() {
                    return Err(Error::Failed("还没有命令".into()));
                }
                let items: Vec<(String, String, String)> = cfg
                    .commands
                    .iter()
                    .map(|c| (c.id.to_string(), c.title.clone(), format!("{} · {}", c.dir, c.summary())))
                    .collect();
                let key = ui::pick_one("选择要删除的命令", items)?;
                let id: u32 = key.parse().map_err(|_| Error::Invalid("命令 id 无效".into()))?;
                self.flow_delete_command(id)
            }
            "copy-command" => {
                let mut cfg = self.load()?;
                if cfg.commands.is_empty() {
                    return Err(Error::Failed("还没有命令".into()));
                }
                let items: Vec<(String, String, String)> = cfg
                    .commands
                    .iter()
                    .map(|c| (c.id.to_string(), c.title.clone(), c.summary()))
                    .collect();
                let key = ui::pick_one("选择要复制的命令", items)?;
                let id: u32 = key.parse().map_err(|_| Error::Invalid("命令 id 无效".into()))?;
                let new_id =
                    config::copy_command(&mut cfg, id).ok_or_else(|| Error::NotFound("命令".into()))?;
                self.save(&cfg)?;
                host::refresh_view(VIEW_ID);
                Ok(Some(format!(
                    "已复制命令，新 id={new_id}（{}）",
                    find_command(&cfg, new_id).map(|c| c.title.clone()).unwrap_or_default()
                )))
            }

            // 上传配置
            "add-profile" => self.flow_profile(None),
            "edit-profile" => {
                let cfg = self.load()?;
                if cfg.profiles.is_empty() {
                    return Err(Error::Failed("还没有上传配置，请先添加".into()));
                }
                let items: Vec<(String, String, String)> = cfg
                    .profiles
                    .iter()
                    .map(|p| (p.id.to_string(), p.name.clone(), p.location.clone()))
                    .collect();
                let key = ui::pick_one("选择要编辑的配置", items)?;
                self.flow_profile(key.parse().ok())
            }
            "delete-profile" => {
                let cfg = self.load()?;
                if cfg.profiles.is_empty() {
                    return Err(Error::Failed("还没有上传配置".into()));
                }
                let items: Vec<(String, String, String)> = cfg
                    .profiles
                    .iter()
                    .map(|p| (p.id.to_string(), p.name.clone(), p.location.clone()))
                    .collect();
                let key = ui::pick_one("选择要删除的配置", items)?;
                let id: u32 = key.parse().map_err(|_| Error::Invalid("配置 id 无效".into()))?;
                self.flow_delete_profile(id)
            }
            "copy-profile" => {
                let mut cfg = self.load()?;
                if cfg.profiles.is_empty() {
                    return Err(Error::Failed("还没有上传配置".into()));
                }
                let items: Vec<(String, String, String)> = cfg
                    .profiles
                    .iter()
                    .map(|p| (p.id.to_string(), p.name.clone(), p.location.clone()))
                    .collect();
                let key = ui::pick_one("选择要复制的配置", items)?;
                let id: u32 = key.parse().map_err(|_| Error::Invalid("配置 id 无效".into()))?;
                let new_id = config::copy_profile(&mut cfg, id)
                    .ok_or_else(|| Error::NotFound("配置".into()))?;
                self.save(&cfg)?;
                host::refresh_view(VIEW_ID);
                Ok(Some(format!("已复制配置，新 id={new_id}")))
            }

            // 部署
            "deploy" => {
                let cfg = self.load()?;
                let targets = self.ask_deploy_targets(&cfg)?;
                self.deploy(targets)
            }
            "deploy-one" => {
                let cfg = self.load()?;
                let dp = self.ask_deploy_target(&cfg)?;
                self.deploy(vec![dp])
            }
            "deploy-selected" => {
                let key = self.selected_key();
                match view::Node::parse(key.as_deref().unwrap_or("")) {
                    Some(node) => {
                        let _ = ctx;
                        self.dispatch_node_action("deploy", node, ctx)
                    }
                    None => Err(Error::Invalid("请先在树里选中服务器或配置".into())),
                }
            }

            // 日志 / 配置 / 搜索 / 远端
            "show-log" => self.show_log(),
            "clear-log" => self.clear_log(),
            "export-config" => self.open_config_dialog("export", "导出配置"),
            "import-config" => self.open_config_dialog("import", "导入配置"),
            "migrate-easy-deploy" => self.open_config_dialog("migrate", "从 Easy Deploy 迁移"),
            // 剪贴板只能由用户发起的命令读取（宿主限制），所以这两条是命令面板入口
            "paste-profile" => self.paste_from_clipboard("profile"),
            "paste-command" => self.paste_from_clipboard("command"),
            "clean-config" => self.clean_config(),
            "remote-browse" => self.remote_browse(),
            "search" => self.search(),
            "clear-search" => {
                *self.query.borrow_mut() = String::new();
                host::refresh_view(VIEW_ID);
                Ok(Some("已清除搜索".into()))
            }
            "open-settings" => {
                host::open_settings(None)?;
                Ok(Some("已打开插件设置".into()))
            }
            "refresh-view" => {
                host::refresh_view(VIEW_ID);
                Ok(Some("已刷新".into()))
            }
            // 视图按钮别名
            "edit" | "delete" => {
                let key = self.selected_key();
                match view::Node::parse(key.as_deref().unwrap_or("")) {
                    Some(node) => self.dispatch_node_action(id, node, ctx),
                    None => Err(Error::Invalid("请先在树里选中一个条目".into())),
                }
            }
            other => Err(Error::NotFound(format!("未知命令 {other}"))),
        }
    }
}

/// 远端路径拼接（保留根目录语义）
fn join_remote(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    }
}

/// 上级目录
fn parent_dir(dir: &str) -> String {
    let trimmed = dir.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => trimmed[..i].to_string(),
    }
}

/// 领域错误 → SDK 错误映射（保留 Denied / Cancelled 语义）
fn deploy_error_to_sdk(e: DeployError) -> Error {
    match e {
        DeployError::Denied(cap) => Error::Denied(cap),
        DeployError::Cancelled => Error::Cancelled,
        other => Error::Failed(other.to_string()),
    }
}

impl Plugin for Main {
    fn activate(&mut self, _ctx: &openidea_plugin::Context) -> Result<(), Error> {
        // 真机自检：只有插件目录里存在 .fd-selfcheck.json 时才跑，平时零开销
        webui::self_check();
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        self.exec(id, ctx)
    }
}

/// 工具窗口：分组树
impl Views for Main {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<Viewport>,
        _ctx: &Invocation,
    ) -> Result<View, Error> {
        if view != VIEW_ID {
            return Err(Error::NotFound(view.into()));
        }
        // 整个面板是一个 Web 单页：表格 + 工具条 + 右键菜单 + 底部日志，
        // 数据通过消息桥增量推送，页面不会被反复重建。
        Ok(View::new(Body::Html(webui::PAGE.to_string())))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if let ViewEvent::Message(text) = &event {
            return webui::handle(self, view, text);
        }
        view::handle(self, view, event, ctx)
    }
}

register_plugin!(Main, views);

#[cfg(test)]
mod tests {
    use super::*;
    use fast_deploy_core::{Command, SshServer, UploadProfile};
    use openidea_plugin::mock::MockHost;

    fn seeded() -> AppConfig {
        let mut cfg = AppConfig::default();
        let mut s1 = SshServer::new(1, "10.0.0.5", "deploy");
        s1.tag = "生产".into();
        let s2 = SshServer::new(2, "10.0.0.6", "deploy");
        cfg.servers = vec![s1, s2];
        let mut c = Command::new(10, 1, "重启");
        c.dir = "/opt/app".into();
        c.content = "systemctl restart app".into();
        cfg.commands = vec![c];
        let mut p = UploadProfile::new(20, 1, "release");
        p.file = "/local/app.jar".into();
        p.location = "/opt/app".into();
        p.post_command_id = Some(10);
        cfg.profiles = vec![p];
        cfg
    }

    #[test]
    fn storage_roundtrip_via_host_store() {
        let _host = MockHost::install();
        let cfg = seeded();
        config::save_config(&HostStore, &cfg).unwrap();
        let loaded = config::load_config(&HostStore).unwrap();
        assert_eq!(loaded.servers.len(), 2);
        assert_eq!(loaded.profiles[0].post_command_id, Some(10));
    }

    #[test]
    fn render_view_returns_web_page_with_core_ui() {
        let host = MockHost::install();
        config::save_config(&HostStore, &seeded()).unwrap();
        let inv = host.invocation();
        let mut plugin = Main::default();
        let view = plugin.render(VIEW_ID, None, &inv).unwrap();
        let openidea_plugin::views::Body::Html(page) = view.body else {
            panic!("面板应该是一个 Web 单页");
        };
        // 对齐 easy-deploy：两个页签 + 单表格 + Actions 列，一屏可达
        for must in [
            "Dashboard",
            "Console",
            "IP | Name | Desc",
            "openidea.postMessage",
            "openidea.onMessage",
            // 表格整张由 renderTable() 生成，列名写在 tableCols 里
            "function tableCols",
            "\"Address\"",
            "\"Username\"",
            "\"Tag\"",
            "\"Description\"",
            "\"Actions\"",
        ] {
            assert!(page.contains(must), "页面缺少关键片段: {must}");
        }
        // 每行四个按钮
        for act in ["upload", "command", "terminal", "more"] {
            assert!(page.contains(&format!(r#"data-act="{act}""#)), "Actions 列缺少 {act}");
        }
        // 弹窗字段顺序照抄 easy-deploy：运行态只有 配置/主机/本地文件/过滤规则/远程目录/前置/后置。没有「执行命令」行。
        for field in ["本地文件", "过滤规则", "远程目录", "前置命令", "后置命令"] {
            assert!(page.contains(field), "上传弹窗缺少字段: {field}");
        }
        assert!(
            !page.contains("runCmdRow") && !page.contains("> 执行命令<"),
            "运行态上传弹窗不应有「执行命令」行（easy-deploy 没有）"
        );
        assert!(page.contains("Cancel") && page.contains("Upload"), "弹窗缺少 Upload/Cancel");
        // 面板不要工具栏按钮：所有操作都在页内，避免两套入口
        assert!(view.toolbar.is_empty());
    }

    #[test]
    fn page_has_no_external_resources() {
        // 沙箱 frame 无网络：任何外链都会静默失败，必须在编译期挡住
        let page = webui::PAGE;
        assert!(!page.contains("http://"), "页面不应引用外部 http 资源");
        assert!(!page.contains("https://"), "页面不应引用外部 https 资源");
        assert!(!page.contains("<script src"), "脚本必须内联");
        assert!(!page.contains("link rel=\"stylesheet\""), "样式必须内联");
    }

    #[test]
    fn rendered_page_reports_stats_and_password_field() {
        let page = webui::PAGE;
        // 密码认证必须能在界面上填——这是 v0.2 修掉的硬伤
        assert!(page.contains("auth_type"));
        assert!(page.contains("password"));
        assert!(page.contains("> 密码</label>") || page.contains("密码</label>"), "缺少密码字段");
        // 「复制配置 / 粘贴配置」是 Easy Deploy 标题行右侧那对按钮，必须真的接上消息
        assert!(page.contains("clip-copy"), "缺少复制配置");
        // 粘贴不能走宿主剪贴板（web 视图消息读不到），页面必须自己弹 Ctrl+V 输入框
        assert!(page.contains("clip-apply"), "缺少粘贴配置");
        assert!(page.contains("openPasteDialog"), "缺少粘贴输入框");
        assert!(page.contains("ICON_COPY") && page.contains("ICON_PASTE"), "缺少复制/粘贴按钮");
        // 主机配置是三个页签（基础/代理/其它），不是单页表单
        for tab in ["基础", "代理", "其它"] {
            assert!(page.contains(&format!("tabBtn(\"proxy\", \"{tab}\")")) || page.contains(tab), "缺少页签 {tab}");
        }
        // 更多菜单只留 Easy Deploy 的三项
        for item in ["属性", "SFTP", "移除"] {
            assert!(page.contains(&format!("label: \"{item}\"")), "更多菜单缺少 {item}");
        }
    }

    #[test]
    fn page_mirrors_easy_deploy_dialog_shapes() {
        let page = webui::PAGE;
        // 命令选择：一行「请选择一条命令」+ 列表 + 列表上方工具条（新增/编辑/删除/复制/运行）
        assert!(page.contains("请选择一条命令"), "命令选择缺少提示字段");
        for cmd in ["new", "edit", "del", "copy", "run"] {
            assert!(
                page.contains(&format!(r#"data-cmd="{cmd}""#)),
                "命令选择的工具条缺少 {cmd}"
            );
        }
        // 配置管理是弹出菜单三项，不是一个自造的综合弹窗
        for item in ["导入配置", "导出配置", "清除配置"] {
            assert!(page.contains(item), "配置管理菜单缺少 {item}");
        }
        // 清除配置要手打确认串
        assert!(page.contains("Delete All Configuration"));
        // 导入必须能用页面自己的 file input 读任意路径（宿主的 fs.read 无法运行时追加前缀）
        assert!(page.contains(r#"id="cm-input""#), "导入缺少 file input");
        assert!(page.contains("b64FromBuffer"), "导入缺少字节编码");
        // 运行态上传弹窗字段只读：不该再有 u-file / u-loc 输入框
        assert!(!page.contains("\"u-file\""), "运行态上传弹窗不该有可编辑的文件框");
        assert!(!page.contains("\"u-loc\""), "运行态上传弹窗不该有可编辑的目录框");
    }

    #[test]
    fn unknown_command_errors() {
        let host = MockHost::install();
        let inv = host.invocation();
        let mut plugin = Main::default();
        assert!(matches!(plugin.exec("no-such", &inv), Err(Error::NotFound(_))));
    }

    #[test]
    fn refresh_and_clear_search_work_without_prompt() {
        let host = MockHost::install();
        let inv = host.invocation();
        let mut plugin = Main::default();
        *plugin.query.borrow_mut() = "x".into();
        plugin.exec("clear-search", &inv).unwrap();
        assert_eq!(plugin.query.borrow().as_str(), "");
        assert_eq!(plugin.exec("refresh-view", &inv).unwrap().as_deref(), Some("已刷新"));
        assert_eq!(plugin.exec("show-log", &inv).unwrap().as_deref(), Some("已打开 Fast Deploy 输出面板"));
        assert!(plugin.exec("clear-log", &inv).is_ok());
    }

    #[test]
    fn remote_path_helpers() {
        assert_eq!(join_remote("/", "app"), "/app");
        assert_eq!(join_remote("/opt/app", "app.jar"), "/opt/app/app.jar");
        assert_eq!(join_remote("/opt/app/", "app.jar"), "/opt/app/app.jar");
        assert_eq!(parent_dir("/opt/app"), "/opt");
        assert_eq!(parent_dir("/opt"), "/");
        assert_eq!(parent_dir("/"), "/");
    }

    #[test]
    fn edit_delete_without_selection_errors() {
        let host = MockHost::install();
        config::save_config(&HostStore, &seeded()).unwrap();
        let inv = host.invocation();
        let mut plugin = Main::default();
        assert!(matches!(plugin.exec("edit", &inv), Err(Error::Invalid(_))));
        assert!(matches!(plugin.exec("delete", &inv), Err(Error::Invalid(_))));
        assert!(matches!(plugin.exec("deploy-selected", &inv), Err(Error::Invalid(_))));
    }

    #[test]
    fn deploy_through_mock_process_succeeds() {
        // 用 MockHost 假装 ssh/scp 成功，验证「查看选中项 → 部署」整条链路真的跑通
        let mock = MockHost::install()
            .with_capabilities(&["storage", "project.read", "process:ssh", "process:scp"]);
        mock.on_process("ssh", |_args, _stdin| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: "ok".into(),
                stderr: String::new(),
            })
        });
        mock.on_process("scp", |_args, _stdin| {
            Ok(openidea_plugin::ProcessOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        });
        config::save_config(&HostStore, &seeded()).unwrap();
        let inv = mock.invocation();
        let mut plugin = Main::default();
        plugin.set_selected(Some("profile:20".into()));
        let out = plugin.exec("deploy-selected", &inv).unwrap();
        assert!(out.unwrap().contains("部署成功"), "unexpected output");
        // 连接测试走阻塞短调用；mkdir -p / 后置命令 / scp 上传走 start_stream 实时输出，
        // 因此从输出面板内容核对（MockHost 不把 start_stream 记进 process_runs）。
        let runs = mock.process_runs();
        assert!(runs.iter().any(|r| r.program == "ssh"), "ssh not invoked");
        let out = mock.output().get("Fast Deploy").cloned().unwrap_or_default();
        assert!(out.contains("$ scp"), "scp not streamed: {out}");
        assert!(out.contains("开始") && out.contains("完成"), "batch progress bars missing: {out}");
    }
}
