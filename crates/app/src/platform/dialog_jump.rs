//! Automatic file dialog jump facade (Windows: `platform/windows/dialog_jump.rs`).

#[cfg(windows)]
pub(crate) use super::windows::dialog_jump::Watcher;
