//! 界面层：立即模式 + 弹簧状态。
//!
//! 每帧从 App 状态重算整棵树（几十台主机的量级，重算比维护增量状态更不容易漂移），
//! 唯一跨帧保留的是"物理量"：弹簧位置、滚动位移与速度、按下的控件、键盘焦点。

pub mod chrome;
pub mod commands;
pub mod console;
pub mod dashboard;
pub mod dialog;
pub mod lists;
pub mod profiles;
pub mod widgets;

use std::collections::HashMap;

use crate::anim::Springs;
use crate::app::{App, Page};
use fast_deploy_core::SshServer;
use crate::paint::{Canvas, Rect};
use crate::theme as th;

/// 一帧的输入快照。事件由 Shell 收，画之前取一次，画完清掉一次性标志。
#[derive(Clone, Debug)]
pub struct Input {
    pub mouse: (f32, f32),
    pub mouse_down: bool,
    pub pressed: bool,
    pub released: bool,
    pub mouse_outside: bool,
    /// (x, y) 逻辑像素
    pub scroll: (f32, f32),
    /// 滚轮（按行）还是触摸板（按像素）：前者直接位移，后者给动量
    pub scroll_lines: bool,
    pub dt: f32,
    /// 当前修饰键状态：带 Ctrl/Alt 的按键不落进输入框
    pub mods: winit::keyboard::ModifiersState,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            mouse: (-100.0, -100.0),
            mouse_down: false,
            pressed: false,
            released: false,
            mouse_outside: true,
            scroll: (0.0, 0.0),
            scroll_lines: true,
            dt: 1.0 / 60.0,
            mods: winit::keyboard::ModifiersState::empty(),
        }
    }
}

/// 界面动作：会改文件/起线程的事情交回 Shell 执行，画的过程中不碰副作用
#[derive(Debug)]
pub enum Action {
    Test(SshServer),
    /// 打开删除确认
    AskDelete(u32),
    NewHost,
    EditHost(u32),
    NewCommand,
    EditCommand(u32),
    AskDeleteCommand(u32),
    NewProfile,
    EditProfile(u32),
    AskDeleteProfile(u32),
    Reload,
    ExportConfig,
    ImportConfig,
    ClearLogs,
    /// 打开部署对话框（选上传配置）
    AskDeploy(u32),
    /// 运行一条命令
    RunCommand(u32),
    /// 自检（完整）；conn_only=true 时只做连通性复测
    Diagnose { conn_only: bool },
    /// 修复授权 / ssh 路径说明
    FixPerms,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Response {
    pub clicked: bool,
    pub hovered: bool,
    pub pressed: bool,
}

pub struct UiState {
    pub springs: Springs,
    pub pressed: Option<u64>,
    pub consumed_press: bool,
    pub scrolls: HashMap<u64, widgets::Scroll>,
    pub log_cache: console::LogCache,
    pub time: f32,
    pub dt: f32,
    pub caret_phase: f32,
    /// 当前弹窗的身份：换了弹窗要重新起弹，同一个弹窗不能每帧重置
    pub sheet_key: Option<u64>,
    /// 弹窗开着的最后一份像素：关闭时用它做淡出（立即模式下内容已销毁，只剩像素）
    pub sheet_snap: Option<crate::paint::Snapshot>,
    /// 正在淡出的弹窗残影
    pub ghost: Option<Ghost>,
    /// 上一帧的页面：切换页面时内容淡入（Apple 的页面切换不是硬切）
    pub page_key: Option<Page>,
    /// 毛玻璃缓存：弹窗开着时背后是静态的，模糊只需算一次，每帧只贴回
    pub blur_key: Option<u64>,
    pub blur_snap: Option<crate::paint::Snapshot>,
}

/// 离场残影：Apple 的出入场要对称，入场是位移+淡入，离场就位移+淡出
pub struct Ghost {
    pub snap: crate::paint::Snapshot,
    /// 0 → 1 淡出进度
    pub t: f32,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            springs: Springs::default(),
            pressed: None,
            consumed_press: false,
            scrolls: HashMap::new(),
            log_cache: console::LogCache::default(),
            time: 0.0,
            dt: 1.0 / 60.0,
            caret_phase: 0.0,
            sheet_key: None,
            sheet_snap: None,
            ghost: None,
            page_key: None,
            blur_key: None,
            blur_snap: None,
        }
    }
}

impl UiState {
    /// 还有没有东西在动（决定要不要继续要帧）
    pub fn animating(&self) -> bool {
        self.springs.is_active()
            || self.scrolls.values().any(|s| s.moving())
            || self.ghost.is_some()
    }
}

/// 控件 id：字符串键做 FNV-1a，稳定且不用自己维护计数器
pub fn id(key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// 命中测试 + 按下/抬起配对
pub fn interact(st: &mut UiState, key: u64, r: Rect, input: &Input) -> Response {
    let hovered = !input.mouse_outside && r.contains(input.mouse);
    if hovered && input.pressed {
        st.pressed = Some(key);
        st.consumed_press = true;
    }
    let pressed = st.pressed == Some(key) && input.mouse_down;
    let clicked = st.pressed == Some(key) && input.released && hovered;
    if input.released && st.pressed == Some(key) {
        st.pressed = None;
    }
    Response { clicked, hovered, pressed }
}

pub fn frame(c: &mut Canvas, st: &mut UiState, app: &mut App, input: &mut Input) -> Vec<Action> {
    st.dt = input.dt.clamp(0.0, 0.1);
    st.time += st.dt;
    st.caret_phase += st.dt;
    st.consumed_press = false;
    st.springs.advance(st.dt);
    app.tick();

    // 系统级无障碍：高对比度在光栅层统一生效，控件不用各自判断
    c.set_contrast(crate::a11y::prefs().high_contrast);

    c.background(th::rgb(th::BG_TOP), th::rgb(th::BG_BOTTOM));
    let (w, h) = c.size();
    let mut actions = Vec::new();

    let title = Rect::new(0.0, 0.0, w, th::TOOLBAR_H);
    let status_h = th::STATUSBAR_H.min(h * 0.2);
    let content = Rect::new(0.0, title.h, w, (h - title.h - status_h).max(0.0));
    let status = Rect::new(0.0, content.bottom(), w, status_h);

    chrome::titlebar(c, st, app, input, title, &mut actions);

    let modal = app.modal_open();
    // 弹窗从"有"变"无"的那一帧，把它最后的样子留下来做淡出
    if modal {
        st.ghost = None;
    } else if let Some(snap) = st.sheet_snap.take() {
        st.ghost = Some(Ghost { snap, t: 0.0 });
        // 关掉弹窗就丢掉模糊缓存：下次打开时背后的内容可能已经变了
        st.blur_key = None;
        st.blur_snap = None;
    }
    // 对话框打开时页面层不该拿到点击/悬停：临时把鼠标标记成"在窗口外"，
    // 底下按钮就不会被误触，也不用给每个控件加 enabled 开关
    let page_outside = input.mouse_outside;
    if modal {
        input.mouse_outside = true;
    }
    let page = app.page;
    // 页面切换不做硬切：新页面用 MOVE 弹簧（0.4s 临界阻尼）淡入。
    // 用弹簧而不是定时器，所以切到一半再切回去时，是从当前透明度继续，不会闪。
    let fid = id("page/fade");
    if st.page_key != Some(page) {
        st.page_key = Some(page);
        st.springs.seed(
            fid,
            if crate::a11y::prefs().reduced_motion { 1.0 } else { 0.0 },
            th::SPRING_MOVE.0,
            th::SPRING_MOVE.1,
        );
    }
    let fade = st.springs.get(fid, 1.0, th::SPRING_MOVE.0, th::SPRING_MOVE.1);
    c.set_alpha(fade);

    let body = Rect::new(content.x, content.y, content.w, content.h);
    match page {
        Page::Dashboard => dashboard::draw(c, st, app, input, body, &mut actions),
        Page::Commands => commands::draw(c, st, app, input, body, &mut actions),
        Page::Profiles => profiles::draw(c, st, app, input, body, &mut actions),
        Page::Console => console::draw(c, st, app, input, body, &mut actions),
    }
    c.set_alpha(1.0);
    if modal {
        input.mouse_outside = page_outside;
        dialog::draw(c, st, app, input, body);
    }

    chrome::statusbar(c, app, status);

    // 离场残影：遮罩跟着一起退，否则底下的页面会"啪"一下变亮
    if let Some(g) = st.ghost.as_mut() {
        let left = (1.0 - g.t).clamp(0.0, 1.0);
        c.fill(body, th::alpha_black((th::SCRIM_ALPHA * left) as u8));
        c.draw_snapshot(&g.snap, th::SHEET_RISE * g.t * 0.5, left);
        g.t += st.dt / th::SHEET_EXIT.max(0.01);
        if g.t >= 1.0 {
            st.ghost = None;
        }
    }

    // 点在空白处：收掉键盘焦点（跟 macOS 点空白丢焦点一致）
    if input.pressed && !st.consumed_press && app.search_focus {
        app.search_focus = false;
        app.preedit = None;
    }

    input.pressed = false;
    input.released = false;
    input.scroll = (0.0, 0.0);
    actions
}

/// 内容区通用卡片：白底、14 圆角、6% 发丝边、极淡外晕
pub fn card(c: &mut Canvas, r: Rect) {
    c.halo(r, th::RADIUS_CARD, 2.0, th::alpha_black(10));
    c.rounded(r, th::RADIUS_CARD, th::rgb(th::CARD));
    c.border(r, th::RADIUS_CARD, th::alpha_black(16));
}

/// 空态提示：图标位只用一个圆角方块，不画花哨图形
pub fn empty_state(c: &mut Canvas, r: Rect, title: &str, hint: &str) {
    let box_w = 48.0;
    let bx = r.cx() - box_w * 0.5;
    let by = r.cy() - 44.0;
    c.rounded(Rect::new(bx, by, box_w, box_w), 14.0, th::rgb(th::FIELD));
    // 三条横线暗示"列表为空"
    for i in 0..3 {
        let y = by + 16.0 + i as f32 * 6.0;
        c.rounded(Rect::new(bx + 14.0, y, box_w - 28.0, 2.0), 1.0, th::alpha_black(30));
    }
    c.text_center(
        Rect::new(r.x, by + box_w + 14.0, r.w, 20.0),
        title,
        th::F_BODY,
        crate::text::Family::Sans,
        crate::text::Weight::Semibold,
        th::rgb(th::TEXT),
    );
    c.text_center(
        Rect::new(r.x, by + box_w + 34.0, r.w, 18.0),
        hint,
        th::F_CAPTION,
        crate::text::Family::Sans,
        crate::text::Weight::Regular,
        th::rgb(th::TEXT_TERTIARY),
    );
}
