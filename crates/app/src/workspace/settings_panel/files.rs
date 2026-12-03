//! Settings › Files: what the list shows, how it behaves, what is confirmed, and copying and
//! moving. The page's own state is the external programs' command lines.

use gpui::{AnyElement, ClickEvent, Context, Entity, Focusable as _, Window, div, prelude::*};
use rust_i18n::t;

use super::rows::{
    Ui, card, choice, command_field, group, regroup, set, sub_row, sub_row_with, switch,
    text_button,
};
use super::{Page, SettingsPanel};
use crate::assets::Icon;
use crate::explorer::drop_policy::DragDefault;
use crate::settings::{NavScope, Settings};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

#[expect(
    clippy::too_many_lines,
    reason = "the page's cards, in the order shown"
)]
pub(super) fn draw(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    let Page {
        s,
        panel: page,
        ui,
        window,
    } = *p;
    let files = vec![
        card(
            Icon::EyeOff,
            t!("settings.show_hidden"),
            None,
            switch("show-hidden", s.show_hidden, |st| {
                st.show_hidden = !st.show_hidden;
            }),
        ),
        card(
            Icon::EyeOff,
            t!("settings.show_protected"),
            Some(t!("settings.show_protected_desc")),
            switch("show-protected", s.show_protected, |st| {
                st.show_protected = !st.show_protected;
            }),
        ),
        card(
            Icon::EyeOff,
            t!("settings.hide_dotfiles"),
            Some(t!("settings.hide_dotfiles_desc")),
            switch("hide-dotfiles", s.hide_dotfiles, |st| {
                st.hide_dotfiles = !st.hide_dotfiles;
            }),
        ),
        // One card: what the list shows of the selection, the check boxes and the item count
        // with the selection's summary in the status row under the list (#528).
        div()
            .flex()
            .flex_col()
            .child(card(
                Icon::Check,
                t!("settings.checkboxes"),
                Some(t!("settings.checkboxes_desc")),
                switch("show-checkboxes", s.show_checkboxes, |st| {
                    st.show_checkboxes = !st.show_checkboxes;
                }),
            ))
            .child(sub_row(
                t!("settings.status_chip"),
                switch("status-chip", s.status_chip, |st| {
                    st.status_chip = !st.status_chip;
                }),
            ))
            .into_any_element(),
        single_click_card(s),
        card(
            Icon::FileExt,
            t!("settings.show_extensions"),
            None,
            switch("show-extensions", s.show_extensions, |st| {
                st.show_extensions = !st.show_extensions;
            }),
        ),
        card(
            Icon::Image,
            t!("settings.show_thumbnails"),
            Some(t!("settings.show_thumbnails_desc")),
            thumbnail_controls(s, cx),
        ),
        card(
            Icon::NetDrive,
            t!("settings.network_thumbnails"),
            Some(t!("settings.network_thumbnails_desc")),
            switch("network-thumbnails", s.network_thumbnails, |st| {
                st.network_thumbnails = !st.network_thumbnails;
            }),
        ),
        card(
            Icon::Drive,
            t!("settings.folder_sizes"),
            Some(t!("settings.folder_sizes_desc")),
            switch("folder-sizes", s.folder_sizes, |st| {
                st.folder_sizes = !st.folder_sizes;
            }),
        ),
        card(
            Icon::Trash,
            t!("settings.confirm_recycle"),
            Some(t!("settings.confirm_recycle_desc")),
            switch("confirm-recycle", s.confirm_recycle, |st| {
                st.confirm_recycle = !st.confirm_recycle;
            }),
        ),
        card(
            Icon::Rename,
            t!("settings.warn_extension"),
            None,
            switch("warn-extension", s.warn_extension_change, |st| {
                st.warn_extension_change = !st.warn_extension_change;
            }),
        ),
        card(
            Icon::ArrowUp,
            t!("settings.double_click_up"),
            None,
            switch("double-click-up", s.double_click_up, |st| {
                st.double_click_up = !st.double_click_up;
            }),
        ),
        preview_card(
            s,
            (
                &page.preview_input,
                page.preview_input.focus_handle(cx).is_focused(window),
            ),
        ),
        card(
            Icon::ArrowLeft,
            t!("settings.nav_scope"),
            Some(t!("settings.nav_scope_desc")),
            choice(
                "nav-scope",
                &[
                    (NavScope::AcrossTabs, t!("settings.nav_scope_across")),
                    (NavScope::WithinTab, t!("settings.nav_scope_within")),
                ],
                s.nav_scope,
                |st, v| st.nav_scope = v,
                ui,
            ),
        ),
        card(
            Icon::ArrowRight,
            t!("settings.swipe_nav"),
            Some(t!("settings.swipe_nav_desc")),
            switch("swipe-nav", s.swipe_nav, |st| {
                st.swipe_nav = !st.swipe_nav;
            }),
        ),
        // One card: the Recycle Bin, and under it copies, both done by Arke on local drives.
        div()
            .flex()
            .flex_col()
            .child(card(
                Icon::Trash,
                t!("settings.fast_recycle"),
                Some(t!("settings.fast_recycle_desc")),
                switch("fast-recycle", s.fast_recycle, |st| {
                    st.fast_recycle = !st.fast_recycle;
                }),
            ))
            .child(sub_row(
                t!("settings.fast_copy"),
                switch("fast-copy", s.fast_copy, |st| {
                    st.fast_copy = !st.fast_copy;
                }),
            ))
            .into_any_element(),
    ];
    let mut files = regroup(
        files,
        &[
            (Some(t!("settings.group_show")), &[0, 2, 1, 5, 6, 7, 8]),
            (
                Some(t!("settings.group_behavior")),
                &[4, 3, 11, 12, 13, 14, 15],
            ),
            (Some(t!("settings.group_confirm")), &[9, 10]),
        ],
    );
    let copy_focused = page.copy_input.focus_handle(cx).is_focused(window);
    files.push(group(
        Some(t!("settings.group_file_ops")),
        file_ops_rows(s, (&page.copy_input, copy_focused), ui),
    ));
    files
}

/// "Show thumbnails": the switch, with "Clear cache (size)" beside it while the cache holds
/// anything (the size is counted at startup, off the UI thread).
fn thumbnail_controls(
    s: &crate::settings::Settings,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let toggle = switch("show-thumbnails", s.show_thumbnails, |st| {
        st.show_thumbnails = !st.show_thumbnails;
    });
    let Some(bytes) = crate::media::thumb_cache()
        .counted_disk_bytes()
        .filter(|&b| b > 0)
    else {
        return toggle;
    };
    let size = arke_core::format::format_size_base(bytes, s.decimal_sizes);
    div()
        .flex()
        .items_center()
        .gap(theme::s_12())
        .child(text_button(
            "clear-thumbnail-cache",
            t!("settings.clear_thumbnail_cache", size = size),
            cx.listener(|_, _: &ClickEvent, _, cx| SettingsPanel::clear_thumbnail_cache(cx)),
        ))
        .child(toggle)
        .into_any_element()
}

/// Single-click opening, and under it while on, whether resting the pointer selects (#46).
fn single_click_card(s: &Settings) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .child(card(
            Icon::ArrowRight,
            t!("settings.single_click"),
            Some(t!("settings.single_click_desc")),
            switch("single-click", s.single_click, |st| {
                st.single_click = !st.single_click;
            }),
        ))
        .when(s.single_click, |d| {
            d.child(sub_row(
                t!("settings.point_to_select"),
                switch("point-to-select", s.point_to_select, |st| {
                    st.point_to_select = !st.point_to_select;
                }),
            ))
        })
        .into_any_element()
}

/// What the external copy program's empty field shows: its syntax by example (`external.rs`).
pub(super) const COPY_PLACEHOLDER: &str = "program.exe {op} {sources} {dest}";
/// The same for the external preview program.
pub(super) const PREVIEW_PLACEHOLDER: &str = "program.exe {file}";

/// The preview pane switch, and under it the external preview program for Space: a line of the
/// same card, so the field doesn't squeeze the description beside the switch.
fn preview_card(s: &crate::settings::Settings, input: (&Entity<TextInput>, bool)) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .child(card(
            Icon::Preview,
            t!("settings.preview"),
            Some(t!("settings.preview_desc")),
            switch("preview", s.preview_pane, |st| {
                st.preview_pane = !st.preview_pane;
            }),
        ))
        .child(sub_row_with(
            t!("settings.external_preview"),
            Some(t!("settings.external_preview_desc")),
            command_field(input),
        ))
        .into_any_element()
}

/// Copy and move: what a plain drag does, the same-drive queue, verify after copy, and the external
/// copy program.
fn file_ops_rows(
    s: &crate::settings::Settings,
    copy: (&Entity<TextInput>, bool),
    ui: &Ui,
) -> Vec<AnyElement> {
    vec![
        // The onboarding's Total / Double Commander preset sets this too; here it can be changed
        // back without redoing the setup.
        card(
            Icon::Copy,
            t!("settings.drag_default"),
            None,
            choice(
                "drag-default",
                &[
                    (DragDefault::Explorer, t!("settings.drag_default_explorer")),
                    (DragDefault::Copy, t!("settings.drag_default_copy")),
                ],
                s.drag_default,
                |st, v| st.drag_default = v,
                ui,
            ),
        ),
        card(
            Icon::Drive,
            t!("settings.queue_same_drive"),
            Some(t!("settings.queue_same_drive_desc")),
            switch("queue-same-drive", s.queue_same_drive, |st| {
                st.queue_same_drive = !st.queue_same_drive;
            }),
        ),
        card(
            Icon::Check,
            t!("settings.verify_copies"),
            Some(t!("settings.verify_copies_desc")),
            switch("verify-copies", s.verify_copies, |st| {
                st.verify_copies = !st.verify_copies;
            }),
        ),
        card(
            Icon::Copy,
            t!("settings.external_copy"),
            None,
            command_field(copy),
        ),
    ]
}

impl SettingsPanel {
    /// An external program's command line: saved as typed (it is only read when a copy starts or
    /// Space is pressed); Enter and Esc return to the page.
    pub(super) fn on_command_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        field: fn(&mut Settings) -> &mut String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).committed_text().trim().to_owned();
        set(cx, move |s| {
            let line = field(s);
            if *line != text {
                *line = text;
            }
        });
        if matches!(event, InputEvent::Confirm | InputEvent::Cancel) {
            window.focus(&self.focus, cx);
        }
    }

    pub(super) fn clear_thumbnail_cache(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let cleared = cx
                .background_spawn(async { crate::media::thumb_cache().clear() })
                .await;
            if let Err(err) = cleared {
                log::warn!("clearing the thumbnail cache: {err}");
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}
