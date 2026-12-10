//! 复制/粘贴配置的线格式。
//!
//! 对齐 Easy Deploy 的 `CopyUploadProfileAction` / `PasteUploadProfileAction`：
//! 把一条配置或命令用 Gson 序列化成 JSON 放进剪贴板，换台机器粘贴回来即可。
//!
//! 所以这里的字段名必须和 Java 侧**完全一致**（驼峰 + `isSelected` 这种古怪前缀），
//! 否则两边互相粘贴会丢字段。内部模型仍是 snake_case，转换只发生在边界上。
//!
//! Gson 默认不输出 null 字段，这里也照做：`commandId` 为空时整键省略，
//! 粘贴方读到缺失即视为 None。

use fast_deploy_core::{Command, UploadProfile};
use serde_json::{Map, Value};

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn opt_id(v: &Value, k: &str) -> Option<u32> {
    v.get(k).and_then(Value::as_u64).map(|x| x as u32).filter(|x| *x != 0)
}

fn opt_bool(v: &Value, k: &str) -> Option<bool> {
    v.get(k).and_then(Value::as_bool)
}

// ---------------------------------------------------------------- 上传配置

/// `UploadProfile` → Easy Deploy 的 JSON
pub fn profile_to_json(p: &UploadProfile) -> Value {
    let mut m = Map::new();
    if p.id != 0 {
        m.insert("id".into(), p.id.into());
    }
    m.insert("uid".into(), p.uid.clone().into());
    m.insert("name".into(), p.name.clone().into());
    m.insert("sshId".into(), p.ssh_id.into());
    // Easy Deploy 的 file 一栏是「路径|是否按正则匹配」，AddUploadProfileDialog 存盘时无条件拼后缀。
    // 我们内部把这两件事拆成 file / pattern，往线上写时再拼回去，对方才认得出正则。
    let file = if p.pattern.trim().is_empty() {
        p.file.clone()
    } else {
        format!("{}|true", p.file)
    };
    m.insert("file".into(), file.into());
    // Easy Deploy 的过滤规则只有 exclude 一栏，我们的 pattern 折进同一个字符串，
    // 这样对方粘贴后照样能过滤，不会白丢用户写的规则。
    let exclude = match (p.exclude.trim(), p.pattern.trim()) {
        ("", "") => String::new(),
        ("", pat) => pat.to_string(),
        (ex, "") => ex.to_string(),
        (ex, pat) => format!("{ex};{pat}"),
    };
    m.insert("exclude".into(), exclude.into());
    m.insert("location".into(), p.location.clone().into());
    if let Some(v) = p.command_id {
        m.insert("commandId".into(), v.into());
    }
    if let Some(v) = p.pre_command_id {
        m.insert("preCommandId".into(), v.into());
    }
    if let Some(v) = p.post_command_id {
        m.insert("postCommandId".into(), v.into());
    }
    m.insert("isSelected".into(), p.selected.into());
    m.insert("useUploadPath".into(), p.use_upload_path.into());
    Value::Object(m)
}

/// Easy Deploy 的 JSON → `UploadProfile`（id/uid 由调用方决定要不要沿用）
pub fn profile_from_json(v: &Value) -> Result<UploadProfile, String> {
    if !v.is_object() {
        return Err("不是一条上传配置".into());
    }
    let name = s(v, "name");
    let file = s(v, "file");
    if name.trim().is_empty() && file.trim().is_empty() {
        return Err("缺少 name / file 字段，看起来不是上传配置".into());
    }
    // file 在 Easy Deploy 里可能是「路径|true」：true 表示按正则匹配文件名。
    // 我们存纯路径，把 true 那半截吃掉，避免上传时把 `|true` 当成文件名。
    let (file, regex_flag) = match file.rsplit_once('|') {
        Some((p, "true")) => (p.to_string(), true),
        Some((p, "false")) => (p.to_string(), false),
        _ => (file, false),
    };
    let exclude = s(v, "exclude");
    let mut p = UploadProfile::new(
        opt_id(v, "id").unwrap_or(0),
        opt_id(v, "sshId").unwrap_or(0),
        name,
    );
    p.uid = s(v, "uid");
    if p.uid.is_empty() {
        p.uid = format!("profile-imported-{}", p.id);
    }
    p.file = file;
    p.exclude = exclude.clone();
    // 粘贴回来的 exclude 里若带通配，保留给 pattern 一起生效
    p.pattern = if regex_flag { exclude } else { String::new() };
    p.location = s(v, "location");
    p.command_id = opt_id(v, "commandId");
    p.pre_command_id = opt_id(v, "preCommandId");
    p.post_command_id = opt_id(v, "postCommandId");
    p.use_upload_path = opt_bool(v, "useUploadPath").unwrap_or(false);
    p.selected = opt_bool(v, "isSelected").unwrap_or(true);
    Ok(p)
}

// ---------------------------------------------------------------- 命令

/// `Command` → Easy Deploy 的 JSON
pub fn command_to_json(c: &Command) -> Value {
    let mut m = Map::new();
    if c.id != 0 {
        m.insert("id".into(), c.id.into());
    }
    m.insert("uid".into(), c.uid.clone().into());
    m.insert("sshId".into(), c.ssh_id.into());
    m.insert("title".into(), c.title.clone().into());
    m.insert("dir".into(), c.dir.clone().into());
    m.insert("content".into(), c.content.clone().into());
    m.insert("sharable".into(), c.sharable.into());
    Value::Object(m)
}

/// Easy Deploy 的 JSON → `Command`
pub fn command_from_json(v: &Value) -> Result<Command, String> {
    if !v.is_object() {
        return Err("不是一条命令".into());
    }
    let title = s(v, "title");
    if title.trim().is_empty() {
        return Err("缺少 title 字段，看起来不是命令".into());
    }
    let mut c = Command::new(
        opt_id(v, "id").unwrap_or(0),
        opt_id(v, "sshId").unwrap_or(0),
        title,
    );
    c.uid = s(v, "uid");
    if c.uid.is_empty() {
        c.uid = format!("command-imported-{}", c.id);
    }
    c.dir = s(v, "dir");
    c.content = s(v, "content");
    c.sharable = opt_bool(v, "sharable").unwrap_or(false);
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_profile() -> UploadProfile {
        let mut p = UploadProfile::new(20, 1, "bb-test-admin");
        p.file = "D:/build/admin.jar".into();
        p.location = "/usr/bluebull/admin".into();
        p.exclude = "*.log".into();
        p.pre_command_id = Some(300);
        p.post_command_id = Some(302);
        p.use_upload_path = true;
        p.selected = true;
        p
    }

    #[test]
    fn profile_json_uses_java_field_names() {
        let j = profile_to_json(&sample_profile());
        for key in [
            "sshId", "preCommandId", "postCommandId", "isSelected", "useUploadPath", "exclude",
        ] {
            assert!(j.get(key).is_some(), "缺少 Java 字段 {key}: {j}");
        }
        // 空的可选 id 不该出现，对齐 Gson 的 null 省略
        assert!(j.get("commandId").is_none());
    }

    #[test]
    fn profile_round_trip_keeps_core_fields() {
        let p = sample_profile();
        let back = profile_from_json(&profile_to_json(&p)).unwrap();
        assert_eq!(back.name, p.name);
        assert_eq!(back.file, p.file);
        assert_eq!(back.location, p.location);
        assert_eq!(back.pre_command_id, p.pre_command_id);
        assert_eq!(back.post_command_id, p.post_command_id);
        assert!(back.use_upload_path);
    }

    #[test]
    fn profile_accepts_easy_deploy_regex_suffix() {
        let j = serde_json::json!({
            "name": "regex-one", "sshId": 1, "file": "D:/build|true", "location": "/opt/x"
        });
        let p = profile_from_json(&j).unwrap();
        assert_eq!(p.file, "D:/build");
        assert!(p.pattern.contains("D:/build") || p.pattern.is_empty());
    }

    #[test]
    fn profile_writes_regex_flag_back_as_file_suffix() {
        // Java 侧靠 file 的 `|true` 后缀判断正则，不带后缀会当成普通路径
        let mut p = sample_profile();
        p.pattern = "*.jar".into();
        let j = profile_to_json(&p);
        assert_eq!(j.get("file").and_then(|f| f.as_str()), Some("D:/build/admin.jar|true"));
        // 我们的 pattern 折进 exclude（Easy Deploy 只有这一栏），两条规则都在
        let exclude = j.get("exclude").and_then(|e| e.as_str()).unwrap();
        assert!(exclude.contains("*.log") && exclude.contains("*.jar"), "exclude={exclude}");
        // 反向：后缀被吃掉，不会当成文件名的一部分
        let back = profile_from_json(&j).unwrap();
        assert_eq!(back.file, "D:/build/admin.jar");
        assert!(!back.pattern.is_empty());
    }

    #[test]
    fn pasted_profile_without_ssh_id_is_flagged() {
        let j = serde_json::json!({ "name": "x", "file": "a.jar", "location": "/opt" });
        let p = profile_from_json(&j).unwrap();
        assert_eq!(p.ssh_id, 0, "让页面提示用户挑一台主机");
    }

    #[test]
    fn junk_json_is_rejected_with_readable_reason() {
        let err = profile_from_json(&serde_json::json!({ "hello": 1 })).unwrap_err();
        assert!(err.contains("上传配置"), "{err}");
        let err = command_from_json(&serde_json::json!({ "dir": "/opt" })).unwrap_err();
        assert!(err.contains("命令"), "{err}");
    }

    #[test]
    fn command_round_trip_keeps_sharable() {
        let mut c = Command::new(7, 1, "重启");
        c.dir = "/opt/app".into();
        c.content = "sh restart.sh".into();
        c.sharable = true;
        let back = command_from_json(&command_to_json(&c)).unwrap();
        assert_eq!(back.title, "重启");
        assert!(back.sharable);
        assert_eq!(back.content, "sh restart.sh");
    }
}
