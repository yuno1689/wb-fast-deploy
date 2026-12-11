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
    // file / exclude 一律原样透传，与 Easy Deploy 逐字节一致：
    //   file    = 多个路径用 '\n' 分隔，单项可带 `::1` 表示「按正则匹配文件名」
    //   exclude = 后缀名，用 ';' 分隔
    // 不要在这里拼后缀或合并字段——任何加工都会让对方粘贴后语义改变。
    m.insert("file".into(), p.file.clone().into());
    m.insert("exclude".into(), p.exclude.clone().into());
    // pattern 是 Fast Deploy 的扩展（Easy Deploy 没有对应字段）。用独立键携带，
    // Gson 反序列化时会忽略未知字段，所以对方粘贴不受影响，我们自己却能读回来。
    if !p.pattern.trim().is_empty() {
        m.insert("fdPattern".into(), p.pattern.clone().into());
    }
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
    // file / exclude 原样收下（含 `\n` 多路径与 `::1` 正则标记），由 core 层解析
    p.file = file;
    p.exclude = exclude;
    // 只有我们自己导出的 JSON 才有这个键；从 Easy Deploy 粘贴过来时它一定不存在
    p.pattern = s(v, "fdPattern");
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
    fn profile_passes_easy_deploy_regex_suffix_through() {
        // Easy Deploy 用「路径::1」表示该项按正则匹配文件名（Constant.STR_TRUE = "1"）
        let j = serde_json::json!({
            "name": "regex-one", "sshId": 1,
            "file": "/opt/build/app::1\n/opt/conf", "location": "/opt/x"
        });
        let p = profile_from_json(&j).unwrap();
        // 原样收下，不做加工，否则转回去对方语义就变了
        assert_eq!(p.file, "/opt/build/app::1\n/opt/conf");
        // 但真正上传时要剥掉标记，不能把 `::1` 当文件名
        assert_eq!(p.local_paths(), vec!["/opt/build/app", "/opt/conf"]);
    }

    #[test]
    fn profile_file_and_exclude_are_written_verbatim() {
        // 不带任何后缀：Easy Deploy 的 file 就是纯路径（多路径用 \n 分隔）
        let p = sample_profile();
        let j = profile_to_json(&p);
        assert_eq!(j.get("file").and_then(|f| f.as_str()), Some("D:/build/admin.jar"));
        assert_eq!(j.get("exclude").and_then(|e| e.as_str()), Some("*.log"));

        // 往返不丢字段
        let back = profile_from_json(&j).unwrap();
        assert_eq!(back.file, "D:/build/admin.jar");
        assert_eq!(back.exclude, "*.log");
    }

    #[test]
    fn fast_deploy_pattern_rides_along_in_own_key() {
        // 我们的 pattern 是扩展能力，用独立键携带：Easy Deploy 的 Gson 会忽略未知字段，
        // 所以它粘贴时不受影响，而我们来回一次能读回来。
        let mut p = sample_profile();
        p.pattern = "target/**".into();
        let j = profile_to_json(&p);
        assert_eq!(j.get("fdPattern").and_then(|v| v.as_str()), Some("target/**"));
        // 关键：没有污染 file / exclude
        assert_eq!(j.get("file").and_then(|v| v.as_str()), Some("D:/build/admin.jar"));
        assert_eq!(j.get("exclude").and_then(|v| v.as_str()), Some("*.log"));

        let back = profile_from_json(&j).unwrap();
        assert_eq!(back.pattern, "target/**");
        assert_eq!(back.file, "D:/build/admin.jar");
    }

    #[test]
    fn pattern_absent_when_empty() {
        let mut p = sample_profile();
        p.pattern = String::new();
        let j = profile_to_json(&p);
        assert!(j.get("fdPattern").is_none(), "空值不该写出去: {j}");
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
