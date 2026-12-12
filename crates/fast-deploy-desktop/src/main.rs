//! fast-deploy 桌面端入口：winit 事件循环 + egui 绘制 + glow(OpenGL) 呈现。
//!
//! 分层：本文件只管窗口与渲染管线；业务状态在 `app`，界面在 `ui`。

mod app;
mod ui;

use std::num::NonZeroU32;
use std::sync::Arc;

use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextAttributesBuilder, PossiblyCurrentContext};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::prelude::*;
use glutin::surface::{Surface, SurfaceAttributesBuilder, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use app::App;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut shell = Shell::default();
    event_loop.run_app(&mut shell)?;
    Ok(())
}

/// 渲染层：窗口 + GL 上下文 + egui 桥接
struct GlStuff {
    window: Window,
    gl_context: PossiblyCurrentContext,
    gl_surface: Surface<WindowSurface>,
    painter: egui_glow::Painter,
    egui_win: egui_winit::State,
}

#[derive(Default)]
struct Shell {
    gl: Option<GlStuff>,
    ctx: Option<egui::Context>,
    app: Option<App>,
}

impl Shell {
    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Box<dyn std::error::Error>> {
        let attrs = Window::default_attributes()
            .with_title("Fast Deploy")
            .with_inner_size(winit::dpi::LogicalSize::new(1000.0, 680.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(420.0, 360.0));

        let template = ConfigTemplateBuilder::new().with_alpha_size(8);
        let (window, gl_config) = DisplayBuilder::new()
            .with_window_attributes(Some(attrs))
            .build(event_loop, template, |mut configs| {
                configs.next().expect("没有可用的 OpenGL 配置")
            })?;
        let window = window.ok_or("窗口创建失败")?;

        let gl_display = gl_config.display();
        let surface_attrs =
            window.build_surface_attributes(SurfaceAttributesBuilder::<WindowSurface>::new())?;
        // SAFETY: window 在 GlStuff 里活得比 surface 长；raw handle 由 winit 保证有效
        let gl_surface = unsafe { gl_display.create_window_surface(&gl_config, &surface_attrs)? };
        let ctx_attrs = ContextAttributesBuilder::new().build(None);
        let not_current = unsafe { gl_display.create_context(&gl_config, &ctx_attrs)? };
        let gl_context = not_current.make_current(&gl_surface)?;

        let gl = unsafe {
            egui_glow::glow::Context::from_loader_function_cstr(|s| {
                gl_display.get_proc_address(s) as *const _
            })
        };
        let painter = egui_glow::Painter::new(Arc::new(gl), "", None, false)?;

        let egui_ctx = egui::Context::default();
        install_cjk_fonts(&egui_ctx);
        egui_ctx.set_visuals(egui::Visuals::light());
        let egui_win = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );

        self.app = Some(App::load());
        self.ctx = Some(egui_ctx);
        self.gl = Some(GlStuff { window, gl_context, gl_surface, painter, egui_win });
        Ok(())
    }

    fn redraw(&mut self) {
        let (Some(gl), Some(ctx), Some(app)) = (&mut self.gl, &self.ctx, &mut self.app) else {
            return;
        };
        let raw = gl.egui_win.take_egui_input(&gl.window);
        let out = ctx.run_ui(raw, |ui| ui::draw(ui, app));
        gl.egui_win.handle_platform_output(&gl.window, out.platform_output.clone());

        let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
        let size = gl.window.inner_size();
        let (w, h) = (size.width.max(1), size.height.max(1));
        unsafe {
            use egui_glow::glow::HasContext;
            gl.painter.gl().clear_color(0.94, 0.94, 0.95, 1.0);
            gl.painter.gl().clear(egui_glow::glow::COLOR_BUFFER_BIT);
        }
        let mut delta = out.textures_delta;
        gl.painter.paint_and_update_textures([w, h], out.pixels_per_point, &prims, &mut delta);
        let _ = gl.gl_surface.swap_buffers(&gl.gl_context);

        // 冒烟自检：设了 FD_CAPTURE=路径 就抓一帧画好的结果存 BMP 后退出。
        // 取的是真实帧缓冲，非合成图，用于无人值守验证渲染管线通不通。
        if let Ok(path) = std::env::var("FD_CAPTURE") {
            match capture_framebuffer(gl.painter.gl(), w, h, &path) {
                Ok(()) => eprintln!("captured {path} ({w}x{h})"),
                Err(e) => eprintln!("capture failed: {e}"),
            }
            gl.painter.destroy();
            std::process::exit(0);
        }

        // 有输入或动画请求时才继续重绘，空闲不烧 CPU
        if ctx.has_requested_repaint() {
            gl.window.request_redraw();
        }
    }
}

impl ApplicationHandler for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gl.is_none() {
            if let Err(e) = self.init(event_loop) {
                eprintln!("初始化失败：{e}");
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(gl) = &mut self.gl else {
            return;
        };
        let resp = gl.egui_win.on_window_event(&gl.window, &event);
        if resp.repaint {
            gl.window.request_redraw();
        }

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
                    gl.gl_surface.resize(&gl.gl_context, w, h);
                }
                gl.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        // egui 的动画（悬浮态、弹窗渐入）需要持续重绘
        if let (Some(gl), Some(ctx)) = (&self.gl, &self.ctx) {
            if ctx.has_requested_repaint() {
                gl.window.request_redraw();
            }
        }
    }
}

/// 中文字形：egui 自带字体只有拉丁字形，不塞中文字体会满屏豆腐块。egui 的 `FontData` 只认单个字体，/// 优先 TTF（ab_glyph 不解析 .ttc 字体集合），逐级回退到系统里存在的那个。
fn install_cjk_fonts(ctx: &egui::Context) {
    const CANDIDATES: &[(&str, &str)] = &[
        ("simhei", r"C:\Windows\Fonts\simhei.ttf"),
        ("deng", r"C:\Windows\Fonts\Deng.ttf"),
        ("simkai", r"C:\Windows\Fonts\simkai.ttf"),
    ];
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded = 0;
    for (name, path) in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else { continue };
        fonts.font_data.insert((*name).to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push((*name).to_owned());
        }
        loaded += 1;
    }
    if loaded == 0 {
        log::warn!("没找到任何中文字体，界面会显示豆腐块");
    }
    ctx.set_fonts(fonts);
}

/// 读当前帧缓冲存成 24 位 BMP（不引入图像库：BMP 头就 54 字节，够用且没有额外依赖）。
fn capture_framebuffer(gl: &egui_glow::glow::Context, w: u32, h: u32, path: &str) -> Result<(), String> {
    use egui_glow::glow::HasContext;
    let px = (w as usize) * (h as usize) * 4;
    let mut buf = vec![0u8; px];
    unsafe {
        gl.read_pixels(
            0,
            0,
            w as i32,
            h as i32,
            egui_glow::glow::RGBA,
            egui_glow::glow::UNSIGNED_BYTE,
            egui_glow::glow::PixelPackData::Slice(Some(&mut buf)),
        );
    }
    // BMP 每行按 4 字节对齐，且自下而上；GL 读出来本来就是自下而上，正好不用翻
    let row_stride = (w as usize * 3 + 3) & !3;
    let data_len = row_stride * h as usize;
    let file_len = 54 + data_len;
    let mut out = Vec::with_capacity(file_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_len as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in 0..h as usize {
        let mut row = Vec::with_capacity(row_stride);
        for x in 0..w as usize {
            let i = (y * w as usize + x) * 4;
            row.extend_from_slice(&[buf[i + 2], buf[i + 1], buf[i]]); // RGBA → BGR
        }
        row.resize(row_stride, 0);
        out.extend_from_slice(&row);
    }
    std::fs::write(path, out).map_err(|e| e.to_string())
}
