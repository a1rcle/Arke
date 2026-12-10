//! The Ctrl+Shift+P command palette over the window.

use gpui::{App, Context, Entity, Window, prelude::*};

use super::{OpenCommandPalette, Workspace};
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
                label: c.label(),
                shortcut: crate::commands::shown_key(c, &settings.shortcuts),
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
                |s| crate::commands::remember(&mut s.recent_commands, id),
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
