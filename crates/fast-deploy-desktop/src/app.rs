//! 应用状态：配置的读写入口，以及会阻塞的动作（连 ssh）都放到后台线程。

use std::sync::{Arc, Mutex};

use fast_deploy_core::{config, AppConfig, DeployTransport, LogSink, SshServer};
use fast_deploy_desktop::{FileStore, NativeTransport};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Console,
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
        Self { store, cfg, page: Page::Dashboard, logs, query: String::new(), tag: String::new(), notice, busy: false }
    }

    /// 重新从磁盘读配置（外部改过文件时用）
    pub fn reload(&mut self) {
        match config::load_config(&self.store) {
            Ok(c) => {
                self.cfg = c;
                self.notice = Some(("已刷新".into(), Level::Ok));
            }
            Err(e) => self.notice = Some((format!("刷新失败：{e}"), Level::Err)),
        }
    }

    fn save(&mut self) {        match config::save_config(&self.store, &self.cfg) {
            Ok(()) => self.notice = Some(("已保存".into(), Level::Ok)),
            Err(e) => self.notice = Some((format!("保存失败：{e}"), Level::Err)),
        }
    }

    /// 删除主机：按 core 的级联规则，连带清掉其下命令/上传配置
    pub fn delete_server(&mut self, id: u32) {
        let report = config::remove_server(&mut self.cfg, id);
        self.save();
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

    /// 后台线程结束时投递的哨兵，用来复位忙碌态
    pub fn tick(&mut self) {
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
}
