//! 输出面板：把领域层日志接到 IDE 的 Output 通道，并在每行刷新时续期任务预算。
//!
//! 对齐 easy-deploy 的 Console：独立输出面板、每步状态、可取消。
//! 说明（REA 复核报告 §5-C）：OpenIDEA 插件的「停止按钮」由宿主任务进度提供
//! ——`begin_task(cancellable=true)` 后 IDE 显示带取消的任务条，`is_cancelled()` 即停止信号。

use fast_deploy_core::LogSink;
use openidea_plugin::{host, Task};

/// 输出面板通道名（IDE 侧显示为 "Fast Deploy"）
pub const CHANNEL: &str = "Fast Deploy";

pub struct OutputSink<'a> {
    task: Option<&'a Task>,
    /// 同时把每行推到这个工具窗口页面（None 时只写输出面板）
    view: Option<&'a str>,
    lines: Vec<String>,
    step: u32,
}

impl<'a> OutputSink<'a> {
    pub fn new(task: Option<&'a Task>) -> Self {
        Self { task, view: None, lines: Vec::new(), step: 0 }
    }

    /// 让日志同时流到 Web 面板的日志区
    pub fn with_view(mut self, view: Option<&'a str>) -> Self {
        self.view = view;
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

    fn push(&mut self, text: String) {
        // 输出面板失败不影响部署本身（例如通道被关闭）
        let _ = host::output_append(CHANNEL, &format!("{text}\n"));
        if let Some(v) = self.view {
            let _ = host::post_view_message(
                v,
                &serde_json::json!({ "t": "log", "line": text }).to_string(),
            );
        }
        self.lines.push(text);
        self.step = self.step.saturating_add(1);
        // 每次 report 都会续期宿主给的任务预算（长部署不被 60s 预算掐断）
        if let Some(t) = self.task {
            t.report(self.step, None, self.lines.last().map(|s| s.as_str()));
        }
    }
}

impl LogSink for OutputSink<'_> {
    fn info(&mut self, msg: &str) {
        self.push(msg.to_string());
    }
    fn error(&mut self, msg: &str) {
        self.push(format!("[错误] {msg}"));
        host::log(openidea_plugin::LogLevel::Error, msg);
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
}
