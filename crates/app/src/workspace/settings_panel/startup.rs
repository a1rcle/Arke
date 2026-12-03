//! Settings › Startup: the Start menu, starting with Windows, the tray, where Arke starts, and
//! opening folders in place of File Explorer.

use gpui::{AnyElement, Context, div, prelude::*};
use rust_i18n::t;

use super::rows::{card, choice, needs, regroup, switch};
use super::{Page, SettingsPanel, search};
use crate::assets::Icon;
use crate::settings::StartLocation;
use crate::theme;

#[expect(
    clippy::too_many_lines,
    reason = "the page's cards, in the order shown"
)]
pub(super) fn draw(p: &Page<'_>, _cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    let Page { s, ui, .. } = *p;
    let mut startup = vec![
        card(
            Icon::WindowStart,
            t!("settings.start_menu"),
            Some(t!("settings.start_menu_desc")),
            switch("start-menu", s.start_menu, |st| {
                st.start_menu = !st.start_menu;
                st.start_menu_offered = true;
            }),
        ),
        card(
            Icon::Bolt,
            t!("settings.autostart"),
            Some(t!("settings.autostart_desc")),
            switch("autostart", s.autostart, |st| {
                st.autostart = !st.autostart;
            }),
        ),
        card(
            Icon::Tray,
            t!("settings.tray"),
            None,
            switch("tray-icon", s.tray_icon, |st| {
                st.tray_icon = !st.tray_icon;
            }),
        ),
        card(
            Icon::WindowStart,
            t!("settings.start"),
            None,
            choice(
                "start",
                &[
                    (StartLocation::HomePage, t!("home.title")),
                    (StartLocation::Home, t!("settings.start_home")),
                    (StartLocation::LastFolder, t!("settings.start_last")),
                    (StartLocation::LastSession, t!("settings.start_session")),
                ],
                s.start_location,
                |st, v| st.start_location = v,
                ui,
            ),
        ),
        card(
            Icon::Power,
            t!("settings.keep_running"),
            Some(t!("settings.keep_running_desc")),
            switch("keep-running", s.keep_running, |st| {
                st.keep_running = !st.keep_running;
                // Taking over Explorer only works while Arke stays in the background.
                if !st.keep_running {
                    st.open_folders_in_arke = false;
                }
            }),
        ),
        card(
            Icon::Folder,
            t!("settings.takeover"),
            Some(t!("settings.takeover_desc")),
            switch("takeover", s.open_folders_in_arke, |st| {
                st.open_folders_in_arke = !st.open_folders_in_arke;
                if st.open_folders_in_arke {
                    st.keep_running = true;
                }
            }),
        ),
        card(
            Icon::Explorer,
            t!("settings.win_e"),
            Some(t!("settings.win_e_desc")),
            switch("win-e", s.win_e_opens_arke, |st| {
                st.win_e_opens_arke = !st.win_e_opens_arke;
                // Only means something while Arke opens folders.
                if st.win_e_opens_arke {
                    st.open_folders_in_arke = true;
                    st.keep_running = true;
                }
            }),
        ),
        card(
            Icon::External,
            t!("settings.dialog_jump"),
            Some(t!("settings.dialog_jump_desc")),
            switch("dialog-jump", s.dialog_jump, |st| {
                st.dialog_jump = !st.dialog_jump;
            }),
        ),
        card(
            Icon::TabOpen,
            t!("settings.single_window"),
            Some(t!("settings.single_window_desc")),
            switch("single-window", s.single_window, |st| {
                st.single_window = !st.single_window;
            }),
        ),
    ];
    // Portable mode writes nothing outside its folder: what would is off (#345).
    let portable = crate::paths::is_portable();
    if portable {
        startup = startup
            .into_iter()
            .enumerate()
            .map(|(ix, row)| {
                if [0, 1, 5, 6].contains(&ix) {
                    needs(false, row)
                } else {
                    row
                }
            })
            .collect();
    }
    // The installer made its own Start menu shortcut; Arke's would only duplicate it.
    let mut startup_order = if crate::update::installed_by_setup() {
        startup.remove(0);
        search::forget(&t!("settings.start_menu"));
        vec![2, 3, 4, 5, 6, 7, 0, 1]
    } else {
        vec![3, 4, 5, 6, 7, 8, 0, 1, 2]
    };
    if portable {
        startup_order.insert(0, startup.len());
        startup.push(
            div()
                .px(theme::s_16())
                .py(theme::s_8())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!("settings.portable").to_string())
                .into_any_element(),
        );
    }
    regroup(startup, &[(None, &startup_order[..])])
}
