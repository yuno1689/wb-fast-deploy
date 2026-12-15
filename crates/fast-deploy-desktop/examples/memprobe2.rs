//! 对比：ab_glyph 按需光栅的常驻内存。
//! cargo run -p fast-deploy-desktop --example memprobe2 --release

use std::mem;

#[repr(C)]
struct Counters {
    cb: u32, page_faults: u32, peak_ws: usize, ws: usize,
    q_peak_pp: usize, q_pp: usize, q_peak_np: usize, q_np: usize,
    pagefile: usize, peak_pagefile: usize, private_usage: usize,
}

fn mem_mb() -> f64 {
    #[link(name = "psapi")]
    extern "system" {
        fn GetProcessMemoryInfo(h: isize, p: *mut Counters, cb: u32) -> i32;
        fn GetCurrentProcess() -> isize;
    }
    let mut c = Counters {
        cb: mem::size_of::<Counters>() as u32, page_faults: 0, peak_ws: 0, ws: 0,
        q_peak_pp: 0, q_pp: 0, q_peak_np: 0, q_np: 0, pagefile: 0,
        peak_pagefile: 0, private_usage: 0,
    };
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.private_usage as f64 / 1024.0 / 1024.0
}

fn main() {
    let base = mem_mb();
    println!("baseline: {base:.1} MB");
    let mut fonts = Vec::new();
    for name in ["segoeui.ttf", "segoeuib.ttf", "consola.ttf", "consolab.ttf", "msyh.ttc", "msyhbd.ttc"] {
        let path = format!(r"C:\Windows\Fonts\{name}");
        let bytes = std::fs::read(&path).unwrap();
        let before = mem_mb();
        // ab_glyph 对 TTC 用 FontVec::try_from_vec（取 collection 0）
        let f = ab_glyph::FontVec::try_from_vec_and_index(bytes, 0).unwrap();
        let after = mem_mb();
        println!("{name:<14} +{:.1} MB  (now {after:.1})", after - before);
        fonts.push(f);
    }
    // 真光栅几个常用汉字与拉丁，模拟稳态
    for f in &fonts {
        for ch in "主机部署测试abcdefg0123".chars() {
            let g = ab_glyph::Font::glyph_id(f, ch).with_scale(24.0);
            if let Some(o) = ab_glyph::Font::outline_glyph(f, g) { o.draw(|_x,_y,_a| {}); }
        }
    }
    println!("after raster: {:.1} MB (delta +{:.1})", mem_mb(), mem_mb() - base);
    std::hint::black_box(&fonts);
}
