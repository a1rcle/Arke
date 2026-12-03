//! The pane's toasts: the notice ("Copied 3 items", with Undo or another action), progress of
//! file operations and extraction, and errors, stacked in the paper's bottom-right.

use rust_i18n::t;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AnyElement, App, ClickEvent, Context, Window, div, prelude::*, svg};

use super::super::{ErrorAction, Explorer};
use super::Tone;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::op_center::ToastDelays;
use crate::theme;

/// How long regular toasts stay before closing
const NOTICE_TTL: Duration = Duration::from_secs(5);
/// A notice with Undo stays longer, so there's time to reach the button.
const NOTICE_UNDO_TTL: Duration = Duration::from_secs(10);
/// Delay keys of the progress toasts (see [`ToastDelays`]).
const OPS_TOAST: &str = "ops";
const EXTRACT_TOAST: &str = "extract";

impl Explorer {
    /// Regular toasts close after a while; errors and progress don't.
    pub(super) fn schedule_notice_dismiss(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = self.notice.text.clone() else {
            return;
        };
        if self
            .notice
            .toast
            .timer
            .as_ref()
            .is_some_and(|(n, _)| *n == notice)
        {
            return;
        }
        let shown = notice.clone();
        let ttl = if self
            .notice
            .undo
            .as_ref()
            .is_some_and(|(text, _)| *text == notice)
            || self
                .notice
                .action
                .as_ref()
                .is_some_and(|a| a.text == notice)
        {
            NOTICE_UNDO_TTL
        } else {
            NOTICE_TTL
        };
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ttl).await;
            let _ = this.update(cx, |this, cx| {
                if this.notice.text.as_deref() == Some(shown.as_str()) {
                    this.notice.text = None;
                    cx.notify();
                }
            });
        });
        self.notice.toast.timer = Some((notice, task));
    }

    /// Running file operation: current item, progress bar, cancel. Also drawn by other views
    /// that run an operation of their own (the Recycle Bin page).
    pub(crate) fn op_toast<V: 'static>(
        progress: &Arc<crate::shell::OpProgress>,
        verb: &'static str,
        cx: &mut Context<V>,
    ) -> AnyElement {
        use std::sync::atomic::Ordering;
        let done = progress.done.load(Ordering::Relaxed);
        let total = progress.work_total.load(Ordering::Relaxed);
        let so_far = progress.work_done.load(Ordering::Relaxed);
        let cancelling = progress.cancel.load(Ordering::Relaxed);
        let op = t!(verb);
        // If the operation center has this job, use its text (percent, speed, time left) and
        // progress so both match.
        let job = crate::op_center::OpCenter::jobs(cx)
            .iter()
            .find(|job| Arc::ptr_eq(&job.progress, progress))
            .map(|job| (job.detail(), job.fraction()));
        if let Some((detail, fraction)) = job.filter(|_| !cancelling) {
            let cancel = Arc::clone(progress);
            return toast(
                "toast-ops",
                crate::op_center::op_icon(verb),
                t!("toast.op_detail", op = op, detail = detail).into_owned(),
                Tone::Normal,
                fraction.map_or(Progress::Indeterminate, Progress::Fraction),
                vec![(
                    t!("toast.cancel"),
                    Box::new(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cancel.cancel.store(true, Ordering::Relaxed);
                        cx.notify();
                    })) as Listener,
                )],
            );
        }
        let text = if cancelling {
            t!("toast.op_cancelling", op = op).into_owned()
        } else if done == 0 {
            // Windows is still enumerating the items.
            t!("toast.op_preparing", op = op).into_owned()
        } else {
            t!(
                "toast.op_progress",
                op = op,
                done = arke_core::format::format_count(usize::try_from(done).unwrap_or(usize::MAX))
            )
            .into_owned()
        };
        let bar = if total > 0 && done > 0 {
            Progress::Fraction(so_far.min(total) as f32 / total as f32)
        } else {
            Progress::Indeterminate
        };
        let cancel = Arc::clone(progress);
        toast(
            "toast-ops",
            crate::op_center::op_icon(verb),
            text,
            Tone::Normal,
            bar,
            (!cancelling)
                .then(|| {
                    (
                        t!("toast.cancel"),
                        Box::new(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cancel.cancel.store(true, Ordering::Relaxed);
                            cx.notify();
                        })) as Listener,
                    )
                })
                .into_iter()
                .collect(),
        )
    }

    /// Short message with Close, plus Undo when it reports an operation that can still be undone.
    fn notice_toast(&self, notice: &str, cx: &mut Context<Self>) -> AnyElement {
        let mut actions: Vec<(_, Listener)> = Vec::new();
        if let Some((_, id)) = self
            .notice
            .undo
            .as_ref()
            .filter(|(text, id)| text == notice && super::super::UndoHistory::has(cx, *id))
        {
            let id = *id;
            actions.push((
                t!("toast.undo"),
                Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.notice.text = None;
                    this.undo_op(id, cx);
                })),
            ));
        }
        if let Some(action) = self.notice.action.as_ref().filter(|a| a.text == notice) {
            let run = std::rc::Rc::clone(&action.run);
            actions.push((
                std::borrow::Cow::Owned(action.label.to_string()),
                Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.notice.text = None;
                    this.notice.action = None;
                    // After this view's update: the action may read it (the sidebar does).
                    let run = std::rc::Rc::clone(&run);
                    cx.defer(move |cx| run(cx));
                    cx.notify();
                })),
            ));
        }
        actions.push((
            t!("toast.close"),
            Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice.text = None;
                cx.notify();
            })),
        ));
        toast(
            "toast-notice",
            Icon::ArrowRight,
            notice.to_owned(),
            Tone::Normal,
            Progress::None,
            actions,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "each toast and its actions, in order"
    )]
    fn render_toasts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut toasts: Vec<AnyElement> = Vec::new();
        let view = cx.entity_id();
        // Progress toasts wait: short jobs are only in the operation center.
        if let Some(job) = self
            .archives.jobs
            // The one running; the others wait in the progress center.
            .first()
            .filter(|_| ToastDelays::shown(cx, view, EXTRACT_TOAST))
        {
            let p = job.progress;
            let progress = if p.total > 0 {
                Progress::Fraction(p.done.min(p.total) as f32 / p.total as f32)
            } else {
                Progress::Indeterminate
            };
            toasts.push(toast(
                "toast-extract",
                Icon::FolderPlus,
                if job.compress {
                    t!("toast.compressing", name = job.name).into_owned()
                } else {
                    t!("toast.extracting", name = job.name).into_owned()
                },
                Tone::Normal,
                progress,
                vec![(
                    t!("toast.cancel"),
                    Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel_extract();
                        cx.notify();
                    })),
                )],
            ));
        }
        if self.running.count() > 0 {
            if ToastDelays::shown(cx, view, OPS_TOAST) {
                if let Some((progress, verb)) = &self.running.progress {
                    toasts.push(Self::op_toast(progress, verb, cx));
                } else {
                    toasts.push(toast(
                        "toast-ops",
                        Icon::Copy,
                        t!("toast.ops_running").into_owned(),
                        Tone::Normal,
                        Progress::Indeterminate,
                        Vec::new(),
                    ));
                }
            }
        } else if let Some(notice) = &self.notice.text {
            toasts.push(self.notice_toast(notice, cx));
        }
        if let Some(error) = &self.error {
            let action: Option<(_, Listener)> = self.error_action.as_ref().map(|a| {
                let label = match a {
                    ErrorAction::Retry(_) | ErrorAction::RetryOp(_) => t!("toast.retry"),
                    ErrorAction::Login(_) => t!("toast.login"),
                    ErrorAction::OpenDefault(_) => t!("toast.open_default"),
                    ErrorAction::Elevate(_) => t!("elevate.continue"),
                };
                let listener: Listener =
                    Box::new(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.run_error_action(window, cx);
                    }));
                (label, listener)
            });
            // The summary's full list: the names and reasons of every item that failed.
            let failures = self
                .error_failures
                .as_ref()
                .filter(|(text, _)| text == error)
                .map(|(_, list)| list);
            let details: Option<(_, Listener)> = failures.map(|list| {
                let label = if list.open {
                    t!("toast.failures_hide")
                } else {
                    t!("toast.failures_show", count = list.lines.len())
                };
                let listener: Listener = Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some((_, list)) = this.error_failures.as_mut() {
                        list.open = !list.open;
                    }
                    cx.notify();
                }));
                (label, listener)
            });
            if let Some(list) = failures.filter(|list| list.open) {
                toasts.push(failure_list_card(&list.lines));
            }
            // Errors stay until dismissed (or the folder changes), so they can always be closed.
            let close: Listener = Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.error = None;
                this.error_action = None;
                cx.notify();
            }));
            toasts.push(toast(
                "toast-error",
                Icon::Close,
                error.clone(),
                Tone::Danger,
                Progress::None,
                details
                    .into_iter()
                    .chain(action)
                    .chain(std::iter::once((t!("toast.close"), close)))
                    .collect(),
            ));
        }
        if toasts.is_empty() {
            return None;
        }
        Some(
            div()
                .absolute()
                .right(theme::s_16())
                .bottom(theme::s_16())
                .w(crate::theme::scaled_px(360.))
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .children(toasts)
                .into_any_element(),
        )
    }

    /// The notice toast as drawn now: its text and whether it offers Undo. Only shown while no
    /// operation runs (the progress toast takes its place).
    fn shown_notice(&self, cx: &App) -> Option<(String, bool)> {
        let notice = self
            .notice
            .text
            .as_ref()
            .filter(|_| self.running.count() == 0)?;
        let undo =
            self.notice.undo.as_ref().is_some_and(|(text, id)| {
                text == notice && super::super::UndoHistory::has(cx, *id)
            }) || self
                .notice
                .action
                .as_ref()
                .is_some_and(|a| &a.text == notice);
        Some((notice.clone(), undo))
    }

    /// A notice that just went away (timed out, closed, replaced by nothing) fades out. Notices are
    /// cleared from many places, so this compares what is shown with the last frame instead.
    pub(super) fn track_notice_exit(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_notice(cx);
        if shown == self.notice.toast.shown {
            return;
        }
        let gone = std::mem::replace(&mut self.notice.toast.shown, shown);
        if self.notice.toast.shown.is_some() {
            self.notice.toast.closing = None;
        } else if let Some(gone) = gone {
            crate::motion::Leaving::start(self, gone, |this| &mut this.notice.toast.closing, cx);
        }
    }

    /// Starts the delay of the progress toasts when a job begins and forgets it when the job ends.
    pub(super) fn track_progress_toasts(&mut self, cx: &mut Context<Self>) {
        ToastDelays::track(cx, OPS_TOAST, self.running.count() > 0);
        ToastDelays::track(cx, EXTRACT_TOAST, !self.archives.jobs.is_empty());
    }

    /// The toasts up now, or else a notice that is fading out.
    pub(super) fn render_toast_stack(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.render_toasts(cx)
            .or_else(|| self.render_leaving_notice())
    }

    /// The faded-out notice, where it was. Drawn only when no other toast is up, so it never
    /// overlaps one. Its buttons are drawn (inert) so the text wraps, and the buttons sit beside
    /// or below it, as they did.
    fn render_leaving_notice(&self) -> Option<AnyElement> {
        let ghost = self.notice.toast.closing.as_ref()?;
        let (text, undo) = &ghost.value;
        let noop = || -> Listener { Box::new(|_, _, _| {}) };
        let mut actions: Vec<(std::borrow::Cow<'static, str>, Listener)> = Vec::new();
        if *undo {
            actions.push((t!("toast.undo"), noop()));
        }
        actions.push((t!("toast.close"), noop()));
        let toast = toast_body(
            "toast-notice",
            Icon::ArrowRight,
            text.clone(),
            Tone::Normal,
            Progress::None,
            actions,
        );
        Some(
            div()
                .absolute()
                .right(theme::s_16())
                .bottom(theme::s_16())
                .w(crate::theme::scaled_px(360.))
                .flex()
                .flex_col()
                .child(crate::motion::leave(
                    div().child(toast),
                    ghost.id("toast-leave"),
                    0.,
                    crate::motion::NUDGE,
                ))
                .into_any_element(),
        )
    }
}

type Listener = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Toast progress bar
#[derive(Clone, Copy)]
enum Progress {
    None,
    /// Unknown remaining time: draw a fixed-length segment
    Indeterminate,
    Fraction(f32),
}

/// An error toast with Close, for views outside the file list (the Recycle Bin page).
pub(crate) fn error_toast(
    id: &'static str,
    text: String,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    toast(
        id,
        Icon::Close,
        text,
        Tone::Danger,
        Progress::None,
        vec![(t!("toast.close"), Box::new(on_close) as Listener)],
    )
}

/// A toast that rises in when it first shows up.
fn toast(
    id: &'static str,
    icon: Icon,
    text: String,
    tone: Tone,
    progress: Progress,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
) -> AnyElement {
    crate::motion::appear(
        div().child(toast_body(id, icon, text, tone, progress, actions)),
        gpui::ElementId::Name(format!("{id}-appear").into()),
        0.,
        crate::motion::NUDGE,
    )
}

/// Every item an error summarized, name and reason each, scrolling when there are many (#575).
fn failure_list_card(lines: &std::sync::Arc<[String]>) -> AnyElement {
    div()
        .id("toast-failures")
        .debug_selector(|| "toast-failures".to_owned())
        .max_h(crate::theme::scaled_px(220.))
        .overflow_y_scroll()
        .px(theme::s_16())
        .py(theme::s_8())
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_float())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .children(lines.iter().map(|line| div().child(line.clone())))
        .into_any_element()
}

fn toast_body(
    id: &'static str,
    icon: Icon,
    text: String,
    tone: Tone,
    progress: Progress,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
) -> AnyElement {
    let danger = tone == Tone::Danger;
    let a11y_role = if danger {
        gpui::Role::Alert
    } else {
        gpui::Role::Status
    };
    // Errors read like a WinUI InfoBar (critical): a soft red fill, the message in regular ink
    // and only the icon in the danger color. A red paragraph is hard to read and looks alarming.
    let glyph = if danger {
        // The "i" upside down is an exclamation mark in a circle, the error glyph.
        svg()
            .path(Icon::Info.path())
            .with_transformation(gpui::Transformation::rotate(gpui::radians(
                std::f32::consts::PI,
            )))
            .text_color(theme::danger())
    } else {
        svg().path(icon.path()).text_color(theme::text_muted())
    };
    // Messages are read out when they appear; progress text changes too often for that, so a
    // reader finds it by moving there (the bar below reports the percentage).
    let toast = div().id(id);
    let toast = if matches!(progress, Progress::None) {
        toast.a11y_live(a11y_role, text.clone())
    } else {
        toast.a11y(a11y_role, text.clone())
    };
    toast
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .px(theme::s_16())
        .py(theme::s_12())
        .rounded(theme::r_12())
        .bg(if danger {
            theme::danger_surface()
        } else {
            theme::overlay()
        })
        .shadow(theme::elev_float())
        .child(toast_row(
            id,
            glyph.size(theme::icon()).flex_none(),
            text,
            actions,
            // Progress text changes as the job runs: its Cancel stays beside it rather than
            // jumping between lines whenever the text gets a little longer or shorter.
            matches!(progress, Progress::None),
        ))
        .children(
            match progress {
                Progress::None => None,
                Progress::Indeterminate => Some((0.3, None)),
                Progress::Fraction(f) => Some((f, Some(f))),
            }
            .map(|(fraction, known)| {
                div()
                    .id("toast-progress")
                    .a11y_progress(known)
                    .h(theme::s_4())
                    .w_full()
                    .rounded(theme::R_FULL)
                    .bg(theme::line())
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded(theme::R_FULL)
                            .bg(theme::signal())
                            .w(gpui::relative(fraction)),
                    )
            }),
        )
        .into_any_element()
}

/// Most lines a toast's message takes before it ends in "…". With the buttons out of the way the
/// message has about 300 px, so six lines hold some 250 characters: an error naming a long full
/// path still reads whole, and even a clamped toast stays under 200 px tall.
const TOAST_LINES: usize = 6;

/// A toast's icon and message, then its buttons. Like a WinUI InfoBar, the buttons sit beside a
/// message that fits on one line next to them ("Copied", Close) and, when `wrap` is set and it
/// doesn't, move to a line of their own below it, right-aligned, so the message gets the toast's
/// whole width instead of a narrow column beside them. Without `wrap` (progress) the message stays
/// on one line, ending in "…" when it is too long, so the icon, the text and Cancel stay lined
/// up on its middle (the operation center shows the whole line).
fn toast_row(
    id: &'static str,
    glyph: impl IntoElement,
    text: String,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
    wrap: bool,
) -> impl IntoElement {
    let buttons = (!actions.is_empty()).then(|| {
        div()
            .debug_selector(move || format!("{id}-actions"))
            .ml_auto()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            .children(
                actions
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (label, on_click))| {
                        toast_button(id, ix, label.into_owned(), on_click)
                    }),
            )
    });
    let row = div()
        .flex()
        .items_center()
        .gap_x(theme::s_8())
        .gap_y(theme::s_4());
    let row = if wrap { row.flex_wrap() } else { row };
    row.child(
        // Grows from the message's own width (not `flex_1`'s zero basis), so a message too wide
        // to sit beside the buttons pushes them to the next line.
        div()
            .flex_auto()
            .min_w_0()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child(glyph)
            .child({
                let message = div().debug_selector(move || format!("{id}-text")).min_w_0();
                let message = if wrap {
                    message.line_clamp(TOAST_LINES).text_ellipsis()
                } else {
                    message.truncate()
                };
                message.child(text)
            }),
    )
    .children(buttons)
}

/// One of a toast's buttons: quiet text that lights up on hover.
fn toast_button(
    id: &'static str,
    ix: usize,
    label: String,
    on_click: Listener,
) -> impl IntoElement {
    crate::components::Button::new(("toast-action", ix), label)
        .variant(crate::components::ButtonVariant::Subtle)
        .selector(format!("{id}-action-{ix}"))
        .on_click(on_click)
}

/// The pane's notice: its text, what it offers (Undo, another action) and the toast showing it.
/// Operations and the workspace set the text and the offers; the toast is this module's.
pub(crate) struct Notice {
    /// Status bar message, e.g. "Copied 3 items".
    pub(crate) text: Option<String>,
    /// Undo offered on the notice: the notice text it belongs to and the undo id. Ignored once
    /// the notice shows something else.
    pub(crate) undo: Option<(String, u64)>,
    /// Another action offered on the notice (e.g. the sidebar's Undo for a removed favorite):
    /// ignored once the notice shows something else.
    pub(crate) action: Option<super::super::NoticeAction>,
    /// The toast's timer and fade.
    pub(crate) toast: NoticeToast,
}

impl Notice {
    pub(in crate::explorer) const fn new() -> Self {
        Self {
            text: None,
            undo: None,
            action: None,
            toast: NoticeToast::new(),
        }
    }
}

/// The notice toast's own state: the timer that closes it, what was drawn last frame and the
/// toast fading out. Only this module changes it; tests read the fading toast.
pub(crate) struct NoticeToast {
    /// The notice counting down to close, and its timer.
    timer: Option<(String, gpui::Task<()>)>,
    /// The toast drawn last frame (text, offers Undo), to notice it going away.
    shown: Option<(String, bool)>,
    /// A toast that just went away, fading out.
    pub(crate) closing: Option<crate::motion::Leaving<(String, bool)>>,
}

impl NoticeToast {
    pub(super) const fn new() -> Self {
        Self {
            timer: None,
            shown: None,
            closing: None,
        }
    }
}
