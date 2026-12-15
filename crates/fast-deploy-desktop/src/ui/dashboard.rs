//! 主机页：标签筛选 + 搜索 + 卡片式主机列表。
//!
//! 行的排布按可用宽度自适应：宽窗口五列全给，窄窗口先砍「认证」再砍「标签」，
//! 但「操作」始终留着——删不掉的主机比看不全信息更让人难受。

use crate::app::App;
use crate::paint::{Canvas, Rect};
use crate::text::{Family, Weight};
use crate::theme as th;
use crate::ui::{card, empty_state, widgets, Action, Input, UiState};

const ROW_H: f32 = 52.0;
const HEAD_H: f32 = 30.0;
const ROW_PAD: f32 = 14.0;

pub fn draw(
    c: &mut Canvas,
    st: &mut UiState,
    app: &mut App,
    input: &Input,
    area: Rect,
    actions: &mut Vec<Action>,
) {
    let pad = th::PAD;
    if area.w < 120.0 || area.h < 120.0 {
        return;
    }
    let inner_w = area.w - pad * 2.0;

    // ── 筛选行 ───────────────────────────────────────────────────────
    let filter = Rect::new(area.x + pad, area.y + 16.0, inner_w, 30.0);
    let refresh_w = 62.0;
    let add_w = 62.0;
    let search_w = (inner_w * 0.30).clamp(160.0, 280.0);
    let refresh = Rect::new(filter.right() - refresh_w, filter.y, refresh_w, filter.h);
    let add = Rect::new(refresh.x - 6.0 - add_w, filter.y, add_w, filter.h);
    let search = Rect::new(add.x - 10.0 - search_w, filter.y, search_w, filter.h);

    // 标签胶囊：放不下就截断，末尾用一个「…」暗示还有
    let tags = app.tags();
    let mut labels: Vec<(String, String)> = vec![("全部".to_string(), String::new())];
    for t in &tags {
        labels.push((t.clone(), t.clone()));
    }
    let mut x = filter.x;
    let limit = search.x - 14.0;
    let mut truncated = false;
    for (i, (label, value)) in labels.iter().enumerate() {
        let w = c.measure(label, th::F_CAPTION, Family::Sans, Weight::Regular) + 22.0;
        if x + w > limit {
            truncated = true;
            break;
        }
        let chip_rect = Rect::new(x, filter.cy() - 13.0, w, 26.0);
        let active = app.tag == *value;
        if widgets::chip(c, st, input, &format!("chip/{value}"), chip_rect, label, active).clicked {
            app.tag = value.clone();
        }
        x += w + 7.0;
        if i > 40 {
            break;
        }
    }
    if truncated {
        // 放不下的标签至少留一个省略号：不能让用户以为"就这么多标签"
        let ex = x.min(limit - 10.0);
        c.text_left_mid(ex, filter, "…", th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));
    }

    widgets::search_field(c, st, input, app, "search", search, "IP / 名称 / 描述");
    if widgets::button(c, st, input, "add-host", add, "新建", widgets::BtnKind::Primary).clicked {
        actions.push(Action::NewHost);
    }
    if widgets::button(c, st, input, "refresh", refresh, "刷新", widgets::BtnKind::Plain).clicked {
        actions.push(Action::Reload);
    }

    // ── 主机卡片 ─────────────────────────────────────────────────────
    let card_rect = Rect::new(area.x + pad, filter.bottom() + 14.0, inner_w, (area.bottom() - pad - filter.bottom() - 14.0).max(80.0));
    card(c, card_rect);

    let rows = app.visible();
    let total = rows.len();
    // 每行要装按钮，先把行数据拷出来，避免画的时候还借着 app.cfg
    let items: Vec<(u32, String, String, String, String)> = rows
        .iter()
        .map(|s| {
            let name = if s.description.trim().is_empty() {
                format!("#{}", s.id)
            } else {
                s.description.clone()
            };
            let tag = if s.group().is_empty() { "未分组".to_string() } else { s.group().to_string() };
            (s.id, name, s.endpoint(), tag, s.auth_type.label().to_string())
        })
        .collect();
    let servers: Vec<_> = rows.into_iter().cloned().collect();

    if total == 0 {
        empty_state(
            c,
            Rect::new(card_rect.x, card_rect.y + HEAD_H, card_rect.w, card_rect.h - HEAD_H),
            "暂无主机",
            if app.query.trim().is_empty() { "还没有服务器，点右上角「新建」把第一台加进来" } else { "没有匹配的主机，换个关键字或清空筛选" },
        );
        return;
    }

    // 列宽：按可用宽度决定显示哪几列
    let wide = card_rect.w >= 700.0;
    let mid = card_rect.w >= 520.0;
    let action_w = 202.0;
    let auth_w = if wide { 62.0 } else { 0.0 };
    let tag_w = if mid { 84.0 } else { 0.0 };
    let ep_w = (card_rect.w * 0.26).clamp(120.0, 220.0);
    let desc_w = (card_rect.w - ROW_PAD * 2.0 - action_w - auth_w - tag_w - ep_w - 24.0).max(80.0);

    let x0 = card_rect.x + ROW_PAD;
    let col_ep = x0 + desc_w + 12.0;
    let col_tag = col_ep + ep_w + 12.0;
    let col_auth = col_tag + tag_w;
    let col_action = card_rect.right() - ROW_PAD - action_w;

    let head_y = card_rect.y + 10.0;
    let hb = c.baseline_mid(head_y + 9.0, th::F_CAPTION, Family::Sans);
    c.text(x0, hb, "主机", th::F_CAPTION, Family::Sans, Weight::Semibold, th::rgb(th::TEXT_TERTIARY));
    c.text(col_ep, hb, "用户@地址:端口", th::F_CAPTION, Family::Sans, Weight::Semibold, th::rgb(th::TEXT_TERTIARY));
    if mid {
        c.text(col_tag, hb, "标签", th::F_CAPTION, Family::Sans, Weight::Semibold, th::rgb(th::TEXT_TERTIARY));
    }
    if wide {
        c.text(col_auth, hb, "认证", th::F_CAPTION, Family::Sans, Weight::Semibold, th::rgb(th::TEXT_TERTIARY));
    }
    let cnt = format!("{total} 台");
    let cw = c.measure(&cnt, th::F_CAPTION, Family::Sans, Weight::Regular);
    c.text(col_action + action_w - cw, hb, &cnt, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));

    // 视口高度必须用差值算：写成 card_rect.bottom() - HEAD_H 会少减起始 y，行会溢出卡片
    let view_top = card_rect.y + HEAD_H + 1.0;
    let viewport = Rect::new(card_rect.x, view_top, card_rect.w, (card_rect.bottom() - view_top).max(10.0));
    let content_h = total as f32 * ROW_H + 6.0;

    widgets::scroll_area(c, st, input, "servers", viewport, content_h, false, |c, st, offset| {
        for (i, item) in items.iter().enumerate() {
            let y = viewport.y + i as f32 * ROW_H - offset;
            if y + ROW_H < viewport.y - 2.0 || y > viewport.bottom() + 2.0 {
                continue; // 视窗外不画：几百行也不掉帧
            }
            let row = Rect::new(card_rect.x + 6.0, y, card_rect.w - 12.0, ROW_H);
            let wid = crate::ui::id(&format!("row/{}", item.0));
            let hovered = !input.mouse_outside && row.contains(input.mouse);
            let hov = st.springs.get(wid, if hovered { 1.0 } else { 0.0 }, 0.2, 1.0);
            if hov > 0.01 {
                c.rounded(row, th::RADIUS_ROW, th::alpha_black((9.0 * hov) as u8));
            }

            let cy = row.cy();
            let base = c.baseline_mid(cy, th::F_BODY, Family::Sans);
            let name = c.fonts().truncate(&item.1, th::F_BODY * c.scale(), Family::Sans, Weight::Regular, desc_w * c.scale());
            c.text(x0, base, &name, th::F_BODY, Family::Sans, Weight::Regular, th::rgb(th::TEXT));

            let ep = c.fonts().truncate(&item.2, 12.0 * c.scale(), Family::Mono, Weight::Regular, ep_w * c.scale());
            c.text(col_ep, base, &ep, 12.0, Family::Mono, Weight::Regular, th::rgb(th::TEXT_SECONDARY));

            if mid {
                let tw = c.measure(&item.3, th::F_CAPTION, Family::Sans, Weight::Regular) + 14.0;
                let pill = Rect::new(col_tag, cy - 9.0, tw.min(tag_w), 18.0);
                c.rounded(pill, 5.0, th::rgb(th::CHIP));
                c.text_left_mid(col_tag + 7.0, pill, &item.3, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_SECONDARY));
            }
            if wide {
                c.text(col_auth, c.baseline_mid(cy, th::F_CAPTION, Family::Sans), &item.4, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));
            }

            // 操作：编辑 / 测试 / 部署 / 删除。部署是这台工具的主用途，必须给到每行；
            // 删除始终保留——删不掉的主机比看不全信息更让人难受。
            let bw = 44.0;
            let bh = 26.0;
            let gap = 4.0;
            let del = Rect::new(col_action + action_w - bw, cy - bh * 0.5, bw, bh);
            let deploy = Rect::new(del.x - bw - gap, cy - bh * 0.5, bw, bh);
            let test = Rect::new(deploy.x - bw - gap, cy - bh * 0.5, bw, bh);
            let edit = Rect::new(test.x - bw - gap, cy - bh * 0.5, bw, bh);
            if widgets::button(c, st, input, &format!("edit/{}", item.0), edit, "编辑", widgets::BtnKind::Plain).clicked {
                actions.push(Action::EditHost(item.0));
            }
            if widgets::button(c, st, input, &format!("test/{}", item.0), test, "测试", widgets::BtnKind::Plain).clicked {
                if let Some(s) = servers.get(i) {
                    actions.push(Action::Test(s.clone()));
                }
            }
            if widgets::button(c, st, input, &format!("deploy/{}", item.0), deploy, "部署", widgets::BtnKind::Primary).clicked {
                actions.push(Action::AskDeploy(item.0));
            }
            if widgets::button(c, st, input, &format!("del/{}", item.0), del, "删除", widgets::BtnKind::Danger).clicked {
                actions.push(Action::AskDelete(item.0));
            }

            if i + 1 < total {
                c.hairline(
                    Rect::new(card_rect.x + ROW_PAD, row.bottom() - 0.5, card_rect.w - ROW_PAD * 2.0, 1.0),
                    th::alpha_black(18),
                );
            }
        }
    });

    // 表头分隔线画在滚动内容之后：行从下面滑过时被这条线压住，不会看起来和表头粘在一起
    c.hairline(
        Rect::new(card_rect.x + ROW_PAD, card_rect.y + HEAD_H - 0.5, card_rect.w - ROW_PAD * 2.0, 1.0),
        th::alpha_black(26),
    );
}
