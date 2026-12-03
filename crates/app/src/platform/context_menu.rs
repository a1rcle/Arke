//! The system's context menu, read and invoked in this process. Arke itself never loads shell
//! extensions: `shell_host.rs` calls these in its helper process (`arke.exe --shell-host`), and in
//! Arke's own only when no helper can be started. Sessions, items and handlers are the menu's own
//! numbers, which only the process that read the menu understands.

#[cfg(windows)]
pub(crate) use super::windows::menu::{
    fill_submenu, flush_clipboard, invoke, query, query_drop_handler, query_handler, release,
    warm_send_to,
};
#[cfg(windows)]
pub(crate) use super::windows::menu_parts::{drop_handlers, handlers};
