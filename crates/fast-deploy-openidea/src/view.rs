//! 工具窗口的**非消息类**视图事件兜底。
//!
//! 面板本身是 `Body::Html` 单页（见 [`crate::webui`]），日常交互全部走消息桥。
//! 这里只保留宿主仍可能派发的结构化事件（按钮/选中/双击/展开），
//! 让面板在极端情况下（页面脚本挂掉）也不至于完全没有响应。

use crate::Main;
use openidea_plugin::views::ViewEvent;
use openidea_plugin::{host, Error, Invocation};

/// 树的 key → 实体（命令面板 deploy-selected 等仍按此解析选中项）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Group(String),
    Server(u32),
    Profile(u32),
    Command(u32),
}

impl Node {
    pub fn parse(key: &str) -> Option<Node> {
        let (kind, rest) = key.split_once(':')?;
        match kind {
            "group" => Some(Node::Group(rest.to_string())),
            "server" => rest.parse().ok().map(Node::Server),
            "profile" => rest.parse().ok().map(Node::Profile),
            "command" => rest.parse().ok().map(Node::Command),
            _ => None,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Node::Group(_) => "分组",
            Node::Server(_) => "服务器",
            Node::Profile(_) => "上传配置",
            Node::Command(_) => "命令",
        }
    }
}

/// 处理选中/展开/按钮事件
pub fn handle(m: &mut Main, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
    if view != crate::VIEW_ID {
        return Ok(());
    }
    match event {
        ViewEvent::Button(btn) => {
            if btn == "more" {
                let _ = m.more_menu(ctx)?;
            } else if btn == "edit" || btn == "delete" {
                // 作用在选中项上
                let key = m.selected_key();
                match Node::parse(key.as_deref().unwrap_or("")) {
                    Some(node) => {
                        let _ = m.dispatch_node_action(&btn, node, ctx)?;
                    }
                    None => {
                        return Err(Error::Invalid("请先在树里选中一个条目".into()));
                    }
                }
            } else {
                let _ = m.exec(&btn, ctx)?;
            }
        }
        ViewEvent::Select(key) => {
            m.set_selected(Some(key));
        }
        ViewEvent::Activate(key) => {
            // 双击 = 编辑该条目
            if let Some(node) = Node::parse(&key) {
                let _ = m.dispatch_node_action("edit", node, ctx)?;
            }
        }
        ViewEvent::Expand(key) | ViewEvent::Collapse(key) => {
            m.set_selected(Some(key));
        }
        _ => {}
    }
    host::refresh_view(crate::VIEW_ID);
    Ok(())
}
