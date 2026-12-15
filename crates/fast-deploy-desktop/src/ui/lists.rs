//! 命令页 / 上传配置页：core 的 CRUD API 已经齐备，这里只做列表与入口。
//!
//! 两页结构相同（工具栏 + 卡片 + 虚拟滚动行 + 行内操作），共用一个绘制骨架，
//! 行内容由调用方给闭包填——避免复制粘贴两份几乎一样的布局代码。

use crate::paint::{Canvas, Rect};
use crate::text::{Family, Weight};
use crate::theme as th;
use crate::ui::{card, empty_state, widgets, Action, Input, UiState};

const ROW_H: f32 = 52.0;
const HEAD_H: f32 = 30.0;
const ROW_PAD: f32 = 14.0;

/// 列表页骨架。
///
/// `key` 用来隔离滚动位置；`head` 是表头各列标签；`empty` 是空态文案；
/// `row` 回调负责在给定的行矩形里画内容，并返回该行的操作按钮是否已点击。
#[allow(clippy::too_many_arguments)]
pub fn draw_list(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    area: Rect,
    key: &str,
    title: &str,
    count: usize,
    empty_title: &str,
    empty_hint: &str,
    actions: &mut Vec<Action>,
    add_action: Action,
    // 是否显示「导出 / 导入」按钮
    io_buttons: bool,
    head: &[(&str, f32)],
    mut row: impl FnMut(&mut Canvas, &mut UiState, &Input, Rect, usize, &mut Vec<Action>),
) {
    if area.w < 120.0 || area.h < 120.0 {
        return;
    }
    let pad = th::PAD;
    let inner_w = area.w - pad * 2.0;
    let filter = Rect::new(area.x + pad, area.y + 16.0, inner_w, 30.0);

    // 标题在左，新建 / 刷新在右
    c.text_left_mid(filter.x + 2.0, filter, title, th::F_BODY, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));
    let refresh_w = 62.0;
    let add_w = 62.0;
    let refresh = Rect::new(filter.right() - refresh_w, filter.y, refresh_w, filter.h);
    let mut left = refresh.x - 6.0;
    if io_buttons {
        let io_import = Rect::new(left - 6.0 - 62.0, filter.y, 62.0, filter.h);
        let io_export = Rect::new(io_import.x - 6.0 - 62.0, filter.y, 62.0, filter.h);
        if widgets::button(c, st, input, &format!("{key}/export"), io_export, "导出", widgets::BtnKind::Plain).clicked {
            actions.push(Action::ExportConfig);
        }
        if widgets::button(c, st, input, &format!("{key}/import"), io_import, "导入", widgets::BtnKind::Plain).clicked {
            actions.push(Action::ImportConfig);
        }
        left = io_export.x - 6.0;
    }
    let add = Rect::new(left - add_w, filter.y, add_w, filter.h);
    if widgets::button(c, st, input, &format!("{key}/add"), add, "新建", widgets::BtnKind::Primary).clicked {
        actions.push(add_action);
    }
    if widgets::button(c, st, input, &format!("{key}/refresh"), refresh, "刷新", widgets::BtnKind::Plain).clicked {
        actions.push(Action::Reload);
    }

    let card_rect = Rect::new(area.x + pad, filter.bottom() + 14.0, inner_w, (area.bottom() - pad - filter.bottom() - 14.0).max(80.0));
    card(c, card_rect);

    let hb = c.baseline_mid(card_rect.y + HEAD_H * 0.5, th::F_CAPTION, Family::Sans);
    let mut x = card_rect.x + ROW_PAD;
    for (label, w) in head {
        c.text(x, hb, label, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));
        x += *w;
    }
    let cnt = format!("{count} 条");
    let cw = c.measure(&cnt, th::F_CAPTION, Family::Sans, Weight::Regular);
    c.text(card_rect.right() - ROW_PAD - cw, hb, &cnt, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));
    c.hairline(
        Rect::new(card_rect.x + ROW_PAD, card_rect.y + HEAD_H, card_rect.w - ROW_PAD * 2.0, 1.0),
        th::alpha_black(14),
    );

    if count == 0 {
        empty_state(
            c,
            Rect::new(card_rect.x, card_rect.y + HEAD_H, card_rect.w, card_rect.h - HEAD_H),
            empty_title,
            empty_hint,
        );
        return;
    }

    let view_top = card_rect.y + HEAD_H + 1.0;
    let viewport = Rect::new(card_rect.x, view_top, card_rect.w, (card_rect.bottom() - view_top).max(10.0));
    let content_h = count as f32 * ROW_H + 6.0;

    widgets::scroll_area(c, st, input, key, viewport, content_h, false, |c, st, offset| {
        let first = ((-offset) / ROW_H).floor().max(0.0) as usize;
        let last = (first + (viewport.h / ROW_H).ceil() as usize + 2).min(count);
        for i in first..last {
            let row_rect = Rect::new(card_rect.x + 6.0, view_top + i as f32 * ROW_H + offset, card_rect.w - 12.0, ROW_H);
            if i > first {
                c.hairline(
                    Rect::new(row_rect.x + ROW_PAD, row_rect.y, row_rect.w - ROW_PAD * 2.0, 1.0),
                    th::alpha_black(18),
                );
            }
            row(c, st, input, row_rect, i, actions);
        }
    });
}

/// 行内两个操作按钮（编辑 / 删除），靠右并排。返回哪个被点了。
pub fn row_buttons(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    key: &str,
    row: Rect,
) -> (bool, bool) {
    let bw = 44.0;
    let bh = 26.0;
    let del = Rect::new(row.right() - ROW_PAD - bw, row.cy() - bh * 0.5, bw, bh);
    let edit = Rect::new(del.x - bw - 4.0, row.cy() - bh * 0.5, bw, bh);
    let e = widgets::button(c, st, input, &format!("{key}/edit"), edit, "编辑", widgets::BtnKind::Plain).clicked;
    let d = widgets::button(c, st, input, &format!("{key}/del"), del, "删除", widgets::BtnKind::Danger).clicked;
    (e, d)
}

/// 行内三个操作按钮（编辑 / 运行 / 删除），命令页专用。
/// 返回 (编辑, 运行, 删除) 三个点击位。
pub fn row_buttons_run(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    key: &str,
    row: Rect,
) -> (bool, bool, bool) {
    let bw = 44.0;
    let bh = 26.0;
    let del = Rect::new(row.right() - ROW_PAD - bw, row.cy() - bh * 0.5, bw, bh);
    let run = Rect::new(del.x - bw - 4.0, row.cy() - bh * 0.5, bw, bh);
    let edit = Rect::new(run.x - bw - 4.0, row.cy() - bh * 0.5, bw, bh);
    let e = widgets::button(c, st, input, &format!("{key}/edit"), edit, "编辑", widgets::BtnKind::Plain).clicked;
    let r = widgets::button(c, st, input, &format!("{key}/run"), run, "运行", widgets::BtnKind::Primary).clicked;
    let d = widgets::button(c, st, input, &format!("{key}/del"), del, "删除", widgets::BtnKind::Danger).clicked;
    (e, r, d)
}

/// 两列布局：左侧主文本（可截断），右侧次要文本。
pub fn two_cols(
    c: &mut Canvas,
    r: Rect,
    primary: &str,
    secondary: &str,
    split: f32,
) {
    let cy = r.cy();
    c.text_left_mid(
        r.x + ROW_PAD,
        Rect::new(r.x + ROW_PAD, r.y, split - ROW_PAD * 2.0, r.h),
        primary,
        th::F_BODY,
        Family::Sans,
        Weight::Regular,
        th::rgb(th::TEXT),
    );
    c.text_left_mid(
        r.x + split,
        Rect::new(r.x + split, r.y, r.w - split - ROW_PAD - 96.0, r.h),
        secondary,
        th::F_CAPTION,
        Family::Sans,
        Weight::Regular,
        th::rgb(th::TEXT_SECONDARY),
    );
    let _ = cy;
}
