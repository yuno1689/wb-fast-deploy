//! 光栅层：tiny-skia 画形状，fontdue 出字形，最后整帧交给 softbuffer。
//!
//! 坐标系：对外一律逻辑像素（DPI 无关），内部用 `Transform::from_scale` 一次性换算，
//! 字形按 `size * scale` 光栅——所以 200% 缩放下字是清晰的，不是放大糊的。
//!
//! 深度用"材质分层"而不是投影：白卡片 + 6% 发丝描边 + 极淡的外沿晕，
//! 这是 macOS 窗口内部的真实做法（窗口外才有大投影）。这样做还有个好处：
//! 每帧零额外开销，滚动时不会因为高斯模糊把帧时间顶上去。

use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, Point, Rect as SkRect,
    Shader, SpreadMode, Transform,
};

use crate::text::{Family, Fonts, Weight};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w * 0.5
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h * 0.5
    }
    pub fn inset(&self, d: f32) -> Self {
        Self::new(self.x + d, self.y + d, (self.w - d * 2.0).max(0.0), (self.h - d * 2.0).max(0.0))
    }
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        if r <= x || b <= y {
            return None;
        }
        Some(Rect::new(x, y, r - x, b - y))
    }
    pub fn contains(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.0 < self.right() && p.1 >= self.y && p.1 < self.bottom()
    }
    /// 以中心为原点缩放：按下反馈只缩控件本身，命中测试仍用原矩形
    pub fn scaled(&self, factor: f32) -> Rect {
        let (w, h) = (self.w * factor, self.h * factor);
        Rect::new(self.cx() - w * 0.5, self.cy() - h * 0.5, w, h)
    }
    /// 整体下移/上移：弹窗入场不做缩放（字会跟着糊），只做位移
    pub fn shifted(&self, dy: f32) -> Rect {
        Rect::new(self.x, self.y + dy, self.w, self.h)
    }
}

/// 圆角矩形路径：四角三次贝塞尔，kappa 取 0.5523（圆的最优近似）
fn round_rect_path(r: Rect, radius: f32) -> Option<tiny_skia::Path> {
    let rr = radius.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
    let mut pb = PathBuilder::new();
    if rr <= 0.01 {
        pb.push_rect(SkRect::from_xywh(r.x, r.y, r.w, r.h)?);
        return pb.finish();
    }
    let k = rr * 0.552_284_8;
    let (l, t, rt, b) = (r.x, r.y, r.right(), r.bottom());
    pb.move_to(l + rr, t);
    pb.line_to(rt - rr, t);
    pb.cubic_to(rt - rr + k, t, rt, t + rr - k, rt, t + rr);
    pb.line_to(rt, b - rr);
    pb.cubic_to(rt, b - rr + k, rt - rr + k, b, rt - rr, b);
    pb.line_to(l + rr, b);
    pb.cubic_to(l + rr - k, b, l, b - rr + k, l, b - rr);
    pb.line_to(l, t + rr);
    pb.cubic_to(l, t + rr - k, l + rr - k, t, l + rr, t);
    pb.close();
    pb.finish()
}

/// 一帧的快照：弹窗离场动画用（内容已经不在状态里，只能留像素）
pub struct Snapshot {
    pixmap: Pixmap,
    x: i32,
    y: i32,
}

/// 水平方向盒式模糊（原地）
fn box_blur_h(buf: &mut [[f32; 3]], sw: usize, sh: usize, r: usize) {
    let mut row = vec![[0f32; 3]; sw];
    for y in 0..sh {
        for i in 0..sw {
            let lo = i.saturating_sub(r);
            let hi = (i + r).min(sw - 1);
            let mut acc = [0f32; 3];
            for x in lo..=hi {
                let p = buf[y * sw + x];
                acc[0] += p[0];
                acc[1] += p[1];
                acc[2] += p[2];
            }
            let n = (hi - lo + 1) as f32;
            row[i] = [acc[0] / n, acc[1] / n, acc[2] / n];
        }
        buf[y * sw..(y + 1) * sw].copy_from_slice(&row);
    }
}

/// 垂直方向盒式模糊（原地）
fn box_blur_v(buf: &mut [[f32; 3]], sw: usize, sh: usize, r: usize) {
    let mut col = vec![[0f32; 3]; sh];
    for x in 0..sw {
        for i in 0..sh {
            let lo = i.saturating_sub(r);
            let hi = (i + r).min(sh - 1);
            let mut acc = [0f32; 3];
            for y in lo..=hi {
                let p = buf[y * sw + x];
                acc[0] += p[0];
                acc[1] += p[1];
                acc[2] += p[2];
            }
            let n = (hi - lo + 1) as f32;
            col[i] = [acc[0] / n, acc[1] / n, acc[2] / n];
        }
        for i in 0..sh {
            buf[i * sw + x] = col[i];
        }
    }
}


pub struct Canvas {
    pixmap: Pixmap,
    fonts: std::rc::Rc<Fonts>,
    scale: f32,
    clips: Vec<Rect>,
    /// 全局不透明度：弹窗入场/离场时整层一起淡，比给每个颜色单独乘 alpha 省事且不会漏
    alpha: f32,
    /// 高对比度：描边加重、次级文字压深（跟随系统"提高对比度"）
    contrast: bool,
}

impl Canvas {
    pub fn new(w: u32, h: u32, scale: f32, fonts: std::rc::Rc<Fonts>) -> Self {
        let pixmap = Pixmap::new(w.max(1), h.max(1)).expect("画布创建失败");
        Self { pixmap, fonts, scale: scale.max(0.1), clips: Vec::new(), alpha: 1.0, contrast: false }
    }

    /// 设置整层不透明度（弹窗动效）；1.0 表示恢复
    pub fn set_alpha(&mut self, a: f32) {
        self.alpha = a.clamp(0.0, 1.0);
    }

    pub fn set_contrast(&mut self, on: bool) {
        self.contrast = on;
    }

    /// 统一出口：所有颜色都过这里，全局 alpha 只在这一处生效
    fn tint(&self, c: Color) -> Color {
        if self.alpha >= 0.999 {
            return c;
        }
        Color::from_rgba(c.red(), c.green(), c.blue(), c.alpha() * self.alpha).unwrap_or(c)
    }

    /// 描边色：高对比度下加深加浓，否则浅底上看不出边界
    fn edge(&self, c: Color) -> Color {
        let c = self.tint(c);
        if !self.contrast {
            return c;
        }
        Color::from_rgba(c.red(), c.green(), c.blue(), (c.alpha() * 2.4).min(1.0)).unwrap_or(c)
    }

    /// 文字色：高对比度下把"中间灰"压到可读区间（近灰才算，彩色语义色不动）
    fn ink(&self, c: Color) -> Color {
        let c = self.tint(c);
        if !self.contrast {
            return c;
        }
        let (r, g, b) = (c.red(), c.green(), c.blue());
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        // 只处理近灰且处在"糊在浅底上"的中间调；纯黑、纯白、品牌色保持原样
        if max - min > 0.06 || !(0.28..0.80).contains(&luma) {
            return c;
        }
        let k = 0.35;
        Color::from_rgba(r * k, g * k, b * k, c.alpha()).unwrap_or(c)
    }


    pub fn fonts(&self) -> &Fonts {
        &self.fonts
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// 逻辑尺寸
    pub fn size(&self) -> (f32, f32) {
        (self.pixmap.width() as f32 / self.scale, self.pixmap.height() as f32 / self.scale)
    }

    fn tf(&self) -> Transform {
        Transform::from_scale(self.scale, self.scale)
    }

    fn clip(&self) -> Option<Rect> {
        self.clips.iter().copied().reduce(|a, b| a.intersect(&b).unwrap_or(Rect::default()))
    }

    pub fn push_clip(&mut self, r: Rect) {
        self.clips.push(r);
    }

    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    /// 底色：自上而下的极淡渐变，比纯白多点层次
    pub fn background(&mut self, top: Color, bottom: Color) {
        let (w, h) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        let shader = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(0.0, h),
            vec![
                GradientStop::new(0.0, top),
                GradientStop::new(1.0, bottom),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        );
        let mut paint = Paint::default();
        paint.shader = shader.unwrap_or_else(|| Shader::SolidColor(top));
        paint.anti_alias = false;
        if let Some(r) = SkRect::from_xywh(0.0, 0.0, w, h) {
            self.pixmap.fill_rect(r, &paint, Transform::identity(), None);
        }
    }

    pub fn fill(&mut self, r: Rect, color: Color) {
        self.rounded(r, 0.0, color);
    }

    /// 圆角填充；被裁剪时把几何先裁掉，省掉整张 mask 的合成开销
    pub fn rounded(&mut self, r: Rect, radius: f32, color: Color) {
        if r.w <= 0.0 || r.h <= 0.0 || color.alpha() <= 0.0 {
            return;
        }
        let Some(r) = self.clip().map_or(Some(r), |c| r.intersect(&c)) else {
            return;
        };
        let Some(path) = round_rect_path(r, radius) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(self.tint(color));
        paint.anti_alias = true;
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, self.tf(), None);
    }

    /// 外沿晕：三层递减 alpha 的圆角矩形，模拟 1~2px 的柔和落影
    pub fn halo(&mut self, r: Rect, radius: f32, dy: f32, color: Color) {
        for i in 0..3 {
            let grow = i as f32 * 1.0;
            let a = color.alpha() * (0.5 - i as f32 * 0.14).max(0.08);
            let c = Color::from_rgba(color.red(), color.green(), color.blue(), a).unwrap_or(color);
            self.rounded(
                Rect::new(r.x - grow, r.y - grow + dy, r.w + grow * 2.0, r.h + grow * 2.0),
                radius + grow,
                c,
            );
        }
    }

    /// 发丝描边：按物理像素对齐，避免 125% 缩放下糊成两像素灰
    pub fn border(&mut self, r: Rect, radius: f32, color: Color) {
        // 高对比度下 1px 发丝线在浅底上几乎消失，加粗到 1.6px 并加深
        let w = if self.contrast { 2.0 / self.scale } else { 1.0 / self.scale };
        self.stroke(r, radius, w, color);
    }

    pub fn stroke(&mut self, r: Rect, radius: f32, width: f32, color: Color) {
        let Some(r) = self.clip().map_or(Some(r), |c| r.intersect(&c)) else {
            return;
        };
        let inset = width * 0.5;
        let inner = r.inset(inset);
        let Some(path) = round_rect_path(inner, radius - inset) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(self.edge(color));
        paint.anti_alias = true;
        let mut stroke = tiny_skia::Stroke::default();
        stroke.width = width;
        self.pixmap
            .stroke_path(&path, &paint, &stroke, self.tf(), None);
    }

    /// 发丝线（水平分隔）
    pub fn hairline(&mut self, r: Rect, color: Color) {
        let h = 1.0 / self.scale;
        self.fill(Rect::new(r.x, r.y, r.w, h), color);
    }

    /// 圆环（放大镜、旋转指示器都用它）
    pub fn ring(&mut self, center: (f32, f32), radius: f32, width: f32, color: Color) {
        let Some(path) = PathBuilder::from_circle(center.0, center.1, radius) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(self.ink(color));
        paint.anti_alias = true;
        let mut stroke = tiny_skia::Stroke::default();
        stroke.width = width;
        self.pixmap.stroke_path(&path, &paint, &stroke, self.tf(), None);
    }

    pub fn circle(&mut self, center: (f32, f32), radius: f32, color: Color) {
        let Some(path) = PathBuilder::from_circle(center.0, center.1, radius) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(self.tint(color));
        paint.anti_alias = true;
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, self.tf(), None);
    }

    pub fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
        let mut pb = PathBuilder::new();
        pb.move_to(from.0, from.1);
        pb.line_to(to.0, to.1);
        let Some(path) = pb.finish() else { return };
        let mut paint = Paint::default();
        paint.set_color(self.ink(color));
        paint.anti_alias = true;
        let mut stroke = tiny_skia::Stroke::default();
        stroke.width = width;
        stroke.line_cap = tiny_skia::LineCap::Round;
        self.pixmap.stroke_path(&path, &paint, &stroke, self.tf(), None);
    }

    pub fn text(
        &mut self,
        x: f32,
        baseline: f32,
        s: &str,
        size: f32,
        family: Family,
        weight: Weight,
        color: Color,
    ) {
        if s.is_empty() || color.alpha() <= 0.0 {
            return;
        }
        let color = self.ink(color);
        let px = size * self.scale;
        // 光学字距：按字号给每个字加一点（或减一点）推进量，measure 用的是同一份规则
        let track = crate::theme::tracking(size) * self.scale;
        let clip = self.clip().map(|c| (c.x * self.scale, c.y * self.scale, c.right() * self.scale, c.bottom() * self.scale));
        let mut pen = x * self.scale;
        let base = baseline * self.scale;
        let mut prev: Option<char> = None;
        let (pw, ph) = (self.pixmap.width() as i64, self.pixmap.height() as i64);

        for c in s.chars() {
            let c = if c == '\t' { ' ' } else { c };
            if let Some(p) = prev {
                pen += self.fonts.kern_pub(p, c, px, family, weight);
            }
            let g = self.fonts.glyph(c, px, family, weight);
            if c != ' ' && g.w > 0 && g.h > 0 {
                let gx = pen + g.xmin as f32;
                let gy = base - (g.ymin + g.h as i32) as f32;
                self.blend_glyph(&g.alpha, g.w, g.h, gx, gy, color, clip, (pw, ph));
            }
            pen += g.advance + track;
            prev = Some(c);
        }
    }

    pub fn measure(&self, s: &str, size: f32, family: Family, weight: Weight) -> f32 {
        let px = size * self.scale;
        let raw = self.fonts.measure(s, px, family, weight);
        // 与 text() 的逐字推进保持一致：n 个字之间多出 (n-1) 份字距
        let n = s.chars().count().saturating_sub(1) as f32;
        (raw + crate::theme::tracking(size) * self.scale * n) / self.scale
    }

    /// 垂直居中 + 左对齐
    pub fn text_left_mid(
        &mut self,
        x: f32,
        r: Rect,
        s: &str,
        size: f32,
        family: Family,
        weight: Weight,
        color: Color,
    ) {
        let base = self.baseline_mid(r.cy(), size, family);
        self.text(x, base, s, size, family, weight, color);
    }

    /// 垂直居中 + 水平居中
    pub fn text_center(
        &mut self,
        r: Rect,
        s: &str,
        size: f32,
        family: Family,
        weight: Weight,
        color: Color,
    ) {
        let w = self.measure(s, size, family, weight);
        let x = r.cx() - w * 0.5;
        let base = self.baseline_mid(r.cy(), size, family);
        self.text(x, base, s, size, family, weight, color);
    }

    pub fn baseline_mid(&self, cy: f32, size: f32, family: Family) -> f32 {
        let (asc, desc) = self.fonts.vertical_metrics(size * self.scale, family);
        cy + (asc + desc) * 0.5 / self.scale
    }

    /// 单字宽度：软换行要逐字判断，整串 measure 帮不上忙
    pub fn ch_w(&self, ch: char, size: f32, family: Family, weight: Weight) -> f32 {
        if ch == '\t' {
            return self.ch_w(' ', size, family, weight) * 4.0;
        }
        self.fonts.glyph(ch, size * self.scale, family, weight).advance / self.scale
    }

    #[allow(clippy::too_many_arguments)]
    fn blend_glyph(
        &mut self,
        alpha: &[u8],
        gw: usize,
        gh: usize,
        x: f32,
        y: f32,
        color: Color,
        clip: Option<(f32, f32, f32, f32)>,
        bounds: (i64, i64),
    ) {
        let x0 = x.floor();
        let y0 = y.floor();
        // 亚像素定位：把每个源像素按小数部分摊到 4 个目标像素上。
        // 只往一个像素上贴会丢掉 (小数部分) 的覆盖率，11px 的细笔画（比如连字符）会整根消失。
        let fx = x - x0;
        let fy = y - y0;
        let (ix, iy) = (x0 as i64, y0 as i64);

        let (cx0, cy0, cx1, cy1) = clip.unwrap_or((0.0, 0.0, bounds.0 as f32, bounds.1 as f32));
        let data = self.pixmap.data_mut();
        let cr = (color.red() * 255.0) as f32;
        let cg = (color.green() * 255.0) as f32;
        let cb = (color.blue() * 255.0) as f32;
        let ca = color.alpha();

        for row in 0..gh {
            for col in 0..gw {
                let a = alpha[row * gw + col];
                if a == 0 {
                    continue;
                }
                let cov = a as f32 / 255.0;
                for (dy_off, wy) in [(0i64, 1.0 - fy), (1i64, fy)] {
                    if wy <= 0.0 {
                        continue;
                    }
                    for (dx_off, wx) in [(0i64, 1.0 - fx), (1i64, fx)] {
                        if wx <= 0.0 {
                            continue;
                        }
                        let dx = ix + col as i64 + dx_off;
                        let dy = iy + row as i64 + dy_off;
                        if dx < 0 || dy < 0 || dx >= bounds.0 || dy >= bounds.1 {
                            continue;
                        }
                        if (dx as f32) < cx0 - 1.0 || (dx as f32) > cx1 || (dy as f32) < cy0 - 1.0 || (dy as f32) > cy1 {
                            continue;
                        }
                        let f = cov * wx * wy * ca;
                        if f <= 0.004 {
                            continue;
                        }
                        let i = ((dy as usize) * bounds.0 as usize + dx as usize) * 4;
                        // 目标已不透明（背景先铺满），所以只在 RGB 上做 source-over
                        let inv = 1.0 - f;
                        data[i] = (cr * f + data[i] as f32 * inv) as u8;
                        data[i + 1] = (cg * f + data[i + 1] as f32 * inv) as u8;
                        data[i + 2] = (cb * f + data[i + 2] as f32 * inv) as u8;
                        data[i + 3] = 255;
                    }
                }
            }
        }
    }

    /// 毛玻璃底：区域内的背影降采样 → 盒式模糊 → 双线性放大回去。
    ///
    /// 只在弹窗打开时调用：滚动路径上一帧都不做，所以不会拖慢列表。
    /// 用降采样而不是全分辨率高斯——16×16 块均值本身就是一次强低通，
    /// 后面再补两遍 5 抽头盒式滤波，肉眼等于高斯，代价只有 1/256。
    pub fn backdrop_blur(&mut self, r: Rect, factor: usize, passes: usize) {
        let s = self.scale;
        let pw = self.pixmap.width() as i64;
        let ph = self.pixmap.height() as i64;
        let x0 = (r.x * s).floor().max(0.0) as i64;
        let y0 = (r.y * s).floor().max(0.0) as i64;
        let x1 = ((r.right() * s).ceil() as i64).min(pw);
        let y1 = ((r.bottom() * s).ceil() as i64).min(ph);
        let (w, h) = (x1 - x0, y1 - y0);
        if w < 4 || h < 4 {
            return;
        }
        let k = factor.max(2) as i64;
        let sw = ((w + k - 1) / k) as usize;
        let sh = ((h + k - 1) / k) as usize;

        let data = self.pixmap.data();
        let mut small = vec![[0f32; 3]; sw * sh];
        for sy in 0..sh {
            for sx in 0..sw {
                let mut acc = [0f32; 3];
                let mut n = 0f32;
                for dy in 0..k {
                    let y = y0 + sy as i64 * k + dy;
                    if y >= y1 {
                        break;
                    }
                    for dx in 0..k {
                        let x = x0 + sx as i64 * k + dx;
                        if x >= x1 {
                            break;
                        }
                        let i = ((y * pw + x) * 4) as usize;
                        acc[0] += data[i] as f32;
                        acc[1] += data[i + 1] as f32;
                        acc[2] += data[i + 2] as f32;
                        n += 1.0;
                    }
                }
                if n > 0.0 {
                    small[sy * sw + sx] = [acc[0] / n, acc[1] / n, acc[2] / n];
                }
            }
        }

        for _ in 0..passes.max(1) {
            box_blur_h(&mut small, sw, sh, 2);
            box_blur_v(&mut small, sw, sh, 2);
        }

        // 放大交给 tiny-skia：它内部是优化过的双线性缩放，
        // 比自己逐像素采样快一个数量级（这里是每帧都跑的路径，不能省这一步）
        let Some(mut tiny) = Pixmap::new(sw as u32, sh as u32) else { return };
        {
            let dst = tiny.data_mut();
            for i in 0..sw * sh {
                let p = small[i];
                let o = i * 4;
                dst[o] = p[0].clamp(0.0, 255.0) as u8;
                dst[o + 1] = p[1].clamp(0.0, 255.0) as u8;
                dst[o + 2] = p[2].clamp(0.0, 255.0) as u8;
                dst[o + 3] = 255;
            }
        }
        let paint = tiny_skia::PixmapPaint::default();
        let tf = Transform::from_scale(k as f32, k as f32);
        let _ = self.pixmap.draw_pixmap(x0 as i32, y0 as i32, tiny.as_ref(), &paint, tf, None);
    }

    /// 抓一块像素下来：弹窗离场时内容已经不在状态里了，只能靠这帧快照做淡出。
    /// 四个角按 `radius` 预乘掉——快照是不透明的，直接贴回去会露出方方的旧背影。
    pub fn snapshot(&self, r: Rect, radius: f32) -> Option<Snapshot> {
        let s = self.scale;
        let pw = self.pixmap.width() as i64;
        let ph = self.pixmap.height() as i64;
        let x0 = (r.x * s).floor().max(0.0) as i64;
        let y0 = (r.y * s).floor().max(0.0) as i64;
        let x1 = ((r.right() * s).ceil() as i64).min(pw);
        let y1 = ((r.bottom() * s).ceil() as i64).min(ph);
        let (w, h) = (x1 - x0, y1 - y0);
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut pm = Pixmap::new(w as u32, h as u32)?;
        let src = self.pixmap.data();
        let dst = pm.data_mut();
        let row = (w * 4) as usize;
        for y in 0..h as usize {
            let si = ((y0 as usize + y) * pw as usize + x0 as usize) * 4;
            dst[y * row..y * row + row].copy_from_slice(&src[si..si + row]);
        }

        // 圆角裁切：只处理四个角的小方块，边长 = 半径，别全图跑一遍
        let rad = (radius * s).clamp(0.0, (w.min(h) as f32) * 0.5);
        if rad > 0.5 {
            let rr = rad.ceil() as usize;
            for cy in 0..rr {
                for cx in 0..rr {
                    // 每个角取它在快照里的落点，四角共用一套距离场
                    let corners = [
                        (cx, cy, rr as f32 - (cx as f32 + 0.5), rr as f32 - (cy as f32 + 0.5)),
                        (w as usize - 1 - cx, cy, rr as f32 - (cx as f32 + 0.5), rr as f32 - (cy as f32 + 0.5)),
                        (cx, h as usize - 1 - cy, rr as f32 - (cx as f32 + 0.5), rr as f32 - (cy as f32 + 0.5)),
                        (w as usize - 1 - cx, h as usize - 1 - cy, rr as f32 - (cx as f32 + 0.5), rr as f32 - (cy as f32 + 0.5)),
                    ];
                    for (px, py, dx, dy) in corners {
                        let dist = (dx * dx + dy * dy).sqrt();
                        // 覆盖率：圆外为 0，圆内 1，边界一像素过渡
                        let cov = (rad - dist + 0.5).clamp(0.0, 1.0);
                        if cov >= 0.999 {
                            continue;
                        }
                        let i = (py * w as usize + px) * 4;
                        // Pixmap 是预乘格式：四个通道一起乘，才不会被当成"半透明白"
                        for k in 0..4 {
                            dst[i + k] = (dst[i + k] as f32 * cov).round() as u8;
                        }
                    }
                }
            }
        }
        Some(Snapshot { pixmap: pm, x: x0 as i32, y: y0 as i32 })
    }

    /// 把快照贴回去，可带下移与整体透明度（离场 = 淡出 + 下落，与入场反向对称）
    pub fn draw_snapshot(&mut self, snap: &Snapshot, dy: f32, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let paint = tiny_skia::PixmapPaint {
            opacity: opacity.clamp(0.0, 1.0),
            ..Default::default()
        };
        let tf = Transform::from_translate(0.0, dy * self.scale);
        let _ = self.pixmap.draw_pixmap(
            snap.x,
            snap.y,
            snap.pixmap.as_ref(),
            &paint,
            tf,
            None,
        );
    }

    /// 把整帧塞进 softbuffer：它要的是 0x00RRGGBB
    pub fn blit(&self, buf: &mut [u32]) {
        let src = self.pixmap.data();
        for (i, out) in buf.iter_mut().enumerate() {
            let p = i * 4;
            // 背景不透明，预乘结果即直值
            *out = (u32::from(src[p]) << 16) | (u32::from(src[p + 1]) << 8) | u32::from(src[p + 2]);
        }
    }

    pub fn save_bmp(&self, path: &str) -> Result<(), String> {
        let w = self.pixmap.width();
        let h = self.pixmap.height();
        let src = self.pixmap.data();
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
        // BMP 自下而上；画布自上而下，逐行倒着写
        for y in (0..h as usize).rev() {
            let mut row = Vec::with_capacity(row_stride);
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 4;
                row.extend_from_slice(&[src[i + 2], src[i + 1], src[i]]);
            }
            row.resize(row_stride, 0);
            out.extend_from_slice(&row);
        }
        std::fs::write(path, out).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersect_clips_rectangles() {
        let a = Rect::new(0.0, 0.0, 100.0, 50.0);
        let b = Rect::new(80.0, 20.0, 100.0, 100.0);
        let c = a.intersect(&b).expect("应相交");
        assert_eq!((c.x, c.y, c.w, c.h), (80.0, 20.0, 20.0, 30.0));
        assert!(a.intersect(&Rect::new(200.0, 0.0, 10.0, 10.0)).is_none());
    }

    #[test]
    fn contains_uses_half_open_interval() {
        let r = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert!(r.contains((0.0, 0.0)));
        assert!(r.contains((9.99, 9.99)));
        assert!(!r.contains((10.0, 5.0)), "右边界不算命中，避免相邻控件同时高亮");
    }

    #[test]
    fn rounded_path_handles_degenerate_radius() {
        assert!(round_rect_path(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0).is_some());
        // 半径超过短边一半时应收敛到胶囊形而不是画崩
        assert!(round_rect_path(Rect::new(0.0, 0.0, 10.0, 4.0), 50.0).is_some());
    }
}
