//! A folder was renamed: tabs and panes showing it, or something under it, follow it to the new
//! path (#690), as File Explorer's do.

use std::path::Path;

use gpui::{App, Context};

use super::Workspace;

impl Workspace {
    /// Every pane of this window follows the rename, the ones behind a page and in other tabs too.
    pub(crate) fn follow_rename(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        let views: Vec<_> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.view.clone()))
            .collect();
        for view in views {
            view.update(cx, |v, cx| v.follow_rename(from, to, cx));
        }
    }
}

/// `from` was renamed to `to`: every window follows.
pub(crate) fn follow_rename_everywhere(from: &Path, to: &Path, cx: &mut App) {
    for window in cx.windows() {
        if let Some(workspace) = window.downcast::<Workspace>() {
            let _ = workspace.update(cx, |ws, _, cx| ws.follow_rename(from, to, cx));
        }
    }
}
