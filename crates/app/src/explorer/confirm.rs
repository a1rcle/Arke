//! Confirmation dialogs: before recycling (when enabled), before deleting permanently, on
//! extension changes, and about items a copy or move kept back because the destination can't
//! keep some of their properties. The name conflict dialog of copies and moves
//! (`conflict_dialog.rs`) keeps its state here too, so either one open owns the keyboard.
//!
//! Covers the whole window like Quick Look. Enter and Y confirm on the press, N cancels (the
//! access keys of Explorer's dialogs) and Space confirms on the release
//! (like a button in Windows), Esc or clicking outside cancels. The dialog owns the keyboard while
//! it is open: nothing reaches the list behind it.
//! Permanent delete always asks here, so the Windows copy engine never shows its own prompt.

use std::path::PathBuf;

use gpui::{
    AnimationExt, App, ClickEvent, Context, FocusHandle, KeyBinding, SharedString, Window, actions,
    anchored, deferred, div, point, prelude::*, px,
};
use rust_i18n::t;

use super::Explorer;
use super::ops::{OpFollowUp, PropertiesAsk};
use crate::a11y::A11yExt as _;
use crate::shell::FileOp;
use crate::theme::{self, UiFont as _};

actions!(explorer, [ConfirmOk, ConfirmCancel]);

const CONTEXT: &str = "ConfirmDialog";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", ConfirmOk, Some(CONTEXT)),
        KeyBinding::new("escape", ConfirmCancel, Some(CONTEXT)),
        // The access keys of Explorer's Yes / No dialogs.
        KeyBinding::new("y", ConfirmOk, Some(CONTEXT)),
        KeyBinding::new("n", ConfirmCancel, Some(CONTEXT)),
    ]);
}

/// Operation to run on confirm.
pub(crate) enum ConfirmAction {
    /// File operation (delete, rename); `follow` decides the selection afterwards
    Op(FileOp, OpFollowUp),
    /// Recycle `recycle` and permanently delete `purge`, which are where there is no Recycle
    /// Bin.
    NoBin {
        recycle: Vec<PathBuf>,
        purge: Vec<PathBuf>,
        follow: OpFollowUp,
    },
    /// Copy or move again, without the properties the destination can't keep, the items kept
    /// back for them; cancelling skips them (#613).
    DropProperties(Box<PropertiesAsk>),
}

impl ConfirmAction {
    /// What the button that doesn't confirm says: Skip for items left out, Cancel otherwise.
    fn cancel_label(&self) -> SharedString {
        match self {
            Self::DropProperties(_) => t!("conflict.skip"),
            Self::Op(..) | Self::NoBin { .. } => t!("confirm.cancel"),
        }
        .into_owned()
        .into()
    }
}

/// Why items to recycle would be deleted permanently instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoBinWhy {
    /// Their drive has no Recycle Bin (or it is turned off).
    NoBin,
    /// Each is bigger than its drive's Recycle Bin may hold.
    TooBig,
}

pub(crate) struct Confirm {
    title: SharedString,
    body: SharedString,
    ok: SharedString,
    /// Use the danger color for the confirm button (delete)
    danger: bool,
    action: ConfirmAction,
    focus: FocusHandle,
    /// Space went down in the dialog: its release confirms.
    space_down: bool,
}

/// The confirmation dialog's own state: the one open and a cancelled one fading out. Only this
/// module changes it; tests see the fading one.
pub(crate) struct ConfirmDialog {
    /// Open confirmation dialog (before delete, extension change).
    open: Option<Confirm>,
    /// A cancelled confirmation fading out.
    pub(crate) closing: Option<crate::motion::Leaving<Confirm>>,
    /// The name conflict dialog of copies and moves, open or waiting to ask.
    pub(super) conflicts: super::conflict_dialog::Asks,
}

impl ConfirmDialog {
    pub(super) const fn new() -> Self {
        Self {
            open: None,
            closing: None,
            conflicts: super::conflict_dialog::Asks::new(),
        }
    }

    /// A dialog is open (not one fading out): a confirmation or the name conflict dialog.
    pub(super) const fn is_open(&self) -> bool {
        self.open.is_some() || self.conflicts.is_open()
    }
}

impl Explorer {
    pub(super) fn ask(
        &mut self,
        title: String,
        body: String,
        ok: String,
        danger: bool,
        action: ConfirmAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.confirm_dialog.open = Some(Confirm {
            title: title.into(),
            body: body.into(),
            ok: ok.into(),
            danger,
            action,
            focus,
            space_down: false,
        });
        cx.notify();
    }

    /// Always ask before a permanent delete (replaces the Windows prompt).
    pub(super) fn ask_delete_permanently(
        &mut self,
        paths: Vec<PathBuf>,
        follow: OpFollowUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = match paths.as_slice() {
            [one] => t!(
                "recycle.confirm_purge_one",
                name = one
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            ),
            many => t!(
                "recycle.confirm_purge_many",
                count = arke_core::format::format_count(many.len())
            ),
        }
        .into_owned();
        self.ask(
            t!("recycle.confirm_purge_title").into_owned(),
            body,
            t!("recycle.purge").into_owned(),
            true,
            ConfirmAction::Op(
                FileOp::Delete {
                    paths,
                    recycle: false,
                },
                follow,
            ),
            window,
            cx,
        );
    }

    /// Some items to recycle can't go to the Recycle Bin: where Windows has none (network share,
    /// USB stick), or too big for it. They would be deleted permanently, so ask like a permanent
    /// delete, naming why.
    pub(super) fn ask_no_recycle_bin(
        &mut self,
        recycle: Vec<PathBuf>,
        purge: Vec<PathBuf>,
        why: NoBinWhy,
        follow: OpFollowUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = |path: &PathBuf| {
            path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        };
        let count = arke_core::format::format_count(purge.len());
        let mut body = match (why, purge.as_slice()) {
            (NoBinWhy::NoBin, [one]) => t!("confirm.no_bin_one", name = name(one)),
            (NoBinWhy::NoBin, _) => t!("confirm.no_bin_many", count = count),
            (NoBinWhy::TooBig, [one]) => t!("confirm.too_big_one", name = name(one)),
            (NoBinWhy::TooBig, _) => t!("confirm.too_big_many", count = count),
        }
        .into_owned();
        if !recycle.is_empty() {
            body.push_str(&t!("confirm.gap"));
            body.push_str(&tn!("confirm.no_bin_others", recycle.len()));
        }
        self.ask(
            t!("recycle.confirm_purge_title").into_owned(),
            body,
            t!("recycle.purge").into_owned(),
            true,
            ConfirmAction::NoBin {
                recycle,
                purge,
                follow,
            },
            window,
            cx,
        );
    }

    /// Asks about the items a recycle kept back as too big for the Recycle Bin (`too_big_ask`):
    /// Delete removes exactly those, permanently; Cancel leaves them. Called during render, since
    /// the dialog takes focus, and only once no other dialog is open.
    pub(super) fn poll_too_big_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_dialog.is_open() {
            return;
        }
        let Some((purge, follow)) = self.too_big_ask.take() else {
            return;
        };
        self.ask_no_recycle_bin(Vec::new(), purge, NoBinWhy::TooBig, follow, window, cx);
    }

    /// Asks about the items copies and moves kept back because the destination can't keep some of
    /// their properties (`properties_ask`), one operation at a time. Called during render, since
    /// the dialog takes focus, and only once no other dialog is open.
    pub(super) fn poll_properties_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_dialog.is_open() || self.properties_ask.is_empty() {
            return;
        }
        let ask = self.properties_ask.remove(0);
        self.ask_drop_properties(ask, window, cx);
    }

    /// Like File Explorer's question about properties that can't be copied: the destination (an
    /// exFAT drive, say) can't keep some of these items' properties, so they were left out.
    /// Asked once for the operation, naming the items like a failure report does; the confirm
    /// button copies or moves them without those properties, Skip leaves them out.
    fn ask_drop_properties(
        &mut self,
        ask: PropertiesAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names: Vec<String> = ask
            .rerun
            .items
            .iter()
            .map(|item| item_name(&item.source))
            .collect();
        let body = match names.as_slice() {
            [one] => t!("confirm.lossy_one", name = one.as_str()),
            many => t!(
                "confirm.lossy_many",
                count = arke_core::format::format_count(many.len()),
                names = some_names(many)
            ),
        }
        .into_owned();
        let ok = if ask.rerun.is_move() {
            t!("confirm.lossy_move")
        } else {
            t!("confirm.lossy_copy")
        }
        .into_owned();
        self.ask(
            t!("confirm.lossy_title").into_owned(),
            body,
            ok,
            false,
            ConfirmAction::DropProperties(Box::new(ask)),
            window,
            cx,
        );
    }

    /// Ask once before recycling (when "Confirm before deleting" is on).
    pub(super) fn ask_recycle(
        &mut self,
        paths: Vec<PathBuf>,
        follow: OpFollowUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = match paths.as_slice() {
            [one] => t!(
                "confirm.recycle_one",
                name = one
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            ),
            many => t!("confirm.recycle_many", count = many.len()),
        }
        .into_owned();
        self.ask(
            t!("confirm.recycle_title").into_owned(),
            body,
            t!("confirm.recycle_ok").into_owned(),
            true,
            ConfirmAction::Op(
                FileOp::Delete {
                    paths,
                    recycle: true,
                },
                follow,
            ),
            window,
            cx,
        );
    }

    /// Extension changed: ask once, like Explorer, since the file may no longer open.
    pub(super) fn ask_extension_change(
        &mut self,
        path: PathBuf,
        new_name: String,
        follow: OpFollowUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask(
            t!("confirm.ext_title").into_owned(),
            t!("confirm.ext_body", name = new_name.as_str()).into_owned(),
            t!("confirm.ext_ok").into_owned(),
            false,
            ConfirmAction::Op(FileOp::Rename { path, new_name }, follow),
            window,
            cx,
        );
    }

    /// Runs the open dialog's action.
    fn confirm_ok(&mut self, _: &ConfirmOk, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.confirm_dialog.open.take() else {
            return;
        };
        window.focus(&self.list_focus, cx);
        match confirm.action {
            ConfirmAction::Op(op, follow) => self.run_op(op, follow, cx),
            ConfirmAction::NoBin {
                recycle,
                purge,
                follow,
            } => {
                let purge_follow = super::ops::OpFollowUp::purge_part(&follow);
                if !recycle.is_empty() {
                    let follow = follow.recycled(recycle.len());
                    self.run_op(
                        FileOp::Delete {
                            paths: recycle,
                            recycle: true,
                        },
                        follow,
                        cx,
                    );
                }
                self.run_op(
                    FileOp::Delete {
                        paths: purge,
                        recycle: false,
                    },
                    purge_follow,
                    cx,
                );
            }
            ConfirmAction::DropProperties(ask) => self.run_without_properties(*ask, cx),
        }
        cx.notify();
    }

    /// Space presses the dialog's confirm button, which acts on the release. The press is kept
    /// from the list behind (Quick Look) and only counts if it began here.
    fn confirm_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "space"
            && !event.keystroke.modifiers.modified()
            && let Some(confirm) = self.confirm_dialog.open.as_mut()
        {
            // The button shows pressed while the key is down (a held key repeats: once).
            if !std::mem::replace(&mut confirm.space_down, true) {
                cx.notify();
            }
            cx.stop_propagation();
        }
    }

    /// Whether the dialog's confirm button is drawn pressed: Space is held down on it.
    #[cfg(test)]
    pub(crate) fn confirm_pressed_for_test(&self) -> bool {
        self.confirm_dialog
            .open
            .as_ref()
            .is_some_and(|c| c.space_down)
    }

    /// The release of a Space that went down in the dialog confirms.
    fn confirm_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key != "space" {
            return;
        }
        if let Some(confirm) = self.confirm_dialog.open.as_mut()
            && std::mem::take(&mut confirm.space_down)
        {
            cx.stop_propagation();
            self.confirm_ok(&ConfirmOk, window, cx);
        }
    }

    /// Cancel (Esc, the button, clicking outside): the dialog fades out. Confirming closes it at
    /// once, since the operation starts right away. Items kept back for properties the
    /// destination can't keep are skipped, and reported as such.
    fn confirm_cancel(&mut self, _: &ConfirmCancel, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut confirm) = self.confirm_dialog.open.take() {
            let skipped = match &mut confirm.action {
                ConfirmAction::DropProperties(ask) => Some(std::mem::take(&mut ask.failed)),
                ConfirmAction::Op(..) | ConfirmAction::NoBin { .. } => None,
            };
            crate::motion::Leaving::start(
                self,
                confirm,
                |this| &mut this.confirm_dialog.closing,
                cx,
            );
            window.focus(&self.list_focus, cx);
            if let Some(failed) = skipped {
                self.skip_without_properties(&failed, cx);
            }
            cx.notify();
        }
    }

    /// Whether a confirmation is open (tests).
    #[cfg(test)]
    pub(crate) fn confirm_title(&self) -> Option<String> {
        self.confirm_dialog
            .open
            .as_ref()
            .map(|c| c.title.to_string())
    }

    /// The open confirmation's text (tests).
    #[cfg(test)]
    pub(crate) fn confirm_body(&self) -> Option<String> {
        self.confirm_dialog
            .open
            .as_ref()
            .map(|c| c.body.to_string())
    }

    /// The open confirmation's confirm button (tests).
    #[cfg(test)]
    pub(crate) fn confirm_ok_label(&self) -> Option<String> {
        self.confirm_dialog.open.as_ref().map(|c| c.ok.to_string())
    }

    pub(super) fn render_confirm(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let viewport = window.viewport_size();
        if let Some(confirm) = &self.confirm_dialog.open {
            return Some(Self::confirm_dialog(confirm, None, viewport, cx));
        }
        // A cancelled dialog fading out. Its buttons and veil act on the open dialog, which is
        // already gone, so they do nothing meanwhile.
        let ghost = self.confirm_dialog.closing.as_ref()?;
        Some(Self::confirm_dialog(
            &ghost.value,
            Some(ghost.id("confirm-leave")),
            viewport,
            cx,
        ))
    }

    /// The veil and the dialog: entering, or (`leaving`: the ghost's animation id) fading out.
    #[expect(
        clippy::too_many_lines,
        reason = "the veil and the dialog are one element tree"
    )]
    fn confirm_dialog(
        confirm: &Confirm,
        leaving: Option<gpui::ElementId>,
        viewport: gpui::Size<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let out = leaving.is_some();
        // The veil covers the whole window (sidebar, tabs and title bar too) and, while the
        // dialog is open, takes every press, hover and wheel turn, so nothing behind it can be
        // clicked or changed (#368). Fading out, it lets them through like Quick Look's.
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("confirm-veil")
                    .when(!out, |d| {
                        d.occlude().on_scroll(|_, _, cx| cx.stop_propagation())
                    })
                    .w(viewport.width)
                    .h(viewport.height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme::veil())
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.confirm_cancel(&ConfirmCancel, window, cx);
                    }))
                    .child(
                        div()
                            .id("confirm")
                            .a11y(gpui::Role::AlertDialog, confirm.title.clone())
                            .aria_description(confirm.body.clone())
                            .key_context(CONTEXT)
                            .track_focus(&confirm.focus)
                            .on_action(cx.listener(Self::confirm_ok))
                            .on_action(cx.listener(Self::confirm_cancel))
                            .on_key_down(cx.listener(Self::confirm_key_down))
                            .on_key_up(cx.listener(Self::confirm_key_up))
                            .w(crate::theme::scaled_px(420.))
                            .p(theme::s_20())
                            .flex()
                            .flex_col()
                            .gap(theme::s_12())
                            .rounded(theme::r_12())
                            .bg(theme::overlay())
                            .shadow(theme::elev_3())
                            .ui_font()
                            .text_size(theme::fs_14())
                            .text_color(theme::text())
                            // A click inside isn't one outside. A keyboard click (Space released
                            // on the focused dialog) is left to `confirm_key_up`.
                            .on_click(|event, _, cx| {
                                if !event.is_keyboard() {
                                    cx.stop_propagation();
                                }
                            })
                            .child(
                                div()
                                    .text_size(theme::fs_15())
                                    .font_weight(theme::FW_STRONG)
                                    .child(confirm.title.clone()),
                            )
                            .child(
                                div()
                                    .text_color(theme::text_muted())
                                    .child(confirm.body.clone()),
                            )
                            .child(
                                div()
                                    .pt(theme::s_8())
                                    .flex()
                                    .flex_wrap()
                                    .justify_end()
                                    .gap(theme::s_8())
                                    .child(
                                        dialog_button(
                                            "confirm-cancel",
                                            confirm.action.cancel_label(),
                                            false,
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.confirm_cancel(&ConfirmCancel, window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        dialog_button(
                                            "confirm-ok",
                                            confirm.ok.clone(),
                                            true,
                                            confirm.danger,
                                        )
                                        // Space is held on it: pressed, as under the mouse.
                                        .when(confirm.space_down, |d| d.opacity(0.8))
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.confirm_ok(&ConfirmOk, window, cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .with_animation(
                        leaving.unwrap_or_else(|| gpui::ElementId::Name("confirm-appear".into())),
                        if out {
                            crate::motion::exit()
                        } else {
                            crate::motion::enter()
                        },
                        move |el, t| {
                            if out {
                                crate::motion::slide_out(el, t, 0., 0.)
                            } else {
                                crate::motion::slide_in(el, t, 0., 0.)
                            }
                        },
                    ),
            ),
        )
        .with_priority(2)
        .into_any_element()
    }
}

/// Dialog button: primary uses the accent color (danger for delete), the others are outlined.
pub(super) fn dialog_button(
    id: impl Into<gpui::ElementId>,
    label: SharedString,
    primary: bool,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    use crate::components::{Button, ButtonSize, ButtonVariant};
    let variant = match (primary, danger) {
        (true, true) => ButtonVariant::Danger,
        (true, false) => ButtonVariant::Primary,
        (false, _) => ButtonVariant::Standard,
    };
    Button::new(id, label)
        .variant(variant)
        .size(ButtonSize::Regular)
        .into_div()
}

/// Whether a rename changes the extension (folders and case-only changes don't count).
pub(crate) fn extension_changed(old: &str, new: &str) -> bool {
    let ext = |name: &str| {
        name.rfind('.')
            .filter(|&dot| dot > 0)
            .map(|dot| name[dot + 1..].to_lowercase())
    };
    ext(old) != ext(new)
}

/// An item's name for a message: its file name, else the whole path.
pub(super) fn item_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The first few of `names` for a message, then "and N more".
pub(super) fn some_names(names: &[String]) -> String {
    const NAMES: usize = 3;
    let mut shown = names
        .iter()
        .take(NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(&t!("ops.list_separator"));
    if names.len() > NAMES {
        shown.push_str(&t!("fail.more_items", count = names.len() - NAMES));
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::extension_changed;

    #[test]
    fn detects_extension_changes() {
        assert!(extension_changed("report.docx", "report.pdf"));
        assert!(extension_changed("report.docx", "report"));
        assert!(extension_changed("notes", "notes.txt"));
        assert!(!extension_changed("report.docx", "new report.docx"));
        assert!(!extension_changed("a.TXT", "b.txt"), "case doesn't count");
        assert!(
            !extension_changed(".gitignore", ".env"),
            "a leading dot is not an extension"
        );
    }
}
