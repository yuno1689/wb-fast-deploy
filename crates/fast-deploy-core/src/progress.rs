//! 上传进度与日志文本进度条（纯逻辑，无宿主依赖）。
//!
//! 输出契约（示例）：
//! `[########------------] 42% · 18.0 MB / 43.2 MB · 6.0 MB/s · app.jar`
//!
//! - 大文件阈值 1 MiB：单独成步，上传中轮询远端字节数推进百分比；
//! - 小文件：按数量/字节分批，每批起止各打印一条进度条；
//! - 任务行百分比按字节推进（`task_report` 把 u64 缩放到宿主 `Task::report` 的 u32）。

/// 大文件阈值：≥ 1 MiB 单独成步并轮询远端大小
pub const LARGE_FILE_BYTES: u64 = 1024 * 1024;

/// 文本进度条宽度（20 格 = 每格 5%）
pub const BAR_WIDTH: usize = 20;

/// 小文件单批上限：文件数 / 字节数，先到先发
pub const SMALL_BATCH_MAX_FILES: usize = 16;
pub const SMALL_BATCH_MAX_BYTES: u64 = 4 * 1024 * 1024;

const MB: f64 = 1024.0 * 1024.0;

/// 本地文件（大小未知时为 None，不伪造百分比）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: String,
    /// 用于日志显示的文件名
    pub name: String,
    /// 相对上传根目录的路径，用于拼远端目标
    pub rel: String,
    pub size: Option<u64>,
}

impl LocalFile {
    pub fn new(path: impl Into<String>, name: impl Into<String>, size: Option<u64>) -> Self {
        let name = name.into();
        let rel = name.clone();
        Self { path: path.into(), name, rel, size }
    }

    pub fn with_rel(mut self, rel: impl Into<String>) -> Self {
        self.rel = rel.into();
        self
    }

    pub fn is_large(&self) -> bool {
        self.size.map(|s| s >= LARGE_FILE_BYTES).unwrap_or(false)
    }
}

/// 上传步骤：大文件单独成步；小文件聚合成批
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadStep {
    Large(LocalFile),
    SmallBatch(Vec<LocalFile>),
}

/// 按大小把文件拆成「大文件单步 + 小文件分批」，保持原有顺序
pub fn plan_upload(files: &[LocalFile]) -> Vec<UploadStep> {
    let mut steps: Vec<UploadStep> = Vec::new();
    let mut batch: Vec<LocalFile> = Vec::new();
    let mut batch_bytes: u64 = 0;

    for f in files {
        if f.is_large() {
            if !batch.is_empty() {
                steps.push(UploadStep::SmallBatch(std::mem::take(&mut batch)));
                batch_bytes = 0;
            }
            steps.push(UploadStep::Large(f.clone()));
            continue;
        }
        batch.push(f.clone());
        batch_bytes = batch_bytes.saturating_add(f.size.unwrap_or(0));
        if batch.len() >= SMALL_BATCH_MAX_FILES || batch_bytes >= SMALL_BATCH_MAX_BYTES {
            steps.push(UploadStep::SmallBatch(std::mem::take(&mut batch)));
            batch_bytes = 0;
        }
    }
    if !batch.is_empty() {
        steps.push(UploadStep::SmallBatch(batch));
    }
    steps
}

/// 所有文件大小都已知时返回总字节数，否则 None（诚实标注未知，不造假进度）
pub fn total_bytes(files: &[LocalFile]) -> Option<u64> {
    let mut sum = 0u64;
    for f in files {
        sum = sum.checked_add(f.size?)?;
    }
    Some(sum)
}

/// 百分比，向下取整并夹在 0..=100；总量未知或为 0 时返回 None
pub fn pct(done: u64, total: Option<u64>) -> Option<u32> {
    let total = total?;
    if total == 0 {
        return None;
    }
    Some(((done as u128 * 100 / total as u128).min(100)) as u32)
}

/// 文本进度条：`[########------------]`
pub fn bar(done: u64, total: Option<u64>, width: usize) -> String {
    let filled = match total {
        Some(t) if t > 0 => ((done as u128 * width as u128 / t as u128).min(width as u128)) as usize,
        _ => 0,
    };
    let mut s = String::with_capacity(width + 2);
    s.push('[');
    for i in 0..width {
        s.push(if i < filled { '#' } else { '-' });
    }
    s.push(']');
    s
}

/// 字节数格式化为 `18.0 MB`
pub fn human_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / MB)
}

/// 速率格式化为 `6.0 MB/s`
pub fn human_speed(bytes_per_sec: f64) -> String {
    format!("{:.1} MB/s", bytes_per_sec.max(0.0) / MB)
}

/// 完整日志行：
/// `[########------------] 42% · 18.0 MB / 43.2 MB · 6.0 MB/s · app.jar`
///
/// `total` 为 None 时显示 `? MB` 且不打印百分比；`speed` 为 None 时省略速率段。
pub fn progress_line(done: u64, total: Option<u64>, speed: Option<f64>, label: &str) -> String {
    let bar = bar(done, total, BAR_WIDTH);
    let total_str = match total {
        Some(t) => human_mb(t),
        None => "? MB".to_string(),
    };
    let pct_str = match pct(done, total) {
        Some(p) => format!("{p}%"),
        None => "—%".to_string(),
    };
    let speed_str = speed.map(|v| format!(" · {}", human_speed(v))).unwrap_or_default();
    format!("{bar} {pct_str} · {} / {total_str}{speed_str} · {label}", human_mb(done))
}

/// 从完整进度行里提取可读的步骤名（去掉 ASCII 条、百分比、字节数与速度）：
/// `[########------------] 42% · 18.1 MB / 43.2 MB · 6.0 MB/s · app.jar` → `app.jar`
///
/// 步骤名自身可含 ` · `（如 `上传 1/1 · app.jar · 完成`），因此只剥离固定前缀。
pub fn label_of(line: &str) -> String {
    let after_bar = line
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .map(|(_, rest)| rest.trim_start())
        .unwrap_or(line);
    let mut parts = after_bar.splitn(4, " · ");
    let pct = parts.next();
    let bytes = parts.next();
    if pct.is_none() || bytes.is_none() {
        return after_bar.trim().to_string();
    }
    match (parts.next(), parts.next()) {
        (Some(third), Some(fourth)) => {
            if is_speed_segment(third) {
                fourth.trim().to_string()
            } else {
                format!("{third} · {fourth}")
            }
        }
        (Some(third), None) => third.trim().to_string(),
        _ => after_bar.trim().to_string(),
    }
}

fn is_speed_segment(seg: &str) -> bool {
    match seg.strip_suffix(" MB/s") {
        Some(n) => !n.is_empty() && n.parse::<f64>().is_ok(),
        None => false,
    }
}

/// 把 u64 字节进度缩放到宿主 `Task::report(done: u32, total: Option<u32>)`。
/// 不超过 u32 上限时原样上报字节；超过时统一折算到 10000 份，保持百分比精确。
pub fn task_report(done: u64, total: Option<u64>) -> (u32, Option<u32>) {
    match total {
        Some(t) if t > u32::MAX as u64 => {
            const SCALE: u128 = 10_000;
            let d = ((done as u128).min(t as u128) * SCALE / t as u128) as u32;
            (d.min(SCALE as u32), Some(SCALE as u32))
        }
        Some(t) => (done.min(t).min(u32::MAX as u64) as u32, Some(t.min(u32::MAX as u64) as u32)),
        None => (done.min(u32::MAX as u64) as u32, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_and_line_match_contract() {
        assert_eq!(bar(18 * 1024 * 1024, Some(43 * 1024 * 1024), 20), "[########------------]");
        // 42% · 18.9 MB / 43.0 MB（按 1024 进制）
        let line = progress_line(
            18 * 1024 * 1024,
            Some(43 * 1024 * 1024),
            Some(6.0 * MB),
            "app.jar",
        );
        assert!(line.starts_with("[########------------] 41% · 18.0 MB / 43.0 MB · 6.0 MB/s · app.jar"), "{line}");
    }

    #[test]
    fn sample_line_42_percent() {
        let total = (43.2 * MB) as u64;
        let done = (total * 42 + 50) / 100;
        assert_eq!(
            progress_line(done, Some(total), Some(6.0 * MB), "app.jar"),
            "[########------------] 42% · 18.1 MB / 43.2 MB · 6.0 MB/s · app.jar"
        );
    }

    #[test]
    fn unknown_total_no_fake_percentage() {
        let line = progress_line(1024, None, None, "a.jar");
        assert_eq!(line, "[--------------------] —% · 0.0 MB / ? MB · a.jar");
        assert_eq!(pct(1024, None), None);
    }

    #[test]
    fn plan_splits_large_and_small() {
        let files = vec![
            LocalFile::new("/a/small1.txt", "small1.txt", Some(1024)),
            LocalFile::new("/a/app.jar", "app.jar", Some(43 * 1024 * 1024)),
            LocalFile::new("/b/big.war", "big.war", Some(LARGE_FILE_BYTES)),
            LocalFile::new("/a/small2.txt", "small2.txt", Some(2048)),
        ];
        let steps = plan_upload(&files);
        assert_eq!(steps.len(), 4);
        assert!(matches!(&steps[0], UploadStep::SmallBatch(v) if v.len() == 1));
        assert!(matches!(&steps[1], UploadStep::Large(f) if f.name == "app.jar"));
        assert!(matches!(&steps[2], UploadStep::Large(f) if f.name == "big.war"));
        assert!(matches!(&steps[3], UploadStep::SmallBatch(v) if v.len() == 1));
        // 两个小文件连续时合并成一批
        let steps2 = plan_upload(&[files[0].clone(), files[3].clone()]);
        assert!(matches!(&steps2[0], UploadStep::SmallBatch(v) if v.len() == 2));
    }

    #[test]
    fn small_batch_splits_by_limit() {
        let files: Vec<LocalFile> = (0..20)
            .map(|i| LocalFile::new(format!("/a/{i}.txt"), format!("{i}.txt"), Some(512)))
            .collect();
        let steps = plan_upload(&files);
        assert_eq!(steps.len(), 2);
        assert!(matches!(&steps[0], UploadStep::SmallBatch(v) if v.len() == SMALL_BATCH_MAX_FILES));
        assert!(matches!(&steps[1], UploadStep::SmallBatch(v) if v.len() == 4));
    }

    #[test]
    fn task_report_scales_u64() {
        assert_eq!(task_report(18, Some(43)), (18, Some(43)));
        let total = u32::MAX as u64 + 1;
        assert_eq!(task_report(total / 2, Some(total)), (5000, Some(10_000)));
    }

    #[test]
    fn label_of_strips_bar_pct_bytes_and_speed() {
        let line = progress_line(9 * 1024 * 1024, Some(20 * 1024 * 1024), Some(6.0 * MB), "app.jar");
        assert_eq!(label_of(&line), "app.jar");
        // 步骤名自身含 ` · `（未知总量 + 开始/完成）
        let line = progress_line(0, None, None, "上传 1/1 · bluebull-drop-shipping.jar · 开始");
        assert_eq!(label_of(&line), "上传 1/1 · bluebull-drop-shipping.jar · 开始");
        let line = progress_line(0, Some(2 * 1024 * 1024), None, "小文件批次 1/2 · 3 个文件 · 完成");
        assert_eq!(label_of(&line), "小文件批次 1/2 · 3 个文件 · 完成");
        let line = progress_line(1024 * 1024, Some(4 * 1024 * 1024), Some(512.0 * 1024.0), "x.txt · 完成");
        assert_eq!(label_of(&line), "x.txt · 完成");
        // 不是进度行时原样返回
        assert_eq!(label_of("上传完成: 1 个文件"), "上传完成: 1 个文件");
    }

    #[test]
    fn total_bytes_unknown_if_any_missing() {
        assert_eq!(total_bytes(&[LocalFile::new("a", "a", Some(10)), LocalFile::new("b", "b", None)]), None);
        assert_eq!(total_bytes(&[LocalFile::new("a", "a", Some(10)), LocalFile::new("b", "b", Some(20))]), Some(30));
    }
}
