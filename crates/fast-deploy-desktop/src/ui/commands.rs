//! 命令页：列出配置里的所有命令，可新建 / 编辑 / 删除。
//! 命令归属于主机，行上标出所属主机，方便判断删掉会不会影响部署流程。

use fast_deploy_core::config;

use crate::app::App;
use crate::paint::{Canvas, Rect};
use crate::text::{Family, Weight};
use crate::theme as th;
use crate::ui::{lists, Action, Input, UiState};

pub fn draw(
    c: &mut Canvas,
    st: &mut UiState,
    app: &mut App,
    input: &Input,
    area: Rect,
    actions: &mut Vec<Action>,
) {
    // 先把行数据拷出来，避免画的时候还借着 app.cfg
    let rows: Vec<(u32, String, String, String)> = app
        .cfg
        .commands
        .iter()
        .map(|cmd| {
            let host = config::find_server(&app.cfg, cmd.ssh_id)
                .map(|s| s.description.clone())
                .unwrap_or_else(|| format!("主机 #{}", cmd.ssh_id));
            (cmd.id, cmd.title.clone(), host, cmd.summary())
        })
        .collect();

    lists::draw_list(
        c,
        st,
        input,
        area,
        "commands",
        "命令",
        rows.len(),
        "暂无命令",
        "点右上角「新建」加一条可在部署前后执行的命令",
        actions,
        Action::NewCommand,
        true,
        &[("名称", 180.0), ("所属主机", 200.0), ("命令预览", 240.0)],
        |c, st, input, row, i, actions| {
            let (id, title, host, summary) = &rows[i];
            let split = (row.w * 0.34).clamp(140.0, 220.0);
            lists::two_cols(c, row, title, host, split);
            // 三个按钮要 144px（44*3 + 间距），预览列按这个预留，不然会被按钮压住
            let btn_w = 144.0;
            let sx = row.x + split + (row.w - split - 16.0 - btn_w) * 0.42;
            let shown = c.fonts().truncate(
                summary,
                th::F_CAPTION * c.scale(),
                Family::Mono,
                Weight::Regular,
                (row.w - sx - 16.0 - btn_w) * c.scale(),
            );
            c.text_left_mid(
                sx,
                Rect::new(sx, row.y, (row.w - sx - 16.0 - btn_w).max(10.0), row.h),
                &shown,
                th::F_CAPTION,
                Family::Mono,
                Weight::Regular,
                th::rgb(th::TEXT_TERTIARY),
            );
            let (edit, run, del) = lists::row_buttons_run(c, st, input, &format!("cmd/{}", id), row);
            if edit {
                actions.push(Action::EditCommand(*id));
            }
            if run {
                actions.push(Action::RunCommand(*id));
            }
            if del {
                actions.push(Action::AskDeleteCommand(*id));
            }
        },
    );
}
