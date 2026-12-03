//! Settings › About: the version, the settings file, updates, What's New, the setup guide,
//! reporting a problem, backing up the settings, and removing Arke. The page's own state is the
//! update route's box, the report's scrolling, the backup's box and note, and the removal's
//! confirmation.

use std::borrow::Cow;

use gpui::{AnyElement, ClickEvent, Context, Entity, Focusable as _, Window, div, prelude::*};
use rust_i18n::t;

use super::rows::{card, expander, group, set, switch, text_button};
use super::{Page, SettingsEvent, SettingsPanel, backup};
use crate::assets::Icon;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

pub(super) fn draw(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    let Page {
        s,
        panel: page,
        ui,
        window,
    } = *p;
    let portable = crate::paths::is_portable();
    let route_focused = page.route_input.focus_handle(cx).is_focused(window);
    let update = super::super::update_page::update_card(
        s,
        page.expanded.contains("update"),
        (&page.route_input, route_focused),
        ui,
        cx,
    );
    let report = super::super::report_page::report_card(
        page.expanded.contains("report"),
        &page.report_scroll,
        &page.report_scrollbar,
        cx,
    );
    let backup_open = page.expanded.contains("backup");
    let backup = backup::backup_body(page.backup.as_ref(), &page.import_input, window, cx);
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "only Windows adds a card below")
    )]
    let mut about = vec![
        card(
            Icon::FileExt,
            t!("settings.settings_file"),
            crate::settings::default_path().map(|p| Cow::Owned(p.display().to_string())),
            text_button(
                "reveal-settings",
                t!("settings.open_folder"),
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    if let Some(path) = crate::settings::default_path() {
                        cx.emit(SettingsEvent::Reveal(path));
                    }
                }),
            ),
        ),
        update,
        card(
            Icon::Bolt,
            t!("whats_new.title"),
            Some(t!("whats_new.desc")),
            text_button(
                "whats-new-show",
                t!("whats_new.open"),
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::WhatsNew(
                        super::super::whats_new_page::Mode::Browse,
                    ));
                }),
            ),
        ),
        card(
            Icon::Explorer,
            t!("onboarding.settings_title"),
            Some(t!("onboarding.settings_desc")),
            text_button(
                "setup-guide-open",
                t!("onboarding.settings_open"),
                cx.listener(|_, _: &ClickEvent, window, cx| {
                    // Closing it puts the focus back on this button (#322).
                    super::super::welcome::open_guide(window.focused(cx), window, cx);
                }),
            ),
        ),
        card(
            Icon::Bolt,
            t!("whats_new.auto"),
            Some(t!("whats_new.auto_desc")),
            switch("whats-new-auto", s.whats_new_auto, |st| {
                st.whats_new_auto = !st.whats_new_auto;
            }),
        ),
        report,
        expander(
            "backup",
            Icon::Restore,
            t!("backup.title"),
            t!("backup.desc"),
            backup::backup_summary(),
            backup_open,
            backup,
            cx,
        ),
    ];
    // A portable copy has nothing to uninstall: deleting its folder removes it (#345).
    if !portable {
        #[cfg(windows)]
        about.push(super::super::uninstall_page::uninstall_card(cx));
    }
    vec![about_header(), group(None, about)]
}

/// About header: the app mark, the name and the version. The only place the version is shown.
fn about_header() -> AnyElement {
    div()
        .pt(theme::s_8())
        .pb(theme::s_16())
        .px(theme::s_4())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(crate::brand::about_mark())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(
                    div()
                        .text_size(theme::fs_20())
                        .font_weight(theme::FW_STRONG)
                        .child("Arke"),
                )
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .child(t!("settings.about_tagline").into_owned()),
                )
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .text_color(theme::text_muted())
                        .child(
                            t!(
                                "settings.version_line",
                                version = crate::build_info::describe()
                            )
                            .into_owned(),
                        ),
                )
                .child(about_legal())
                .child(about_star()),
        )
        .into_any_element()
}

/// "Star Arke on GitHub": only opens the repository in the browser. Nothing is recorded and
/// nothing depends on it.
fn about_star() -> AnyElement {
    // A row of its own so the button keeps its width instead of filling the column.
    div()
        .pt(theme::s_8())
        .flex()
        .child(text_button(
            "about-star",
            t!("settings.star_on_github"),
            |_, _, cx| super::super::update_page::open_url(crate::build_info::SOURCE_URL, cx),
        ))
        .into_any_element()
}

/// The license line under the version, with links to the source code and the license texts.
fn about_legal() -> AnyElement {
    div()
        .pt(theme::s_4())
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(theme::s_12())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(t!("settings.about_legal").into_owned())
        .child(
            crate::components::Link::new("about-source", t!("settings.source_code").into_owned())
                .key_stop()
                .on_click(|_, _, cx| {
                    super::super::update_page::open_url(crate::build_info::SOURCE_URL, cx);
                }),
        )
        .child(
            crate::components::Link::new("about-licenses", t!("settings.licenses").into_owned())
                .key_stop()
                .on_click(|_, _, _| open_licenses()),
        )
        .into_any_element()
}

/// "Licenses": writes the embedded third-party notices and license texts to `%LOCALAPPDATA%\Arke`
/// as a `.txt`, which every PC can open (Notepad by default), and opens it. On a background thread.
fn open_licenses() {
    crate::explorer::spawn_thread("open-licenses", || {
        let Some(dir) = crate::paths::local_dir() else {
            return;
        };
        let path = dir.join("THIRD_PARTY_LICENSES.txt");
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, crate::build_info::licenses_text()));
        match written {
            Ok(()) => {
                let _ = std::process::Command::new("rundll32.exe")
                    .arg("url.dll,FileProtocolHandler")
                    .arg(&path)
                    .spawn();
            }
            Err(err) => log::warn!("writing {}: {err}", path.display()),
        }
    });
}

impl SettingsPanel {
    /// Background image path input: Enter applies (empty means no image), Esc cancels.
    /// The download route is saved as typed; Settings says under it when it can't be used.
    pub(super) fn on_route_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).committed_text().trim().to_owned();
        set(cx, |s| {
            if s.update_route != text {
                s.update_route = text;
            }
        });
        if matches!(event, InputEvent::Confirm | InputEvent::Cancel) {
            window.focus(&self.focus, cx);
        }
    }
}
