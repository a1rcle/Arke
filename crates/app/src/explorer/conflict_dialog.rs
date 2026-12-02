//! The name conflict dialog: one per copy or move, listing every item whose name is taken where
//! it goes (nested ones by their path), with both sides' size and modified date and the newer one
//! marked, and a choice per item (Keep both, Replace, Skip) plus buttons that set them all. The
//! job waits on its own thread for the answer (`conflicts::settle_with_user`).
//!
//! Like the confirmation dialog (`confirm.rs`) it covers the whole window and owns the keyboard
//! while open: Enter goes on with the choices shown, Esc cancels (nothing runs), Up and Down move
//! between items, Left and Right (or 1, 2, 3) change the item's choice, and Ctrl+1, 2, 3 set every
//! item's. A click outside does nothing: the choices made so far stay. The list draws only the
//! rows in view, so thousands of conflicts stay smooth.

use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

use arke_core::filetype::{FileKind, kind_for_extension};
use arke_core::format::{format_count, format_size};
use gpui::{
    AnimationExt as _, App, ClickEvent, Context, FocusHandle, KeyBinding, ScrollStrategy,
    SharedString, UniformListScrollHandle, Window, actions, anchored, deferred, div, point,
    prelude::*, px, uniform_list,
};
use rust_i18n::t;

use super::Explorer;
use super::conflicts::{Ask, Choice, Conflict, Side};
use crate::a11y::A11yExt as _;
use crate::scrollbar::ScrollbarDrag;
use crate::shell::FileOp;
use crate::theme::{self, UiFont as _};

actions!(
    explorer,
    [
        ConflictGo,
        ConflictCancel,
        ConflictUp,
        ConflictDown,
        ConflictFirst,
        ConflictLast,
        ConflictPrevChoice,
        ConflictNextChoice,
        ConflictKeepBoth,
        ConflictReplace,
        ConflictSkip,
        ConflictKeepBothAll,
        ConflictReplaceAll,
        ConflictSkipAll,
    ]
);

const CONTEXT: &str = "ConflictDialog";

/// Rows shown at most before the list scrolls.
const ROWS_SHOWN: usize = 7;

pub(crate) fn bind_keys(cx: &mut App) {
    let at = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("enter", ConflictGo, at),
        KeyBinding::new("escape", ConflictCancel, at),
        KeyBinding::new("up", ConflictUp, at),
        KeyBinding::new("down", ConflictDown, at),
        KeyBinding::new("home", ConflictFirst, at),
        KeyBinding::new("end", ConflictLast, at),
        KeyBinding::new("left", ConflictPrevChoice, at),
        KeyBinding::new("right", ConflictNextChoice, at),
        KeyBinding::new("1", ConflictKeepBoth, at),
        KeyBinding::new("2", ConflictReplace, at),
        KeyBinding::new("3", ConflictSkip, at),
        KeyBinding::new("ctrl-1", ConflictKeepBothAll, at),
        KeyBinding::new("ctrl-2", ConflictReplaceAll, at),
        KeyBinding::new("ctrl-3", ConflictSkipAll, at),
    ]);
}

/// A row's height: the name and a line for each side.
fn row_h() -> gpui::Pixels {
    // The name and two detail lines, with room above and below so that a row's last line
    // doesn't read as the first of the next.
    theme::scaled_px(76.)
}

/// The open dialog.
struct Dialog {
    ask: Box<Ask>,
    /// One per conflict, in the list's order.
    choices: Vec<Choice>,
    /// The row the keys act on.
    cursor: usize,
    title: SharedString,
    body: SharedString,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    scrollbar: ScrollbarDrag,
}

/// The dialog's own state: the one open and the jobs waiting to ask. Only this module changes it.
pub(crate) struct Asks {
    open: Option<Dialog>,
    waiting: VecDeque<Box<Ask>>,
}

impl Asks {
    pub(super) const fn new() -> Self {
        Self {
            open: None,
            waiting: VecDeque::new(),
        }
    }

    /// The dialog is open.
    pub(super) const fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

/// The dialog's title and text for `ask`: which names are taken where, and a line saying that
/// folders merge when some do.
fn question(ask: &Ask) -> (String, String) {
    let scan = &ask.scan;
    let dest = match &scan.op {
        FileOp::Copy { dest, .. } | FileOp::Move { dest, .. } => dest.file_name().map_or_else(
            || dest.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        _ => String::new(),
    };
    let mut body = match scan.conflicts.as_slice() {
        [one] => t!("conflict.one", name = one.rel, dest = dest),
        many => t!(
            "conflict.many",
            count = format_count(many.len()),
            dest = dest
        ),
    }
    .into_owned();
    if scan.merges {
        body.push_str(&t!("confirm.gap"));
        body.push_str(&t!("conflict.merged"));
    }
    (t!("conflict.title").into_owned(), body)
}

/// "12 KB · 1/2/2026 10:00" for a file, "Folder · ..." for a folder.
fn details(side: &Side, time: &dyn Fn(std::time::SystemTime) -> String) -> String {
    let what = if side.is_dir {
        t!("conflict.folder").into_owned()
    } else {
        format_size(side.size)
    };
    match side.modified {
        Some(modified) => format!("{what}{}{}", t!("ops.separator"), time(modified)),
        None => what,
    }
}

/// The kind icon for a conflicting item.
fn kind_of(conflict: &Conflict) -> FileKind {
    if conflict.incoming.is_dir {
        return FileKind::Folder;
    }
    let ext = conflict
        .rel
        .rsplit_once('.')
        .map_or("", |(_, ext)| ext)
        .to_lowercase();
    kind_for_extension(&ext)
}

fn choice_label(choice: Choice) -> String {
    match choice {
        Choice::KeepBoth => t!("conflict.keep_both"),
        Choice::Replace => t!("conflict.replace"),
        Choice::Skip => t!("conflict.skip"),
    }
    .into_owned()
}

impl Explorer {
    /// A job asks about the names taken in its destination: the dialog opens on the next frame
    /// (see [`Self::poll_conflict_ask`]), after any open before it.
    pub(super) fn handle_conflict_ask(&mut self, ask: Box<Ask>, cx: &mut Context<Self>) {
        self.confirm_dialog.conflicts.waiting.push_back(ask);
        // Drawn only while this pane is: in a tab in the background the job would wait unseen
        // (its turn on the drive can come long after the paste, #642).
        cx.emit(super::ExplorerEvent::ConflictAsked);
        cx.notify();
    }

    /// Opens the next question once no other dialog is open, and closes one whose job was
    /// cancelled meanwhile (in the operation center). Called during render, since the dialog
    /// takes focus.
    pub(super) fn poll_conflict_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::atomic::Ordering;
        let cancelled = self
            .confirm_dialog
            .conflicts
            .open
            .as_ref()
            .is_some_and(|open| open.ask.progress.cancel.load(Ordering::Relaxed));
        if cancelled {
            self.answer_conflicts(None, window, cx);
            return;
        }
        if self.confirm_dialog.is_open() {
            return;
        }
        let asks = &mut self.confirm_dialog.conflicts;
        while let Some(ask) = asks.waiting.pop_front() {
            if ask.progress.cancel.load(Ordering::Relaxed) {
                let _ = ask.reply.send(None);
                continue;
            }
            let (title, body) = question(&ask);
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            asks.open = Some(Dialog {
                choices: vec![Choice::KeepBoth; ask.scan.conflicts.len()],
                ask,
                cursor: 0,
                title: title.into(),
                body: body.into(),
                focus,
                scroll: UniformListScrollHandle::new(),
                scrollbar: ScrollbarDrag::default(),
            });
            cx.notify();
            break;
        }
    }

    /// Closes the dialog with `answer` (`None` is Cancel) for the job waiting on it.
    fn answer_conflicts(
        &mut self,
        answer: Option<Vec<Choice>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.confirm_dialog.conflicts.open.take() else {
            return;
        };
        // The job may have stopped meanwhile: then nobody waits for the answer.
        let _ = open.ask.reply.send(answer);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn conflict_go(&mut self, _: &ConflictGo, window: &mut Window, cx: &mut Context<Self>) {
        let choices = self
            .confirm_dialog
            .conflicts
            .open
            .as_ref()
            .map(|open| open.choices.clone());
        if let Some(choices) = choices {
            self.answer_conflicts(Some(choices), window, cx);
        }
    }

    fn conflict_cancel(&mut self, _: &ConflictCancel, window: &mut Window, cx: &mut Context<Self>) {
        self.answer_conflicts(None, window, cx);
    }

    /// Moves the keys' row to `to` (clamped) and keeps it in view.
    fn conflict_cursor(&mut self, to: impl FnOnce(usize, usize) -> usize, cx: &mut Context<Self>) {
        let Some(open) = self.confirm_dialog.conflicts.open.as_mut() else {
            return;
        };
        let count = open.choices.len();
        if count == 0 {
            return;
        }
        open.cursor = to(open.cursor, count).min(count - 1);
        open.scroll
            .scroll_to_item(open.cursor, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn conflict_up(&mut self, _: &ConflictUp, _: &mut Window, cx: &mut Context<Self>) {
        self.conflict_cursor(|at, _| at.saturating_sub(1), cx);
    }

    fn conflict_down(&mut self, _: &ConflictDown, _: &mut Window, cx: &mut Context<Self>) {
        self.conflict_cursor(|at, _| at + 1, cx);
    }

    fn conflict_first(&mut self, _: &ConflictFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.conflict_cursor(|_, _| 0, cx);
    }

    fn conflict_last(&mut self, _: &ConflictLast, _: &mut Window, cx: &mut Context<Self>) {
        self.conflict_cursor(|_, count| count, cx);
    }

    /// Sets row `ix`'s choice, if that item allows it.
    fn choose_conflict(&mut self, ix: usize, choice: Choice, cx: &mut Context<Self>) {
        let Some(open) = self.confirm_dialog.conflicts.open.as_mut() else {
            return;
        };
        let allowed = open
            .ask
            .scan
            .conflicts
            .get(ix)
            .is_some_and(|c| c.allows(choice));
        if let (true, Some(slot)) = (allowed, open.choices.get_mut(ix)) {
            *slot = choice;
            open.cursor = ix;
            cx.notify();
        }
    }

    /// Sets the choice of the keys' row.
    fn choose_at_cursor(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if let Some(at) = self
            .confirm_dialog
            .conflicts
            .open
            .as_ref()
            .map(|o| o.cursor)
        {
            self.choose_conflict(at, choice, cx);
        }
    }

    /// The keys' row takes the choice before or after its own (skipping one it doesn't allow).
    fn step_choice(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(open) = self.confirm_dialog.conflicts.open.as_ref() else {
            return;
        };
        let at = open.cursor;
        let (Some(conflict), Some(current)) =
            (open.ask.scan.conflicts.get(at), open.choices.get(at))
        else {
            return;
        };
        let allowed: Vec<Choice> = Choice::ALL
            .into_iter()
            .filter(|c| conflict.allows(*c))
            .collect();
        let Some(now) = allowed.iter().position(|c| c == current) else {
            return;
        };
        let next = if forward {
            (now + 1).min(allowed.len() - 1)
        } else {
            now.saturating_sub(1)
        };
        if let Some(choice) = allowed.get(next).copied() {
            self.choose_conflict(at, choice, cx);
        }
    }

    /// Every row takes `choice`; a row that doesn't allow it (Replace for a file against a
    /// folder) keeps its own.
    fn choose_all(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let Some(open) = self.confirm_dialog.conflicts.open.as_mut() else {
            return;
        };
        for (slot, conflict) in open.choices.iter_mut().zip(&open.ask.scan.conflicts) {
            if conflict.allows(choice) {
                *slot = choice;
            }
        }
        cx.notify();
    }

    /// The open dialog's rows and their choices (tests): the item's path from the destination,
    /// whether it may be replaced, and its choice.
    #[cfg(test)]
    pub(crate) fn conflict_rows(&self) -> Option<Vec<(String, bool, Choice)>> {
        let open = self.confirm_dialog.conflicts.open.as_ref()?;
        Some(
            open.ask
                .scan
                .conflicts
                .iter()
                .zip(&open.choices)
                .map(|(c, choice)| (c.rel.to_string(), c.replaceable, *choice))
                .collect(),
        )
    }

    /// The open dialog's text and the keys' row (tests).
    #[cfg(test)]
    pub(crate) fn conflict_text(&self) -> Option<(String, String, usize)> {
        let open = self.confirm_dialog.conflicts.open.as_ref()?;
        Some((open.title.to_string(), open.body.to_string(), open.cursor))
    }

    /// The veil and the dialog, while one is open.
    #[expect(
        clippy::too_many_lines,
        reason = "the veil and the dialog are one element tree, keys included"
    )]
    pub(super) fn render_conflicts(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let open = self.confirm_dialog.conflicts.open.as_ref()?;
        let viewport = window.viewport_size();
        let margin = theme::s_24();
        let count = open.choices.len();
        let list = uniform_list(
            "conflict-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                this.render_conflict_rows(range, cx)
            }),
        )
        .track_scroll(&open.scroll)
        .size_full();
        let list_h = row_h() * count.min(ROWS_SHOWN) as f32;
        let all = |id: &'static str, choice: Choice, label: String| {
            super::confirm::dialog_button(id, label.into(), false, false)
                .debug_selector(move || id.to_owned())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.choose_all(choice, cx);
                }))
        };
        let dialog = div()
            .id("conflict-dialog")
            .a11y(gpui::Role::Dialog, open.title.clone())
            .aria_description(open.body.clone())
            .key_context(CONTEXT)
            .track_focus(&open.focus)
            .on_action(cx.listener(Self::conflict_go))
            .on_action(cx.listener(Self::conflict_cancel))
            .on_action(cx.listener(Self::conflict_up))
            .on_action(cx.listener(Self::conflict_down))
            .on_action(cx.listener(Self::conflict_first))
            .on_action(cx.listener(Self::conflict_last))
            .on_action(cx.listener(|this, _: &ConflictPrevChoice, _, cx| {
                this.step_choice(false, cx);
            }))
            .on_action(cx.listener(|this, _: &ConflictNextChoice, _, cx| {
                this.step_choice(true, cx);
            }))
            .on_action(cx.listener(|this, _: &ConflictKeepBoth, _, cx| {
                this.choose_at_cursor(Choice::KeepBoth, cx);
            }))
            .on_action(cx.listener(|this, _: &ConflictReplace, _, cx| {
                this.choose_at_cursor(Choice::Replace, cx);
            }))
            .on_action(cx.listener(|this, _: &ConflictSkip, _, cx| {
                this.choose_at_cursor(Choice::Skip, cx);
            }))
            .on_action(cx.listener(|this, _: &ConflictKeepBothAll, _, cx| {
                this.choose_all(Choice::KeepBoth, cx);
            }))
            .on_action(cx.listener(|this, _: &ConflictReplaceAll, _, cx| {
                this.choose_all(Choice::Replace, cx);
            }))
            .on_action(cx.listener(|this, _: &ConflictSkipAll, _, cx| {
                this.choose_all(Choice::Skip, cx);
            }))
            .w(theme::scaled_px(640.))
            .max_w(viewport.width - margin * 2.)
            .max_h(viewport.height - margin * 2.)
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
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .child(open.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(theme::text_muted())
                    .child(open.body.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .text_color(theme::text_muted())
                            .child(t!("conflict.for_all").into_owned()),
                    )
                    .child(all(
                        "conflict-all-keep",
                        Choice::KeepBoth,
                        t!("conflict.all_keep_both").into_owned(),
                    ))
                    .child(all(
                        "conflict-all-replace",
                        Choice::Replace,
                        t!("conflict.all_replace").into_owned(),
                    ))
                    .child(all(
                        "conflict-all-skip",
                        Choice::Skip,
                        t!("conflict.all_skip").into_owned(),
                    )),
            )
            .child(
                div()
                    .id("conflict-list")
                    .a11y_list(|| t!("conflict.list").into_owned(), count)
                    .relative()
                    .w_full()
                    .h(list_h)
                    .min_h(row_h())
                    .flex_shrink(1.)
                    .border_t_1()
                    .border_b_1()
                    .border_color(theme::line())
                    .child(list)
                    .child(crate::scrollbar::scrollbar(
                        open.scroll.0.borrow().base_handle.clone(),
                        Rc::clone(&open.scrollbar),
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme::s_8())
                    .child(
                        super::confirm::dialog_button(
                            "conflict-cancel",
                            t!("confirm.cancel").into_owned().into(),
                            false,
                            false,
                        )
                        .debug_selector(|| "conflict-cancel".to_owned())
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.conflict_cancel(&ConflictCancel, window, cx);
                            },
                        )),
                    )
                    .child(
                        super::confirm::dialog_button(
                            "conflict-go",
                            t!("conflict.go").into_owned().into(),
                            true,
                            false,
                        )
                        .debug_selector(|| "conflict-go".to_owned())
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.conflict_go(&ConflictGo, window, cx);
                            },
                        )),
                    ),
            );
        // The veil covers the whole window and takes every press, hover and wheel turn, so
        // nothing behind it can be clicked or changed. A click on it does nothing: the choices
        // made so far are worth keeping.
        Some(
            deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("conflict-veil")
                        .occlude()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .w(viewport.width)
                        .h(viewport.height)
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme::veil())
                        .child(dialog.with_animation(
                            "conflict-appear",
                            crate::motion::enter(),
                            |el, t| crate::motion::slide_in(el, t, 0., 0.),
                        )),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The rows in view.
    fn render_conflict_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(open) = self.confirm_dialog.conflicts.open.as_ref() else {
            return Vec::new();
        };
        let shell = &self.services.shell;
        let time = |at: std::time::SystemTime| shell.format_time(at);
        range
            .filter_map(|ix| {
                let conflict = open.ask.scan.conflicts.get(ix)?;
                let choice = *open.choices.get(ix)?;
                let at_cursor = open.cursor == ix;
                // Marked only where the times shown differ: a few seconds apart reads as the same.
                let newer = conflict.incoming_newer().filter(|_| {
                    let shown = |side: &Side| side.modified.map(&time);
                    shown(&conflict.incoming) != shown(&conflict.existing)
                });
                let line = |label: String, mark: bool| {
                    div()
                        .flex()
                        .min_w_0()
                        .gap(theme::s_4())
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(div().min_w_0().truncate().child(label))
                        .when(mark, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_color(theme::signal())
                                    .font_weight(theme::FW_STRONG)
                                    .child(t!("conflict.newer").into_owned()),
                            )
                        })
                };
                let incoming = t!(
                    "conflict.incoming",
                    details = details(&conflict.incoming, &time)
                )
                .into_owned();
                let existing = t!(
                    "conflict.existing",
                    details = details(&conflict.existing, &time)
                )
                .into_owned();
                let label = {
                    let name = conflict.rel.to_string();
                    let (incoming, existing) = (incoming.clone(), existing.clone());
                    let choice = choice_label(choice);
                    move || crate::a11y::item_label(&name, &[incoming, existing, choice])
                };
                let row = div()
                    .id(("conflict-row", ix))
                    .debug_selector(move || format!("conflict-row-{ix}"))
                    .a11y_item(ix, false, at_cursor, label)
                    .w_full()
                    .h(row_h())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .rounded(theme::r_8())
                    .when(at_cursor, |d| d.bg(theme::selection()))
                    .when(!at_cursor, |d| d.hover(|s| s.bg(theme::wash())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.conflict_cursor(|_, _| ix, cx);
                    }))
                    .child(super::kind_icon(kind_of(conflict), theme::icon_lg()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(theme::s_2())
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    // A long path keeps its end: the item's own name.
                                    .text_ellipsis_start()
                                    .child(SharedString::from(conflict.rel.to_string())),
                            )
                            .child(line(incoming, newer == Some(true)))
                            .child(line(existing, newer == Some(false))),
                    )
                    .child(Self::render_choices(ix, conflict, choice, cx));
                Some(row.into_any_element())
            })
            .collect()
    }

    /// A row's choices as a segmented control; one the item doesn't allow is dimmed.
    fn render_choices(
        ix: usize,
        conflict: &Conflict,
        current: Choice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        crate::components::Segmented::new()
            .into_div()
            .flex_none()
            .items_center()
            .children(Choice::ALL.into_iter().enumerate().map(|(k, choice)| {
                let active = choice == current;
                let enabled = conflict.allows(choice);
                let label = choice_label(choice);
                div()
                    .id(("conflict-choice", ix * Choice::ALL.len() + k))
                    .debug_selector(move || format!("conflict-{ix}-{k}"))
                    .a11y(gpui::Role::RadioButton, label.clone())
                    .aria_toggled(crate::a11y::toggled(active))
                    .a11y_disabled(!enabled)
                    .h(super::viewopts::segment_h())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .text_size(theme::fs_12())
                    .whitespace_nowrap()
                    .when(active || enabled, |d| {
                        crate::components::segment(d, active, theme::text_subtle())
                    })
                    .when(!active && enabled, |d| {
                        d.cursor_pointer().on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.choose_conflict(ix, choice, cx);
                            },
                        ))
                    })
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
                    .child(label)
            }))
    }
}
