//! 部署编排状态机：对齐 easy-deploy 的执行流程（任务目标书 §2.3 / REA 复核报告 §3.3）。
//! 连接测试 → 前置命令 → 远端目录自动创建 → 上传（过滤）→ 后置命令 → 主命令 → 退出码判定。

use crate::model::{Command, DeployProfile, SshServer, UploadProfile};
use crate::transport::{
    CmdResult, CommandSpec, DeployError, DeployTransport, LogSink, TransferReport, UploadRequest,
};

/// 一次部署的完整计划（由 DeployProfile 解析得到）
#[derive(Debug, Clone, PartialEq)]
pub struct DeployPlan {
    pub server: SshServer,
    pub profile: UploadProfile,
    pub pre_command: Option<Command>,
    pub post_command: Option<Command>,
    pub main_command: Option<Command>,
    /// 跳板机（对齐 easy-deploy proxy 代理链）：Some 时 ssh 走 ProxyCommand/-J
    pub proxy: Option<SshServer>,
}

impl DeployPlan {
    /// 从配置集合构建计划（对齐 DeployProfile：server + uploadProfile + command 绑定）
    pub fn build(
        dp: &DeployProfile,
        servers: &[SshServer],
        profiles: &[UploadProfile],
        commands: &[Command],
    ) -> Result<Self, DeployError> {
        let server = servers.iter().find(|s| s.id == dp.ssh_id)
            .cloned()
            .ok_or_else(|| DeployError::Config(format!("找不到服务器 id={}", dp.ssh_id)))?;
        let profile = profiles.iter().find(|p| p.id == dp.profile_id)
            .cloned()
            .ok_or_else(|| DeployError::Config(format!("找不到上传配置 id={}", dp.profile_id)))?;
        // Easy Deploy 的兼容规则（CommandUtil.executeUpload + UploadProfileDialog.updateProfileInfo）：
        // 前置、后置都为空而 commandId 有值时，把 commandId 当作「后置命令」执行。
        // 它没有「上传完成后再跑一条中间主命令」这种步骤，所以 main_command 恒为 None。
        let post_id = match (profile.pre_command_id, profile.post_command_id, profile.command_id) {
            (None, None, Some(cid)) => Some(cid),
            _ => profile.post_command_id,
        };
        let pre = profile.pre_command_id.and_then(|id| commands.iter().find(|c| c.id == id)).cloned();
        let post = post_id.and_then(|id| commands.iter().find(|c| c.id == id)).cloned();
        let main = None;
        let proxy = server.proxy.and_then(|pid| {
            servers.iter().find(|s| s.id == pid && s.id != server.id).cloned()
        });
        Ok(Self { server, profile, pre_command: pre, post_command: post, main_command: main, proxy })
    }

    /// 命令执行目录：useUploadPath=true 时用上传目录覆盖
    fn command_dir(&self, cmd: &Command) -> String {
        if self.profile.use_upload_path && !self.profile.location.trim().is_empty() {
            self.profile.location.clone()
        } else {
            cmd.dir.clone()
        }
    }

    /// 一行摘要，用于通知与日志标题
    pub fn summary(&self) -> String {
        let steps = [
            ("前置", self.pre_command.is_some()),
            ("上传", true),
            ("后置", self.post_command.is_some()),
            ("主命令", self.main_command.is_some()),
        ];
        let flow: Vec<&str> = steps.iter().filter(|(_, on)| *on).map(|(n, _)| *n).collect();
        format!("{} → {}", self.profile.name, flow.join(" → "))
    }
}

/// 部署结果记录
#[derive(Debug, Clone, PartialEq)]
pub struct DeployOutcome {
    pub upload: Option<TransferReport>,
    pub pre_result: Option<CmdResult>,
    pub post_result: Option<CmdResult>,
    pub main_result: Option<CmdResult>,
    pub ensured_dir: bool,
    pub success: bool,
}

impl DeployOutcome {
    fn empty() -> Self {
        Self {
            upload: None,
            pre_result: None,
            post_result: None,
            main_result: None,
            ensured_dir: false,
            success: false,
        }
    }
}

/// 检查取消的回调（宿主层用 Task::is_cancelled 实现）
pub type CancelledFn<'a> = dyn Fn() -> bool + 'a;

/// 执行部署计划。
/// cancel: Option<&CancelledFn>，Some 时每步前检查取消（宿主任务取消即「停止按钮」）。
pub fn execute<T: DeployTransport>(
    transport: &T,
    plan: &DeployPlan,
    log: &mut dyn LogSink,
    cancel: Option<&CancelledFn<'_>>,
) -> Result<DeployOutcome, DeployError> {
    let check_cancel = || -> Result<(), DeployError> {
        if cancel.map(|f| f()).unwrap_or(false) {
            Err(DeployError::Cancelled)
        } else {
            Ok(())
        }
    };

    crate::transport::validate_server(&plan.server)?;
    let mut outcome = DeployOutcome::empty();

    // 0) 连接测试（静默：成功不刷屏，失败由 Err 带回原因）
    let status = transport.check_connection(&plan.server)?;
    if !status.success {
        return Err(DeployError::Process(format!("连接失败: {}", status.message)));
    }
    check_cancel()?;

    // 输出只保留「命令 + 必要输出」：命令回显由传输层负责，这里不再打印步骤名/退出码 0

    // 1) 前置命令
    if let Some(cmd) = &plan.pre_command {
        let spec = CommandSpec::new(plan.command_dir(cmd), cmd.content.clone());
        let res = transport.exec(&plan.server, &spec, log)?;
        if !plan.server.is_command_success(res.exit_code) {
            return Err(DeployError::Process(format!(
                "「{}」失败(exit={}): {}",
                cmd.title,
                res.exit_code,
                res.stderr.trim()
            )));
        }
        outcome.pre_result = Some(res);
        check_cancel()?;
    }

    // 2) 远端目录自动创建（对齐 ISshService.isDirExist + upload(createRemoteDir)）
    let req = UploadRequest::from_profile(&plan.profile);
    if req.create_remote_dir && !req.remote_dir.trim().is_empty() {
        transport.ensure_dir(&plan.server, &req.remote_dir, log)?;
        outcome.ensured_dir = true;
        check_cancel()?;
    }

    // 3) 上传
    let report = transport.upload(&plan.server, &req, log)?;
    outcome.upload = Some(report);
    check_cancel()?;

    // 4) 后置命令（useUploadPath 时工作目录覆盖为上传目录）
    if let Some(cmd) = &plan.post_command {
        let spec = CommandSpec::new(plan.command_dir(cmd), cmd.content.clone());
        let res = transport.exec(&plan.server, &spec, log)?;
        if !plan.server.is_command_success(res.exit_code) {
            return Err(DeployError::Process(format!(
                "「{}」失败(exit={}): {}",
                cmd.title,
                res.exit_code,
                res.stderr.trim()
            )));
        }
        outcome.post_result = Some(res);
        check_cancel()?;
    }

    // 5) 主命令（若有）
    if let Some(cmd) = &plan.main_command {
        let spec = CommandSpec::new(plan.command_dir(cmd), cmd.content.clone());
        let res = transport.exec(&plan.server, &spec, log)?;
        if !plan.server.is_command_success(res.exit_code) {
            return Err(DeployError::Process(format!(
                "「{}」失败(exit={}): {}",
                cmd.title,
                res.exit_code,
                res.stderr.trim()
            )));
        }
        outcome.main_result = Some(res);
    }

    outcome.success = true;
    log.info("✓ 部署完成");
    Ok(outcome)
}

/// 批量部署：按顺序执行多个计划，任一失败即停（对齐 easy-deploy 多选并行部署的串行退化版；
/// 真并行需要并发任务，见 REA 复核报告 §6-S8）。
pub fn execute_batch<T: DeployTransport>(
    transport: &T,
    plans: &[DeployPlan],
    log: &mut dyn LogSink,
    cancel: Option<&CancelledFn<'_>>,
) -> Vec<(String, Result<DeployOutcome, DeployError>)> {
    let mut results = Vec::new();
    for plan in plans {
        log.info(&format!("===== {} =====", plan.summary()));
        let r = execute(transport, plan, log, cancel);
        let stopped = r.is_err();
        results.push((plan.profile.name.clone(), r));
        if stopped {
            break;
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct FakeTransport {
        exec_log: RefCell<Vec<String>>,
        upload_log: RefCell<Vec<UploadRequest>>,
        dirs: RefCell<Vec<String>>,
        fail_exec_at: Option<usize>,
        seen: RefCell<usize>,
    }
    impl FakeTransport {
        fn new() -> Self {
            Self::default()
        }
        fn failing() -> Self {
            Self { fail_exec_at: Some(0), ..Self::default() }
        }
    }
    impl DeployTransport for FakeTransport {
        fn check_connection(&self, _s: &SshServer) -> Result<crate::transport::Status, DeployError> {
            Ok(crate::transport::Status { success: true, message: "OK".into() })
        }
        fn exec(&self, _s: &SshServer, spec: &CommandSpec, _log: &mut dyn LogSink) -> Result<CmdResult, DeployError> {
            let mut seen = self.seen.borrow_mut();
            if self.fail_exec_at == Some(*seen) {
                return Ok(CmdResult { exit_code: 9, stdout: String::new(), stderr: "boom".into() });
            }
            *seen += 1;
            self.exec_log.borrow_mut().push(spec.shell_line());
            Ok(CmdResult { exit_code: 0, stdout: String::new(), stderr: String::new() })
        }
        fn upload(&self, _s: &SshServer, req: &UploadRequest, _log: &mut dyn LogSink) -> Result<TransferReport, DeployError> {
            self.upload_log.borrow_mut().push(req.clone());
            Ok(TransferReport { files_transferred: 2, files_skipped: 1, bytes_hint: 0 })
        }
        fn ensure_dir(&self, _s: &SshServer, dir: &str, _log: &mut dyn LogSink) -> Result<CmdResult, DeployError> {
            self.dirs.borrow_mut().push(dir.to_string());
            Ok(CmdResult::ok_empty())
        }
    }

    fn fixture() -> (DeployPlan, Vec<Command>) {
        let server = SshServer::new(1, "1.2.3.4", "root");
        let mut pre = Command::new(10, 1, "pre");
        pre.dir = "/home/app".into(); pre.content = "echo pre".into();
        let mut post = Command::new(11, 1, "post");
        post.dir = "/home/app".into(); post.content = "echo post".into();
        let mut profile = UploadProfile::new(2, 1, "deploy");
        profile.file = "/local/app.jar".into();
        profile.location = "/opt/app".into();
        profile.exclude = "log".into();
        profile.pre_command_id = Some(10);
        profile.post_command_id = Some(11);
        profile.use_upload_path = true;
        let dp = DeployProfile::new(true, 1, 2);
        let commands = vec![pre, post];
        let plan = DeployPlan::build(&dp, &[server], &[profile], &commands).unwrap();
        (plan, commands)
    }

    #[test]
    fn legacy_command_id_runs_as_post_command() {
        // 老版本只存 commandId：easy-deploy 把它当后置命令执行，且没有中间「主命令」这一步
        let server = SshServer::new(1, "1.2.3.4", "root");
        let mut legacy = Command::new(12, 1, "legacy");
        legacy.dir = "/home/app".into(); legacy.content = "echo legacy".into();
        let mut profile = UploadProfile::new(2, 1, "deploy");
        profile.file = "/local/app.jar".into();
        profile.location = "/opt/app".into();
        profile.command_id = Some(12);
        let dp = DeployProfile::new(true, 1, 2);
        let plan = DeployPlan::build(&dp, &[server.clone()], &[profile.clone()], &[legacy.clone()]).unwrap();
        assert!(plan.pre_command.is_none());
        assert_eq!(plan.post_command.as_ref().map(|c| c.id), Some(12));
        assert!(plan.main_command.is_none());

        // 前置命令存在时，老的 commandId 不再被当成后置命令（与 Java 侧条件一致）
        let mut both = profile.clone();
        both.pre_command_id = Some(10);
        let mut pre = Command::new(10, 1, "pre");
        pre.dir = "/home/app".into(); pre.content = "echo pre".into();
        let plan = DeployPlan::build(&dp, &[server], &[both], &[pre, legacy]).unwrap();
        assert_eq!(plan.pre_command.as_ref().map(|c| c.id), Some(10));
        assert!(plan.post_command.is_none());
        assert!(plan.main_command.is_none());
    }

    #[test]
    fn deploy_order_is_pre_mkdir_upload_post() {
        let (plan, _) = fixture();
        let t = FakeTransport::new();
        let mut log = crate::transport::NoopLog;
        let out = execute(&t, &plan, &mut log, None).unwrap();
        assert!(out.success);
        assert!(out.ensured_dir);
        assert_eq!(out.upload.unwrap().files_transferred, 2);
        assert_eq!(t.dirs.borrow().as_slice(), &["/opt/app".to_string()]);
        let execs = t.exec_log.borrow();
        assert_eq!(execs.len(), 2);
        assert_eq!(execs[0], "cd /opt/app; echo pre");  // useUploadPath 覆盖
        assert_eq!(execs[1], "cd /opt/app; echo post");
    }

    #[test]
    fn cancel_stops_before_upload() {
        let (plan, _) = fixture();
        let t = FakeTransport::new();
        let mut log = crate::transport::NoopLog;
        let cancelled = || true;
        let err = execute(&t, &plan, &mut log, Some(&cancelled)).unwrap_err();
        assert_eq!(err, DeployError::Cancelled);
        assert!(t.upload_log.borrow().is_empty());
    }

    #[test]
    fn failing_pre_command_aborts_before_upload() {
        let (plan, _) = fixture();
        let t = FakeTransport::failing();
        let mut log = crate::transport::NoopLog;
        let err = execute(&t, &plan, &mut log, None).unwrap_err();
        assert!(matches!(err, DeployError::Process(_)));
        assert!(t.upload_log.borrow().is_empty());
    }

    #[test]
    fn deploy_log_keeps_only_final_status() {
        struct Capture(Vec<String>);
        impl LogSink for Capture {
            fn info(&mut self, msg: &str) { self.0.push(msg.to_string()); }
            fn error(&mut self, msg: &str) { self.0.push(msg.to_string()); }
        }
        let (plan, _) = fixture();
        let t = FakeTransport::new();
        let mut log = Capture(Vec::new());
        execute(&t, &plan, &mut log, None).unwrap();
        assert_eq!(log.0, vec!["✓ 部署完成".to_string()]);
        let all = log.0.join("\n");
        for noisy in ["连接成功", "执行前置", "执行后置", "退出码", "上传完成", "确保远端目录", "个路径到"] {
            assert!(!all.contains(noisy), "冗余输出 {noisy}: {all}");
        }
    }

    #[test]
    fn build_rejects_missing_server() {
        let dp = DeployProfile::new(true, 99, 2);
        assert!(DeployPlan::build(&dp, &[], &[], &[]).is_err());
    }

    #[test]
    fn build_resolves_proxy_and_skips_self_reference() {
        let mut target = SshServer::new(1, "10.0.0.1", "root");
        let jump = SshServer::new(2, "1.1.1.1", "ops");
        target.proxy = Some(2);
        let profile = UploadProfile::new(5, 1, "p");
        let plan = DeployPlan::build(
            &DeployProfile::new(true, 1, 5),
            &[target.clone(), jump.clone()],
            &[profile.clone()],
            &[],
        )
        .unwrap();
        assert_eq!(plan.proxy.as_ref().unwrap().id, 2);

        // 自引用跳板机必须被忽略，否则 ssh 会自我递归
        target.proxy = Some(1);
        let plan = DeployPlan::build(
            &DeployProfile::new(true, 1, 5),
            &[target, jump],
            &[profile],
            &[],
        )
        .unwrap();
        assert!(plan.proxy.is_none());
    }

    #[test]
    fn summary_lists_enabled_steps() {
        let (plan, _) = fixture();
        assert_eq!(plan.summary(), "deploy → 前置 → 上传 → 后置");
    }

    #[test]
    fn batch_stops_on_first_failure() {
        let (plan, _) = fixture();
        let plans = vec![plan.clone(), plan];
        let t = FakeTransport::failing();
        let mut log = crate::transport::NoopLog;
        let results = execute_batch(&t, &plans, &mut log, None);
        assert_eq!(results.len(), 1); // 第一个失败后不再继续
        assert!(results[0].1.is_err());
        assert_eq!(t.upload_log.borrow().len(), 0);
    }

    #[test]
    fn batch_runs_all_when_successful() {
        let (plan, _) = fixture();
        let plans = vec![plan.clone(), plan];
        let t = FakeTransport::new();
        let mut log = crate::transport::NoopLog;
        let results = execute_batch(&t, &plans, &mut log, None);
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|(_, r)| r.is_ok()));
        assert_eq!(t.upload_log.borrow().len(), 2);
    }
}
