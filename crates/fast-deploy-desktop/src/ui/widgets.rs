//! 控件：按钮、分段控件、标签、搜索框、滚动区、旋转指示器。
//!
//! 全部是"画一次 + 返回一次结果"的立即模式，状态只存在 UiState 里。

use crate::app::App;
use crate::paint::{Canvas, Rect};
use crate::text::{Family, Weight};
use crate::theme as th;

use super::{id, interact, Input, Response, UiState};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtnKind {
    /// 主操作：实心强调色
    Primary,
    /// 次级：文字 + 悬停淡底
    Plain,
    /// 破坏性：红字
    Danger,
}

pub fn button(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    key: &str,
    r: Rect,
    label: &str,
    kind: BtnKind,
) -> Response {
    let wid = id(key);
    // 命中测试用原矩形：视觉缩了 3%，手指/鼠标不该跟着变小
    let resp = interact(st, wid, r, input);
    let hover = st.springs.get(wid, if resp.hovered { 1.0 } else { 0.0 }, th::SPRING_HOVER.0, th::SPRING_HOVER.1);
    // 按下即反馈：按下那一帧就开始缩，抬起回弹；和颜色变化同一个弹簧起点
    let sink = st.springs.get(
        wid ^ 0x5052_4553,
        if resp.pressed { 1.0 } else { 0.0 },
        th::SPRING_PRESS.0,
        th::SPRING_PRESS.1,
    );
    let r = r.scaled(1.0 - (1.0 - th::PRESS_SCALE) * sink);
    let pressed = resp.pressed;

    let (fg, weight) = match kind {
        BtnKind::Primary => {
            // 悬停/按下各压一档亮度：按下要比悬停更深，才像被按进去
            let base = if pressed {
                th::rgb(0x0062CB)
            } else if hover > 0.5 {
                th::rgb(0x0B84FF)
            } else {
                th::rgb(th::ACCENT)
            };
            c.rounded(r, th::RADIUS_CONTROL - 2.0, base);
            (th::rgb(0xFFFFFF), Weight::Semibold)
        }
        BtnKind::Plain => {
            let a = (26.0 * hover + 12.0 * sink) as u8;
            c.rounded(r, th::RADIUS_CONTROL - 2.0, th::alpha_black(a));
            (th::rgb(th::ACCENT), Weight::Regular)
        }
        BtnKind::Danger => {
            let a = (26.0 * hover + 12.0 * sink) as u8;
            c.rounded(r, th::RADIUS_CONTROL - 2.0, th::alpha_black(a));
            (th::rgb(th::RED), Weight::Regular)
        }
    };
    c.text_center(r, label, th::F_BODY, Family::Sans, weight, fg);
    resp
}

/// 表单输入框的只读描述：值由调用方从自己的状态里取，控件不持有数据
pub struct FieldSpec<'a> {
    pub text: &'a str,
    pub placeholder: &'a str,
    pub focused: bool,
    /// 当前认证方式用不到这一格时置灰，点了也不会拿到焦点
    pub enabled: bool,
    pub masked: bool,
    /// 输入法预编辑串，只在聚焦格显示
    pub preedit: &'a str,
}

/// 通用文本输入框（对话框用）：焦点环、光标、密码遮蔽、汉字预编辑下划线
pub fn text_input(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    key: &str,
    r: Rect,
    spec: FieldSpec,
) -> Response {
    let resp = interact(st, id(key), r, input);

    c.rounded(r, th::RADIUS_CONTROL, if spec.enabled { th::rgb(th::FIELD) } else { th::alpha_black(8) });
    if spec.focused && spec.enabled {
        c.stroke(
            Rect::new(r.x - 1.5, r.y - 1.5, r.w + 3.0, r.h + 3.0),
            th::RADIUS_CONTROL + 1.5,
            3.0,
            accent_alpha(0.18),
        );
        c.stroke(r, th::RADIUS_CONTROL, 1.0, accent_alpha(0.9));
    } else {
        c.border(r, th::RADIUS_CONTROL, th::alpha_black(12));
    }

    let size = th::F_BODY;
    let text_x = r.x + 9.0;
    let avail = (r.w - 18.0).max(8.0);
    let base = c.baseline_mid(r.cy(), size, Family::Sans);
    let shown: String = if spec.masked && !spec.text.is_empty() {
        // 密码不回显：长度按字符数给点，认证方式切换时看不出差异
        "•".repeat(spec.text.chars().count().min(24))
    } else {
        spec.text.to_string()
    };
    let combined = format!("{}{}", shown, if spec.focused { spec.preedit } else { "" });

    if combined.is_empty() {
        let col = th::rgb(th::TEXT_TERTIARY);
        c.text_left_mid(text_x, r, spec.placeholder, size, Family::Sans, Weight::Regular, col);
    } else {
        let fitted = tail_fit(c, &combined, size, avail);
        let col = if spec.enabled { th::rgb(th::TEXT) } else { th::rgb(th::TEXT_SECONDARY) };
        c.text(text_x, base, &fitted, size, Family::Sans, Weight::Regular, col);

        if spec.focused && !spec.preedit.is_empty() {
            let pw = c.measure(spec.preedit, size, Family::Sans, Weight::Regular).min(avail);
            let x0 = (text_x + c.measure(&fitted, size, Family::Sans, Weight::Regular) - pw).max(text_x);
            c.fill(Rect::new(x0, base + 2.0, pw, 1.0), accent_alpha(0.7));
        }
    }

    if spec.focused && spec.enabled {
        let caret_x = if combined.is_empty() {
            text_x
        } else {
            (text_x + c.measure(&combined, size, Family::Sans, Weight::Regular)).min(r.right() - 6.0)
        };
        if st.caret_phase % 1.06 < 0.58 {
            c.rounded(Rect::new(caret_x, r.cy() - 8.0, 1.6, 16.0), 0.8, th::rgb(th::ACCENT));
        }
    }
    resp
}

/// 分段控件（Apple 的 Segmented Control）：滑块带轻微过冲，文字不动
pub fn segmented(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    key: &str,
    r: Rect,
    items: &[&str],
    selected: usize,
) -> Option<usize> {
    let seg_w = r.w / items.len().max(1) as f32;
    c.rounded(r, th::RADIUS_CONTROL, th::rgb(th::TRACK));

    let pos = st.springs.get(id(key), selected as f32, th::SPRING_SLIDE.0, th::SPRING_SLIDE.1);
    let thumb = Rect::new(r.x + 2.0 + pos * seg_w, r.y + 2.0, seg_w - 4.0, r.h - 4.0);
    c.halo(thumb, th::RADIUS_CONTROL - 2.0, 1.0, th::alpha_black(24));
    c.rounded(thumb, th::RADIUS_CONTROL - 2.0, th::rgb(th::CARD));
    c.border(thumb, th::RADIUS_CONTROL - 2.0, th::alpha_black(18));

    let mut hit = None;
    for (i, label) in items.iter().enumerate() {
        let cell = Rect::new(r.x + i as f32 * seg_w, r.y, seg_w, r.h);
        let resp = interact(st, id(&format!("{key}/{i}")), cell, input);
        if resp.clicked {
            hit = Some(i);
        }
        let active = (pos - i as f32).abs() < 0.5;
        let color = if active { th::rgb(th::TEXT) } else { th::rgb(th::TEXT_SECONDARY) };
        let weight = if active { Weight::Semibold } else { Weight::Regular };
        c.text_center(cell, label, th::F_BODY, Family::Sans, weight, color);
    }
    hit
}

/// 标签胶囊：选中时实心强调色
pub fn chip(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    key: &str,
    r: Rect,
    label: &str,
    active: bool,
) -> Response {
    let wid = id(key);
    let resp = interact(st, wid, r, input);
    let hover = st.springs.get(wid, if resp.hovered { 1.0 } else { 0.0 }, th::SPRING_HOVER.0, th::SPRING_HOVER.1);
    let sink = st.springs.get(
        wid ^ 0x4348_4950,
        if resp.pressed { 1.0 } else { 0.0 },
        th::SPRING_PRESS.0,
        th::SPRING_PRESS.1,
    );
    let r = r.scaled(1.0 - (1.0 - th::PRESS_SCALE) * sink * 0.8);
    if active {
        c.rounded(r, th::RADIUS_CHIP, th::rgb(th::CHIP_ACTIVE));
        c.text_center(r, label, th::F_CAPTION, Family::Sans, Weight::Semibold, th::rgb(0xFFFFFF));
    } else {
        let bg = th::rgb(th::CHIP);
        c.rounded(r, th::RADIUS_CHIP, bg);
        if hover > 0.01 {
            c.rounded(r, th::RADIUS_CHIP, th::alpha_black((6.0 * hover) as u8));
        }
        c.text_center(r, label, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_SECONDARY));
    }
    resp
}

/// 搜索框：自绘光标、支持输入法预编辑串、内容超宽时贴尾显示
pub fn search_field(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    app: &mut App,
    key: &str,
    r: Rect,
    placeholder: &str,
) -> bool {
    let hovered = !input.mouse_outside && r.contains(input.mouse);
    if hovered && input.pressed {
        app.search_focus = true;
        st.consumed_press = true;
    }
    let focused = app.search_focus;

    c.rounded(r, th::RADIUS_CONTROL, th::rgb(th::FIELD));
    if focused {
        // 焦点环：外圈 3px 强调色淡淡一层，内圈 1px 实色，和 macOS 输入框一致
        c.stroke(
            Rect::new(r.x - 1.5, r.y - 1.5, r.w + 3.0, r.h + 3.0),
            th::RADIUS_CONTROL + 1.5,
            3.0,
            accent_alpha(0.18),
        );
        c.stroke(r, th::RADIUS_CONTROL, 1.0, accent_alpha(0.9));
    } else {
        c.border(r, th::RADIUS_CONTROL, th::alpha_black(12));
    }

    // 放大镜
    let icon = (r.x + 15.0, r.cy() - 1.0);
    c.ring(icon, 5.0, 1.4, if focused { th::rgb(th::ACCENT) } else { th::rgb(th::TEXT_TERTIARY) });
    c.line(
        (icon.0 + 3.6, icon.1 + 3.6),
        (icon.0 + 7.0, icon.1 + 7.0),
        1.4,
        if focused { th::rgb(th::ACCENT) } else { th::rgb(th::TEXT_TERTIARY) },
    );

    let clear_w = if app.query.is_empty() { 0.0 } else { 22.0 };
    let text_x = r.x + 28.0;
    let avail = (r.right() - 12.0 - clear_w - text_x).max(10.0);
    let size = th::F_BODY;

    let preedit = app.preedit.clone().map(|(t, _)| t).unwrap_or_default();
    let full = format!("{}{}", app.query, preedit);
    let shown = if full.is_empty() {
        String::new()
    } else {
        tail_fit(c, &full, size, avail)
    };

    let base = c.baseline_mid(r.cy(), size, Family::Sans);
    if shown.is_empty() && !app.query.is_empty() {
        // 理论上不会发生，留个兜底
    } else if shown.is_empty() {
        c.text_left_mid(text_x, r, placeholder, size, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));
    } else {
        c.text(text_x, base, &shown, size, Family::Sans, Weight::Regular, th::rgb(th::TEXT));
    }

    // 预编辑串下划线
    if !preedit.is_empty() {
        let pre_w = c.measure(&preedit, size, Family::Sans, Weight::Regular);
        let x0 = text_x + c.measure(&shown, size, Family::Sans, Weight::Regular) - pre_w;
        let w = pre_w.min(avail);
        c.fill(Rect::new(x0.max(text_x), base + 2.0, w, 1.0), accent_alpha(0.7));
    }

    if focused {
        let caret_x = if shown.is_empty() {
            text_x
        } else {
            text_x + c.measure(&shown, size, Family::Sans, Weight::Regular)
        };
        let visible = st.caret_phase % 1.06 < 0.58;
        if visible {
            c.rounded(Rect::new(caret_x.min(r.right() - 6.0), r.cy() - 8.0, 1.6, 16.0), 0.8, th::rgb(th::ACCENT));
        }
    }

    // 清空按钮
    if !app.query.is_empty() {
        let cr = Rect::new(r.right() - 24.0, r.cy() - 9.0, 18.0, 18.0);
        let resp = interact(st, id(&format!("{key}/clear")), cr, input);
        let hov = st.springs.get(id(&format!("{key}/clear")), if resp.hovered { 1.0 } else { 0.0 }, th::SPRING_HOVER.0, th::SPRING_HOVER.1);
        if hov > 0.02 {
            c.circle((cr.cx(), cr.cy()), 8.0, th::alpha_black((26.0 * hov) as u8));
        }
        let col = th::rgb(if hov > 0.5 { th::TEXT } else { th::TEXT_TERTIARY });
        let d = 3.0;
        c.line((cr.cx() - d, cr.cy() - d), (cr.cx() + d, cr.cy() + d), 1.3, col);
        c.line((cr.cx() + d, cr.cy() - d), (cr.cx() - d, cr.cy() + d), 1.3, col);
        if resp.clicked {
            app.query.clear();
            st.consumed_press = true;
        }
    }

    focused
}

fn accent_alpha(a: f32) -> tiny_skia::Color {
    let c = th::rgb(th::ACCENT);
    tiny_skia::Color::from_rgba8(
        (c.red() * 255.0) as u8,
        (c.green() * 255.0) as u8,
        (c.blue() * 255.0) as u8,
        (a.clamp(0.0, 1.0) * 255.0) as u8,
    )
}

/// 超宽时从尾部截：输入过程中看到的是光标附近，而不是开头
fn tail_fit(c: &Canvas, text: &str, size: f32, avail: f32) -> String {
    if c.measure(text, size, Family::Sans, Weight::Regular) <= avail {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut w = 0.0;
    let mut start = chars.len();
    while start > 0 {
        let cw = c.measure(&chars[start - 1].to_string(), size, Family::Sans, Weight::Regular);
        if w + cw > avail {
            break;
        }
        w += cw;
        start -= 1;
    }
    chars[start..].iter().collect()
}

/// 旋转指示器：八个点，亮度绕圈递减
pub fn spinner(c: &mut Canvas, st: &UiState, center: (f32, f32), radius: f32, color: tiny_skia::Color) {
    let t = st.time * 2.2;
    for i in 0..8 {
        let a = i as f32 / 8.0 * std::f32::consts::TAU + t;
        let k = 0.12 + 0.88 * (i as f32 / 8.0);
        let col = tiny_skia::Color::from_rgba(
            color.red(),
            color.green(),
            color.blue(),
            color.alpha() * k,
        )
        .unwrap_or(color);
        c.circle((center.0 + a.cos() * radius, center.1 + a.sin() * radius), radius * 0.26, col);
    }
}

/// 苹果官方动量投射：给定松手速度（px/s），预测惯性滑行的距离。
/// 减速率 0.998/ms ⇒ 时间常数 499.5ms，与该公式自洽（v·τ = v·0.499）。
pub fn project(velocity: f32) -> f32 {
    (velocity / 1000.0) * th::DECELERATION / (1.0 - th::DECELERATION)
}

/// 滚动区：动量 + 出界橡皮筋 + 自绘滚动条（可拖）
pub struct Scroll {
    pub offset: f32,
    pub vel: f32,
    pub max: f32,
    stick: bool,
    drag: Option<(f32, f32)>,
}

impl Default for Scroll {
    fn default() -> Self {
        Self { offset: 0.0, vel: 0.0, max: 0.0, stick: false, drag: None }
    }
}

impl Scroll {
    pub fn moving(&self) -> bool {
        self.vel.abs() > 0.4 || self.offset < -0.4 || self.offset > self.max + 0.4
    }

    fn step(&mut self, dt: f32) {
        if self.max <= 0.0 {
            self.offset = 0.0;
            self.vel = 0.0;
            return;
        }
        let out_of_bounds = self.offset < 0.0 || self.offset > self.max;
        if out_of_bounds {
            // 出界：临界阻尼弹簧拉回边界。用"惯性积分 + 额外阻尼"会在回弹时冲过界，
            // 停在界内某个不该停的位置，所以这里整段换成弹簧方程。
            let target = if self.offset < 0.0 { 0.0 } else { self.max };
            let k: f32 = 260.0;
            let c: f32 = 2.0 * k.sqrt();
            let a = -k * (self.offset - target) - c * self.vel;
            self.vel += a * dt;
            self.offset += self.vel * dt;
            if (self.offset - target).abs() < 0.4 && self.vel.abs() < 8.0 {
                self.offset = target;
                self.vel = 0.0;
            }
        } else {
            // 先用苹果的投射公式算终点：要是这一甩会飞出边界，
            // 把速度收到"刚好停在边界"——猛甩撞出去几百像素再弹回来，手感非常"机器"。
            let projected = self.offset + project(self.vel);
            if projected < 0.0 || projected > self.max {
                let bound = if projected < 0.0 { 0.0 } else { self.max };
                let d = (bound - self.offset).abs();
                let cap = 1000.0 * d * (1.0 - th::DECELERATION) / th::DECELERATION;
                if self.vel.abs() > cap {
                    self.vel = self.vel.signum() * cap;
                }
            }
            self.offset += self.vel * dt;
            // 499.5ms 时间常数：与 0.998/ms 的官方减速率一致（原来写 325ms 是估的，投射距离会对不上）
            self.vel *= (-dt / 0.4995).exp();
            if self.vel.abs() < 0.6 {
                self.vel = 0.0;
            }
        }
        // 硬上限只防病态输入：拉到极限时把速度也清零，否则下一帧还会继续往外拽
        let hard = self.offset.clamp(-56.0, self.max + 56.0);
        if (hard - self.offset).abs() > 0.01 {
            self.offset = hard;
            self.vel = 0.0;
        }
    }
}

pub fn scroll_area(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    key: &str,
    viewport: Rect,
    content_h: f32,
    stick_to_bottom: bool,
    body: impl FnOnce(&mut Canvas, &mut UiState, f32),
) {
    let sid = id(key);
    let (offset, max, thumb, vis, hovered) = {
        let s = st.scrolls.entry(sid).or_default();
        let old_max = s.max;
        s.max = (content_h - viewport.h).max(0.0);
        s.stick = stick_to_bottom;

        if stick_to_bottom && s.offset >= old_max - 2.0 {
            // 内容变长且原本就在底部：继续贴底（日志面板的默认行为）
            s.offset = s.max;
            s.vel = 0.0;
        }

        let hovered = !input.mouse_outside && viewport.contains(input.mouse);

        // 滚动条几何（先算，命中测试要用）
        let track_w = 6.0;
        let track_x = viewport.right() - track_w - 4.0;
        let thumb_h = if s.max > 0.0 {
            (viewport.h * viewport.h / content_h).clamp(28.0, viewport.h)
        } else {
            0.0
        };
        let ratio = if s.max > 0.0 { s.max / (viewport.h - thumb_h).max(1.0) } else { 0.0 };

        // 拖拽滚动条
        if hovered && input.pressed && s.max > 0.0 {
            let ty = if s.max > 0.0 {
                viewport.y + (-s.offset).clamp(0.0, s.max) / s.max * (viewport.h - thumb_h)
            } else {
                viewport.y
            };
            let candle = Rect::new(track_x - 4.0, ty, track_w + 8.0, thumb_h);
            if candle.contains(input.mouse) {
                s.drag = Some((input.mouse.1, s.offset));
                st.consumed_press = true;
            }
        }
        if let Some((y0, o0)) = s.drag {
            if input.mouse_down {
                let delta = input.mouse.1 - y0;
                s.offset = (o0 - delta * ratio.max(0.0001)).clamp(-56.0, s.max + 56.0);
                s.vel = 0.0;
            } else {
                s.drag = None;
            }
        }

        // 滚轮 / 触摸板
        let (_, dy) = input.scroll;
        if hovered && dy.abs() > 0.01 {
            if input.scroll_lines {
                s.offset = (s.offset - dy).clamp(-56.0, s.max + 56.0);
                s.vel = 0.0;
            } else {
                s.vel -= dy * 90.0;
            }
        }

        s.step(st.dt);

        let thumb_y = if s.max > 0.0 {
            viewport.y + (-s.offset).clamp(0.0, s.max) / s.max * (viewport.h - thumb_h)
        } else {
            viewport.y
        };
        let thumb = Rect::new(track_x, thumb_y, track_w, thumb_h);
        let active = s.moving() || hovered || s.drag.is_some();
        let vis = st
            .springs
            .get(sid ^ 0x5bd1_e995, if active { 1.0 } else { 0.0 }, th::SPRING_HOVER.0, th::SPRING_HOVER.1);
        (s.offset, s.max, thumb, vis, hovered)
    };

    c.push_clip(viewport);
    body(c, st, offset);
    c.pop_clip();

    // 滚动条：静止时淡出，滚动或悬停时浮现
    if max > 0.0 && thumb.h > 0.0 && vis > 0.02 {
        let a = (255.0 * 0.28 * vis) as u8;
        c.rounded(thumb, 3.0, th::alpha_black(a));
    }
    let _ = hovered;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll_with(max: f32, offset: f32) -> Scroll {
        Scroll { offset, vel: 0.0, max, stick: false, drag: None }
    }

    #[test]
    fn content_shorter_than_viewport_pins_to_top() {
        let mut s = scroll_with(0.0, 40.0);
        s.step(1.0 / 60.0);
        assert_eq!(s.offset, 0.0);
    }

    #[test]
    fn momentum_decays_and_stops_inside_bounds() {
        let mut s = scroll_with(1000.0, 0.0);
        s.vel = 900.0;
        for _ in 0..600 {
            s.step(1.0 / 60.0);
        }
        assert!(!s.moving(), "十秒后应完全静止");
        assert!(s.offset >= -0.5 && s.offset <= 1000.5, "停在界内，实际 {}", s.offset);
    }

    #[test]
    fn overscroll_springs_back_to_bounds() {
        let mut s = scroll_with(200.0, 240.0); // 冲出下界 40px
        for _ in 0..400 {
            s.step(1.0 / 60.0);
        }
        assert!((s.offset - 200.0).abs() < 1.0, "应回弹到 200，实际 {}", s.offset);
    }

    #[test]
    fn overscroll_is_clamped_hard() {
        let mut s = scroll_with(100.0, 0.0);
        s.offset = -500.0;
        s.step(1.0 / 60.0);
        assert!(s.offset >= -56.0, "上界不应无限拉，实际 {}", s.offset);
    }

    #[test]
    fn projection_matches_apple_deceleration_curve() {
        // 官方减速率 0.998/ms：1000px/s 松手约滑 499px
        assert!((project(1000.0) - 499.0).abs() < 1.0, "project(1000)={}", project(1000.0));
        assert_eq!(project(0.0), 0.0);
    }

    #[test]
    fn fling_is_capped_at_boundary_instead_of_slamming() {
        // 猛甩：不做投射钳制的话会撞出上百像素再弹回来
        let mut s = scroll_with(300.0, 0.0);
        s.vel = 20_000.0;
        let mut peak = 0.0f32;
        for _ in 0..600 {
            s.step(1.0 / 60.0);
            peak = peak.max(s.offset);
        }
        assert!((s.offset - 300.0).abs() < 1.0, "应停在边界 300，实际 {}", s.offset);
        assert!(peak < 320.0, "不应甩出边界太远，峰值 {peak}");
    }

    #[test]
    fn momentum_distance_matches_projection_formula() {
        // 减速积分与投射公式必须自洽：600px/s 的滑行距离 ≈ project(600)
        let mut s = scroll_with(5000.0, 0.0);
        s.vel = 600.0;
        for _ in 0..600 {
            s.step(1.0 / 60.0);
        }
        let travelled = s.offset;
        let predicted = project(600.0);
        assert!(
            (travelled - predicted).abs() < 12.0,
            "实际滑行 {travelled} 应接近投射预测 {predicted}"
        );
    }
}

