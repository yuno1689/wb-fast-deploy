//! 字形层：按需光栅，自己排版。
//!
//! 不依赖任何 C 库：ab_glyph 只持有字体字节，字形轮廓在第一次用到时才展开并光栅，
//! 不像 fontdue 在 `from_bytes` 时把整个字体集（微软雅黑 6 万+ 字形）全部预展开到内存。
//! 实测：fontdue 六个字体常驻 380MB，ab_glyph 只有 38MB（就是字体文件本身）。
//!
//! 中英混排按码点分派字体（Segoe UI 管拉丁，微软雅黑管汉字），宽度带 kerning，
//! 字形按 (字体, 字符, 像素尺寸) 缓存——稳态只有界面实际用到的几百个字。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use ab_glyph::{Font, FontVec, Glyph as AgGlyph, PxScale, ScaleFont};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Family {
    Sans,
    Mono,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Regular,
    Semibold,
}

/// 字体槽位：同一个 family+weight 下，拉丁与汉字各一个 face
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Slot {
    family: Family,
    weight: Weight,
    cjk: bool,
}

struct Face {
    font: Option<FontVec>,
}

#[derive(Clone)]
pub struct Glyph {
    pub w: usize,
    pub h: usize,
    pub xmin: i32,
    pub ymin: i32,
    pub advance: f32,
    pub alpha: Arc<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    slot: Slot,
    ch: char,
    px: u16,
}

pub struct Fonts {
    sans: Face,
    sans_bold: Face,
    mono: Face,
    mono_bold: Face,
    cjk: Face,
    cjk_bold: Face,
    cache: RefCell<HashMap<GlyphKey, Rc<Glyph>>>,
}

/// 8 位码点区间的宽表：命中即按东亚字体排（覆盖汉字、假名、谚文、全角标点）
fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
        0x1100..=0x11FF
        | 0x2E80..=0x303F
        | 0x3040..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7FF
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE4F
        | 0xFF00..=0xFFEF
        | 0x20000..=0x3FFFF)
}

fn load(path: &str) -> Face {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            log::warn!("字体缺失 {path}：{e}");
            return Face { font: None };
        }
    };
    // TTC 取第一个 face：微软雅黑简体在 index 0
    match FontVec::try_from_vec_and_index(bytes, 0) {
        Ok(f) => Face { font: Some(f) },
        Err(e) => {
            log::warn!("字体解析失败 {path}：{e}");
            Face { font: None }
        }
    }
}

impl Fonts {
    pub fn load() -> Self {
        let win = |f: &str| format!(r"C:\Windows\Fonts\{f}");
        let mut cjk = load(&win("msyh.ttc"));
        if cjk.font.is_none() {
            cjk = load(&win("simhei.ttf"));
        }
        let mut cjk_bold = load(&win("msyhbd.ttc"));
        if cjk_bold.font.is_none() {
            cjk_bold = load(&win("Dengb.ttf"));
        }
        Self {
            sans: load(&win("segoeui.ttf")),
            sans_bold: load(&win("segoeuib.ttf")),
            mono: load(&win("consola.ttf")),
            mono_bold: load(&win("consolab.ttf")),
            cjk,
            cjk_bold,
            cache: RefCell::new(HashMap::new()),
        }
    }

    fn face(&self, slot: Slot) -> &Face {
        match (slot.family, slot.weight, slot.cjk) {
            (Family::Sans, Weight::Regular, false) => &self.sans,
            (Family::Sans, Weight::Semibold, false) => &self.sans_bold,
            (Family::Sans, Weight::Regular, true) => &self.cjk,
            (Family::Sans, Weight::Semibold, true) => &self.cjk_bold,
            (Family::Mono, Weight::Regular, false) => &self.mono,
            (Family::Mono, Weight::Semibold, false) => &self.mono_bold,
            (Family::Mono, _, true) => &self.cjk,
        }
    }

    fn slot_for(&self, c: char, family: Family, weight: Weight) -> Slot {
        let cjk = is_cjk(c);
        let slot = Slot { family, weight, cjk };
        if self.face(slot).font.is_some() {
            return slot;
        }
        let alt_family = if family == Family::Mono { Family::Sans } else { Family::Mono };
        let alt = Slot { family: alt_family, weight, cjk };
        if self.face(alt).font.is_some() {
            return alt;
        }
        let plain = Slot { family: Family::Sans, weight: Weight::Regular, cjk };
        if self.face(plain).font.is_some() {
            return plain;
        }
        slot
    }

    fn px_key(px: f32) -> u16 {
        (px * 4.0).round().clamp(1.0, 4096.0) as u16
    }

    /// 取字形：缓存未命中时按需光栅一个字
    pub fn glyph(&self, c: char, px: f32, family: Family, weight: Weight) -> Rc<Glyph> {
        let slot = self.slot_for(c, family, weight);
        let key = GlyphKey { slot, ch: c, px: Self::px_key(px) };
        if let Some(g) = self.cache.borrow().get(&key) {
            return g.clone();
        }
        let px = f32::from(key.px) / 4.0;
        let g = self.rasterize(slot, c, px);
        let mut cache = self.cache.borrow_mut();
        // 稳态只有几百字；上限是防病态输入（比如刷一屏随机字符）撑爆
        if cache.len() > 6000 {
            cache.clear();
        }
        cache.insert(key, g.clone());
        g
    }

    fn rasterize(&self, slot: Slot, c: char, px: f32) -> Rc<Glyph> {
        let Some(font) = self.face(slot).font.as_ref() else {
            return Rc::new(Glyph { w: 0, h: 0, xmin: 0, ymin: 0, advance: px * 0.5, alpha: Arc::new(Vec::new()) });
        };
        let scaled = font.as_scaled(PxScale::from(px));
        let gid = scaled.glyph_id(c);
        let advance = scaled.h_advance(gid);

        let ag = AgGlyph {
            id: gid,
            scale: PxScale::from(px),
            position: ab_glyph::point(0.0, 0.0),
        };
        let Some(outlined) = font.outline_glyph(ag) else {
            return Rc::new(Glyph { w: 0, h: 0, xmin: 0, ymin: 0, advance, alpha: Arc::new(Vec::new()) });
        };
        let bb = outlined.px_bounds();
        let w = bb.width().max(0.0) as usize;
        let h = bb.height().max(0.0) as usize;
        if w == 0 || h == 0 {
            return Rc::new(Glyph { w: 0, h: 0, xmin: 0, ymin: 0, advance, alpha: Arc::new(Vec::new()) });
        }
        let mut alpha = vec![0u8; w * h];
        outlined.draw(|x, y, cov| {
            let (x, y) = (x as usize, y as usize);
            if x < w && y < h {
                alpha[y * w + x] = (cov.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });
        // 与 fontdue 的 metrics 对齐：xmin/ymin 是相对基座的偏移。
        // ab_glyph 的 px_bounds 已是 "屏幕坐标，y 向下为正"，paint.rs 里用
        // `gy = base - (ymin + h)` 把字形放到基线上，故这里取负号换算。
        Rc::new(Glyph {
            w,
            h,
            xmin: bb.min.x.round() as i32,
            ymin: (-bb.max.y).round() as i32,
            advance,
            alpha: Arc::new(alpha),
        })
    }

    /// 行内垂直度量（物理像素）：ascent 为正、descent 为负，相加即行高
    pub fn vertical_metrics(&self, px: f32, family: Family) -> (f32, f32) {
        let slot = Slot { family, weight: Weight::Regular, cjk: false };
        match self.face(slot).font.as_ref() {
            Some(f) => {
                let s = f.as_scaled(PxScale::from(px));
                (s.ascent(), s.descent())
            }
            None => (px * 0.8, -px * 0.2),
        }
    }

    pub fn kern_pub(&self, a: char, b: char, px: f32, family: Family, weight: Weight) -> f32 {
        self.kern(a, b, px, family, weight)
    }

    fn kern(&self, a: char, b: char, px: f32, family: Family, weight: Weight) -> f32 {
        let sa = self.slot_for(a, family, weight);
        let sb = self.slot_for(b, family, weight);
        if sa != sb {
            return 0.0;
        }
        match self.face(sa).font.as_ref() {
            Some(f) => {
                let s = f.as_scaled(PxScale::from(px));
                s.kern(s.glyph_id(a), s.glyph_id(b))
            }
            None => 0.0,
        }
    }

    /// 文本宽度（逻辑像素；px 已是乘以 DPI 的物理尺寸）
    pub fn measure(&self, text: &str, px: f32, family: Family, weight: Weight) -> f32 {
        let mut w = 0.0;
        let mut prev: Option<char> = None;
        for c in text.chars() {
            let c = if c == '\t' { ' ' } else { c };
            if let Some(p) = prev {
                w += self.kern(p, c, px, family, weight);
            }
            w += self.glyph(c, px, family, weight).advance;
            prev = Some(c);
        }
        w
    }

    /// 单行截断：超出宽度时尾部补省略号
    pub fn truncate(&self, text: &str, px: f32, family: Family, weight: Weight, max_w: f32) -> String {
        if self.measure(text, px, family, weight) <= max_w {
            return text.to_string();
        }
        let ell = self.measure("…", px, family, weight);
        let budget = (max_w - ell).max(0.0);
        let mut out = String::new();
        let mut w = 0.0;
        for c in text.chars() {
            let cw = self.glyph(c, px, family, weight).advance;
            if w + cw > budget {
                break;
            }
            w += cw;
            out.push(c);
        }
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_ranges_cover_common_chars() {
        for c in ['中', '文', '，', '。', 'あ', '한'] {
            assert!(is_cjk(c), "{c} 应走汉字字体");
        }
        for c in ['a', 'Z', '0', '@', '.'] {
            assert!(!is_cjk(c), "{c} 应走拉丁字体");
        }
    }

    #[test]
    fn cjk_text_is_wider_than_latin() {
        let fonts = Fonts::load();
        let cjk = fonts.measure("主机", 16.0, Family::Sans, Weight::Regular);
        let latin = fonts.measure("ab", 16.0, Family::Sans, Weight::Regular);
        assert!(cjk > latin, "两个汉字应比两个拉丁字母宽：{cjk} vs {latin}");
    }

    #[test]
    fn truncate_respects_budget() {
        let fonts = Fonts::load();
        let src = "这是一台用于生产环境部署的服务器，描述很长很长";
        let out = fonts.truncate(src, 13.0, Family::Sans, Weight::Regular, 60.0);
        assert!(out.ends_with('…'));
        assert!(fonts.measure(&out, 13.0, Family::Sans, Weight::Regular) <= 68.0);
    }

    #[test]
    fn glyph_raster_is_nonempty() {
        let fonts = Fonts::load();
        let g = fonts.glyph('主', 16.0, Family::Sans, Weight::Regular);
        assert!(g.w > 0 && g.h > 0, "汉字应能光栅出非空位图");
        assert!(g.advance > 0.0);
        assert!(g.alpha.iter().any(|&a| a > 0), "位图不该全透明");
    }
}
