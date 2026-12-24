//! 上传进度编排的本地侧辅助：枚举本地文件与大小、解析 rsync 清单。
//!
//! 上传路径通常在打开的项目里（构建产物），不属于任何 `fs.read:<path>` 授权，
//! 因此按四级降级：
//! 1) `host::fs::stat` / `read_dir`（插件私有目录，或已授权 `fs.read:<path>`）；
//! 2) `workspace::project_of` + `project.stat` / `project.find_files`
//!    （路径在 OpenIDEA 打开的项目内，走 `project.read`，不需要额外授权）；
//! 3) `rsync --list-only --out-format=%s|%n`（已授权 `process:rsync` 且本机装有 rsync）；
//! 4) 都不行时返回 `size = None`，不伪造百分比，仍走流式上传与实时日志。

use fast_deploy_core::filter::FilterSpec;
use fast_deploy_core::progress::LocalFile;
use openidea_plugin::{host, FileKind};

const MAX_DEPTH: usize = 12;
const MAX_FILES: usize = 8192;

fn file_name(path: &str) -> String {
    let p = path.replace('\\', "/");
    p.rsplit('/').next().unwrap_or(&p).to_string()
}

fn join_path(base: &str, tail: &str) -> String {
    let b = base.trim_end_matches(['/', '\\']);
    let t = tail.trim_start_matches(['/', '\\']);
    if t.is_empty() {
        b.to_string()
    } else {
        format!("{b}/{t}")
    }
}

/// 用宿主 fs 能力递归枚举；任何 IOException / Denied 都转成可读原因以便降级
fn enumerate_by_fs(path: &str, filter: &FilterSpec) -> Result<Vec<LocalFile>, String> {
    let stat = host::fs::stat(path).map_err(|e| format!("fs.stat: {e}"))?;
    let mut out = Vec::new();
    match stat.kind {
        FileKind::File => {
            out.push(LocalFile::new(path, file_name(path), Some(stat.size)).with_rel(file_name(path)));
        }
        FileKind::Directory => {
            let mut stack = vec![(path.to_string(), String::new(), 0usize)];
            while let Some((dir, rel, depth)) = stack.pop() {
                if depth > MAX_DEPTH || out.len() >= MAX_FILES {
                    break;
                }
                let entries = host::fs::read_dir(&dir).map_err(|e| format!("fs.read_dir: {e}"))?;
                for e in entries {
                    let child = join_path(&dir, &e.name);
                    let child_rel = if rel.is_empty() { e.name.clone() } else { join_path(&rel, &e.name) };
                    if filter.is_excluded(&child) {
                        continue;
                    }
                    match e.kind {
                        FileKind::File => {
                            let st = host::fs::stat(&child).map_err(|e| format!("fs.stat: {e}"))?;
                            out.push(
                                LocalFile::new(&child, file_name(&child), Some(st.size))
                                    .with_rel(&child_rel),
                            );
                        }
                        FileKind::Directory => {
                            if !filter.is_dir_pruned(&child) {
                                stack.push((child, child_rel, depth + 1));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => return Err("fs.stat: 不是普通文件或目录".to_string()),
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// `path` 相对 `root` 的路径（`/` 分隔）；不在 `root` 下返回 None。
fn rel_under_root(root: &str, path: &str) -> Option<String> {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_string();
    let r = norm(root);
    let p = norm(path);
    if p.eq_ignore_ascii_case(&r) {
        return Some(String::new());
    }
    let prefix = format!("{r}/");
    let head = p.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(&prefix) {
        p.get(prefix.len()..).map(|s| s.to_string())
    } else {
        None
    }
}

/// 用 `project.read` 读取打开项目内的文件元数据。
///
/// 只处理单文件：`fs.read` 授权只覆盖插件私有目录与显式列出的路径，项目里的构建产物
/// （如 `target/*.jar`）拿不到 `fs.stat`；而 `project.stat` 对隐藏/被忽略的文件同样有效。
/// 目录不在这里展开：`project.find_files` 会跳过被忽略的文件（构建输出目录通常整目录被
/// 忽略），用它枚举会静默漏传，因此目录仍走 fs / rsync / 未知大小路径。
fn enumerate_by_project(path: &str, filter: &FilterSpec) -> Result<Vec<LocalFile>, String> {
    if filter.is_excluded(path) {
        return Ok(Vec::new());
    }
    let Some(proj) = host::project_of(path) else {
        return Err("project_of: 路径不在任何已打开的项目内".to_string());
    };
    let root = proj.root().map_err(|e| format!("project.root: {e}"))?;
    if rel_under_root(&root, path).is_none() {
        return Err(format!("project: 路径不在项目根 {root} 下"));
    }
    let stat = proj.stat(path).map_err(|e| format!("project.stat: {e}"))?;
    match stat.kind {
        FileKind::File => {
            Ok(vec![LocalFile::new(path, file_name(path), Some(stat.size)).with_rel(file_name(path))])
        }
        other => Err(format!("project.stat: 不是普通文件（{other:?}）")),
    }
}

/// 解析 `rsync --list-only --out-format=%s|%n` 的输出。
/// 形如 `1048576|app.jar` 或 `4096|lib/a.so`；忽略目录行（以 `/` 结尾）与空行。
pub fn parse_rsync_list(output: &str, base: &str) -> Vec<LocalFile> {
    let mut out = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        let Some((size_s, rel)) = line.split_once('|') else { continue };
        let rel = rel.trim();
        if rel.is_empty() || rel.ends_with('/') {
            continue;
        }
        let Ok(size) = size_s.trim().parse::<u64>() else { continue };
        let path = join_path(base, rel);
        out.push(LocalFile::new(&path, file_name(&path), Some(size)).with_rel(rel));
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// 调用 rsync --list-only 枚举（不传远端，纯本地读，不产生网络流量）
fn enumerate_by_rsync(path: &str, filter: &FilterSpec) -> Result<Vec<LocalFile>, String> {
    let prog = "rsync";
    let args = vec![
        "--list-only".to_string(),
        "--no-human-readable".to_string(),
        "--out-format=%s|%n".to_string(),
        "--".to_string(),
        path.to_string(),
    ];
    let out = host::run_process(prog, &args, None).map_err(|e| format!("rsync: {e}"))?;
    if out.status != Some(0) {
        return Err(format!("rsync: exit={:?}", out.status));
    }
    // 单文件：path 就是文件本身；目录：path 是父目录，rel 相对于它
    let base = if path.ends_with('/') || path.ends_with('\\') {
        path.to_string()
    } else {
        // 试探：清单里若只有一行且名字等于 path 的 basename，则 base 取父目录
        let name = file_name(path);
        let parsed = parse_rsync_list(&out.stdout, path);
        if parsed.len() == 1 && parsed[0].name == name {
            return Ok(parsed.into_iter().filter(|f| !filter.is_excluded(&f.path)).collect());
        }
        format!("{path}/")
    };
    let files = parse_rsync_list(&out.stdout, &base);
    if files.is_empty() {
        return Err("rsync: 清单为空".to_string());
    }
    Ok(files.into_iter().filter(|f| !filter.is_excluded(&f.path)).collect())
}

/// 枚举一个本地路径下的文件，同时返回各降级环节的失败原因（供日志定位）。
pub fn enumerate_local_traced(path: &str, filter: &FilterSpec) -> (Vec<LocalFile>, Vec<String>) {
    let mut trace = Vec::new();
    match enumerate_by_fs(path, filter) {
        Ok(files) => return (files, trace),
        Err(e) => trace.push(e),
    }
    match enumerate_by_project(path, filter) {
        Ok(files) => return (files, trace),
        Err(e) => trace.push(e),
    }
    match enumerate_by_rsync(path, filter) {
        Ok(files) => return (files, trace),
        Err(e) => trace.push(e),
    }
    (vec![LocalFile::new(path, file_name(path), None)], trace)
}

/// 枚举一个本地路径下的文件；失败时返回单个 `size = None` 项，交给流式上传降级处理。
#[cfg(test)]
pub fn enumerate_local(path: &str, filter: &FilterSpec) -> Vec<LocalFile> {
    enumerate_local_traced(path, filter).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rsync_list_skips_dirs_and_bad_lines() {
        let text = "1048576|app.jar\n4096|lib/\n2048|lib/a.so\nnot-a-size|bad.txt\n";
        let files = parse_rsync_list(text, "/build");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "/build/app.jar");
        assert_eq!(files[0].size, Some(1048576));
        assert_eq!(files[1].path, "/build/lib/a.so");
        assert_eq!(files[1].name, "a.so");
    }

    #[test]
    fn project_file_size_resolves_without_fs_grant() {
        let mock = openidea_plugin::mock::MockHost::install().with_capabilities(&["project.read"]);
        mock.set_project_root(Some("/proj"));
        mock.add_file("/proj/out/app.jar", &"x".repeat(1500 * 1024));
        let files = enumerate_local("/proj/out/app.jar", &FilterSpec::default());
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].size, Some(1500 * 1024), "项目内文件应通过 project.stat 拿到大小");
        assert_eq!(files[0].name, "app.jar");
    }

    #[test]
    fn rel_under_root_handles_case_and_separators() {
        assert_eq!(rel_under_root("D:/work/app", "d:\\work\\app\\target\\a.jar").as_deref(), Some("target/a.jar"));
        assert_eq!(rel_under_root("/proj/", "/proj").as_deref(), Some(""));
        assert_eq!(rel_under_root("/proj", "/proj2/a"), None);
    }

    #[test]
    fn join_path_normalizes_slashes() {
        assert_eq!(join_path("D:/build/dist/", "/app.jar"), "D:/build/dist/app.jar");
        assert_eq!(join_path("/opt/app", "sub/a.jar"), "/opt/app/sub/a.jar");
    }
}
