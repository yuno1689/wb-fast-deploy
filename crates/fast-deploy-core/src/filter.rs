//! 文件过滤：对齐 easy-deploy 的两套过滤机制。
//!
//! 1) `exclude`：后缀名过滤（如 "log,tmp"），对应 UploadProfile.exclude；
//! 2) `pattern`：通配/正则过滤，对应 easy-deploy 的 RegexFileFilter。
//!
//! 关于 pattern 的取舍（已在 REA 复核报告 §5 记录）：沙箱内不引入 regex 依赖（体积 + 编译成本），
//! 用 **glob 通配**（`*`、`?`、`**`）覆盖 easy-deploy 正则的实际用法（`*.log`、`target/**`、`**/tmp/*`）。
//! 行为差异：正则的 `|`、`[]`、`^$` 不支持；pattern 以 `/` 结尾视作目录前缀。

/// 一套过滤规则
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterSpec {
    /// 排除后缀（已归一化为 ".log" 形式）
    pub suffixes: Vec<String>,
    /// 排除通配模式（命中即排除）
    pub patterns: Vec<String>,
}

impl FilterSpec {
    /// 由配置字段构建。exclude 支持 , ; 空白分隔；pattern 支持 , 或换行分隔。
    pub fn parse(exclude: &str, pattern: &str) -> Self {
        Self {
            suffixes: parse_excludes(exclude),
            patterns: parse_patterns(pattern),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.suffixes.is_empty() && self.patterns.is_empty()
    }

    /// path 是否被排除（true = 不上传）
    pub fn is_excluded(&self, path: &str) -> bool {
        if self.suffixes.is_empty() && self.patterns.is_empty() {
            return false;
        }
        let lower = path.to_lowercase();
        // 后缀命中
        if self.suffixes.iter().any(|ext| lower.ends_with(ext)) {
            return true;
        }
        // 通配命中：整路径或任一路径片段命中都排除（用户写 "node_modules" 即排除该目录）
        let normalized = normalize_path(path);
        for pat in &self.patterns {
            if glob_match(pat, &normalized) {
                return true;
            }
            if !pat.contains('/') && matches_any_segment(pat, &normalized) {
                return true;
            }
        }
        false
    }

    /// 目录是否应整体跳过（后缀 + 片段通配都适用）
    pub fn is_dir_pruned(&self, dir: &str) -> bool {
        self.is_excluded(dir)
    }
}

/// 解析 exclude 字符串为后缀列表（统一小写）
pub fn parse_excludes(exclude: &str) -> Vec<String> {
    exclude
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .map(|s| if s.starts_with('.') { s } else { format!(".{s}") })
        .collect()
}

/// 解析 pattern 字符串为通配模式列表
pub fn parse_patterns(pattern: &str) -> Vec<String> {
    pattern
        .split(|c: char| c == ',' || c == '\n' || c == ';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| normalize_path(&s))
        .collect()
}

/// 统一分隔符为 '/'，去掉 "./" 前缀
pub fn normalize_path(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.to_lowercase()
}

/// 兼容旧接口：后缀过滤
pub fn is_excluded(path: &str, excludes: &[String]) -> bool {
    if excludes.is_empty() {
        return false;
    }
    let lower = path.to_lowercase();
    excludes.iter().any(|ext| lower.ends_with(&ext.to_lowercase()))
}

/// 路径的任一片段是否命中模式（"node_modules" 命中 "a/node_modules/b"）
fn matches_any_segment(pattern: &str, path: &str) -> bool {
    path.split('/').filter(|s| !s.is_empty()).any(|seg| glob_match(pattern, seg))
}

/// glob 匹配：`*` 匹配任意字符（含分隔符），`?` 匹配单字符，`**/` 可跨目录且可匹配零层。
/// 模式与文本都应先经 normalize_path。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    match_at(&p, &t, 0)
}

/// 递归回溯匹配。加深度上限防止 `.workbuddy` 这类病态模式的组合爆炸。
fn match_at(p: &[char], t: &[char], depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    let Some(&head) = p.first() else {
        return t.is_empty();
    };
    match head {
        '*' => {
            let double = p.len() > 1 && p[1] == '*';
            let rest = if double { &p[2..] } else { &p[1..] };
            // `**/` 允许匹配零层目录
            let rest = if double && rest.first() == Some(&'/') { &rest[1..] } else { rest };
            if match_at(rest, t, depth + 1) {
                return true;
            }
            // 单 '*' 也允许跨目录：用户写 "*.log" 的意图通常是「任何位置的 .log」
            for i in 1..=t.len() {
                if match_at(rest, &t[i..], depth + 1) {
                    return true;
                }
            }
            false
        }
        '?' => !t.is_empty() && t[0] != '/' && match_at(&p[1..], &t[1..], depth + 1),
        c => !t.is_empty() && t[0] == c && match_at(&p[1..], &t[1..], depth + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_excludes_normalizes_dot() {
        let e = parse_excludes("log, tmp, .class");
        assert_eq!(e, vec![".log", ".tmp", ".class"]);
    }

    #[test]
    fn parse_excludes_handles_whitespace_and_semicolon() {
        let e = parse_excludes(".log .tmp; .class");
        assert_eq!(e, vec![".log", ".tmp", ".class"]);
    }

    #[test]
    fn exclude_matching_is_case_insensitive() {
        let e = parse_excludes("log,tmp");
        assert!(is_excluded("app.LOG", &e));
        assert!(is_excluded("/x/y.log", &e));
        assert!(!is_excluded("catalog", &e)); // 后缀不是裸子串
        assert!(!is_excluded("app.jar", &e));
    }

    #[test]
    fn empty_excludes_accept_all() {
        assert!(!is_excluded("anything", &[]));
        let f = FilterSpec::default();
        assert!(f.is_empty());
        assert!(!f.is_excluded("anything"));
    }

    #[test]
    fn glob_basics() {
        assert!(glob_match("*.log", "app.log"));
        assert!(glob_match("*.log", "a/b/app.log")); // '*' 可跨目录（便于用户少写路径）
        assert!(!glob_match("*.log", "app.txt"));
        assert!(glob_match("app?.jar", "app1.jar"));
        assert!(!glob_match("app?.jar", "app12.jar"));
        assert!(glob_match("**/target/*.jar", "a/b/target/x.jar"));
        assert!(glob_match("**/target/*.jar", "target/x.jar")); // 零层
    }

    #[test]
    fn pattern_excludes_dir_segment() {
        let f = FilterSpec::parse("", "node_modules, .git");
        assert!(f.is_excluded("web/node_modules/lib/index.js"));
        assert!(f.is_excluded("web/.git/config"));
        assert!(!f.is_excluded("web/src/index.js"));
    }

    #[test]
    fn pattern_excludes_by_extension_glob() {
        let f = FilterSpec::parse("", "*.log\n*.tmp");
        assert!(f.is_excluded("/var/app/app.log"));
        assert!(f.is_excluded("x.tmp"));
        assert!(!f.is_excluded("app.jar"));
    }

    #[test]
    fn suffix_and_pattern_combine() {
        let f = FilterSpec::parse("log", "node_modules");
        assert!(f.is_excluded("a/b.log")); // 后缀
        assert!(f.is_excluded("a/node_modules/c.js")); // 通配
        assert!(!f.is_excluded("a/b.js"));
        assert!(f.is_dir_pruned("x/node_modules"));
    }

    #[test]
    fn normalize_path_unifies_separators() {
        assert_eq!(normalize_path("./Src\\Main.RS"), "src/main.rs");
    }

    #[test]
    fn pathological_pattern_does_not_hang() {
        // 双星号 + 长路径：命中或未命中都必须快速返回
        let long = "a/".repeat(80) + "b.txt";
        assert!(!glob_match("**/*.rs", &long));
    }
}
