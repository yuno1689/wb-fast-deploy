//! 界面绘制：Dashboard（主机表）与 Console（日志）。
//! 每帧从 App 状态重算，不做增量更新——几十台主机的量级，够用且不会出现状态漂移。
//!
//! egui 0.38 起面板挂在根 `Ui` 上（`Panel::top(...).show(ui, ..)`），不再是 `CentralPanel::show(ctx, ..)`。

use egui::{Align, Color32, Layout, RichText, ScrollArea, Ui};

use crate::app::{App, Level, Page};

pub fn draw(ui: &mut Ui, app: &mut App) {
    app.tick();

    egui::Panel::top("tabs").show(ui, |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            for (page, label) in [(Page::Dashboard, "Dashboard"), (Page::Console, "Console")] {
                if ui.selectable_label(app.page == page, RichText::new(label).strong()).clicked() {
                    app.page = page;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if app.busy {
                    ui.label(RichText::new("执行中…").color(Color32::from_rgb(200, 120, 0)));
                    ui.spinner();
                }
            });
        });
        ui.add_space(4.0);
    });

    egui::Panel::bottom("status").show(ui, |ui| {
        ui.horizontal(|ui| {
            let s = fast_deploy_core::config::stats(&app.cfg);
            ui.label(format!(
                "主机 {} · 配置 {} · 命令 {} · 分组 {}",
                s.servers, s.profiles, s.commands, s.groups
            ));
            ui.separator();
            if let Some((msg, level)) = &app.notice {
                ui.label(RichText::new(msg).color(level_color(*level)));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(app.store.path().display().to_string()).weak().small());
            });
        });
    });

    egui::CentralPanel::default_margins().show(ui, |ui| match app.page {
        Page::Dashboard => dashboard(ui, app),
        Page::Console => console(ui, app),
    });
}

fn dashboard(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        ui.label("标签");
        let tags = app.tags();
        egui::ComboBox::from_id_salt("tagfilter")
            .selected_text(if app.tag.is_empty() { "全部".to_string() } else { app.tag.clone() })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut app.tag, String::new(), "全部");
                for t in tags {
                    ui.selectable_value(&mut app.tag, t.clone(), t);
                }
            });
        ui.label("搜索");
        ui.add(
            egui::TextEdit::singleline(&mut app.query)
                .hint_text("IP | Name | Desc")
                .desired_width(220.0),
        );
        if ui.button("清空").clicked() {
            app.query.clear();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("刷新").clicked() {
                app.reload();
            }
        });
    });
    ui.separator();

    let rows: Vec<_> = app.visible().into_iter().cloned().collect();
    let mut action: Option<Action> = None;

    if rows.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("暂无主机").weak());
        });
        return;
    }

    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("servers").num_columns(5).striped(true).spacing([12.0, 6.0]).show(ui, |ui| {
            for h in ["主机", "用户@地址:端口", "标签", "认证", "操作"] {
                ui.label(RichText::new(h).strong());
            }
            ui.end_row();

            for s in &rows {
                ui.label(if s.description.trim().is_empty() {
                    format!("#{}", s.id)
                } else {
                    s.description.clone()
                });
                ui.label(RichText::new(s.endpoint()).monospace());
                ui.label(if s.group().is_empty() { "未分组" } else { s.group() });
                ui.label(RichText::new(s.auth_type.label()).weak().small());
                ui.horizontal(|ui| {
                    if ui.button("测试").clicked() {
                        action = Some(Action::Test(s.clone()));
                    }
                    if ui.button("删除").clicked() {
                        action = Some(Action::Delete(s.id));
                    }
                });
                ui.end_row();
            }
        });
    });

    match action {
        Some(Action::Test(s)) => app.test_connection(s),
        Some(Action::Delete(id)) => app.delete_server(id),
        None => {}
    }
}

fn console(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        if ui.button("清空").clicked() {
            if let Ok(mut g) = app.logs.lock() {
                g.clear();
            }
        }
        ui.label(RichText::new("自检与部署输出").weak().small());
    });
    ui.separator();

    let lines = app.snapshot_logs();
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            for line in lines {
                ui.label(RichText::new(&line.text).monospace().color(level_color(line.level)));
            }
        });
}

fn level_color(level: Level) -> Color32 {
    match level {
        Level::Info => Color32::from_rgb(60, 60, 66),
        Level::Ok => Color32::from_rgb(20, 130, 70),
        Level::Warn => Color32::from_rgb(180, 110, 0),
        Level::Err => Color32::from_rgb(190, 40, 40),
    }
}

enum Action {
    Test(fast_deploy_core::SshServer),
    Delete(u32),
}
