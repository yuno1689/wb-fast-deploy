//! 输出面板：把领域层日志接到 IDE 的 Output 通道，并在每行刷新时续期任务预算。
//!
//! 对齐 easy-deploy 的 Console：独立输出面板、每步状态、可取消。
//! 说明（REA 复核报告 §5-C）：OpenIDEA 插件的「停止按钮」由宿主任务进度提供
//! ——`begin_task(cancellable=true)` 后 IDE 显示带取消的任务条，`is_cancelled()` 即停止信号。
//!
//! 本模块同时把每一行和字节级进度实时推到 webview：
//! - `{"t":"log","line":...,"level":...}`：普通实时日志行；
//! - `{"t":"progress","row":...,"pct":...,"done":...,"total":...,"text":...,"label":...,"state":...}`：
//!   既驱动任务行（图形进度条 + `label` + 百分比），也驱动日志区里 `row` 对应的**同一行原地刷新**
//!   （同一步骤的多条进度条合并为一条动态行；IDE 输出面板只写「开始」与「终态」两行）。
//!
//! 失败 / 取消时只切换 `state`，**不清零、不丢弃当前百分比与当前行文本**。

use std::cell::Cell;
use std::rc::Rc;

use fast_deploy_core::{progress, LogSink};
use openidea_plugin::{host, Task};

/// 输出面板通道名（IDE 侧显示为 "Fast Deploy"）
pub const CHANNEL: &str = "Fast Deploy";

/// 宿主任务取消信号与传输层共享：日志/进度回调里顺手检查 `task.is_cancelled()`，
/// 让流式进程循环无需持有 `Task` 引用也能立即响应取消。
#[derive(Clone, Default, Debug)]
pub struct CancelFlag(Rc<Cell<bool>>);

impl CancelFlag {
    pub fn set(&self) {
        self.0.set(true);
    }

    pub fn get(&self) -> bool {
        self.0.get()
    }
}

pub struct OutputSink<'a> {
    task: Option<&'a Task>,
    /// 同时把每行推到这个工具窗口页面（None 时只写输出面板）
    view: Option<&'a str>,
    lines: Vec<String>,
    step: u32,
    /// 字节级进度（由上传过程推进），存在时 task.report 按字节而不是按日志行数
    progress_bytes: Option<(u64, Option<u64>)>,
    /// 最近一次百分比，失败 / 取消时保留
    last_pct: Option<u32>,
    last_message: String,
    /// 当前可原地刷新的日志行 id（由 `progress_row` 设置）
    row: Option<String>,
    /// 该行在 webview 日志区的当前文本
    row_text: String,
    /// 该行最近一次写入 IDE 输出面板的文本（首次写入后，只在终态再写一次）
    row_panel_text: String,
    cancel_flag: Option<CancelFlag>,
}

impl<'a> OutputSink<'a> {
    pub fn new(task: Option<&'a Task>) -> Self {
        Self {
            task,
            view: None,
            lines: Vec::new(),
            step: 0,
            progress_bytes: None,
            last_pct: None,
            last_message: String::new(),
            row: None,
            row_text: String::new(),
            row_panel_text: String::new(),
            cancel_flag: None,
        }
    }

    /// 让日志同时流到 Web 面板的日志区
    pub fn with_view(mut self, view: Option<&'a str>) -> Self {
        self.view = view;
        self
    }

    /// 把宿主取消信号与传输层共享
    pub fn with_cancel_flag(mut self, flag: CancelFlag) -> Self {
        self.cancel_flag = Some(flag);
        self
    }

    /// 已记录的行（用于最终通知/返回值摘要）
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn tail(&self, n: usize) -> String {
        let start = self.lines.len().saturating_sub(n);
        self.lines[start..].join("\n")
    }

    /// 最近一次百分比（用于失败 / 取消时维持任务行显示）
    #[cfg(test)]
    pub fn last_pct(&self) -> Option<u32> {
        self.last_pct
    }

    fn check_cancel(&self) {
        if let (Some(t), Some(flag)) = (self.task, &self.cancel_flag) {
            if t.is_cancelled() {
                flag.set();
            }
        }
    }

    /// 同步宿主任务条：有字节级进度时按字节推进，否则按日志行数续期预算
    fn report_task(&self, message: Option<&str>) {
        if let Some(t) = self.task {
            let (done, total) = match self.progress_bytes {
                Some((d, total)) => progress::task_report(d, total),
                None => (self.step, None),
            };
            t.report(done, total, message);
        }
    }

    fn post(&self, msg: &serde_json::Value) {
        if let Some(v) = self.view {
            let _ = host::post_view_message(v, &msg.to_string());
        }
    }

    /// 写一行到 IDE 输出面板（不可原地刷新），同时记入摘要行
    fn panel_line(&mut self, text: &str) {
        let _ = host::output_append(CHANNEL, &format!("{text}\n"));
        self.lines.push(text.to_string());
    }

    fn push(&mut self, text: String, level: Option<&str>) {
        self.check_cancel();
        // 输出面板失败不影响部署本身（例如通道被关闭）
        let _ = host::output_append(CHANNEL, &format!("{text}\n"));
        if let Some(v) = self.view {
            let mut msg = serde_json::json!({ "t": "log", "line": text });
            if let Some(lv) = level {
                msg["level"] = serde_json::Value::String(lv.to_string());
            }
            let _ = host::post_view_message(v, &msg.to_string());
        }
        self.lines.push(text);
        self.step = self.step.saturating_add(1);
        // 每次 report 都会续期宿主给的任务预算（长部署不被 60s 预算掐断）
        self.report_task(self.lines.last().map(|s| s.as_str()));
    }

    /// 进度推进的公共路径：`row` 为 None 时只更新任务行，不产生日志区新行
    fn emit(&mut self, row: Option<&str>, done: u64, total: Option<u64>, message: &str) {
        self.check_cancel();
        self.progress_bytes = Some((done, total));
        self.last_pct = progress::pct(done, total).or(self.last_pct);
        self.last_message = message.to_string();
        let label = progress::label_of(message);
        if let Some(id) = row {
            if self.row.as_deref() != Some(id) {
                // 新步骤：IDE 输出面板先写一行起始文本，webview 建一行后原地刷新
                self.row = Some(id.to_string());
                self.row_panel_text = message.to_string();
                self.panel_line(message);
            }
            self.row_text = message.to_string();
        }
        let mut msg = serde_json::json!({
            "t": "progress",
            "pct": self.last_pct,
            "done": done,
            "total": total,
            "text": message,
            "label": label,
            "state": "running",
        });
        if let Some(id) = row {
            msg["row"] = serde_json::Value::String(id.to_string());
        }
        self.post(&msg);
        self.report_task(Some(&label));
    }
}

impl LogSink for OutputSink<'_> {
    fn info(&mut self, msg: &str) {
        self.push(msg.to_string(), None);
    }

    fn error(&mut self, msg: &str) {
        self.push(format!("[错误] {msg}"), Some("err"));
        host::log(openidea_plugin::LogLevel::Error, msg);
    }

    fn progress(&mut self, done: u64, total: Option<u64>, message: &str) {
        self.emit(None, done, total, message);
    }

    fn progress_row(&mut self, id: &str, done: u64, total: Option<u64>, message: &str) {
        self.emit(Some(id), done, total, message);
    }

    fn progress_state(&mut self, state: &str) {
        self.check_cancel();
        let final_text = if self.row.is_some() { self.row_text.clone() } else { self.last_message.clone() };
        let label = progress::label_of(&final_text);
        let text = if state == "cancelled" {
            format!("已取消 · 当前进度 {}", self.last_pct.map(|p| format!("{p}%")).unwrap_or_else(|| "—".into()))
        } else if state == "failed" {
            format!("已失败 · 当前进度 {}", self.last_pct.map(|p| format!("{p}%")).unwrap_or_else(|| "—".into()))
        } else {
            final_text.clone()
        };
        // 终态在 IDE 输出面板补写最终行（webview 是同一 row 原地刷新，无需重复写）
        if state != "running" && self.row.is_some() && self.row_panel_text != self.row_text {
            let line = self.row_text.clone();
            self.row_panel_text = line.clone();
            self.panel_line(&line);
        }
        let mut msg = serde_json::json!({
            "t": "progress",
            "pct": self.last_pct,
            "state": state,
            "text": text,
            "label": label,
        });
        if let Some(id) = &self.row {
            msg["row"] = serde_json::Value::String(id.clone());
        }
        self.post(&msg);
        // 失败 / 取消不把任务行清零：沿用最近一次字节进度，只更新状态文案
        self.report_task(Some(if label.is_empty() { &text } else { &label }));
    }

    fn heartbeat(&mut self) {
        self.check_cancel();
        self.report_task(None);
    }
}

/// 在输出面板插入一条分隔标题
pub fn banner(title: &str) {
    let _ = host::output_append(CHANNEL, &format!("\n===== {title} =====\n"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    fn line(done: u64, total: u64, label: &str) -> String {
        progress::progress_line(done, Some(total), None, label)
    }

    #[test]
    fn sink_records_lines_without_task() {
        let _host = MockHost::install();
        let mut sink = OutputSink::new(None);
        sink.info("a");
        sink.error("b");
        assert_eq!(sink.lines(), &["a".to_string(), "[错误] b".to_string()]);
        assert_eq!(sink.tail(1), "[错误] b");
    }

    #[test]
    fn channel_name_is_stable() {
        // 面板名是被用户看见的契约，改动需同步文档
        assert_eq!(CHANNEL, "Fast Deploy");
    }

    #[test]
    fn cancel_flag_propagation() {
        let flag = CancelFlag::default();
        assert!(!flag.get());
        flag.set();
        assert!(flag.get());
    }

    #[test]
    fn progress_state_preserves_pct_and_byte_report() {
        let mock = MockHost::install();
        let task = host::begin_task("t", true);
        let mut sink = OutputSink::new(Some(&task)).with_view(Some("servers"));
        sink.progress(18, Some(43), "[########------------] 41% · 18.0 MB / 43.0 MB · 6.0 MB/s · app.jar");
        sink.progress_state("cancelled");
        assert_eq!(sink.last_pct(), Some(41));
        let msgs = mock.view_messages();
        let last = &msgs.last().unwrap().1;
        assert!(last.contains("\"pct\":41"), "{last}");
        assert!(last.contains("\"state\":\"cancelled\""), "{last}");
        let reports = &mock.tasks()[0].reports;
        assert_eq!(reports.last().unwrap().0, 18);
        assert_eq!(reports.last().unwrap().1, Some(43));
    }

    #[test]
    fn progress_row_merges_into_single_webview_row_and_two_panel_lines() {
        let mock = MockHost::install();
        let task = host::begin_task("t", true);
        let mut sink = OutputSink::new(Some(&task)).with_view(Some("servers"));
        sink.progress_row("up:app.jar", 0, Some(100), &line(0, 100, "app.jar · 开始"));
        sink.progress_row("up:app.jar", 40, Some(100), &line(40, 100, "app.jar"));
        sink.progress_row("up:app.jar", 100, Some(100), &line(100, 100, "app.jar · 完成"));
        sink.progress_state("done");

        let msgs: Vec<serde_json::Value> = mock
            .view_messages()
            .into_iter()
            .map(|(_, m)| serde_json::from_str(&m).unwrap())
            .collect();
        // 没有普通 log 行：进度条全部走 progress 消息，由前端按 row 原地刷新
        assert!(msgs.iter().all(|m| m["t"] == "progress"), "{msgs:#?}");
        assert!(msgs.iter().all(|m| m["row"] == "up:app.jar"), "{msgs:#?}");
        // 任务行标签是去掉 ASCII 条 / 百分比 / 字节 / 速度后的步骤名
        let mid = msgs.iter().find(|m| m["done"] == 40).unwrap();
        assert_eq!(mid["label"], "app.jar");
        let last_running = msgs.iter().rev().find(|m| m["state"] == "running").unwrap();
        assert_eq!(last_running["label"], "app.jar · 完成");
        assert_eq!(last_running["pct"], 100);

        // IDE 输出面板（不能原地刷新）只有「开始」与「终态」两行
        let panel = &mock.output()[CHANNEL];
        assert_eq!(panel.matches("app.jar · 开始").count(), 1, "{panel}");
        assert_eq!(panel.matches("app.jar · 完成").count(), 1, "{panel}");
        assert_eq!(panel.lines().filter(|l| !l.is_empty()).count(), 2, "{panel}");
        assert_eq!(sink.lines().len(), 2);
    }

    #[test]
    fn failed_progress_row_keeps_text_and_writes_terminal_panel_line() {
        let mock = MockHost::install();
        let task = host::begin_task("t", true);
        let mut sink = OutputSink::new(Some(&task)).with_view(Some("servers"));
        sink.progress_row("up:a.jar", 0, Some(100), &line(0, 100, "a.jar · 开始"));
        sink.progress_row("up:a.jar", 42, Some(100), &line(42, 100, "a.jar · 上传失败"));
        sink.progress_state("failed");

        let msgs = mock.view_messages();
        let last: serde_json::Value = serde_json::from_str(&msgs.last().unwrap().1).unwrap();
        assert_eq!(last["state"], "failed");
        assert_eq!(last["pct"], 42);
        assert_eq!(last["row"], "up:a.jar");
        assert_eq!(last["label"], "a.jar · 上传失败");
        let panel = &mock.output()[CHANNEL];
        assert!(panel.contains("a.jar · 上传失败"), "{panel}");
        assert_eq!(panel.lines().filter(|l| !l.is_empty()).count(), 2, "{panel}");
    }
}
