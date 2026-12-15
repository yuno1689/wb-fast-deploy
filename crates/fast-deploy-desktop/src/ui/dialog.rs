//! 对话框：新建/编辑主机表单 + 删除确认。
//!
//! 打开时页面层收不到点击（由 `ui::frame` 屏蔽），键盘也整体交给这里，
//! 避免"底层按钮被误触"这类经典弹窗事故。

use fast_deploy_core::AuthType;

use crate::app::{App, Field};
use crate::paint::{Canvas, Rect};
use crate::text::{Family, Weight};
use crate::theme as th;
use crate::ui::widgets::{self, BtnKind, FieldSpec};
use crate::ui::{card, Input, UiState};

const ROW_H: f32 = 38.0;
/// 带说明文字的行要多留 16px，否则说明会压到下一行/被底栏裁掉
const HINT_H: f32 = 16.0;
const LABEL_W: f32 = 78.0;
const FOOT_H: f32 = 54.0;
const HEAD_H: f32 = 46.0;

/// 表单行：标签 + 输入框 + 说明
struct Row {
    field: Field,
    label: &'static str,
    placeholder: &'static str,
    hint: Option<&'static str>,
}

fn row_h(row: &Row) -> f32 {
    if row.hint.is_some() {
        ROW_H + HINT_H
    } else {
        ROW_H
    }
}

const ROWS: [Row; 9] = [
    Row { field: Field::Ip, label: "IP", placeholder: "10.0.0.1", hint: None },
    Row { field: Field::Port, label: "端口", placeholder: "22", hint: None },
    Row { field: Field::User, label: "用户", placeholder: "root", hint: None },
    Row { field: Field::Password, label: "密码", placeholder: "只存在本机配置里", hint: None },
    Row { field: Field::Pem, label: "私钥", placeholder: "~/.ssh/id_rsa", hint: None },
    Row { field: Field::Phrase, label: "密码短语", placeholder: "私钥带口令时填", hint: None },
    Row { field: Field::Tag, label: "标签", placeholder: "测试 / 生产", hint: None },
    Row { field: Field::Desc, label: "描述", placeholder: "生产-订单服务", hint: None },
    Row { field: Field::ExitCode, label: "退出代码", placeholder: "0", hint: Some("判定命令成功的退出码，默认 0") },
];

/// 弹窗身份：同一类弹窗换内容（比如换一台主机编辑）要重新起弹，同内容持续时不重启
fn modal_key(app: &App) -> Option<u64> {
    if let Some(c) = &app.confirm {
        return Some(crate::ui::id(&format!("confirm/{}/{}", c.id, c.title)));
    }
    if app.host_form.is_some() {
        return Some(crate::ui::id("form/host"));
    }
    if let Some(f) = &app.simple_form {
        return Some(crate::ui::id(&format!("form/simple/{}/{}/{}", f.kind as u8, f.id, f.title)));
    }
    if let Some(p) = &app.deploy_pick {
        return Some(crate::ui::id(&format!("pick/{}", p.host_label)));
    }
    if app.diag_view.is_some() {
        return Some(crate::ui::id("diag"));
    }
    None
}

/// 入场进度 0→1：新弹窗用 0 起手，走 Apple 的 sheet 弹簧（0.3s / 阻尼 0.8）
fn sheet_progress(st: &mut UiState, key: u64) -> f32 {
    let sid = crate::ui::id("sheet/enter");
    if crate::a11y::prefs().reduced_motion {
        // 减弱动效：不做过渡，直接到位
        st.sheet_key = Some(key);
        st.springs.seed(sid, 1.0, th::SPRING_SHEET.0, th::SPRING_SHEET.1);
        return 1.0;
    }
    if st.sheet_key != Some(key) {
        st.sheet_key = Some(key);
        st.springs.seed(sid, 0.0, th::SPRING_SHEET.0, th::SPRING_SHEET.1);
    }
    st.springs.get(sid, 1.0, th::SPRING_SHEET.0, th::SPRING_SHEET.1)
}

pub fn draw(c: &mut Canvas, st: &mut UiState, app: &mut App, input: &Input, area: Rect) {
    let Some(key) = modal_key(app) else { return };
    let m = sheet_progress(st, key);
    let dy = (1.0 - m) * th::SHEET_RISE;
    let prefs = crate::a11y::prefs();

    // 材质：先把背后的界面真正模糊掉，再盖一层半透明白——这才叫毛玻璃。
    // 系统关掉"透明效果"时退化成实色遮罩，不糊、不闪、文字照样读得清。
    if m > 0.01 {
        if prefs.reduce_transparency {
            c.fill(area, th::alpha_black((th::SCRIM_ALPHA * 1.7 * m).min(255.0) as u8));
        } else {
            // 弹窗开着时背后的页面是冻结的（点击被屏蔽），所以"模糊 + 材质"只合成一次，
            // 每帧只把它按入场进度贴一次（一次带透明度的 blit）。
            // 三次全屏光栅换成一次 blit，是入场动画能保持流畅的关键。
            if st.blur_key != Some(key) {
                c.backdrop_blur(area, 8, 2);
                c.fill(area, th::alpha_white(th::MATERIAL_ALPHA));
                c.fill(area, th::alpha_black((th::SCRIM_ALPHA * 0.55) as u8));
                st.blur_snap = c.snapshot(area, 0.0);
                st.blur_key = Some(key);
            }
            if let Some(snap) = &st.blur_snap {
                c.draw_snapshot(snap, 0.0, m);
            }
        }
    }

    // 整层透明度跟着入场进度一起走：内容不"啪"地出现
    c.set_alpha(m);
    let sheet = if let Some(confirm) = &app.confirm {
        let (title, body) = (confirm.title.clone(), confirm.body.clone());
        Some(confirm_dialog(c, st, app, input, area, &title, &body, dy))
    } else if app.host_form.is_some() {
        Some(host_dialog(c, st, app, input, area, dy))
    } else if app.simple_form.is_some() {
        Some(simple_dialog(c, st, app, input, area, dy))
    } else if app.deploy_pick.is_some() {
        Some(deploy_pick_dialog(c, st, app, input, area, dy))
    } else if app.diag_view.is_some() {
        Some(diag_dialog(c, st, app, input, area, dy))
    } else {
        None
    };
    c.set_alpha(1.0);

    // 留一份像素：关闭后靠它做淡出（立即模式下内容已经不在状态里了）
    st.sheet_snap = sheet.and_then(|r| c.snapshot(r, th::RADIUS_CARD));
}

/// 部署选择：列出主机下的上传配置，点选后执行完整部署流。
fn deploy_pick_dialog(
    c: &mut Canvas,
    st: &mut UiState,
    app: &mut App,
    input: &Input,
    area: Rect,
    dy: f32,
) -> Rect {
    let Some(pick) = app.deploy_pick.clone() else { return Rect::default() };
    let w = (area.w - 48.0).min(460.0);
    let row_h = 40.0;
    let head_h = 58.0;
    let foot_h = 54.0;
    let h = (head_h + pick.items.len() as f32 * (row_h + 6.0) + foot_h).min(area.h - 40.0).max(200.0);
    let sheet = Rect::new(area.cx() - w * 0.5, area.cy() - h * 0.5, w, h).shifted(dy);
    card(c, sheet);

    let hb = c.baseline_mid(sheet.y + 26.0, th::F_TITLE, Family::Sans);
    c.text(sheet.x + 20.0, hb, "选择要部署的配置", th::F_TITLE, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));
    let sub = format!("主机：{}", pick.host_label);
    c.text_left_mid(
        sheet.x + 20.0,
        Rect::new(sheet.x + 20.0, sheet.y + 40.0, sheet.w - 40.0, 18.0),
        &sub,
        th::F_CAPTION,
        Family::Sans,
        Weight::Regular,
        th::rgb(th::TEXT_TERTIARY),
    );
    c.hairline(Rect::new(sheet.x + 20.0, sheet.y + head_h - 4.0, sheet.w - 40.0, 1.0), th::alpha_black(14));

    let list_top = sheet.y + head_h + 4.0;
    let list_bottom = sheet.bottom() - foot_h;
    let mut clicked: Option<usize> = None;
    for (i, (_, name)) in pick.items.iter().enumerate() {
        let y = list_top + i as f32 * (row_h + 6.0);
        if y + row_h > list_bottom {
            break;
        }
        let r = Rect::new(sheet.x + 20.0, y, sheet.w - 40.0, row_h);
        let active = i == pick.selected;
        c.rounded(r, th::RADIUS_ROW, if active { th::alpha(th::ACCENT, 31) } else { th::rgb(th::FIELD) });
        if active {
            c.border(r, th::RADIUS_ROW, th::alpha_black(30));
        }
        c.text_left_mid(r.x + 14.0, r, name, th::F_BODY, Family::Sans, Weight::Regular, th::rgb(th::TEXT));
        if widgets::button(c, st, input, &format!("deploy-pick/{i}"), r, "", widgets::BtnKind::Plain).clicked {
            clicked = Some(i);
        }
    }
    if let Some(i) = clicked {
        if let Some(p) = app.deploy_pick.as_mut() {
            p.selected = i;
        }
        app.deploy_pick_confirm();
        return sheet;
    }

    let bh = 30.0;
    let by = sheet.bottom() - foot_h + 12.0;
    let cancel = Rect::new(sheet.right() - 20.0 - 62.0, by, 62.0, bh);
    let ok = Rect::new(cancel.x - 8.0 - 76.0, by, 76.0, bh);
    if widgets::button(c, st, input, "deploy-pick/cancel", cancel, "取消", BtnKind::Plain).clicked {
        app.deploy_pick = None;
        return sheet;
    }
    if widgets::button(c, st, input, "deploy-pick/ok", ok, "部署", BtnKind::Primary).clicked {
        app.deploy_pick_confirm();
    }
    sheet
}

/// 诊断结果：把自检/复测的每一行原文展示出来，可滚动关闭。
fn diag_dialog(c: &mut Canvas, st: &mut UiState, app: &mut App, input: &Input, area: Rect, dy: f32) -> Rect {
    let Some(view) = app.diag_view.clone() else { return Rect::default() };
    let w = (area.w - 48.0).min(620.0);
    let h = (area.h - 48.0).min(460.0);
    let sheet = Rect::new(area.cx() - w * 0.5, area.cy() - h * 0.5, w, h).shifted(dy);
    card(c, sheet);

    let head_h = 52.0;
    let foot_h = 54.0;
    let hb = c.baseline_mid(sheet.y + 28.0, th::F_TITLE, Family::Sans);
    c.text(sheet.x + 20.0, hb, &view.title, th::F_TITLE, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));
    c.hairline(Rect::new(sheet.x, sheet.y + head_h - 0.5, sheet.w, 1.0), th::alpha_black(18));

    let viewport = Rect::new(sheet.x + 12.0, sheet.y + head_h + 4.0, sheet.w - 24.0, (h - head_h - foot_h - 8.0).max(20.0));
    let lh = 17.0;
    let content_h = view.lines.len() as f32 * lh + 8.0;
    widgets::scroll_area(c, st, input, "diag", viewport, content_h, false, |c, _st, offset| {
        for (i, line) in view.lines.iter().enumerate() {
            let y = viewport.y + i as f32 * lh - offset;
            if y + lh < viewport.y || y > viewport.bottom() {
                continue;
            }
            c.text(viewport.x + 8.0, y + lh - 4.0, line, 12.0, Family::Mono, Weight::Regular, th::rgb(th::TEXT_SECONDARY));
        }
    });

    let bh = 30.0;
    let by = sheet.bottom() - foot_h + 12.0;
    let close = Rect::new(sheet.right() - 20.0 - 76.0, by, 76.0, bh);
    if widgets::button(c, st, input, "diag/close", close, "关闭", BtnKind::Plain).clicked {
        app.close_diag();
    }
    sheet
}

/// 命令 / 上传配置共用的表单对话框：标签 + 输入框列表 + 保存/取消。
fn simple_dialog(c: &mut Canvas, st: &mut UiState, app: &mut App, input: &Input, area: Rect, dy: f32) -> Rect {
    let Some(form) = &app.simple_form else { return Rect::default() };
    let title = form.title.clone();
    let err = form.err.clone();
    let rows = form.fields.clone();
    let focus = form.focus;
    let n = rows.len();

    let w = (area.w - 48.0).min(520.0);
    let h = HEAD_H + n as f32 * ROW_H + HINT_H + FOOT_H;
    let sheet = Rect::new(area.cx() - w * 0.5, area.cy() - h * 0.5, w, h).shifted(dy);
    card(c, sheet);

    let hb = c.baseline_mid(sheet.y + HEAD_H * 0.5, th::F_TITLE, Family::Sans);
    c.text(sheet.x + 20.0, hb, &title, th::F_TITLE, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));
    c.hairline(
        Rect::new(sheet.x + 20.0, sheet.y + HEAD_H, sheet.w - 40.0, 1.0),
        th::alpha_black(14),
    );

    let cx = sheet.x + 20.0 + LABEL_W;
    let cw = sheet.w - 40.0 - LABEL_W;
    let mut y = sheet.y + HEAD_H + 8.0;
    for (i, (label, value, placeholder)) in rows.iter().enumerate() {
        let lb = c.baseline_mid(y + ROW_H * 0.5, th::F_BODY, Family::Sans);
        c.text(sheet.x + 20.0, lb, label, th::F_BODY, Family::Sans, Weight::Regular, th::rgb(th::TEXT_SECONDARY));
        let r = Rect::new(cx, y + 4.0, cw, ROW_H - 8.0);
        let resp = widgets::text_input(
            c,
            st,
            input,
            &format!("simple/{i}"),
            r,
            FieldSpec {
                text: value,
                placeholder,
                focused: i == focus,
                enabled: true,
                masked: false,
                preedit: "",
            },
        );
        if resp.clicked {
            if let Some(f) = app.simple_form.as_mut() {
                f.focus = i;
            }
        }
        y += ROW_H;
    }

    if let Some(e) = &err {
        c.text_left_mid(
            sheet.x + 20.0,
            Rect::new(sheet.x + 20.0, y, sheet.w - 40.0, HINT_H),
            e,
            th::F_CAPTION,
            Family::Sans,
            Weight::Regular,
            th::rgb(th::RED),
        );
    }

    let by = sheet.bottom() - FOOT_H + 12.0;
    let bh = 30.0;
    let cancel = Rect::new(sheet.right() - 20.0 - 62.0, by, 62.0, bh);
    let ok = Rect::new(cancel.x - 8.0 - 76.0, by, 76.0, bh);
    if widgets::button(c, st, input, "simple/cancel", cancel, "取消", BtnKind::Plain).clicked {
        app.simple_cancel();
        return sheet;
    }
    if widgets::button(c, st, input, "simple/save", ok, "保存", BtnKind::Primary).clicked {
        app.simple_submit();
    }
    sheet
}

fn confirm_dialog(
    c: &mut Canvas,
    st: &mut UiState,
    app: &mut App,
    input: &Input,
    area: Rect,
    title: &str,
    body: &str,
    dy: f32,
) -> Rect {
    let w = (area.w - 48.0).min(420.0);
    let h = 176.0;
    let sheet = Rect::new(area.cx() - w * 0.5, area.cy() - h * 0.5, w, h).shifted(dy);
    card(c, sheet);

    let hb = c.baseline_mid(sheet.y + 30.0, th::F_TITLE, Family::Sans);
    c.text(sheet.x + 20.0, hb, title, th::F_TITLE, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));

    // 正文按宽度软换行：文案里有主机名，长短不定
    let max_w = sheet.w - 40.0;
    let mut line = String::new();
    let mut y = sheet.y + 56.0;
    for ch in body.chars() {
        line.push(ch);
        if c.measure(&line, th::F_BODY, Family::Sans, Weight::Regular) > max_w {
            line.pop();
            c.text(sheet.x + 20.0, c.baseline_mid(y, th::F_BODY, Family::Sans), &line, th::F_BODY, Family::Sans, Weight::Regular, th::rgb(th::TEXT_SECONDARY));
            y += 20.0;
            line.clear();
            line.push(ch);
        }
    }
    if !line.is_empty() {
        c.text(sheet.x + 20.0, c.baseline_mid(y, th::F_BODY, Family::Sans), &line, th::F_BODY, Family::Sans, Weight::Regular, th::rgb(th::TEXT_SECONDARY));
    }

    let bh = 28.0;
    let by = sheet.bottom() - bh - 16.0;
    let cancel = Rect::new(sheet.right() - 20.0 - 76.0, by, 76.0, bh);
    let ok = Rect::new(cancel.x - 8.0 - 84.0, by, 84.0, bh);
    if widgets::button(c, st, input, "confirm/no", cancel, "取消", BtnKind::Plain).clicked {
        app.confirm_no();
        return sheet;
    }
    if widgets::button(c, st, input, "confirm/ok", ok, "删除", BtnKind::Danger).clicked {
        app.confirm_yes();
    }
    sheet
}

fn host_dialog(c: &mut Canvas, st: &mut UiState, app: &mut App, input: &Input, area: Rect, dy: f32) -> Rect {
    let rows = ROWS.iter().fold(0.0, |acc, r| acc + row_h(r)) + ROW_H; // +认证方式那一行
    let body_h = rows;
    let err_h = if app.host_form.as_ref().and_then(|f| f.err.as_ref()).is_some() { 22.0 } else { 0.0 };
    let needed = HEAD_H + body_h + err_h + FOOT_H + 12.0;
    let w = (area.w - 40.0).min(560.0);
    let h = (area.h - 32.0).min(needed).max(300.0);
    let sheet = Rect::new(area.cx() - w * 0.5, area.cy() - h * 0.5, w, h).shifted(dy);
    card(c, sheet);

    let editing = app.host_form.as_ref().map(|f| f.id != 0).unwrap_or(false);
    let title = if editing { "编辑主机" } else { "新增主机" };
    let hb = c.baseline_mid(sheet.y + 26.0, th::F_TITLE, Family::Sans);
    c.text(sheet.x + 20.0, hb, title, th::F_TITLE, Family::Sans, Weight::Semibold, th::rgb(th::TEXT));
    if editing {
        let idtext = format!("#{}", app.host_form.as_ref().map(|f| f.id).unwrap_or(0));
        c.text_left_mid(sheet.x + 84.0, Rect::new(sheet.x + 84.0, sheet.y + 14.0, 60.0, 24.0), &idtext, th::F_CAPTION, Family::Sans, Weight::Regular, th::rgb(th::TEXT_TERTIARY));
    }
    c.hairline(Rect::new(sheet.x, sheet.y + HEAD_H - 0.5, sheet.w, 1.0), th::alpha_black(18));

    let body_top = sheet.y + HEAD_H + 6.0;
    let body_bottom = sheet.bottom() - FOOT_H - err_h;
    let body = Rect::new(sheet.x, body_top, sheet.w, (body_bottom - body_top).max(40.0));

    let focus = app.host_form.as_ref().map(|f| f.focus).unwrap_or(Field::Ip);
    let auth = app.host_form.as_ref().map(|f| f.auth).unwrap_or(AuthType::PemPrivateKey);
    let preedit = app.preedit.clone().map(|(t, _)| t).unwrap_or_default();

    let mut clicked_field: Option<Field> = None;
    let mut new_auth: Option<AuthType> = None;

    let cx = sheet.x + 20.0 + LABEL_W;
    let cw = sheet.w - 20.0 * 2.0 - LABEL_W;
    let mut y = body.y + 4.0;

    // 窗口太矮时表单会被裁：裁在 body 边界内，别让行画到按钮上
    c.push_clip(body);
    for row in ROWS.iter() {
        // 认证方式排在「用户」之后：表单顺序要和用户的填写顺序一致
        if row.field == Field::Password {
            draw_auth_row(c, st, input, sheet, &mut y, cx, cw, auth, &mut new_auth);
        }
        let f = row.field;
        let enabled = f.enabled(auth);
        let r = Rect::new(cx, y + 5.0, cw, ROW_H - 10.0);
        let text = app.host_form.as_ref().map(|x| x.value(f).to_string()).unwrap_or_default();
        let spec = FieldSpec {
            text: &text,
            placeholder: row.placeholder,
            focused: focus == f && enabled,
            enabled,
            masked: f.masked(),
            preedit: if focus == f { &preedit } else { "" },
        };
        c.text_left_mid(
            sheet.x + 20.0,
            Rect::new(sheet.x + 20.0, r.y, LABEL_W - 8.0, r.h),
            row.label,
            th::F_BODY,
            Family::Sans,
            Weight::Regular,
            if enabled { th::rgb(th::TEXT_SECONDARY) } else { th::rgb(th::TEXT_TERTIARY) },
        );
        let resp = widgets::text_input(c, st, input, &format!("host/{f:?}"), r, spec);
        if resp.clicked && enabled {
            clicked_field = Some(f);
        }
        if let Some(hint) = row.hint {
            c.text_left_mid(
                sheet.x + 20.0,
                Rect::new(sheet.x + 20.0, r.bottom() + 1.0, sheet.w - 40.0, HINT_H),
                hint,
                th::F_CAPTION,
                Family::Sans,
                Weight::Regular,
                th::rgb(th::TEXT_TERTIARY),
            );
        }
        y += row_h(row);
    }
    c.pop_clip();

    // 焦点切换/认证切换在这里落地，避免画的时候借两个可变引用
    if let Some(f) = clicked_field {
        if let Some(form) = app.host_form.as_mut() {
            form.focus = f;
        }
        app.preedit = None;
    }
    if let Some(a) = new_auth {
        app.form_set_auth(a);
        app.preedit = None;
    }

    // 错误提示
    if let Some(err) = app.host_form.as_ref().and_then(|f| f.err.clone()) {
        let ey = body_bottom + 2.0;
        c.text_left_mid(
            sheet.x + 20.0,
            Rect::new(sheet.x + 20.0, ey, sheet.w - 40.0, 20.0),
            &format!("• {err}"),
            th::F_CAPTION,
            Family::Sans,
            Weight::Regular,
            th::rgb(th::RED),
        );
    }

    // 底部按钮
    let bh = 28.0;
    let by = sheet.bottom() - bh - 16.0;
    let cancel = Rect::new(sheet.right() - 20.0 - 72.0, by, 72.0, bh);
    let ok = Rect::new(cancel.x - 8.0 - 76.0, by, 76.0, bh);
    if widgets::button(c, st, input, "host/cancel", cancel, "取消", BtnKind::Plain).clicked {
        app.form_cancel();
        return sheet;
    }
    if widgets::button(c, st, input, "host/save", ok, "保存", BtnKind::Primary).clicked {
        app.form_submit();
        return sheet;
    }
    if editing {
        let dup = Rect::new(sheet.x + 20.0, by, 84.0, bh);
        if widgets::button(c, st, input, "host/dup", dup, "复制一份", BtnKind::Plain).clicked {
            app.host_duplicate();
        }
    }
    sheet
}

#[allow(clippy::too_many_arguments)]
fn draw_auth_row(
    c: &mut Canvas,
    st: &mut UiState,
    input: &Input,
    sheet: Rect,
    y: &mut f32,
    cx: f32,
    cw: f32,
    auth: AuthType,
    out: &mut Option<AuthType>,
) {
    let r = Rect::new(cx, *y + 5.0, cw.min(200.0), ROW_H - 10.0);
    c.text_left_mid(
        sheet.x + 20.0,
        Rect::new(sheet.x + 20.0, r.y, LABEL_W - 8.0, r.h),
        "认证方式",
        th::F_BODY,
        Family::Sans,
        Weight::Regular,
        th::rgb(th::TEXT_SECONDARY),
    );
    let sel = if auth == AuthType::Password { 0 } else { 1 };
    if let Some(i) = widgets::segmented(c, st, input, "host/auth", r, &["密码", "私钥"], sel) {
        *out = Some(if i == 0 { AuthType::Password } else { AuthType::PemPrivateKey });
    }
    *y += ROW_H;
}
