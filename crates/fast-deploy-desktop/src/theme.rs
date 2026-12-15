//! 视觉常量：Apple 语义色、字号阶梯、圆角与节奏。
//!
//! 取色对齐 macOS Sonoma 浅色外观：背景分两层（窗口底色 + 卡片），
//! 强调色 #007AFF，次级文字 #6E6E73，分隔线是 6% 黑而不是实心灰——
//! 实心灰在浅底上会显脏，半透明叠加能跟着底色走。

use tiny_skia::Color;

pub fn rgb(hex: u32) -> Color {
    Color::from_rgba8(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
        0xFF,
    )
}

/// 给任意 hex 颜色加 alpha（0-255）：语义色的半透明叠层用
pub fn alpha(hex: u32, a: u8) -> Color {
    Color::from_rgba8(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
        a,
    )
}

/// 半透明黑/白：Apple 用 alpha 叠层做分隔与悬浮，而不是换一个灰
pub fn alpha_black(a: u8) -> Color {
    Color::from_rgba8(0, 0, 0, a)
}

pub fn alpha_white(a: u8) -> Color {
    Color::from_rgba8(255, 255, 255, a)
}

// ── 底色 ────────────────────────────────────────────────────────────────
/// 窗口底色：比纯白低一档，让白卡片能浮起来
pub const BG_TOP: u32 = 0xFBFBFD;
pub const BG_BOTTOM: u32 = 0xF0F0F4;
pub const CARD: u32 = 0xFFFFFF;

// ── 文字 ────────────────────────────────────────────────────────────────
pub const TEXT: u32 = 0x1D1D1F;
pub const TEXT_SECONDARY: u32 = 0x6E6E73;
pub const TEXT_TERTIARY: u32 = 0x8E8E93;

// ── 强调 / 语义 ─────────────────────────────────────────────────────────
pub const ACCENT: u32 = 0x007AFF;
pub const GREEN: u32 = 0x1E8E3E;
pub const ORANGE: u32 = 0xB25E00;
pub const RED: u32 = 0xD70015;

// ── 控件 ────────────────────────────────────────────────────────────────
pub const TRACK: u32 = 0xE8E8ED;
pub const FIELD: u32 = 0xF2F2F7;
pub const CHIP: u32 = 0xEDEDF2;
pub const CHIP_ACTIVE: u32 = 0x007AFF;

// ── 尺寸 ────────────────────────────────────────────────────────────────
pub const RADIUS_CARD: f32 = 14.0;
pub const RADIUS_CONTROL: f32 = 9.0;
pub const RADIUS_CHIP: f32 = 7.0;
pub const RADIUS_ROW: f32 = 10.0;

// ── 字号阶梯（逻辑像素，渲染时乘 DPI）──────────────────────────────────
pub const F_TITLE: f32 = 15.0;
pub const F_BODY: f32 = 13.0;
pub const F_CAPTION: f32 = 11.5;

/// 布局节奏：8 的倍数为主，12/20 做呼吸
pub const PAD: f32 = 20.0;
pub const TOOLBAR_H: f32 = 52.0;
pub const STATUSBAR_H: f32 = 28.0;

// ── 弹簧令牌：(response 秒, 阻尼比) ─────────────────────────────────────
// 参数一律写成 Apple 的语义，别在控件里散魔数——散了就没人知道 0.32/0.86 是哪来的。
/// 指针悬停/按下：要"即时响应"，所以最短的 response + 临界阻尼（不过冲）
pub const SPRING_PRESS: (f32, f32) = (0.2, 1.0);
pub const SPRING_HOVER: (f32, f32) = (0.2, 1.0);
/// 分段控件滑块：介于 MOVE(0.4/1.0) 与 SHEET(0.3/0.8) 之间，保留轻微过冲的手感
pub const SPRING_SLIDE: (f32, f32) = (0.32, 0.86);
/// 抽屉 / 弹窗：WWDC 官方 sheet 参数（0.3s，阻尼 0.8）
pub const SPRING_SHEET: (f32, f32) = (0.3, 0.8);
/// 大范围移动 / 画中画：WWDC 官方参数（0.4s，临界阻尼）
pub const SPRING_MOVE: (f32, f32) = (0.4, 1.0);

/// 按下时控件收缩到 97%：Apple 的按钮按下反馈是"被压进去"，光变颜色不够
pub const PRESS_SCALE: f32 = 0.97;

// ── 动量与材质 ──────────────────────────────────────────────────────────
/// 苹果官方滚动减速率（每毫秒 0.998）
pub const DECELERATION: f32 = 0.998;
/// 弹窗入场位移：从下方 14px 上浮，配 0.8 阻尼的轻微回弹
pub const SHEET_RISE: f32 = 14.0;
/// 遮罩浓度（0-255）：压暗但保留底下的轮廓
pub const SCRIM_ALPHA: f32 = 72.0;
/// 毛玻璃材质叠加：模糊之后再盖一层半透明白，才像"材质"而不是"糊了"
pub const MATERIAL_ALPHA: u8 = 186;
/// 离场淡出时长（秒）：比入场短，走的是"取消"的语义
pub const SHEET_EXIT: f32 = 0.16;

/// 光学字距（逻辑像素）：字号越大越要收紧，越小越要放松。
/// 这是 SF 的做法——同一套字形在 11px 和 24px 上的视觉密度并不一样。
pub fn tracking(size: f32) -> f32 {
    if size >= 20.0 {
        -0.45
    } else if size >= 15.0 {
        -0.2
    } else if size >= 13.0 {
        0.0
    } else if size >= 11.5 {
        0.15
    } else {
        0.25
    }
}

pub fn level_color(level: crate::app::Level) -> Color {
    use crate::app::Level::*;
    rgb(match level {
        Info => TEXT,
        Ok => GREEN,
        Warn => ORANGE,
        Err => RED,
    })
}
