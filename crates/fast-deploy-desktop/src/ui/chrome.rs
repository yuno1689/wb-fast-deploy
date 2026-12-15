//! 窗口外壳：顶栏（标记 / 标题 / 分段控件 / 忙碌态）与状态栏。

use fast_deploy_core::config;

use crate::app::{App, Page};
use crate::paint::{Canvas, Rect};
use crate::text::{Family, Weight};
use crate::theme as th;
use crate::ui::{widgets, Action, Input, UiState};

pub fn titlebar(
    c: &mut Canvas,
    st: &mut UiState,
    app: &mut App,
    input: &Input,
    r: Rect,
    _actions: &mut Vec<Action>,
) {
    // 顶栏比内容区亮一档，加一条发丝线分隔内容，形成"材质层"
    c.fill(r, th::alpha_white(190));
    c.hairline(Rect::new(r.x, r.bottom() - 1.0 / c.scale(), r.w, 1.0), th::alpha_black(20));

    // 应用标记
    let mark = Rect::new(r.x + th::PAD, r.cy() - 15.0, 30.0, 30.0);
    c.rounded(mark, 9.0, th::rgb(th::ACCENT));
    c.text_center(mark, "FD", 11.5, Family::Sans, Weight::Semibold, th::rgb(0xFFFFFF));

    // 单行标题 + 副标题（同一基线，靠字重和颜色分层）
    let tx = mark.right() + 12.0;
    let base = c.baseline_mid(r.cy(), th::F_TITLE, Family::Sans);
    c.text(tx, base, "Fast Deploy", th::F_TITLE, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));
    let title_w = c.measure("Fast Deploy", th::F_TITLE, Family::Sans, Weight::Semibold);
    let s = config::stats(&app.cfg);
    let sub = format!("{} 台主机 · {} 个配置", s.servers, s.profiles);
    // 宽窗口才显示副标题；窄了分段控件会贴过来，让它静默让位
    if r.w > 900.0 {
        c.text(
            tx + title_w + 10.0,
            base,
            &sub,
            th::F_CAPTION,
            Family::Sans,
            Weight::Regular,
            th::rgb(th::TEXT_TERTIARY),
        );
    }

    // 分段控件：四页（主机 / 命令 / 上传 / 输出）。窄窗口让标题副标题让位，
    // 保证四段都点得到——功能入口被挤没了比标题好看重要。
    let seg_w = 240.0_f32.min(r.w - 120.0);
    let seg_h = 30.0;
    let center_x = (r.w - seg_w) * 0.5;
    let min_x = tx + title_w + 10.0;
    let seg_x = center_x.max(min_x).min(r.right() - th::PAD - seg_w - 20.0).max(mark.right() + 8.0);
    let seg_rect = Rect::new(seg_x, r.cy() - seg_h * 0.5, seg_w, seg_h);
    let page = app.page;
    let hit = widgets::segmented(
        c,
        st,
        input,
        "tabbar",
        seg_rect,
        &["主机", "命令", "上传", "输出"],
        match page {
            Page::Dashboard => 0,
            Page::Commands => 1,
            Page::Profiles => 2,
            Page::Console => 3,
        },
    );
    if let Some(i) = hit {
        app.page = match i {
            0 => Page::Dashboard,
            1 => Page::Commands,
            2 => Page::Profiles,
            _ => Page::Console,
        };
    }

    // 忙碌态：旋转指示 + 文字
    if app.busy {
        let label = "执行中";
        let w = c.measure(label, th::F_CAPTION, Family::Sans, Weight::Regular);
        let x = r.right() - th::PAD - w;
        c.text_left_mid(x, r, label, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::ORANGE));
        widgets::spinner(c, st, (x - 12.0, r.cy()), 6.0, th::rgb(th::ORANGE));
    }
}

pub fn statusbar(c: &mut Canvas, app: &App, r: Rect) {
    c.fill(r, th::alpha_white(150));
    c.hairline(r, th::alpha_black(20));

    let s = config::stats(&app.cfg);
    let text = format!("主机 {} · 配置 {} · 命令 {} · 分组 {}", s.servers, s.profiles, s.commands, s.groups);
    let base = c.baseline_mid(r.cy(), th::F_CAPTION, Family::Sans);
    c.text(r.x + th::PAD, base, &text, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));
    let mut x = r.x + th::PAD + c.measure(&text, th::F_CAPTION, Family::Sans, Weight::Regular) + 18.0;

    if let Some((msg, level)) = &app.notice {
        let dot = th::level_color(*level);
        c.circle((x + 2.0, r.cy()), 2.6, dot);
        x += 12.0;
        let room = (r.right() - th::PAD - x - 240.0).max(80.0);
        let shown = c.fonts().truncate(msg, th::F_CAPTION * c.scale(), Family::Sans, Weight::Regular, room * c.scale());
        c.text(x, base, &shown, th::F_CAPTION, Family::Sans, Weight::Regular, dot);
    }

    // 右侧：配置文件路径（次要信息，永远退到背景）
    let path = app.store.path().display().to_string();
    let room = (r.w * 0.42).max(120.0);
    let shown = c.fonts().truncate(&path, 10.5 * c.scale(), Family::Sans, Weight::Regular, room * c.scale());
    let w = c.measure(&shown, 10.5, Family::Sans, Weight::Regular);
    c.text_left_mid(r.right() - th::PAD - w, r, &shown, 10.5, Family::Sans, Weight::Regular, th::alpha_black(90));
}
