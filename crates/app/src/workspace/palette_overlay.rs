// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Ctrl+Shift+P command palette over the window.

use std::path::PathBuf;

use arke_core::NavKind;
use gpui::{App, Context, Entity, Window, prelude::*};

use super::sides::Spot;
use super::{OpenCommandPalette, Workspace};
use crate::explorer::{Explorer, Printers};
use crate::palette::{Command, LocationPalette, PaletteEvent};
use crate::settings::SettingsStore;

impl Workspace {
    /// Ctrl+Shift+P: opens the command palette.
    pub(super) fn open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.open.is_some() {
            return;
        }
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let command_rows = crate::commands::palette_order(&settings.recent_commands)
            .into_iter()
            .map(|c| Command {
                id: c.id,
                label: c.label(cx),
                shortcut: crate::commands::shown_key(c, &settings.shortcuts, cx),
            })
            .collect();
        let palette = cx.new(|cx| LocationPalette::new(command_rows, window, cx));
        let subscription = cx.subscribe_in(&palette, window, Self::on_palette_event);
        self.palette.open = Some((palette, subscription));
        cx.notify();
    }

    /// Runs a command from the palette: the box closes first, so it runs where focus returns to
    /// (the active pane).
    fn run_command(id: &str, window: &mut Window, cx: &mut App) {
        let Some(command) = crate::commands::find(id) else {
            return;
        };
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    // Off in Settings (#977): nothing new is kept.
                    if s.remember_commands {
                        crate::commands::remember(&mut s.recent_commands, id);
                    }
                },
                cx,
            );
        });
        let action = command.action();
        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
    }
    /// Close the palette at once (a choice was made).
    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.open = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Dismissed (Escape, clicking outside): the palette fades out.
    pub(super) fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((palette, _)) = self.palette.open.take() {
            crate::motion::Leaving::start(self, palette, |this| &mut this.palette.closing, cx);
        }
        self.close_palette(window, cx);
    }

    /// Opens `path` beside the pane `from_pane` of tab `tab_ix`, on the other side when there is
    /// one, else splitting first (the palette's Shift+Enter, a folder's "Open in split pane").
    pub(super) fn open_in_split(
        &mut self,
        tab_ix: usize,
        from_pane: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = Spot {
            tab: tab_ix,
            pane: from_pane,
        };
        if let Some(beside) = self.beside(from) {
            // A page over that side gives way to the folder.
            let view = self.view_at(beside).clone();
            self.activate_pane(beside.tab, beside.pane, window, cx);
            // A pinned tab keeps its folder: beside it another one, on the same side.
            if self.active_pinned_elsewhere(&path, cx) {
                self.open_child_tab(beside.tab, path, true, window, cx);
            } else {
                view.update(cx, |e, cx| e.navigate(path, NavKind::New, cx));
            }
        } else {
            self.split(tab_ix, path, window, cx);
            self.active_view()
                .update(cx, |e, _| e.printers = Printers::HandOver);
        }
    }

    /// Folders dropped on the split button of `source` (#2405): one opens beside it; of two the
    /// first opens in it and the second beside.
    pub(super) fn open_beside(
        &mut self,
        source: &Entity<Explorer>,
        folders: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab, pane)) = self.locate(source) else {
            return;
        };
        let (here, beside) = match folders {
            [one] => (None, one),
            [first, second] => (Some(first), second),
            _ => return,
        };
        self.activate_pane(tab, pane, window, cx);
        if let Some(here) = here {
            // A pinned tab keeps its folder: another tab next to it shows the first one.
            if self.active_pinned_elsewhere(here, cx) {
                self.open_child_tab(tab, here.clone(), true, window, cx);
            } else {
                let here = here.clone();
                source.update(cx, |e, cx| e.navigate(here, NavKind::New, cx));
            }
        }
        let now = self.spot_in_use();
        self.open_in_split(now.tab, now.pane, beside.clone(), window, cx);
    }

    fn on_palette_event(
        &mut self,
        _: &Entity<LocationPalette>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PaletteEvent::Chosen(id) = event else {
            self.dismiss_palette(window, cx);
            return;
        };
        self.close_palette(window, cx);
        Self::run_command(id, window, cx);
    }
}
