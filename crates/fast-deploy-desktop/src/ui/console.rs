//! 输出页：等宽日志，按级别着色，软换行 + 贴底。
//!
//! 换行结果缓存起来（键 = 日志条数 + 宽度），否则每帧给几百行重新排版会白烧 CPU。

use crate::app::{App, Level};
use crate::paint::{Canvas, Rect};
use crate::text::{Family, Weight};
use crate::theme as th;
use crate::ui::{card, widgets, Action, Input, UiState};

const LH: f32 = 18.0;

#[derive(Default)]
pub struct LogCache {
    count: usize,
    width: f32,
    lines: Vec<(String, Level)>,
}

pub fn draw(
    c: &mut Canvas,
    st: &mut UiState,
    app: &mut App,
    input: &Input,
    area: Rect,
    actions: &mut Vec<Action>,
) {
    let pad = th::PAD;
    if area.w < 120.0 || area.h < 100.0 {
        return;
    }
    let card_rect = Rect::new(area.x + pad, area.y + 16.0, area.w - pad * 2.0, (area.h - pad - 16.0).max(60.0));
    card(c, card_rect);

    // 卡片内工具条
    let bar = Rect::new(card_rect.x + 16.0, card_rect.y + 8.0, card_rect.w - 32.0, 30.0);
    let base = c.baseline_mid(bar.cy(), th::F_BODY, Family::Sans);
    c.text(bar.x, base, "输出", th::F_BODY, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));

    let logs = app.snapshot_logs();
    let count_text = format!("{} 行", logs.len());
    let title_w = c.measure("输出", th::F_BODY, Family::Sans, Weight::Semibold);
    c.text(
        bar.x + title_w + 10.0,
        base,
        &count_text,
        th::F_CAPTION,
        Family::Sans,
        Weight::Regular,
        th::rgb(th::TEXT_TERTIARY),
    );

    let clear = Rect::new(bar.right() - 62.0, bar.cy() - 14.0, 62.0, 28.0);
    if widgets::button(c, st, input, "console/clear", clear, "清空", widgets::BtnKind::Plain).clicked {
        actions.push(Action::ClearLogs);
    }

    // 诊断三连：自检 / 连通性复测 / 修复授权，靠右排在「清空」左边。
    // 对齐 webview 面板 Console 页的三个按钮，把排查入口放在日志旁边。
    let dw = 62.0;
    let gap = 6.0;
    let perms = Rect::new(clear.x - gap - dw, clear.y, dw, clear.h);
    let recheck = Rect::new(perms.x - gap - dw, clear.y, dw, clear.h);
    let diag = Rect::new(recheck.x - gap - dw, clear.y, dw, clear.h);
    if widgets::button(c, st, input, "console/diag", diag, "自检", widgets::BtnKind::Plain).clicked {
        actions.push(Action::Diagnose { conn_only: false });
    }
    if widgets::button(c, st, input, "console/recheck", recheck, "复测", widgets::BtnKind::Plain).clicked {
        actions.push(Action::Diagnose { conn_only: true });
    }
    if widgets::button(c, st, input, "console/perms", perms, "授权", widgets::BtnKind::Plain).clicked {
        actions.push(Action::FixPerms);
    }
    if app.busy {
        let x = diag.x - 16.0;
        widgets::spinner(c, st, (x, bar.cy()), 6.0, th::rgb(th::ORANGE));
    }

    c.hairline(Rect::new(card_rect.x, bar.bottom() + 6.0, card_rect.w, 1.0), th::alpha_black(14));

    let viewport = Rect::new(card_rect.x + 4.0, bar.bottom() + 8.0, card_rect.w - 8.0, (card_rect.bottom() - bar.bottom() - 14.0).max(10.0));

    // 换行缓存：条数或宽度变了才重排
    let text_x = 14.0;
    let avail = (viewport.w - text_x - 14.0).max(40.0);
    if st.log_cache.count != logs.len() || (st.log_cache.width - avail).abs() > 0.5 {
        let mut lines = Vec::with_capacity(logs.len());
        // 只渲染最近 1500 行：控制台不是归档，更早的内容看文件
        let start = logs.len().saturating_sub(1500);
        for line in &logs[start..] {
            wrap(c, &line.text, 12.0, avail, line.level, &mut lines);
        }
        st.log_cache = LogCache { count: logs.len(), width: avail, lines };
    }

    if st.log_cache.lines.is_empty() {
        c.text_center(
            Rect::new(viewport.x, viewport.cy() - 20.0, viewport.w, 18.0),
            "暂无输出",
            th::F_BODY,
            Family::Sans,
            Weight::Regular,
            th::rgb(th::TEXT_TERTIARY),
        );
        c.text_center(
            Rect::new(viewport.x, viewport.cy(), viewport.w, 18.0),
            "点主机行的「测试」会把 ssh 过程写到这里",
            th::F_CAPTION,
            Family::Sans,
            Weight::Regular,
            th::alpha_black(80),
        );
        return;
    }

    let content_h = st.log_cache.lines.len() as f32 * LH + 12.0;
    let meta: Vec<(String, tiny_skia::Color)> =
        st.log_cache.lines.iter().map(|(t, l)| (t.clone(), th::level_color(*l))).collect();

    widgets::scroll_area(c, st, input, "console", viewport, content_h, true, |c, _st, offset| {
        let first = ((offset - 2.0) / LH).floor().max(0.0) as usize;
        let visible = (viewport.h / LH).ceil() as usize + 2;
        for i in first..(first + visible).min(meta.len()) {
            let y = viewport.y + 6.0 + i as f32 * LH - offset;
            let (text, color) = &meta[i];
            c.text(viewport.x + text_x, y + LH - 5.0, text, 12.0, Family::Mono, Weight::Regular, *color);
        }
    });
}

/// 软换行：先按字符宽累加，超宽就断一行；制表符换成四个空格
fn wrap(c: &Canvas, text: &str, size: f32, avail: f32, level: Level, out: &mut Vec<(String, Level)>) {
    let mut cur = String::new();
    let mut w = 0.0;
    for ch in text.chars() {
        if ch == '\n' {
            out.push((std::mem::take(&mut cur), level));
            w = 0.0;
            continue;
        }
        if ch == '\t' {
            for _ in 0..4 {
                let cw = c.ch_w(' ', size, Family::Mono, Weight::Regular);
                if w + cw > avail && !cur.is_empty() {
                    out.push((std::mem::take(&mut cur), level));
                    w = 0.0;
                }
                cur.push(' ');
                w += cw;
            }
            continue;
        }
        let cw = c.ch_w(ch, size, Family::Mono, Weight::Regular);
        if w + cw > avail && !cur.is_empty() {
            out.push((std::mem::take(&mut cur), level));
            w = 0.0;
        }
        cur.push(ch);
        w += cw;
    }
    out.push((cur, level));
}
