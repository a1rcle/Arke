//! Typing in the path bar: starting and ending the edit, going to what was typed (or running it
//! as a command in the folder), and which text box has the keyboard.

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Context, Entity, FocusHandle, Focusable, Window};

use super::{AppEvent, Explorer, FocusPathBar, TypingIn, spawn_thread};
use crate::text_input::{InputEvent, TextInput};

impl Explorer {
    pub(super) fn on_path_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.confirm_path(window, cx),
            InputEvent::Cancel => self.stop_edit_path(window, cx),
            InputEvent::Changed => self.refresh_suggestions(cx),
        }
    }

    pub(crate) fn focus_path_bar(
        &mut self,
        _: &FocusPathBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_edit_path(window, cx);
    }

    /// Ctrl+L (or F6) on the Home page shown over this pane, whose focus is `home`: edits Home's
    /// path bar (#479). Enter goes where was typed, Esc back to the page.
    pub(crate) fn edit_path_on_home(
        &mut self,
        home: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_bar.home = Some(home);
        self.start_edit_path(window, cx);
    }

    pub(super) fn start_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Home is no folder: its box starts empty rather than with the folder under it.
        let text = self
            .display_path()
            .filter(|_| !self.path_bar.on_home())
            .map_or_default(|p| p.display().to_string());
        self.path_bar.editing = true;
        self.path_bar.begin_edit(text, cx);
        let focus = self.path_bar.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Click elsewhere (empty title bar, sidebar): end path editing without navigating, and release
    /// filter box focus back to the list, same as clicking the content. The filter text stays.
    /// The path bar or the search box, when the keyboard is in one of them.
    pub(crate) fn typing_in(&self, window: &Window, cx: &App) -> Option<TypingIn> {
        if self.path_bar.editing
            && self
                .path_bar
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            Some(TypingIn::PathBar)
        } else if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            Some(TypingIn::Search)
        } else {
            None
        }
    }

    /// The search panel under the box has the keyboard.
    pub(crate) fn panel_held(&self, window: &Window) -> bool {
        self.panel.focus.is_focused(window)
    }

    /// Something over the list owns Tab: Quick Look, or an open menu or rename.
    pub(crate) const fn list_keeps_tab(&self) -> bool {
        self.quick_look.open || self.context_menu.open.is_some() || self.renaming.is_some()
    }

    pub(crate) fn cancel_path_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.path_bar.editing {
            self.stop_edit_path(window, cx);
        }
        if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            window.focus(&self.list_focus, cx);
            cx.notify();
        }
    }

    pub(super) fn stop_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.path_bar.editing = false;
        self.clear_suggestions();
        self.path_bar_done(window, cx);
        cx.notify();
    }

    pub(super) fn confirm_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An autocomplete item was picked with the arrow keys: go there.
        if let Some(target) = self.chosen_suggestion() {
            self.stop_edit_path(window, cx);
            self.open_from_path_bar(target, cx);
            return;
        }
        let text = self.path_bar.input.read(cx).text().to_owned();
        self.stop_edit_path(window, cx);
        // Nothing typed on Home: Home stays, as with Esc (the folder under it isn't "here").
        if self.path_bar.on_home() && text.trim().is_empty() {
            return;
        }
        // Not a path (cmd, powershell, wt, `code .`, ...): run it in the current folder, like
        // Explorer.
        if let Some(command) = self.command_in_path_bar(&text) {
            self.run_in_current_folder(command, cx);
            return;
        }
        let expanded = self.services.shell.expand_env(&text);
        let base = self
            .display_path()
            .map_or_else(|| PathBuf::from("C:\\"), Path::to_path_buf);
        if let Some(target) = arke_core::path::resolve_input(&base, &expanded) {
            // Typed in a pinned tab: it may be a file, which shouldn't get a tab of its own.
            if self.locked_elsewhere(&target) {
                self.locked_nav(target, Vec::new(), cx);
            } else {
                self.open_from_path_bar(target, cx);
            }
        }
    }

    /// The path bar holds a command rather than a path: the first word doesn't look like a path (no
    /// `\`, `/`, `:`, `%`, `~`, no leading `.`) and no subfolder here has that name.
    fn command_in_path_bar(&self, text: &str) -> Option<String> {
        // A path pasted from "Copy as path" comes in quotes; it's still a path.
        let text = arke_core::path::unquote(text);
        let first = text.split_whitespace().next()?;
        // A quoted first word is a full program path with spaces; run it as a command.
        let pathy = !first.starts_with('"')
            && (first.contains(['\\', '/', ':', '%', '~']) || first.starts_with('.'));
        if pathy {
            return None;
        }
        let folder_named = self.model.as_ref().is_some_and(|m| {
            m.entries
                .iter()
                .any(|e| e.is_dir_like() && e.name.eq_ignore_ascii_case(text))
        });
        (!folder_named).then(|| text.to_string())
    }

    fn run_in_current_folder(&mut self, command: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("run-command", move || {
            if let Err(e) = shell.run_in(&command, &dir) {
                let program = command
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.command_failed",
                    name = program,
                    error = e
                )
                .into_owned())));
            }
        });
        cx.notify();
    }
}
