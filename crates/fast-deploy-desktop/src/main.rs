//! fast-deploy 桌面端入口：winit 事件循环 + softbuffer 呈现 + tiny-skia 光栅。
//!
//! 分层：本文件只管窗口、事件换算与呈现；业务状态在 `app`，界面在 `ui`，
//! 光栅在 `paint`，字形在 `text`，物理动画在 `anim`。
//!
//! 没有 GL、没有 C 依赖：一帧在 CPU 上画进 `tiny_skia::Pixmap`，再整块交给 softbuffer。

mod a11y;
mod anim;
mod app;
mod paint;
mod text;
mod theme;
mod ui;

use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use app::App;
use ui::Action;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let event_loop = EventLoop::new()?;
    // 抓帧/冒烟模式用 Poll：帧数由自己数，不靠事件驱动（后台日志落地后也能继续出帧）
    let smoke = std::env::var("FD_CAPTURE").is_ok() || std::env::var("FD_FRAMES").is_ok();
    event_loop.set_control_flow(if smoke { ControlFlow::Poll } else { ControlFlow::Wait });
    let mut shell = Shell { smoke, ..Default::default() };
    event_loop.run_app(&mut shell)?;
    Ok(())
}

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
}

impl Gfx {
    fn new(window: Rc<Window>) -> Result<Self, Box<dyn std::error::Error>> {
        let context = softbuffer::Context::new(window.clone())?;
        let surface = softbuffer::Surface::new(&context, window.clone())?;
        Ok(Self { window, surface })
    }
}

#[derive(Default)]
struct Shell {
    gfx: Option<Gfx>,
    app: Option<App>,
    state: ui::UiState,
    input: ui::Input,
    last_frame: Option<Instant>,
    frame: u64,
    smoke: bool,
    /// 抓帧脚本接管指针时，忽略真实鼠标事件（否则真实光标会把注入的位置覆盖掉）
    pointer_locked: bool,
    /// 当前生效的缩放比：winit 给的是物理像素，界面布局用逻辑像素，事件进来必须除它
    eff_scale: f32,
    /// 空闲时的定时唤醒时刻：只为了让光标继续闪，不做无谓的整帧重绘
    idle_wake: Option<Instant>,
}

/// 物理像素 → 逻辑像素。
///
/// winit 的 `CursorMoved` 给的是物理像素，而 `Rect` 全是逻辑像素：不换算的话
/// 在 200% 缩放下，点逻辑 (300,200) 处要传到物理 (600,400)，命中测试却拿 600 去比 300，
/// 表现为「点哪都不对、hover 高亮跳到别的行」。125%/150% 同样错位。
fn to_logical(x: f64, y: f64, scale: f32) -> (f32, f32) {
    let s = if scale > 0.01 { scale } else { 1.0 };
    ((x as f32) / s, (y as f32) / s)
}

impl Shell {
    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Box<dyn std::error::Error>> {
        let mut size = LogicalSize::new(1080.0, 720.0);
        // FD_SIZE=1600x900：抓帧时核对宽/窄窗口下的列取舍
        if let Ok(v) = std::env::var("FD_SIZE") {
            if let Some((w, h)) = v.split_once('x') {
                if let (Ok(w), Ok(h)) = (w.trim().parse::<f64>(), h.trim().parse::<f64>()) {
                    size = LogicalSize::new(w, h);
                }
            }
        }
        let attrs = Window::default_attributes()
            .with_title("Fast Deploy")
            .with_inner_size(size)
            .with_min_inner_size(LogicalSize::new(560.0, 420.0));

        let window = Rc::new(event_loop.create_window(attrs)?);
        let gfx = Gfx::new(window.clone())?;

        let mut app = App::load();
        app.set_scale(window.scale_factor() as f32);
        window.set_ime_allowed(true);

        // 无人值守验收钩子：起一个必然失败的本地连接测试，让输出页出现真实日志
        if let Ok(id) = std::env::var("FD_AUTO_TEST") {
            if let Ok(id) = id.trim().parse::<u32>() {
                if let Some(s) = app.cfg.servers.iter().find(|s| s.id == id).cloned() {
                    app.test_connection(s);
                }
            }
        }
        // 抓帧时直接定到某一页（真实鼠标可能把页面点走，截图取证要可复现）
        if let Ok(v) = std::env::var("FD_PAGE") {
            app.page = if v.eq_ignore_ascii_case("console") {
                app::Page::Console
            } else if v.eq_ignore_ascii_case("commands") {
                app::Page::Commands
            } else if v.eq_ignore_ascii_case("profiles") {
                app::Page::Profiles
            } else {
                app.page
            };
        }
        // 输入态取证：预置搜索词 / 焦点 / 输入法预编辑串
        if let Ok(q) = std::env::var("FD_QUERY") {
            app.query = q;
        }        if std::env::var("FD_FOCUS").map(|v| v == "1").unwrap_or(false) {
            app.search_focus = true;
        }
        if let Ok(p) = std::env::var("FD_PREEDIT") {
            app.preedit = Some((p, Some((0, 0))));
        }
        // 取证钩子：直接打开表单。正常使用是点「新建」或行内「编辑」，
        // 这台机器没有可信的光标输入，只能从这里进——后续的按键仍走真实键盘消息。
        if let Ok(v) = std::env::var("FD_OPEN") {
            if v.eq_ignore_ascii_case("new") {
                app.open_new_host();
            } else if v.eq_ignore_ascii_case("new-command") {
                app.open_new_command();
            } else if v.eq_ignore_ascii_case("new-profile") {
                app.open_new_profile();
            } else if let Some(rest) = v.split_once(':') {
                if rest.0.eq_ignore_ascii_case("edit") {
                    if let Ok(id) = rest.1.parse::<u32>() {
                        app.open_edit_host(id);
                    }
                } else if rest.0.eq_ignore_ascii_case("edit-command") {
                    if let Ok(id) = rest.1.parse::<u32>() {
                        app.open_edit_command(id);
                    }
                } else if rest.0.eq_ignore_ascii_case("edit-profile") {
                    if let Ok(id) = rest.1.parse::<u32>() {
                        app.open_edit_profile(id);
                    }
                }
            }
        }

        // 抓帧时把光标钉在窗口内某点（滚轮只在悬停的滚动区生效）
        if let Ok(v) = std::env::var("FD_MOUSE") {
            if let Some((x, y)) = v.split_once(',') {
                if let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>()) {
                    self.input.mouse = (x, y);
                    self.input.mouse_outside = false;
                }
            }
        }

        self.app = Some(app);
        self.gfx = Some(gfx);
        self.last_frame = Some(Instant::now());
        self.pointer_locked = std::env::var("FD_CLICK").is_ok()
            || std::env::var("FD_CLICK2").is_ok()
            || std::env::var("FD_MOUSE").is_ok()
            || std::env::var("FD_HOLD").is_ok();
        Ok(())
    }

    fn redraw(&mut self) {
        let (Some(gfx), Some(app)) = (&mut self.gfx, &mut self.app) else {
            return;
        };
        let size = gfx.window.inner_size();
        let (w, h) = (size.width.max(1), size.height.max(1));
        let (Some(wnz), Some(hnz)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
            return;
        };
        if gfx.surface.resize(wnz, hnz).is_err() {
            return;
        }

        let now = Instant::now();
        self.input.dt = self
            .last_frame
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(1.0 / 60.0)
            .clamp(0.001, 0.1);
        self.last_frame = Some(now);

        let scale = gfx.window.scale_factor() as f32;
        let mut scale = scale;
        if let Ok(v) = std::env::var("FD_SCALE") {
            if let Ok(v) = v.parse::<f32>() {
                scale = v.max(0.5);
            }
        }
        // 鼠标事件换算用同一份缩放比：FD_SCALE 只影响取证，平时就是系统 DPI
        self.eff_scale = scale;

        // 脚本化输入：在第 n 帧注入一次滚动，走的是和真实滚轮完全相同的处理路径
        if let Ok(at) = std::env::var("FD_SCROLL_AT") {
            if at.trim().parse::<u64>().ok() == Some(self.frame) {
                if let Ok(dy) = std::env::var("FD_SCROLL_DY") {
                    if let Ok(dy) = dy.trim().parse::<f32>() {
                        self.input.scroll.1 += dy;
                        self.input.scroll_lines = true;
                    }
                }
            }
        }

        // 脚本化长按：FD_HOLD="x,y,按下帧,抬起帧" —— 用来抓"按下即反馈"的压缩态。
        // 走的是和真实鼠标完全一样的 hit-test / 按下抬起路径，只是按住多帧。
        if let Ok(v) = std::env::var("FD_HOLD") {
            let parts: Vec<&str> = v.split(',').collect();
            if parts.len() == 4 {
                if let (Ok(x), Ok(y), Ok(down), Ok(up)) = (
                    parts[0].trim().parse::<f32>(),
                    parts[1].trim().parse::<f32>(),
                    parts[2].trim().parse::<u64>(),
                    parts[3].trim().parse::<u64>(),
                ) {
                    if self.frame >= down && self.frame <= up {
                        self.input.mouse = (x, y);
                        self.input.mouse_outside = false;
                        self.input.mouse_down = true;
                        if self.frame == down {
                            self.input.pressed = true;
                        }
                        if self.frame == up {
                            self.input.released = true;
                            self.input.mouse_down = false;
                        }
                    }
                }
            }
        }

        // 脚本化点击：FD_CLICK / FD_CLICK2 = "x,y,frame" —— 与真实鼠标走同一条 hit-test / 按下抬起路径。
        // 两个槽位用于无人值守验证两步链路（如：打开对话框 → 点确认）。
        for key in ["FD_CLICK", "FD_CLICK2"] {
            if let Ok(v) = std::env::var(key) {
                let parts: Vec<&str> = v.split(',').collect();
                if parts.len() == 3 {
                    if let (Ok(x), Ok(y), Ok(at)) = (
                        parts[0].trim().parse::<f32>(),
                        parts[1].trim().parse::<f32>(),
                        parts[2].trim().parse::<u64>(),
                    ) {
                        if self.frame == at {
                            self.input.mouse = (x, y);
                            self.input.mouse_outside = false;
                            self.input.pressed = true;
                            self.input.mouse_down = true;
                        } else if self.frame == at + 1 {
                            self.input.mouse = (x, y);
                            self.input.mouse_outside = false;
                            self.input.released = true;
                            self.input.mouse_down = false;
                        }
                    }
                }
            }
        }

        let mut canvas = paint::Canvas::new(w, h, scale, app.fonts.clone());
        let actions = ui::frame(&mut canvas, &mut self.state, app, &mut self.input);

        let mut buf = match gfx.surface.buffer_mut() {
            Ok(b) => b,
            Err(e) => {
                log::warn!("取缓冲失败：{e}");
                return;
            }
        };
        canvas.blit(&mut buf[..]);

        // 冒烟自检：FD_CAPTURE=路径 时把这一真实帧存成 BMP 后退出。
        // FD_CAPTURE_AT=n 可以等到第 n 帧再抓（等后台日志落地）。
        if let Ok(path) = std::env::var("FD_CAPTURE") {
            let at = std::env::var("FD_CAPTURE_AT")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            // FD_CAPTURE_IDLE=1：等后台任务收尾（忙碌态结束）再抓，才拍得到完整日志
            let wait_idle = std::env::var("FD_CAPTURE_IDLE").map(|v| v == "1").unwrap_or(false);
            if self.frame >= at && (!wait_idle || !app.busy) {
                match canvas.save_bmp(&path) {
                    Ok(()) => eprintln!("captured {path} ({w}x{h} scale {scale} frame {})", self.frame),
                    Err(e) => eprintln!("capture failed: {e}"),
                }
                std::process::exit(0);
            }
        }
        if let Err(e) = buf.present() {
            log::warn!("呈现失败：{e}");
        }
        self.frame += 1;

        for action in actions {
            match action {
                Action::Test(s) => app.test_connection(s),
                Action::AskDelete(id) => app.ask_delete(id),
                Action::NewHost => app.open_new_host(),
                Action::EditHost(id) => app.open_edit_host(id),
                Action::NewCommand => app.open_new_command(),
                Action::EditCommand(id) => app.open_edit_command(id),
                Action::AskDeleteCommand(id) => app.ask_delete_command(id),
                Action::NewProfile => app.open_new_profile(),
                Action::EditProfile(id) => app.open_edit_profile(id),
                Action::AskDeleteProfile(id) => app.ask_delete_profile(id),
                Action::Reload => app.reload(),
                Action::ExportConfig => app.export_config(),
                Action::ImportConfig => app.import_config(),
                Action::ClearLogs => app.clear_logs(),
                Action::AskDeploy(id) => app.ask_deploy(id),
                Action::RunCommand(id) => app.run_command(id),
                Action::Diagnose { conn_only } => app.diagnose(conn_only),
                Action::FixPerms => app.show_perm_help(),
            }
        }

        // 有限的冒烟帧数：FD_FRAMES=n 跑 n 帧后自退，用于无人值守验证
        if let Ok(n) = std::env::var("FD_FRAMES") {
            if let Ok(n) = n.parse::<u64>() {
                if self.frame >= n {
                    std::process::exit(0);
                }
            }
        }
        if self.state.animating() || app.busy || self.smoke {
            gfx.window.request_redraw();
        } else if app.search_focus || app.modal_open() {
            // 此时唯一在变的只有光标闪烁（1.06s 一个周期）。
            // 每帧重绘等着它闪等于空转——实测弹窗常开时 CPU 占满一个核的 70%。
            // 换成 400ms 醒一次：闪得照样准，CPU 掉到 1% 量级。
            self.idle_wake = Some(Instant::now() + std::time::Duration::from_millis(400));
        }
    }

    fn on_key(&mut self, key: &Key, state: ElementState) {
        if state != ElementState::Pressed {
            return;
        }
        let Some(app) = &mut self.app else { return };
        // 带 Ctrl/Alt 的组合键留给系统与快捷键，不进输入框
        let mods = self.input.mods;
        if mods.control_key() || mods.alt_key() {
            return;
        }

        // 对话框打开时键盘整体交给它：Tab 换格、Enter 保存、Esc 取消
        if app.confirm.is_some() {
            match key {
                Key::Named(NamedKey::Enter) => app.confirm_yes(),
                Key::Named(NamedKey::Escape) => app.confirm_no(),
                _ => {}
            }
            if let Some(gfx) = &self.gfx {
                gfx.window.request_redraw();
            }
            return;
        }
        // 部署选择对话框：上下键挑配置、Enter 确认、Esc 取消
        if app.deploy_pick.is_some() {
            match key {
                Key::Named(NamedKey::ArrowDown) => app.deploy_pick_move(1),
                Key::Named(NamedKey::ArrowUp) => app.deploy_pick_move(-1),
                Key::Named(NamedKey::Enter) => app.deploy_pick_confirm(),
                Key::Named(NamedKey::Escape) => app.deploy_pick = None,
                _ => {}
            }
            if let Some(gfx) = &self.gfx {
                gfx.window.request_redraw();
            }
            return;
        }
        // 诊断结果对话框：任意 Enter / Esc / 空格关闭
        if app.diag_view.is_some() {
            match key {
                Key::Named(NamedKey::Enter)
                | Key::Named(NamedKey::Escape)
                | Key::Named(NamedKey::Space) => app.close_diag(),
                _ => {}
            }
            if let Some(gfx) = &self.gfx {
                gfx.window.request_redraw();
            }
            return;
        }
        if app.host_form.is_some() {
            match key {
                Key::Named(NamedKey::Backspace) => app.form_backspace(),
                Key::Named(NamedKey::Escape) => app.form_cancel(),
                Key::Named(NamedKey::Enter) => app.form_submit(),
                Key::Named(NamedKey::Tab) => app.form_tab(),
                Key::Character(s) => app.form_push(s),
                _ => {}
            }
            if let Some(gfx) = &self.gfx {
                gfx.window.request_redraw();
            }
            return;
        }
        if app.simple_form.is_some() {
            match key {
                Key::Named(NamedKey::Backspace) => app.simple_backspace(),
                Key::Named(NamedKey::Escape) => app.simple_cancel(),
                Key::Named(NamedKey::Enter) => app.simple_submit(),
                Key::Named(NamedKey::Tab) => app.simple_tab(),
                Key::Character(s) => app.simple_push(s),
                _ => {}
            }
            if let Some(gfx) = &self.gfx {
                gfx.window.request_redraw();
            }
            return;
        }

        match key {
            Key::Named(NamedKey::Backspace) => app.search_backspace(),
            Key::Named(NamedKey::Escape) => app.search_escape(),
            Key::Named(NamedKey::Enter) => app.search_commit(),
            Key::Named(NamedKey::Tab) => app.toggle_page(),
            Key::Character(s) => app.search_push(s),
            _ => {}
        }
        if let Some(gfx) = &self.gfx {
            gfx.window.request_redraw();
        }
    }
}

impl ApplicationHandler for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_none() {
            if let Err(e) = self.init(event_loop) {
                eprintln!("初始化失败：{e}");
                event_loop.exit();
            }
        }
    }

    /// 没有事件时要么彻底睡（Wait），要么睡到光标该闪的那一刻（WaitUntil）。
    /// 这样"静止的画面"真的不烧 CPU，动起来的时候又不会漏掉一帧。
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.smoke {
            return;
        }
        let now = Instant::now();
        match self.idle_wake {
            Some(t) if t <= now => {
                self.idle_wake = None;
                if let Some(g) = &self.gfx {
                    g.window.request_redraw();
                }
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            Some(t) => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // 先把窗口把手拷出来：后面要 &mut self 处理按键，不能一直借着 self.gfx
        let Some(window) = self.gfx.as_ref().map(|g| g.window.clone()) else {
            return;
        };
        if self.pointer_locked
            && matches!(
                event,
                WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::MouseInput { .. }
            )
        {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
                return;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(app) = &mut self.app {
                    app.set_scale(window.scale_factor() as f32);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.input.mouse = to_logical(position.x, position.y, self.eff_scale);
                self.input.mouse_outside = false;
            }
            WindowEvent::CursorLeft { .. } => {
                self.input.mouse_outside = true;
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                ElementState::Pressed => {
                    self.input.pressed = true;
                    self.input.mouse_down = true;
                }
                ElementState::Released => {
                    self.input.released = true;
                    self.input.mouse_down = false;
                }
            },
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy, lines) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x * 30.0, y * 40.0, true),
                    // 触摸板走的是物理像素，同样要折回逻辑像素，否则 200% 下滚一半距离
                    MouseScrollDelta::PixelDelta(p) => {
                        let (dx, dy) = to_logical(p.x, p.y, self.eff_scale);
                        (dx, dy, false)
                    }
                };
                self.input.scroll = (self.input.scroll.0 + dx, self.input.scroll.1 + dy);
                self.input.scroll_lines = lines;
            }
            WindowEvent::ModifiersChanged(m) => {
                self.input.mods = m.state();
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if let Some(app) = &mut self.app {
                    // 中文提交进当前打开的对话框，否则进搜索框
                    if app.host_form.is_some() {
                        app.form_push(&text);
                    } else if app.simple_form.is_some() {
                        app.simple_push(&text);
                    } else {
                        app.search_push(&text);
                    }
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, caret)) => {
                if let Some(app) = &mut self.app {
                    app.preedit = if text.is_empty() { None } else { Some((text, caret)) };
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.on_key(&event.logical_key, event.state);
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
                return;
            }
            _ => {}
        }
        window.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::to_logical;

    #[test]
    fn cursor_is_converted_from_physical_to_logical() {
        // 200% 缩放：光标在物理 (600,400) 等于逻辑 (300,200)
        assert_eq!(to_logical(600.0, 400.0, 2.0), (300.0, 200.0));
        // 100% 缩放：原样
        assert_eq!(to_logical(600.0, 400.0, 1.0), (600.0, 400.0));
    }

    #[test]
    fn fractional_scaling_is_handled() {
        // 125% 这类非整数倍最容易漏：物理 250 → 逻辑 200
        let (x, y) = to_logical(250.0, 125.0, 1.25);
        assert!((x - 200.0).abs() < 0.01, "x={x}");
        assert!((y - 100.0).abs() < 0.01, "y={y}");
    }

    #[test]
    fn missing_scale_falls_back_to_one() {
        // 缩放比还没拿到时不能除零，也不能放大 10 倍
        assert_eq!(to_logical(10.0, 10.0, 0.0), (10.0, 10.0));
        assert_eq!(to_logical(10.0, 10.0, f32::NAN), (10.0, 10.0));
    }
}
