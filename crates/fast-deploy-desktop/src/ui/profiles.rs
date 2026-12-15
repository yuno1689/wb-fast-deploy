//! 上传配置页：本地路径 → 远端目录的部署单元，可新建 / 编辑 / 删除。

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
    let rows: Vec<(u32, String, String, String)> = app
        .cfg
        .profiles
        .iter()
        .map(|p| {
            let host = config::find_server(&app.cfg, p.ssh_id)
                .map(|s| s.description.clone())
                .unwrap_or_else(|| format!("主机 #{}", p.ssh_id));
            let files = {
                let paths = p.local_paths();
                if paths.is_empty() {
                    "（未选文件）".to_string()
                } else if paths.len() == 1 {
                    paths[0].clone()
                } else {
                    format!("{} 等 {} 项", paths[0], paths.len())
                }
            };
            (p.id, p.name.clone(), host, files)
        })
        .collect();

    lists::draw_list(
        c,
        st,
        input,
        area,
        "profiles",
        "上传配置",
        rows.len(),
        "暂无上传配置",
        "点右上角「新建」定义要上传的文件与远端目录",
        actions,
        Action::NewProfile,
        false,
        &[("名称", 180.0), ("所属主机", 200.0), ("本地文件", 240.0)],
        |c, st, input, row, i, actions| {
            let (id, name, host, files) = &rows[i];
            let split = (row.w * 0.34).clamp(140.0, 220.0);
            lists::two_cols(c, row, name, host, split);
            let sx = row.x + split + (row.w - split - 16.0 - 96.0) * 0.42;
            let room = row.w - sx - 16.0 - 96.0;
            let shown = c.fonts().truncate(files, th::F_CAPTION * c.scale(), Family::Sans, Weight::Regular, room * c.scale());
            c.text_left_mid(
                sx,
                Rect::new(sx, row.y, room.max(10.0), row.h),
                &shown,
                th::F_CAPTION,
                Family::Sans,
                Weight::Regular,
                th::rgb(th::TEXT_TERTIARY),
            );
            let (edit, del) = lists::row_buttons(c, st, input, &format!("prof/{}", id), row);
            if edit {
                actions.push(Action::EditProfile(*id));
            }
            if del {
                actions.push(Action::AskDeleteProfile(*id));
            }
        },
    );
}
