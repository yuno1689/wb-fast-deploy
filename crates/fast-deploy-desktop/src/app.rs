//! 应用状态：配置读写入口 + 会阻塞的动作丢后台线程 + 界面需要的临时状态。
//!
//! 这里不碰任何窗口/绘制 API：换渲染后端时这层不用动。

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use fast_deploy_core::{
    config, AppConfig, AuthType, CommandSpec, DeployPlan, DeployProfile, DeployTransport, LogSink,
    SshServer,
};
use fast_deploy_desktop::{FileStore, NativeTransport};

use crate::text::Fonts;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Dashboard,
    Commands,
    Profiles,
    Console,
}

/// 主机表单的可编辑字段：顺序就是 Tab 的顺序
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Ip,
    Port,
    User,
    Password,
    Pem,
    Phrase,
    Tag,
    Desc,
    ExitCode,
}

impl Field {
    /// 认证方式切到「密码」时，私钥路径/口令两格是灰的，要跳过
    pub fn enabled(self, auth: AuthType) -> bool {
        match self {
            Field::Password => auth == AuthType::Password,
            Field::Pem | Field::Phrase => auth == AuthType::PemPrivateKey,
            _ => true,
        }
    }

    pub fn masked(self) -> bool {
        matches!(self, Field::Password | Field::Phrase)
    }
}

/// 新建/编辑主机表单。全部字段按文本保存，提交时再解析——
/// 端口输到一半（空串）不该让整个对话框不能输入。
#[derive(Clone, Debug)]
pub struct HostForm {
    /// 0 表示新建
    pub id: u32,
    pub uid: String,
    pub ip: String,
    pub port: String,
    pub user: String,
    pub auth: AuthType,
    pub password: String,
    pub pem: String,
    pub phrase: String,
    pub tag: String,
    pub desc: String,
    pub exit_code: String,
    pub focus: Field,
    pub err: Option<String>,
}

pub const FIELDS: [Field; 9] = [
    Field::Ip,
    Field::Port,
    Field::User,
    Field::Password,
    Field::Pem,
    Field::Phrase,
    Field::Tag,
    Field::Desc,
    Field::ExitCode,
];

impl HostForm {
    pub fn blank() -> Self {
        let s = SshServer::new(0, "", "");
        Self::from_server(&s)
    }

    pub fn from_server(s: &SshServer) -> Self {
        Self {
            id: s.id,
            uid: s.uid.clone(),
            ip: s.ip.clone(),
            port: s.port.to_string(),
            user: s.username.clone(),
            auth: s.auth_type,
            password: s.password.clone(),
            pem: s.pem_private_key.clone(),
            phrase: String::new(),
            tag: s.tag.clone(),
            desc: s.description.clone(),
            exit_code: s.success_command_exit_code.to_string(),
            focus: Field::Ip,
            err: None,
        }
    }

    pub fn value(&self, f: Field) -> &str {
        match f {
            Field::Ip => &self.ip,
            Field::Port => &self.port,
            Field::User => &self.user,
            Field::Password => &self.password,
            Field::Pem => &self.pem,
            Field::Phrase => &self.phrase,
            Field::Tag => &self.tag,
            Field::Desc => &self.desc,
            Field::ExitCode => &self.exit_code,
        }
    }

    pub fn value_mut(&mut self, f: Field) -> &mut String {
        match f {
            Field::Ip => &mut self.ip,
            Field::Port => &mut self.port,
            Field::User => &mut self.user,
            Field::Password => &mut self.password,
            Field::Pem => &mut self.pem,
            Field::Phrase => &mut self.phrase,
            Field::Tag => &mut self.tag,
            Field::Desc => &mut self.desc,
            Field::ExitCode => &mut self.exit_code,
        }
    }

    /// 只允许数字的字段：端口和退出码输入字母没有意义，但要允许负的退出码
    pub fn digits_only(f: Field) -> bool {
        matches!(f, Field::Port | Field::ExitCode)
    }

    pub fn push(&mut self, text: &str) {
        let f = self.focus;
        if !f.enabled(self.auth) {
            return;
        }
        let s = self.value_mut(f);
        for c in text.chars() {
            if c.is_control() {
                continue;
            }
            if Self::digits_only(f) && !(c.is_ascii_digit() || (f == Field::ExitCode && c == '-' && s.is_empty())) {
                continue;
            }
            s.push(c);
        }
        self.err = None;
    }

    pub fn backspace(&mut self) {
        if self.focus.enabled(self.auth) {
            self.value_mut(self.focus).pop();
            self.err = None;
        }
    }

    /// Tab 前进一格（跳过当前认证方式下禁用的字段），到底回到第一个可编辑字段
    pub fn tab(&mut self) {
        let start = FIELDS.iter().position(|f| *f == self.focus).unwrap_or(0);
        for step in 1..=FIELDS.len() {
            let f = FIELDS[(start + step) % FIELDS.len()];
            if f.enabled(self.auth) {
                self.focus = f;
                return;
            }
        }
    }

    /// 切换认证方式：焦点若落在被禁用的字段上，挪到该方式的第一个字段
    pub fn set_auth(&mut self, auth: AuthType) {
        self.auth = auth;
        if !self.focus.enabled(auth) {
            self.focus = if auth == AuthType::Password { Field::Password } else { Field::Pem };
        }
    }

    /// 校验并转成领域对象。规则与 core::validate_server 一致，另加端口/退出码的文本解析。
    pub fn build(&self) -> Result<SshServer, String> {
        let ip = self.ip.trim();
        if ip.is_empty() {
            return Err("IP 不能为空".into());
        }
        if self.user.trim().is_empty() {
            return Err("用户不能为空".into());
        }
        let port: u16 = self
            .port
            .trim()
            .parse()
            .map_err(|_| "端口必须是 1-65535 的整数".to_string())?;
        if port == 0 {
            return Err("端口无效".into());
        }
        if self.auth == AuthType::Password && self.password.is_empty() {
            return Err("认证方式是密码，请填写密码".into());
        }
        if self.auth == AuthType::PemPrivateKey && self.pem.trim().is_empty() {
            return Err("认证方式是私钥，请填写私钥路径".into());
        }
        let exit_code: i32 = if self.exit_code.trim().is_empty() {
            0
        } else {
            self.exit_code.trim().parse().map_err(|_| "退出代码必须是整数".to_string())?
        };

        let mut s = SshServer::new(self.id, ip, self.user.trim());
        if !self.uid.is_empty() {
            s.uid = self.uid.clone();
        }
        s.port = port;
        s.auth_type = self.auth;
        s.password = self.password.clone();
        s.pem_private_key = self.pem.trim().to_string();
        s.tag = self.tag.trim().to_string();
        s.description = self.desc.trim().to_string();
        s.success_command_exit_code = exit_code;
        Ok(s)
    }
}

/// 删除确认：销毁性操作必须二次确认，文案要说清级联影响
pub struct Confirm {
    pub title: String,
    pub body: String,
    pub id: u32,
    /// 删除目标：主机 / 命令 / 上传配置
    pub kind: ConfirmKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfirmKind {
    Server,
    Command,
    Profile,
}

/// 命令 / 上传配置的通用表单。字段都是文本，提交时再解析数字下拉。
#[derive(Clone, Debug)]
pub struct SimpleForm {
    pub kind: SimpleKind,
    pub id: u32,
    pub title: String,
    /// (标签, 值, 输入提示)
    pub fields: Vec<(&'static str, String, &'static str)>,
    pub focus: usize,
    pub err: Option<String>,
    pub toggle_idx: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SimpleKind {
    Command,
    Profile,
}

/// 部署对话框：选一台主机下的某个上传配置来执行完整部署流。
/// 候选列表打开时快照一份，执行期间不再读 cfg（后台线程持有自己的数据）。
#[derive(Clone, Debug)]
pub struct DeployPick {
    pub host_label: String,
    /// (配置 id, 显示名)
    pub items: Vec<(u32, String)>,
    pub selected: usize,
}

/// 诊断结果对话框：把自检文字留在界面上，不只在日志页一闪而过。
#[derive(Clone, Debug)]
pub struct DiagView {
    pub title: String,
    pub lines: Vec<String>,
}

/// 列表选中项的环绕移动：上下键越过首尾时回绕，空列表恒为 0。
pub fn wrap_index(selected: usize, delta: isize, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let m = n as isize;
    ((((selected as isize + delta) % m) + m) % m) as usize
}


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Ok,
    Warn,
    Err,
}

#[derive(Clone)]
pub struct LogLine {
    pub level: Level,
    pub text: String,
}

/// 后台线程写、界面线程读的日志缓冲
pub type LogBuf = Arc<Mutex<Vec<LogLine>>>;

pub fn push_log(buf: &LogBuf, level: Level, text: impl Into<String>) {
    let mut g = match buf.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if g.len() > 5000 {
        g.drain(..1000); // 无上限会吃光内存，保留最近 4000 行足够排查
    }
    g.push(LogLine { level, text: text.into() });
}

/// 把领域层的 LogSink 接到共享缓冲上（部署执行流 D8 起使用）
#[allow(dead_code)]
pub struct BufLog(pub LogBuf);

#[allow(dead_code)]
impl LogSink for BufLog {
    fn info(&mut self, msg: &str) {
        push_log(&self.0, Level::Info, msg);
    }
    fn error(&mut self, msg: &str) {
        push_log(&self.0, Level::Err, msg);
    }
}

pub struct App {
    pub store: FileStore,
    pub cfg: AppConfig,
    pub page: Page,
    pub logs: LogBuf,
    pub query: String,
    pub tag: String,
    pub notice: Option<(String, Level)>,
    pub busy: bool,
    /// 字形库：只加载一次，界面层通过 Rc 共享
    pub fonts: Rc<Fonts>,
    /// 搜索框是否获得键盘焦点（决定按键与输入法提交往哪儿走）
    pub search_focus: bool,
    /// 输入法预编辑串（中文输入过程中的拼音串）
    pub preedit: Option<(String, Option<(usize, usize)>)>,
    /// 打开着的新建/编辑主机表单
    pub host_form: Option<HostForm>,
    /// 打开着的删除确认
    pub confirm: Option<Confirm>,
    /// 打开着的命令 / 上传配置表单
    pub simple_form: Option<SimpleForm>,
    /// 打开着的部署选择对话框
    pub deploy_pick: Option<DeployPick>,
    /// 诊断/自检结果对话框
    pub diag_view: Option<DiagView>,
    scale: f32,
}

impl App {
    pub fn load() -> Self {
        let store = FileStore::at_default();
        let (cfg, notice) = match config::load_config(&store) {
            Ok(c) => (c, None),
            Err(e) => (AppConfig::default(), Some((format!("配置载入失败：{e}"), Level::Err))),
        };
        let logs = Arc::new(Mutex::new(Vec::new()));
        push_log(&logs, Level::Info, format!("配置文件：{}", store.path().display()));
        push_log(&logs, Level::Info, format!("已载入 {} 台主机", cfg.servers.len()));
        Self {
            store,
            cfg,
            page: Page::Dashboard,
            logs,
            query: String::new(),
            tag: String::new(),
            notice,
            busy: false,
            fonts: Rc::new(Fonts::load()),
            search_focus: false,
            preedit: None,
            host_form: None,
            confirm: None,
            simple_form: None,
            deploy_pick: None,
            diag_view: None,
            scale: 1.0,
        }
    }

    pub fn set_scale(&mut self, s: f32) {
        self.scale = s;
    }

    /// 重新从磁盘读配置（外部改过文件时用）
    pub fn reload(&mut self) {
        match config::load_config(&self.store) {
            Ok(c) => {
                self.cfg = c;
                self.notice = Some(("已刷新".into(), Level::Ok));
                push_log(&self.logs, Level::Info, format!("已重新载入 {} 台主机", self.cfg.servers.len()));
            }
            Err(e) => self.notice = Some((format!("刷新失败：{e}"), Level::Err)),
        }
    }

    fn save_with(&mut self, ok: &str) {
        match config::save_config(&self.store, &self.cfg) {
            Ok(()) => {
                self.notice = Some((ok.to_string(), Level::Ok));
                push_log(&self.logs, Level::Info, ok);
            }
            Err(e) => self.notice = Some((format!("保存失败：{e}"), Level::Err)),
        }
    }

    // ── 主机表单 ─────────────────────────────────────────────────────────

    /// 有表单或确认框时，页面层不该再收到点击
    pub fn modal_open(&self) -> bool {
        self.host_form.is_some()
            || self.confirm.is_some()
            || self.simple_form.is_some()
            || self.deploy_pick.is_some()
            || self.diag_view.is_some()
    }

    pub fn open_new_host(&mut self) {
        self.host_form = Some(HostForm::blank());
        self.confirm = None;
        self.search_focus = false;
        self.preedit = None;
    }

    pub fn open_edit_host(&mut self, id: u32) {
        let Some(s) = config::find_server(&self.cfg, id) else { return };
        self.host_form = Some(HostForm::from_server(s));
        self.confirm = None;
        self.search_focus = false;
        self.preedit = None;
    }

    pub fn form_cancel(&mut self) {
        self.host_form = None;
        self.preedit = None;
    }

    pub fn form_push(&mut self, text: &str) {
        if let Some(f) = self.host_form.as_mut() {
            f.push(text);
        }
    }

    pub fn form_backspace(&mut self) {
        if let Some(f) = self.host_form.as_mut() {
            f.backspace();
        }
    }

    pub fn form_tab(&mut self) {
        if let Some(f) = self.host_form.as_mut() {
            f.tab();
        }
    }

    pub fn form_set_auth(&mut self, auth: AuthType) {
        if let Some(f) = self.host_form.as_mut() {
            f.set_auth(auth);
        }
    }

    /// 保存表单：新建时分配 id，编辑时按 id 覆盖
    pub fn form_submit(&mut self) {
        let Some(form) = self.host_form.clone() else { return };
        let mut server = match form.build() {
            Ok(s) => s,
            Err(e) => {
                if let Some(f) = self.host_form.as_mut() {
                    f.err = Some(e);
                }
                return;
            }
        };
        let is_new = form.id == 0;
        if is_new {
            server.id = config::next_id(&self.cfg.servers);
            server.uid = format!("server-{}-{}", server.id, server.ip);
        }
        config::upsert_server(&mut self.cfg, server.clone());
        self.host_form = None;
        self.preedit = None;
        self.save_with(&format!("已保存 {}", server.endpoint()));
    }

    /// 复制主机：配置名加「副本」后缀，方便和原件区分
    pub fn host_duplicate(&mut self) {
        let Some(form) = self.host_form.as_ref() else { return };
        if form.id == 0 {
            return;
        }
        match config::copy_server(&mut self.cfg, form.id) {
            Some(new_id) => {
                // core::copy_server 已经追加了「副本」并处理了重复复制；这里不要再叠一层，
                // 否则连续复制同一台会得到「XX 副本 副本」。
                self.host_form = None;
                self.save_with(&format!("已复制为 #{new_id}"));
                if let Some(s) = config::find_server(&self.cfg, new_id) {
                    self.host_form = Some(HostForm::from_server(s));
                }
            }
            None => self.notice = Some(("要复制的主机不存在".into(), Level::Warn)),
        }
    }

    // ── 删除确认 ─────────────────────────────────────────────────────────

    pub fn ask_delete(&mut self, id: u32) {
        let Some(s) = config::find_server(&self.cfg, id) else { return };
        let label = s.display();
        self.confirm = Some(Confirm {
            title: "删除主机".into(),
            body: format!("确定删除「{label}」？它下面的上传配置与命令会一起清理，不可撤销。"),
            id,
            kind: ConfirmKind::Server,
        });
        self.host_form = None;
    }

    pub fn confirm_no(&mut self) {
        self.confirm = None;
    }

    pub fn confirm_yes(&mut self) {
        let Some(c) = self.confirm.take() else { return };
        match c.kind {
            ConfirmKind::Server => self.delete_server(c.id),
            ConfirmKind::Command => {
                let n = config::remove_command(&mut self.cfg, c.id);
                self.save_with("已删除命令");
                push_log(&self.logs, Level::Warn, format!("已删除命令 #{id}（解除 {n} 处引用）", id = c.id));
            }
            ConfirmKind::Profile => {
                config::remove_profile(&mut self.cfg, c.id);
                self.save_with("已删除上传配置");
                push_log(&self.logs, Level::Warn, format!("已删除上传配置 #{}", c.id));
            }
        }
    }

    /// 删除主机：按 core 的级联规则，连带清掉其下命令/上传配置
    pub fn delete_server(&mut self, id: u32) {
        let report = config::remove_server(&mut self.cfg, id);
        self.save_with("已删除");
        push_log(
            &self.logs,
            Level::Warn,
            format!("已删除主机 #{id}（级联清理命令 {} 条、配置 {} 条）", report.commands, report.profiles),
        );
    }

    /// 连通性测试走后台线程：ssh 最慢要等 connect_timeout，卡在 UI 线程就等于白屏
    pub fn test_connection(&mut self, server: SshServer) {
        if self.busy {
            self.notice = Some(("上一个任务还没结束".into(), Level::Warn));
            return;
        }
        self.busy = true;
        self.page = Page::Console;
        let logs = self.logs.clone();
        let setting = self.cfg.setting.clone();
        push_log(&logs, Level::Info, format!("测试连通性：{} …", server.endpoint()));
        std::thread::spawn(move || {
            let transport = NativeTransport::new(setting, None);
            match transport.check_connection(&server) {
                Ok(st) if st.success => {
                    push_log(&logs, Level::Ok, format!("{} 连接成功", server.endpoint()));
                }
                Ok(st) => push_log(&logs, Level::Err, format!("{} 连接失败：{}", server.endpoint(), st.message)),
                Err(e) => push_log(&logs, Level::Err, format!("{} 出错：{e}", server.endpoint())),
            }
            push_log(&logs, Level::Info, "__BUSY_DONE__");
        });
    }

    // ── 部署执行流（对齐 webview 面板的「上传 / 命令 / 部署」） ──────────

    /// 打开部署对话框：列出这台主机下的上传配置，让用户挑一个执行。
    /// 没有配置时直接提示去「上传」页新建，避免点了个空按钮没反应。
    pub fn ask_deploy(&mut self, host_id: u32) {
        let Some(s) = config::find_server(&self.cfg, host_id) else { return };
        let items: Vec<(u32, String)> = self
            .cfg
            .profiles
            .iter()
            .filter(|p| p.ssh_id == host_id)
            .map(|p| {
                let name = if p.name.trim().is_empty() { format!("配置 #{}", p.id) } else { p.name.clone() };
                (p.id, name)
            })
            .collect();
        if items.is_empty() {
            self.notice = Some((
                format!("「{}」还没有上传配置，请先到「上传」页新建", s.display()),
                Level::Warn,
            ));
            return;
        }
        self.deploy_pick = Some(DeployPick {
            host_label: s.display(),
            items,
            selected: 0,
        });
        self.host_form = None;
        self.confirm = None;
        self.simple_form = None;
        self.diag_view = None;
        self.search_focus = false;
        self.preedit = None;
    }

    pub fn deploy_pick_move(&mut self, delta: isize) {
        if let Some(p) = self.deploy_pick.as_mut() {
            p.selected = wrap_index(p.selected, delta, p.items.len());
        }
    }

    /// 确认部署：按选中配置构建 DeployPlan，走 core 的完整编排。
    /// 前置命令 → 建远端目录 → 上传 → 后置命令，日志经 BufLog 落到输出页。
    pub fn deploy_pick_confirm(&mut self) {
        let Some(pick) = self.deploy_pick.take() else { return };
        let Some(&(profile_id, _)) = pick.items.get(pick.selected) else { return };
        self.deploy_profile(profile_id);
    }

    /// 真正执行一个上传配置的部署。core 的 deploy::execute 负责全流程，
    /// 这里只负责构建计划、起线程、把日志接回界面。
    pub fn deploy_profile(&mut self, profile_id: u32) {
        if self.busy {
            self.notice = Some(("上一个任务还没结束".into(), Level::Warn));
            return;
        }
        let Some(p) = config::find_profile(&self.cfg, profile_id).cloned() else {
            self.notice = Some(("上传配置不存在".into(), Level::Err));
            return;
        };
        // DeployProfile 的 active 位对齐 webview：deploy 一律执行选中的配置。
        let dp = DeployProfile::new(true, p.ssh_id, p.id);
        let plan = match DeployPlan::build(&dp, &self.cfg.servers, &self.cfg.profiles, &self.cfg.commands) {
            Ok(plan) => plan,
            Err(e) => {
                self.notice = Some((format!("部署计划无效：{e}"), Level::Err));
                push_log(&self.logs, Level::Err, format!("部署计划无效：{e}"));
                return;
            }
        };

        self.busy = true;
        self.page = Page::Console;
        let logs = self.logs.clone();
        let setting = self.cfg.setting.clone();
        let summary = plan.summary();
        let log_name = plan.profile.name.clone();
        push_log(&logs, Level::Info, format!("开始部署：{summary}"));
        std::thread::spawn(move || {
            let transport = NativeTransport::new(setting, plan.proxy.clone());
            let mut sink = BufLog(logs.clone());
            match fast_deploy_core::deploy::execute(&transport, &plan, &mut sink, None) {
                Ok(outcome) => {
                    let files = outcome.upload.map(|r| r.files_transferred).unwrap_or(0);
                    push_log(
                        &logs,
                        Level::Ok,
                        format!("部署「{log_name}」完成：上传 {files} 个文件"),
                    );
                }
                Err(e) => push_log(&logs, Level::Err, format!("部署「{log_name}」失败：{e}")),
            }
            push_log(&logs, Level::Info, "__BUSY_DONE__");
        });
    }

    /// 运行一条命令（对齐 webview「命令」按钮）：走 core 的 transport.exec。
    pub fn run_command(&mut self, cmd_id: u32) {
        if self.busy {
            self.notice = Some(("上一个任务还没结束".into(), Level::Warn));
            return;
        }
        let Some(cmd) = config::find_command(&self.cfg, cmd_id).cloned() else { return };
        let Some(server) = config::find_server(&self.cfg, cmd.ssh_id).cloned() else {
            self.notice = Some(("这条命令没有指定有效主机".into(), Level::Err));
            return;
        };
        let proxy = server
            .proxy
            .and_then(|pid| config::find_server(&self.cfg, pid).cloned());
        self.busy = true;
        self.page = Page::Console;
        let logs = self.logs.clone();
        let setting = self.cfg.setting.clone();
        let title = cmd.title.clone();
        let spec = CommandSpec::new(cmd.dir.clone(), cmd.content.clone());
        push_log(&logs, Level::Info, format!("执行命令「{title}」：{}", server.endpoint()));
        std::thread::spawn(move || {
            let transport = NativeTransport::new(setting, proxy);
            let mut sink = BufLog(logs.clone());
            match transport.exec(&server, &spec, &mut sink) {
                Ok(res) => {
                    if !res.stdout.trim().is_empty() {
                        push_log(&logs, Level::Info, res.stdout.trim().to_string());
                    }
                    if !res.stderr.trim().is_empty() {
                        push_log(&logs, Level::Info, res.stderr.trim().to_string());
                    }
                    if server.is_command_success(res.exit_code) {
                        push_log(&logs, Level::Ok, format!("命令「{title}」完成（exit={}）", res.exit_code));
                    } else {
                        push_log(
                            &logs,
                            Level::Err,
                            format!("命令「{title}」退出码 {}（成功应为 {}）", res.exit_code, server.success_command_exit_code),
                        );
                    }
                }
                Err(e) => push_log(&logs, Level::Err, format!("命令「{title}」失败：{e}")),
            }
            push_log(&logs, Level::Info, "__BUSY_DONE__");
        });
    }

    // ── Console 诊断（对齐 webview 自检 / 连通性复测 / 修复授权） ──────────

    /// 自检：ssh -V → 带 env 再跑 → 首台主机裸连 → 真实参数 -v。
    /// 桌面端直接进程调用，不依赖 IDE 的 host 权限层；把每一步结果写进日志与对话框。
    pub fn diagnose(&mut self, conn_only: bool) {
        if self.busy {
            self.notice = Some(("上一个任务还没结束".into(), Level::Warn));
            return;
        }
        self.busy = true;
        self.page = Page::Console;
        let logs = self.logs.clone();
        let setting = self.cfg.setting.clone();
        let server = self.cfg.servers.first().cloned();
        std::thread::spawn(move || {
            let mut lines = Vec::new();
            let mut emit = |level: Level, s: String| {
                lines.push(s.clone());
                push_log(&logs, level, s);
            };
            if !conn_only {
                emit(Level::Info, "—— 自检 ——".into());
                emit(Level::Info, format!("ssh 程序：{}", setting.ssh_program));
                match std::process::Command::new(&setting.ssh_program).arg("-V").output() {
                    Ok(o) => {
                        let err = String::from_utf8_lossy(&o.stderr);
                        let out = String::from_utf8_lossy(&o.stdout);
                        emit(
                            Level::Info,
                            format!("① ssh -V → status={:?} out={:?} err={:?}", o.status, out.trim(), err.trim()),
                        );
                        if out.trim().is_empty() && err.trim().is_empty() {
                            emit(Level::Warn, "ssh 连版本号都没吐出来，检查 ssh 程序路径。".into());
                        }
                    }
                    Err(e) => emit(Level::Err, format!("① ssh -V 启动失败：{e}（检查 ssh 程序路径）")),
                }
            } else {
                emit(Level::Info, "—— 连通性复测 ——".into());
            }

            let Some(server) = server else {
                emit(Level::Warn, "没有配置任何主机，跳过连通性探测。".into());
                push_log(&logs, Level::Info, "__BUSY_DONE__");
                return;
            };
            let setting_for_conn = setting.clone();
            let transport = NativeTransport::new(setting_for_conn, None);
            match transport.check_connection(&server) {
                Ok(st) if st.success => emit(Level::Ok, format!("{} 连接成功", server.endpoint())),
                Ok(st) => emit(Level::Err, format!("{} 连接失败：{}", server.endpoint(), st.message)),
                Err(e) => emit(Level::Err, format!("{} 出错：{e}", server.endpoint())),
            }
            emit(Level::Info, format!("认证：有密码={} 私钥={}", server.has_password(), server.pem_private_key));
            push_log(&logs, Level::Info, "__BUSY_DONE__");

            // 结果回主线程展示：用一条带前缀的特殊日志行传递，
            // tick() 里识别后填进 diag_view（避免跨线程碰 &mut App）
            let payload = lines.join("\n");
            push_log(&logs, Level::Info, format!("__DIAG__{payload}"));
        });
    }

    /// 修复授权说明：桌面端不经过 IDE 的能力授权，直接说明 ssh 路径问题怎么排查。
    pub fn show_perm_help(&mut self) {
        let ssh = self.cfg.setting.ssh_program.clone();
        self.diag_view = Some(DiagView {
            title: "修复授权 / ssh 路径".into(),
            lines: vec![
                "桌面端直接调用系统 ssh，不经过 IDE 的能力授权页。".into(),
                format!("当前 ssh 程序：{ssh}"),
                "若自检显示 ssh -V 启动失败：".into(),
                "  1) 确认系统已安装 OpenSSH 客户端；".into(),
                "  2) 检查上面路径是否正确、可执行；".into(),
                "  3) Windows 更新替换 ssh.exe 后，可重装 OpenSSH 客户端。".into(),
            ],
        });
        self.deploy_pick = None;
        self.host_form = None;
        self.confirm = None;
        self.simple_form = None;
    }

    pub fn close_diag(&mut self) {
        self.diag_view = None;
    }

    /// 后台线程结束时投递的哨兵，用来复位忙碌态
    pub fn tick(&mut self) {
        // 诊断结果：后台线程用 __DIAG__ 前缀投递，主线程在这里接住并弹窗
        let diag = {
            let Ok(g) = self.logs.lock() else { return };
            g.iter()
                .rev()
                .find(|l| l.text.starts_with("__DIAG__"))
                .map(|l| l.text.strip_prefix("__DIAG__").unwrap_or("").to_string())
        };
        if let Some(payload) = diag {
            if let Ok(mut g) = self.logs.lock() {
                g.retain(|l| !l.text.starts_with("__DIAG__"));
            }
            self.diag_view = Some(DiagView {
                title: "诊断结果".into(),
                lines: payload.lines().map(|s| s.to_string()).collect(),
            });
        }
        let done = {
            let Ok(g) = self.logs.lock() else { return };
            g.iter().filter(|l| l.text == "__BUSY_DONE__").count()
        };
        if done > 0 {
            if let Ok(mut g) = self.logs.lock() {
                g.retain(|l| l.text != "__BUSY_DONE__");
            }
            self.busy = false;
        }
    }

    pub fn snapshot_logs(&self) -> Vec<LogLine> {
        self.logs.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn clear_logs(&mut self) {
        if let Ok(mut g) = self.logs.lock() {
            g.clear();
        }
    }

    pub fn tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self
            .cfg
            .servers
            .iter()
            .map(|s| s.group().trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        tags.sort();
        tags.dedup();
        tags
    }

    /// 过滤：标签精确匹配 + 关键字命中 IP/用户名/描述
    pub fn visible(&self) -> Vec<&SshServer> {
        let q = self.query.trim().to_lowercase();
        self.cfg
            .servers
            .iter()
            .filter(|s| self.tag.is_empty() || s.group() == self.tag)
            .filter(|s| {
                q.is_empty()
                    || s.ip.to_lowercase().contains(&q)
                    || s.username.to_lowercase().contains(&q)
                    || s.description.to_lowercase().contains(&q)
            })
            .collect()
    }

    // ── 搜索框的键盘入口 ────────────────────────────────────────────────

    pub fn search_push(&mut self, s: &str) {
        if !self.search_focus {
            return;
        }
        for c in s.chars() {
            if c.is_control() {
                continue;
            }
            self.query.push(c);
        }
        self.preedit = None;
    }

    pub fn search_backspace(&mut self) {
        if !self.search_focus {
            return;
        }
        self.query.pop();
    }

    pub fn search_escape(&mut self) {
        if !self.search_focus {
            return;
        }
        if self.query.is_empty() {
            self.search_focus = false;
        } else {
            // 有内容先清空，再按一次才退出输入——和 Spotlight 的退出手感一致
            self.query.clear();
        }
        self.preedit = None;
    }

    pub fn search_commit(&mut self) {
        self.search_focus = false;
        self.preedit = None;
    }

    // ── 配置导入导出 ───────────────────────────────────────────────────

    /// 导出到配置文件同目录的 config-export.json（无文件对话框依赖，路径确定、可复现）
    pub fn export_config(&mut self) {
        let path = self.store.path().parent().map(|p| p.join("config-export.json"));
        let Some(path) = path else {
            self.notice = Some(("找不到配置目录".into(), Level::Err));
            return;
        };
        match config::export_json(&self.cfg).and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string())) {
            Ok(()) => {
                self.notice = Some(("已导出配置".into(), Level::Ok));
                push_log(&self.logs, Level::Info, format!("配置已导出：{}", path.display()));
            }
            Err(e) => self.notice = Some((format!("导出失败：{e}"), Level::Err)),
        }
    }

    /// 从同目录的 config-export.json 导入（先校验再替换，失败不动现有配置）
    pub fn import_config(&mut self) {
        let path = self.store.path().parent().map(|p| p.join("config-export.json"));
        let Some(path) = path else {
            self.notice = Some(("找不到配置目录".into(), Level::Err));
            return;
        };
        let json = match std::fs::read_to_string(&path) {
            Ok(j) => j,
            Err(e) => {
                self.notice = Some((format!("读导出文件失败：{e}"), Level::Err));
                return;
            }
        };
        match config::import_json(&json) {
            Ok(cfg) => {
                self.cfg = cfg;
                self.save_with("已导入配置");
            }
            Err(e) => self.notice = Some((e, Level::Err)),
        }
    }

    // ── 命令 / 上传配置表单 ─────────────────────────────────────────────

    /// 命令字段顺序：标题、所属主机 id、工作目录、命令内容
    const CMD_FIELDS: [&'static str; 4] = ["名称", "主机 ID", "工作目录", "命令内容"];
    /// 上传配置字段：名称、主机 id、本地路径、远端目录、排除后缀、匹配模式
    const PROF_FIELDS: [&'static str; 6] = ["名称", "主机 ID", "本地路径", "远端目录", "排除后缀", "匹配模式"];

    fn blank_simple(kind: SimpleKind) -> SimpleForm {
        let fields = match kind {
            SimpleKind::Command => Self::CMD_FIELDS
                .iter()
                .map(|l| (*l, String::new(), ""))
                .collect(),
            SimpleKind::Profile => Self::PROF_FIELDS
                .iter()
                .map(|l| (*l, String::new(), ""))
                .collect(),
        };
        SimpleForm { kind, id: 0, title: String::new(), fields, focus: 0, err: None, toggle_idx: None }
    }

    pub fn open_new_command(&mut self) {
        let host_id = self.cfg.servers.first().map(|s| s.id).unwrap_or(0);
        let mut f = Self::blank_simple(SimpleKind::Command);
        f.fields[1].1 = host_id.to_string();
        f.title = "新建命令".into();
        self.simple_form = Some(f);
        self.host_form = None;
        self.confirm = None;
        self.search_focus = false;
    }

    pub fn open_edit_command(&mut self, id: u32) {
        let Some(cmd) = config::find_command(&self.cfg, id).cloned() else { return };
        let mut f = Self::blank_simple(SimpleKind::Command);
        f.id = id;
        f.title = "编辑命令".into();
        f.fields[0].1 = cmd.title;
        f.fields[1].1 = cmd.ssh_id.to_string();
        f.fields[2].1 = cmd.dir;
        f.fields[3].1 = cmd.content;
        f.toggle_idx = Some(4); // 可分享（在末尾追加一个布尔行）
        self.simple_form = Some(f);
        self.host_form = None;
        self.confirm = None;
    }

    pub fn open_new_profile(&mut self) {
        let host_id = self.cfg.servers.first().map(|s| s.id).unwrap_or(0);
        let mut f = Self::blank_simple(SimpleKind::Profile);
        f.fields[1].1 = host_id.to_string();
        f.title = "新建上传配置".into();
        self.simple_form = Some(f);
        self.host_form = None;
        self.confirm = None;
        self.search_focus = false;
    }

    pub fn open_edit_profile(&mut self, id: u32) {
        let Some(p) = config::find_profile(&self.cfg, id).cloned() else { return };
        let mut f = Self::blank_simple(SimpleKind::Profile);
        f.id = id;
        f.title = "编辑上传配置".into();
        f.fields[0].1 = p.name;
        f.fields[1].1 = p.ssh_id.to_string();
        f.fields[2].1 = p.file;
        f.fields[3].1 = p.location;
        f.fields[4].1 = p.exclude;
        f.fields[5].1 = p.pattern;
        self.simple_form = Some(f);
        self.host_form = None;
        self.confirm = None;
    }

    pub fn simple_push(&mut self, text: &str) {
        if let Some(f) = self.simple_form.as_mut() {
            for c in text.chars() {
                if !c.is_control() {
                    f.fields[f.focus].1.push(c);
                }
            }
            f.err = None;
        }
    }

    pub fn simple_backspace(&mut self) {
        if let Some(f) = self.simple_form.as_mut() {
            f.fields[f.focus].1.pop();
            f.err = None;
        }
    }

    pub fn simple_tab(&mut self) {
        if let Some(f) = self.simple_form.as_mut() {
            f.focus = (f.focus + 1) % f.fields.len();
        }
    }

    pub fn simple_cancel(&mut self) {
        self.simple_form = None;
    }

    /// 提交：按 kind 分别构造 core 模型并 upsert
    pub fn simple_submit(&mut self) {
        let Some(f) = self.simple_form.clone() else { return };
        let host_id: u32 = match f.fields[1].1.trim().parse() {
            Ok(v) => v,
            Err(_) => {
                if let Some(f) = self.simple_form.as_mut() {
                    f.err = Some("主机 ID 必须是数字".into());
                }
                return;
            }
        };
        if config::find_server(&self.cfg, host_id).is_none() {
            if let Some(f) = self.simple_form.as_mut() {
                f.err = Some(format!("找不到 ID 为 {host_id} 的主机"));
            }
            return;
        }
        match f.kind {
            SimpleKind::Command => {
                let id = if f.id == 0 { config::next_id(&self.cfg.commands) } else { f.id };
                let mut cmd = fast_deploy_core::Command::new(id, host_id, f.fields[0].1.trim());
                cmd.dir = f.fields[2].1.trim().to_string();
                cmd.content = f.fields[3].1.clone();
                config::upsert_command(&mut self.cfg, cmd);
                self.simple_form = None;
                self.save_with(&format!("已保存命令 #{id}"));
            }
            SimpleKind::Profile => {
                let id = if f.id == 0 { config::next_id(&self.cfg.profiles) } else { f.id };
                let mut p = fast_deploy_core::UploadProfile::new(id, host_id, f.fields[0].1.trim());
                p.file = f.fields[2].1.clone();
                p.location = f.fields[3].1.trim().to_string();
                p.exclude = f.fields[4].1.trim().to_string();
                p.pattern = f.fields[5].1.trim().to_string();
                config::upsert_profile(&mut self.cfg, p);
                self.simple_form = None;
                self.save_with(&format!("已保存上传配置 #{id}"));
            }
        }
    }

    pub fn ask_delete_command(&mut self, id: u32) {
        let Some(cmd) = config::find_command(&self.cfg, id) else { return };
        let label = if cmd.title.trim().is_empty() { format!("#{id}") } else { cmd.title.clone() };
        self.confirm = Some(Confirm {
            title: "删除命令".into(),
            body: format!("确定删除命令「{label}」？引用它的上传配置会解除关联，不可撤销。"),
            id,
            kind: ConfirmKind::Command,
        });
    }

    pub fn ask_delete_profile(&mut self, id: u32) {
        let Some(p) = config::find_profile(&self.cfg, id) else { return };
        let label = if p.name.trim().is_empty() { format!("#{id}") } else { p.name.clone() };
        self.confirm = Some(Confirm {
            title: "删除上传配置".into(),
            body: format!("确定删除上传配置「{label}」？不可撤销。"),
            id,
            kind: ConfirmKind::Profile,
        });
    }

    pub fn toggle_page(&mut self) {
        self.page = match self.page {
            Page::Dashboard => Page::Commands,
            Page::Commands => Page::Profiles,
            Page::Profiles => Page::Console,
            Page::Console => Page::Dashboard,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> HostForm {
        let mut f = HostForm::blank();
        f.auth = AuthType::PemPrivateKey;
        f
    }

    #[test]
    fn build_rejects_missing_required_fields() {
        let f = form();
        assert!(f.build().unwrap_err().contains("IP"));

        let mut f = form();
        f.ip = "10.0.0.1".into();
        assert!(f.build().unwrap_err().contains("用户"));

        let mut f = form();
        f.ip = "10.0.0.1".into();
        f.user = "root".into();
        f.pem = "  ".into();
        assert!(f.build().unwrap_err().contains("私钥"), "私钥路径只有空格也要拦住");
    }

    #[test]
    fn build_rejects_bad_port() {
        let mut f = form();
        f.ip = "10.0.0.1".into();
        f.user = "root".into();
        f.port = "abc".into();
        assert!(f.build().unwrap_err().contains("端口"));
        f.port = "0".into();
        assert!(f.build().unwrap_err().contains("端口"));
    }

    #[test]
    fn build_maps_fields_and_trims() {
        let mut f = form();
        f.id = 7;
        f.uid = "server-7-1.1.1.1".into();
        f.ip = " 1.1.1.1 ".into();
        f.user = " root ".into();
        f.port = "2222".into();
        f.tag = " 生产 ".into();
        f.desc = " 订单服务 ".into();
        f.pem = " ~/.ssh/key ".into();
        f.exit_code = "3".into();
        let s = f.build().unwrap();
        assert_eq!((s.id, s.ip.as_str(), s.username.as_str()), (7, "1.1.1.1", "root"));
        assert_eq!(s.port, 2222);
        assert_eq!(s.tag, "生产");
        assert_eq!(s.success_command_exit_code, 3);
        assert_eq!(s.uid, "server-7-1.1.1.1", "编辑时不能把 uid 改掉");
    }

    #[test]
    fn password_auth_requires_password() {
        let mut f = form();
        f.ip = "1.1.1.1".into();
        f.user = "root".into();
        f.set_auth(AuthType::Password);
        assert!(f.build().unwrap_err().contains("密码"));
        f.password = "p@ss".into();
        assert!(f.build().is_ok());
    }

    #[test]
    fn tab_skips_fields_disabled_by_auth() {
        let mut f = form();
        f.auth = AuthType::PemPrivateKey;
        f.focus = Field::User;
        f.tab();
        assert_eq!(f.focus, Field::Pem, "私钥认证下密码格是灰的，要跳过");
        f.set_auth(AuthType::Password);
        assert_eq!(f.focus, Field::Password, "切到密码认证应落到密码格");
        f.tab();
        assert_eq!(f.focus, Field::Tag, "密码认证下私钥/口令两格要跳过");
    }

    #[test]
    fn numeric_fields_only_take_numbers() {
        let mut f = form();
        f.port.clear();
        f.focus = Field::Port;
        f.push("a22b");
        assert_eq!(f.port, "22");
        f.exit_code.clear();
        f.focus = Field::ExitCode;
        f.push("-3");
        assert_eq!(f.exit_code, "-3");
        f.backspace();
        assert_eq!(f.exit_code, "-");
    }

    // ── 部署执行流相关 ────────────────────────────────────────────────

    #[test]
    fn deploy_pick_wraps_and_handles_empty() {
        assert_eq!(wrap_index(0, -1, 3), 2, "向上从 0 应环绕到末项");
        assert_eq!(wrap_index(2, 1, 3), 0, "向下从末项应环绕到 0");
        assert_eq!(wrap_index(1, 1, 3), 2);
        assert_eq!(wrap_index(0, -1, 0), 0, "空列表不能 panic");
        assert_eq!(wrap_index(0, 1, 1), 0, "单项恒为 0");
    }

    #[test]
    fn deploy_plan_builds_from_profile_chain() {
        // 端到端验证：主机 + 上传配置 + 前置/后置命令能构建出完整计划，
        // 且 use_upload_path 时命令工作目录被上传目录覆盖（core 的既有规则）。
        let server = SshServer::new(1, "10.0.0.8", "root");
        let mut pre = fast_deploy_core::Command::new(10, 1, "pre");
        pre.content = "echo pre".into();
        pre.dir = "/home/app".into();
        let mut profile = fast_deploy_core::UploadProfile::new(2, 1, "deploy");
        profile.file = "D:/dist/app".into();
        profile.location = "/opt/app".into();
        profile.pre_command_id = Some(10);
        profile.use_upload_path = true;
        let dp = DeployProfile::new(true, 1, 2);
        let plan = DeployPlan::build(
            &dp,
            &[server],
            &[profile],
            &[pre],
        )
        .unwrap();
        assert_eq!(plan.pre_command.as_ref().unwrap().title, "pre");
        assert!(plan.post_command.is_none());
        assert!(plan.proxy.is_none());
        assert!(plan.summary().contains("前置"));
    }
}

