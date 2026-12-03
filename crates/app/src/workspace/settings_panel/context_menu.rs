//! Settings › Context menu: which entries the folder's menu shows and in what order, and the
//! extra "Open with" programs (`menuprefs.rs` draws them). The page's own state is the box a
//! program's path is typed into.

use gpui::{AnyElement, Context, Entity, Window};

use super::{Page, SettingsPanel};
use crate::settings::SettingsStore;
use crate::text_input::{InputEvent, TextInput};

pub(super) fn draw(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    super::super::menuprefs::menu_section(p.s, &p.panel.app_input, p.window, cx)
}

impl SettingsPanel {
    /// New app path field. Enter adds it (quotes from Explorer's "Copy as path" are stripped), Esc cancels.
    pub(super) fn on_app_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *event == InputEvent::Changed {
            return;
        }
        if *event == InputEvent::Confirm {
            let text = input.read(cx).committed_text();
            let text = text.trim().trim_matches('"').trim().to_string();
            if !text.is_empty() {
                let exe = std::path::PathBuf::from(text);
                input.update(cx, |input, cx| input.set_text("", cx));
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(
                        |st| {
                            if !st.open_with_extra.contains(&exe) {
                                st.open_with_extra.push(exe);
                            }
                        },
                        cx,
                    );
                });
            }
        }
        window.focus(&self.focus, cx);
    }
}
