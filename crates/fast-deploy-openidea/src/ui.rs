//! 交互式表单：把 easy-deploy 的 Dialog 家族换成 OpenIDEA 的 input/pick/confirm 序列。
//!
//! 设计约束（REA 复核报告 §5-C）：插件 API 没有多字段对话框，只能「逐项 prompt」，
//! 因此每个实体一个流程函数，编辑时用当前值作默认值，取消即中止（Error::Cancelled）。

use crate::Main;
use fast_deploy_core::config::{
    command_usage, find_command, find_profile, find_server, next_id, upsert_command, upsert_profile,
    upsert_server,
};
use fast_deploy_core::{AppConfig, AuthType, Command, DeployProfile, SshServer, UploadProfile};
use openidea_plugin::{host, Error, PickItem};

/// 单行输入（取消 → Cancelled）
pub(crate) fn ask(prompt: &str, default: Option<&str>) -> Result<String, Error> {
    match host::input(prompt, default)? {
        Some(v) => Ok(v),
        None => Err(Error::Cancelled),
    }
}

/// 必填单行输入：空值重问一次，再空则报错（避免存下不可用的配置）
pub(crate) fn ask_required(prompt: &str, default: Option<&str>) -> Result<String, Error> {
    let v = ask(prompt, default)?;
    if v.trim().is_empty() {
        return Err(Error::Invalid(format!("{prompt} 不能为空")));
    }
    Ok(v.trim().to_string())
}

/// 多行输入
pub(crate) fn ask_multiline(prompt: &str, default: Option<&str>) -> Result<String, Error> {
    match host::input_multiline(prompt, default)? {
        Some(v) => Ok(v),
        None => Err(Error::Cancelled),
    }
}

pub(crate) fn ask_confirm(title: &str, body: &str) -> Result<bool, Error> {
    host::confirm(title, body)
}

/// 数字输入，带范围校验
pub(crate) fn ask_number(prompt: &str, default: u32, min: u32, max: u32) -> Result<u32, Error> {
    let raw = ask(prompt, Some(&default.to_string()))?;
    let v: u32 = raw
        .trim()
        .parse()
        .map_err(|_| Error::Invalid(format!("{prompt} 必须是 {min}~{max} 的数字")))?;
    if v < min || v > max {
        return Err(Error::Invalid(format!("{prompt} 必须在 {min}~{max} 之间")));
    }
    Ok(v)
}

/// 单选；返回 key。items 为 (key, label, description)
pub(crate) fn pick_one(
    title: &str,
    items: Vec<(String, String, String)>,
) -> Result<String, Error> {
    let picks: Vec<PickItem> = items
        .into_iter()
        .map(|(k, l, d)| PickItem::new(&k, &l).description(&d))
        .collect();
    match host::pick(title, &picks)? {
        Some(k) => Ok(k),
        None => Err(Error::Cancelled),
    }
}

/// 可选单选：列表首项固定为「(无)」= key "0"，返回 None 表示不选
pub(crate) fn pick_optional(
    title: &str,
    items: Vec<(String, String, String)>,
) -> Result<Option<String>, Error> {
    let mut all = vec![("0".to_string(), "(无)".to_string(), "不绑定".to_string())];
    all.extend(items);
    let key = pick_one(title, all)?;
    Ok(if key == "0" { None } else { Some(key) })
}

impl Main {
    // -----------------------------------------------------------------
    // 服务器
    // -----------------------------------------------------------------

    /// 新增 / 编辑服务器；id=None 为新增
    pub(crate) fn flow_server(&self, id: Option<u32>) -> Result<Option<String>, Error> {
        let mut cfg = self.load()?;
        let existing = match id {
            Some(i) => find_server(&cfg, i).cloned(),
            None => None,
        };
        let is_new = existing.is_none();
        let mut s = existing.unwrap_or_else(|| SshServer::new(next_id(&cfg.servers), "", ""));

        s.ip = ask_required("服务器 IP / 主机名", if s.ip.is_empty() { None } else { Some(&s.ip) })?;
        s.username = ask_required(
            "登录用户名",
            if s.username.is_empty() { Some("root") } else { Some(&s.username) },
        )?;
        s.port = ask_number("SSH 端口", s.port as u32, 1, 65535)? as u16;

        let auth_items = vec![
            ("2".to_string(), "私钥认证".to_string(), "推荐（无交互，process 模式唯一可用）".to_string()),
            ("1".to_string(), "密码认证".to_string(), "process 模式无 TTY，暂不可执行部署".to_string()),
        ];
        let auth_key = pick_one("认证方式", auth_items)?;
        s.auth_type = AuthType::from_code(auth_key.parse().unwrap_or(2));
        if s.auth_type == AuthType::PemPrivateKey {
            s.pem_private_key = ask_required("私钥路径", Some(&s.pem_private_key))?;
        }

        // 标签：以现有标签为候选，支持新建
        let mut tags: Vec<String> = cfg.servers.iter().map(|x| x.tag.clone()).filter(|t| !t.trim().is_empty()).collect();
        tags.sort();
        tags.dedup();
        let mut tag_items: Vec<(String, String, String)> = tags
            .iter()
            .map(|t| (format!("tag:{t}"), t.clone(), String::new()))
            .collect();
        tag_items.push(("tag:".to_string(), "(不分组)".to_string(), "归入「未分组」".to_string()));
        tag_items.push(("__new__".to_string(), "新建分组…".to_string(), "输入新的分组名".to_string()));
        let tag_key = pick_one("分组标签", tag_items)?;
        s.tag = if tag_key == "__new__" {
            ask("新分组名", Some(&s.tag))?
        } else {
            tag_key.trim_start_matches("tag:").to_string()
        };

        s.description = ask("描述（可选，显示在树与选择器上）", Some(&s.description))?;

        // 跳板机：不能选自己
        let proxy_items: Vec<(String, String, String)> = cfg
            .servers
            .iter()
            .filter(|x| Some(x.id) != id)
            .map(|x| (x.id.to_string(), x.endpoint(), x.group().to_string()))
            .collect();
        s.proxy = if proxy_items.is_empty() {
            None
        } else {
            let cur = s.proxy.map(|p| p.to_string());
            let picked = pick_optional_with_current("跳板机（ProxyJump）", proxy_items, cur.as_deref())?;
            picked.map(|k| k.parse::<u32>().unwrap_or(0)).filter(|v| *v > 0)
        };

        s.success_command_exit_code =
            ask_number("命令成功退出码", s.success_command_exit_code.max(0) as u32, 0, 255)? as i32;

        if !is_new {
            let usage: Vec<String> = cfg
                .profiles
                .iter()
                .filter(|p| p.ssh_id == s.id)
                .map(|p| p.name.clone())
                .collect();
            if !usage.is_empty() {
                host::log(
                    openidea_plugin::LogLevel::Info,
                    &format!("服务器 {} 关联配置: {}", s.endpoint(), usage.join(", ")),
                );
            }
        }

        upsert_server(&mut cfg, s.clone());
        self.save(&cfg)?;
        host::refresh_view(crate::VIEW_ID);
        Ok(Some(format!(
            "{} {}",
            if is_new { "已添加服务器" } else { "已更新服务器" },
            s.display()
        )))
    }

    /// 删除服务器（级联提示）
    pub(crate) fn flow_delete_server(&self, id: u32) -> Result<Option<String>, Error> {
        let mut cfg = self.load()?;
        let s = find_server(&cfg, id).cloned().ok_or_else(|| Error::NotFound("服务器".into()))?;
        let profiles = cfg.profiles.iter().filter(|p| p.ssh_id == id).count();
        let commands = cfg.commands.iter().filter(|c| c.ssh_id == id).count();
        let ok = ask_confirm(
            &format!("删除服务器 {}？", s.display()),
            &format!("将同时删除其下 {profiles} 个上传配置、{commands} 条命令，且不可撤销。"),
        )?;
        if !ok {
            return Ok(None);
        }
        let report = fast_deploy_core::config::remove_server(&mut cfg, id);
        self.save(&cfg)?;
        self.clear_selection_if(&format!("server:{id}"));
        host::refresh_view(crate::VIEW_ID);
        Ok(Some(format!(
            "已删除服务器 {}（连带 {} 个配置、{} 条命令，清理跳板机引用 {} 处）",
            s.endpoint(),
            report.profiles,
            report.commands,
            report.proxies_cleared
        )))
    }

    // -----------------------------------------------------------------
    // 命令
    // -----------------------------------------------------------------

    pub(crate) fn flow_command(&self, id: Option<u32>) -> Result<Option<String>, Error> {
        let mut cfg = self.load()?;
        if cfg.servers.is_empty() {
            return Err(Error::Failed("请先添加服务器（Fast Deploy: Add Server）".into()));
        }
        let existing = match id {
            Some(i) => find_command(&cfg, i).cloned(),
            None => None,
        };
        let is_new = existing.is_none();
        let mut c = existing.unwrap_or_else(|| {
            let sid = cfg.servers[0].id;
            Command::new(next_id(&cfg.commands), sid, "")
        });

        // 所属服务器
        let server_items: Vec<(String, String, String)> = cfg
            .servers
            .iter()
            .map(|s| (s.id.to_string(), s.endpoint(), s.group().to_string()))
            .collect();
        let sid = pick_one_with_current("所属服务器", server_items, &c.ssh_id.to_string())?;
        c.ssh_id = sid.parse().map_err(|_| Error::Invalid("服务器 id 无效".into()))?;

        c.title = ask_required("命令名称", if c.title.is_empty() { None } else { Some(&c.title) })?;
        c.dir = ask("执行目录（空则用当前目录）", Some(&c.dir))?;
        c.content = ask_multiline("命令内容（可多行，按顺序执行）", Some(&c.content))?;
        if c.content.trim().is_empty() {
            return Err(Error::Invalid("命令内容不能为空".into()));
        }
        c.sharable = ask_confirm("是否可分享？", "标记为可分享后，复制到其他项目时保留该命令。")?;

        upsert_command(&mut cfg, c.clone());
        self.save(&cfg)?;
        host::refresh_view(crate::VIEW_ID);
        Ok(Some(format!(
            "{} 命令「{}」（{}）",
            if is_new { "已添加" } else { "已更新" },
            c.title,
            if c.sharable { "可分享" } else { "私用" }
        )))
    }

    pub(crate) fn flow_delete_command(&self, id: u32) -> Result<Option<String>, Error> {
        let mut cfg = self.load()?;
        let c = find_command(&cfg, id).cloned().ok_or_else(|| Error::NotFound("命令".into()))?;
        let used = command_usage(&cfg, id);
        let ok = ask_confirm(
            &format!("删除命令「{}」？", c.title),
            &format!("有 {used} 个上传配置引用它，删除后这些引用会被清空。"),
        )?;
        if !ok {
            return Ok(None);
        }
        let cleared = fast_deploy_core::config::remove_command(&mut cfg, id);
        self.save(&cfg)?;
        self.clear_selection_if(&format!("command:{id}"));
        host::refresh_view(crate::VIEW_ID);
        Ok(Some(format!("已删除命令「{}」，清理 {} 处引用", c.title, cleared)))
    }

    // -----------------------------------------------------------------
    // 上传配置
    // -----------------------------------------------------------------

    pub(crate) fn flow_profile(&self, id: Option<u32>) -> Result<Option<String>, Error> {
        let mut cfg = self.load()?;
        if cfg.servers.is_empty() {
            return Err(Error::Failed("请先添加服务器（Fast Deploy: Add Server）".into()));
        }
        let existing = match id {
            Some(i) => find_profile(&cfg, i).cloned(),
            None => None,
        };
        let is_new = existing.is_none();
        let mut p = existing.unwrap_or_else(|| {
            UploadProfile::new(next_id(&cfg.profiles), cfg.servers[0].id, "deploy")
        });

        p.name = ask_required("配置名称", Some(&p.name))?;

        let server_items: Vec<(String, String, String)> = cfg
            .servers
            .iter()
            .map(|s| (s.id.to_string(), s.endpoint(), s.group().to_string()))
            .collect();
        let sid = pick_one_with_current("目标服务器", server_items, &p.ssh_id.to_string())?;
        p.ssh_id = sid.parse().map_err(|_| Error::Invalid("服务器 id 无效".into()))?;

        // 本地文件/目录：提供选择器，减少手输路径
        if ask_confirm("选择本地文件/目录？", "点「确定」用文件选择器追加路径；「取消」直接手工编辑列表。")? {
            let current = p.file.clone();
            let mut picked: Vec<String> = p.local_paths();
            loop {
                let mut items = vec![
                    ("__file__".to_string(), "选择文件…".to_string(), String::new()),
                    ("__dir__".to_string(), "选择目录…".to_string(), String::new()),
                ];
                if !picked.is_empty() {
                    items.push(("__done__".to_string(), "完成".to_string(), format!("已选 {} 项", picked.len())));
                }
                let k = pick_one("本地路径", items)?;
                match k.as_str() {
                    "__done__" => break,
                    "__file__" => {
                        if let Some(path) = host::pick_file("选择要上传的文件", &Default::default())? {
                            picked.push(path);
                        }
                    }
                    "__dir__" => {
                        if let Some(path) = host::pick_directory("选择要上传的目录", None)? {
                            picked.push(path);
                        }
                    }
                    _ => break,
                }
                if picked.len() >= 20 {
                    break;
                }
            }
            if !picked.is_empty() {
                p.file = picked.join("\n");
            } else {
                p.file = current;
            }
        }
        p.file = ask_multiline("本地路径（每行一个，支持文件与目录）", Some(&p.file))?;
        if p.file.trim().is_empty() {
            return Err(Error::Invalid("本地路径不能为空".into()));
        }

        p.location = ask_required(
            "远端目标目录（如 /opt/app）",
            if p.location.is_empty() { None } else { Some(&p.location) },
        )?;
        p.exclude = ask("排除后缀（逗号分隔，如 log,tmp 或 .log）", Some(&p.exclude))?;
        p.pattern = ask(
            "排除通配（逗号/换行分隔，如 node_modules,*.log,**/tmp/*）",
            Some(&p.pattern),
        )?;
        p.use_upload_path = ask_confirm(
            "命令工作目录用上传路径？",
            "开启后前置/后置/主命令的 cd 目录统一替换为上面的远端目标目录（对齐 useUploadPath）。",
        )?;
        p.create_remote_dir = ask_confirm(
            "上传前自动创建远端目录？",
            "开启后先执行 mkdir -p，避免目标目录不存在导致上传失败。",
        )?;

        // 前置 / 主 / 后置命令绑定（这是 easy-deploy F3「一键部署」真正跑通的关键）
        let cmds: Vec<(String, String, String)> = cfg
            .commands
            .iter()
            .filter(|c| c.ssh_id == p.ssh_id)
            .map(|c| (c.id.to_string(), c.title.clone(), c.summary()))
            .collect();
        if cmds.is_empty() {
            host::notify(
                openidea_plugin::NotificationLevel::Info,
                "Fast Deploy",
                "该服务器还没有命令；可稍后用 Fast Deploy: Add Command 添加，再回来编辑绑定。",
            );
        }
        p.pre_command_id = pick_optional("前置命令（上传前执行）", cmds.clone())?
            .and_then(|k| k.parse::<u32>().ok());
        p.command_id = pick_optional("主命令（上传后执行）", cmds.clone())?
            .and_then(|k| k.parse::<u32>().ok());
        p.post_command_id = pick_optional("后置命令（最后执行）", cmds)?
            .and_then(|k| k.parse::<u32>().ok());

        upsert_profile(&mut cfg, p.clone());
        self.save(&cfg)?;
        host::refresh_view(crate::VIEW_ID);
        Ok(Some(format!(
            "{} 配置「{}」→ {}:{}（{}）",
            if is_new { "已添加" } else { "已更新" },
            p.name,
            cfg.servers
                .iter()
                .find(|s| s.id == p.ssh_id)
                .map(|s| s.target())
                .unwrap_or_else(|| "?".into()),
            p.location,
            p.command_hint()
        )))
    }

    pub(crate) fn flow_delete_profile(&self, id: u32) -> Result<Option<String>, Error> {
        let mut cfg = self.load()?;
        let p = find_profile(&cfg, id).cloned().ok_or_else(|| Error::NotFound("配置".into()))?;
        if !ask_confirm(&format!("删除配置「{}」？", p.name), "删除后无法恢复。")? {
            return Ok(None);
        }
        fast_deploy_core::config::remove_profile(&mut cfg, id);
        self.save(&cfg)?;
        self.clear_selection_if(&format!("profile:{id}"));
        host::refresh_view(crate::VIEW_ID);
        Ok(Some(format!("已删除配置「{}」", p.name)))
    }

    // -----------------------------------------------------------------
    // 选择器（部署/测试连接共用）
    // -----------------------------------------------------------------

    pub(crate) fn ask_server(&self, cfg: &AppConfig, title: &str) -> Result<SshServer, Error> {
        if cfg.servers.is_empty() {
            return Err(Error::Failed("请先添加服务器（Fast Deploy: Add Server）".into()));
        }
        let items: Vec<(String, String, String)> = cfg
            .servers
            .iter()
            .map(|s| (s.id.to_string(), s.endpoint(), s.group().to_string()))
            .collect();
        let key = pick_one(title, items)?;
        cfg.servers
            .iter()
            .find(|s| s.id.to_string() == key)
            .cloned()
            .ok_or_else(|| Error::Invalid("找不到服务器".into()))
    }

    /// 选一个部署配置并组装 DeployProfile
    pub(crate) fn ask_deploy_target(&self, cfg: &AppConfig) -> Result<DeployProfile, Error> {
        if cfg.profiles.is_empty() {
            return Err(Error::Failed("请先添加上传配置（Fast Deploy: Add Upload Profile）".into()));
        }
        let items: Vec<(String, String, String)> = cfg
            .profiles
            .iter()
            .map(|p| {
                let server = cfg.servers.iter().find(|s| s.id == p.ssh_id);
                (
                    p.id.to_string(),
                    p.name.clone(),
                    format!(
                        "{}:{} · {}",
                        server.map(|s| s.target()).unwrap_or_else(|| "?".into()),
                        p.location,
                        p.command_hint()
                    ),
                )
            })
            .collect();
        let key = pick_one("选择部署配置", items)?;
        let pid: u32 = key.parse().map_err(|_| Error::Invalid("无效的配置".into()))?;
        let p = find_profile(cfg, pid).ok_or_else(|| Error::Invalid("找不到上传配置".into()))?;
        Ok(DeployProfile::new(true, p.ssh_id, p.id))
    }

    /// 多选部署目标（批量部署，对齐 easy-deploy 多配置文件并行下发）
    pub(crate) fn ask_deploy_targets(&self, cfg: &AppConfig) -> Result<Vec<DeployProfile>, Error> {
        if cfg.profiles.is_empty() {
            return Err(Error::Failed("请先添加上传配置（Fast Deploy: Add Upload Profile）".into()));
        }
        let items: Vec<PickItem> = cfg
            .profiles
            .iter()
            .map(|p| {
                let server = cfg.servers.iter().find(|s| s.id == p.ssh_id);
                PickItem::new(&p.id.to_string(), &p.name)
                    .description(&format!("{}:{}", server.map(|s| s.target()).unwrap_or_else(|| "?".into()), p.location))
            })
            .collect();
        let keys = match host::pick_many("选择要部署的配置（可多选）", &items)? {
            Some(k) if !k.is_empty() => k,
            Some(_) => return Err(Error::Cancelled),
            None => return Err(Error::Cancelled),
        };
        let mut out = Vec::new();
        for k in keys {
            if let Ok(pid) = k.parse::<u32>() {
                if let Some(p) = find_profile(cfg, pid) {
                    out.push(DeployProfile::new(true, p.ssh_id, p.id));
                }
            }
        }
        if out.is_empty() {
            return Err(Error::Invalid("没有选中有效配置".into()));
        }
        Ok(out)
    }
}

/// 带当前值的单选：把当前项排在首位并标注「当前」
fn pick_one_with_current(
    title: &str,
    items: Vec<(String, String, String)>,
    current: &str,
) -> Result<String, Error> {
    let mut items = items;
    if let Some(pos) = items.iter().position(|(k, _, _)| k == current) {
        let mut cur = items.remove(pos);
        cur.2 = format!("当前 · {}", cur.2);
        items.insert(0, cur);
    }
    pick_one(title, items)
}

/// 带当前值的可选单选
fn pick_optional_with_current(
    title: &str,
    items: Vec<(String, String, String)>,
    current: Option<&str>,
) -> Result<Option<String>, Error> {
    let mut all = vec![("0".to_string(), "(直连)".to_string(), "不使用跳板机".to_string())];
    all.extend(items);
    if let Some(cur) = current {
        if let Some(pos) = all.iter().position(|(k, _, _)| k == cur) {
            let mut item = all.remove(pos);
            item.2 = format!("当前 · {}", item.2);
            all.insert(1, item);
        }
    }
    let key = pick_one(title, all)?;
    Ok(if key == "0" { None } else { Some(key) })
}
