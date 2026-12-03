//! Moving in an open menu: the arrow keys and access keys, hovering and clicking the rows that
//! open submenus, and closing it.

use std::time::Duration;

use gpui::{Context, KeyDownEvent, Window};

use super::access::{AccessHit, access_hit, shift_hit};
use super::{
    MenuConfirm, MenuDismiss, MenuDown, MenuEnd, MenuEntry, MenuHome, MenuLeft, MenuRight, MenuUp,
};
use crate::explorer::Explorer;

/// Hover delay before a submenu opens or switches, so moving diagonally into a submenu doesn't
/// close it.
const SUBMENU_DELAY: Duration = Duration::from_millis(180);

/// How far (physical pixels) the pointer may drift from where a menu opened and still count as
/// resting there.
const SPAWN_SLACK: i32 = 2;

impl Explorer {
    fn move_highlight(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let selectable: Vec<usize> = menu
            .level(menu.open.len())
            .iter()
            .enumerate()
            .filter(|(_, e)| e.selectable())
            .map(|(ix, _)| ix)
            .collect();
        if selectable.is_empty() {
            return;
        }
        let pos = menu
            .highlighted
            .and_then(|h| selectable.iter().position(|&ix| ix == h));
        let next = match (pos, forward) {
            (None, true) => 0,
            (None, false) => selectable.len() - 1,
            (Some(p), true) => (p + 1) % selectable.len(),
            (Some(p), false) => (p + selectable.len() - 1) % selectable.len(),
        };
        menu.highlight_by_key(selectable[next]);
        cx.notify();
    }

    /// Home and End: the first or last row that can be picked, as in a Windows menu.
    fn highlight_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let entries = menu.level(menu.open.len());
        let found = if last {
            entries.iter().rposition(MenuEntry::selectable)
        } else {
            entries.iter().position(MenuEntry::selectable)
        };
        let Some(ix) = found else {
            return;
        };
        menu.highlight_by_key(ix);
        cx.notify();
    }

    pub(super) fn menu_up(&mut self, _: &MenuUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_highlight(false, cx);
    }

    pub(super) fn menu_down(&mut self, _: &MenuDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_highlight(true, cx);
    }

    pub(super) fn menu_home(&mut self, _: &MenuHome, _: &mut Window, cx: &mut Context<Self>) {
        self.highlight_edge(false, cx);
    }

    pub(super) fn menu_end(&mut self, _: &MenuEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.highlight_edge(true, cx);
    }

    /// A letter or digit: picks the row with that access key (`access_hit`), as Windows does.
    /// Shift counts as the letter; Ctrl and Alt make it a shortcut of something else.
    pub(super) fn menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let mods = keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        // Any key shows the underlines.
        menu.cues.pressed();
        cx.notify();
        let mut chars = keystroke.key_char.as_deref().unwrap_or_default().chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return;
        };
        if !typed.is_alphanumeric() {
            return;
        }
        cx.stop_propagation();
        let hit = shift_hit(
            access_hit(menu.level(menu.open.len()), menu.highlighted, typed),
            mods.shift,
        );
        match hit {
            AccessHit::Nothing => {}
            AccessHit::Run(command) => self.run_menu_command(command, window, cx),
            AccessHit::Open(ix) => {
                menu.highlighted = Some(ix);
                menu.scroll_row_into_view(menu.open.len(), ix);
                self.enter_submenu(cx);
            }
            AccessHit::Move(ix) => menu.highlight_by_key(ix),
        }
    }

    /// Right: opens the highlighted submenu and selects its first item.
    pub(super) fn menu_right(&mut self, _: &MenuRight, _: &mut Window, cx: &mut Context<Self>) {
        self.enter_submenu(cx);
    }

    /// Left: closes the innermost submenu and returns to the row that opened it.
    pub(super) fn menu_left(&mut self, _: &MenuLeft, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.context_menu.open.as_mut()
            && let Some(ix) = menu.open.pop()
        {
            menu.highlighted = Some(ix);
            menu.hover_task = None;
            cx.notify();
        }
    }

    /// A screen reader opened or closed the submenu of row `ix` in menu `level` (#322): opens it
    /// as Right does from that row, or closes it and goes back to the row.
    pub(super) fn a11y_toggle_submenu(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let was_open = menu.open.get(level) == Some(&ix);
        menu.open.truncate(level);
        menu.highlighted = Some(ix);
        menu.hover_task = None;
        if was_open {
            cx.notify();
        } else {
            self.enter_submenu(cx);
        }
    }

    fn enter_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return false;
        };
        let Some(ix) = menu.highlighted else {
            return false;
        };
        let first = match menu.level(menu.open.len()).get(ix) {
            Some(MenuEntry::Submenu {
                enabled: true,
                children,
                ..
            }) => children.iter().position(MenuEntry::selectable),
            _ => return false,
        };
        let level = menu.open.len();
        menu.open.push(ix);
        menu.highlighted = first;
        menu.hover_task = None;
        menu.keyboard = true;
        menu.cues.pressed();
        self.ensure_shell_menu();
        self.fill_lazy_submenu(level, ix);
        cx.notify();
        true
    }

    pub(super) fn menu_confirm(
        &mut self,
        _: &MenuConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.enter_submenu(cx) {
            return;
        }
        let command = self.context_menu.open.as_ref().and_then(|m| {
            match m.level(m.open.len()).get(m.highlighted?)? {
                MenuEntry::Item(i) if i.enabled => Some(i.command),
                _ => None,
            }
        });
        match command {
            Some(command) => self.run_menu_command(command, window, cx),
            None => self.close_menu(window, cx),
        }
    }

    /// Esc: closes the open submenu first, otherwise the whole menu.
    pub(super) fn menu_dismiss(
        &mut self,
        _: &MenuDismiss,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .context_menu
            .open
            .as_ref()
            .is_some_and(|m| !m.open.is_empty())
        {
            self.menu_left(&MenuLeft, window, cx);
            return;
        }
        self.close_menu(window, cx);
    }

    /// Dismiss the menu (Escape, clicking outside): it fades out. Running a command closes it
    /// instantly instead (`run_menu_command`).
    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_shell_menu();
        // A drop whose menu closed without an answer is cancelled.
        self.pending_drop = None;
        if let Some(mut menu) = self.context_menu.open.take() {
            menu.hover_task = None;
            menu.watch.clear();
            crate::motion::Leaving::start(self, menu, |this| &mut this.context_menu.closing, cx);
            window.focus(&self.list_focus, cx);
            cx.notify();
        }
    }

    /// Menu closed without a choice: release the background Windows menus too (fire and forget).
    pub(super) fn release_shell_menu(&mut self) {
        self.release_shell_menus_but(None);
    }

    /// Releases the menu's Windows menus (whole and single extensions) except session `keep`,
    /// which is about to run a command.
    pub(super) fn release_shell_menus_but(&mut self, keep: Option<u64>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let mut sessions: Vec<u64> = menu.parts.drain(..).map(|(s, _)| s).collect();
        if menu.shell_session.is_some_and(|s| Some(s) != keep) {
            sessions.extend(menu.shell_session.take());
        }
        for session in sessions.into_iter().filter(|s| Some(*s) != keep) {
            self.services.shell.release_shell_menu(session);
        }
    }

    /// The pointer is at `screen` (physical pixels) over a row. `true` once it has moved from the
    /// spot the menu opened at, which hovering a row needs (`ContextMenu::pointer_moved`).
    pub(super) fn pointer_has_moved(&mut self, screen: (i32, i32)) -> bool {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return false;
        };
        if !menu.pointer_moved {
            menu.pointer_moved = (screen.0 - menu.at.0).abs() > SPAWN_SLACK
                || (screen.1 - menu.at.1).abs() > SPAWN_SLACK;
        }
        menu.pointer_moved
    }

    /// Hovering row `ix` at `level`: after a short delay, open its submenu (or close another one).
    pub(super) fn hover_row(
        &mut self,
        level: usize,
        ix: usize,
        submenu: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let want: Vec<usize> = menu
            .open
            .iter()
            .take(level)
            .copied()
            .chain(submenu.then_some(ix))
            .collect();
        if menu.open == want {
            menu.hover_task = None;
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUBMENU_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(menu) = this.context_menu.open.as_mut() {
                    menu.open = want;
                    menu.highlighted = None;
                    menu.keyboard = false;
                    this.ensure_shell_menu();
                    // A submenu filled only when opened is asked for now, as it opens, not for
                    // every row the pointer passes over on its way: each fill holds up the
                    // Windows menu for a while.
                    if submenu {
                        this.fill_lazy_submenu(level, ix);
                    }
                    cx.notify();
                }
            });
        });
        menu.hover_task = Some(task);
    }

    /// Clicking a submenu row opens it immediately.
    pub(super) fn click_submenu(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.open.truncate(level);
            menu.open.push(ix);
            menu.highlighted = None;
            menu.hover_task = None;
            menu.keyboard = false;
            self.ensure_shell_menu();
            self.fill_lazy_submenu(level, ix);
            cx.notify();
        }
    }
}
