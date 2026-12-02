//! Recycle Bin (Arke's own page, opened from the sidebar in place of the pane).
//!
//! Lists the recycle bins of all drives: name, original location, deletion date, size. Restore or
//! permanently delete the selection, restore all, or empty. Permanent delete always asks first
//! (Arke's own dialog) and then runs as Arke's own operation, with no Windows dialogs: progress and
//! Cancel in a toast, listed in the operation center, items that fail named in an error toast while
//! the rest go. Name conflicts on restore are left to Windows. Listing, restore and delete run in
//! the background.
//!
//! A big bin (tens of thousands of items) is listed a batch at a time (#660): the first items show
//! as soon as they are read, and the rest are sorted in as they come, a few times a second. Only
//! Restore all and Empty wait for the whole list, since they act on all of it. A listing that
//! fails or dies ends the loading with what went wrong, never leaving "Loading" up.
//!
//! The search box in the page's title row filters the list by name and by original location
//! (#559), through the interface every page's box goes through (`page_filter.rs`). Restore all and
//! Empty still act on the whole bin, as their confirmations say.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, KeyBinding, MouseButton, MouseDownEvent, Pixels, Point, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window, actions, anchored, deferred, div,
    point, prelude::*, px, svg, uniform_list,
};
use rust_i18n::t;

use arke_core::filetype::{FileKind, kind_for_extension};
use arke_core::filter::FieldMatch;
use arke_core::format::{format_count, format_size};

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{Explorer, kind_icon, spawn_thread};
use crate::op_center::OpCenter;
use crate::page_filter::{FilterItems, FilterPage, FilterTarget, ItemFilter, SearchBox};
use crate::scrollbar::ScrollbarDrag;
use crate::shell::WindowRef;
use crate::shell::{OpOutcome, OpProgress, RecycledItem, Shell, ShellError};
use crate::theme;

/// Permanent delete's name in the operation center and its toast (locale key)
const PURGE_VERB: &str = "op.delete_permanently";

actions!(
    recycle_bin,
    [
        RecycleClose,
        RecycleSelectAll,
        RecyclePurge,
        RecycleReload,
        RecycleUp,
        RecycleDown,
        RecycleConfirm
    ]
);

const CONTEXT: &str = "RecycleBin";
/// Hide the original location column below this window width
fn from_column_from() -> gpui::Pixels {
    crate::theme::scaled_px(980.)
}
fn menu_w() -> gpui::Pixels {
    crate::theme::scaled_px(220.)
}

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", RecycleClose, Some(CONTEXT)),
        KeyBinding::new("ctrl-a", RecycleSelectAll, Some(CONTEXT)),
        KeyBinding::new("delete", RecyclePurge, Some(CONTEXT)),
        KeyBinding::new("f5", RecycleReload, Some(CONTEXT)),
        KeyBinding::new("up", RecycleUp, Some(CONTEXT)),
        KeyBinding::new("down", RecycleDown, Some(CONTEXT)),
        KeyBinding::new("enter", RecycleConfirm, Some(CONTEXT)),
    ]);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecycleEvent {
    /// Leave this page
    Close,
    /// Open this folder (an item's original location)
    OpenFolder(PathBuf),
    /// Restore or permanent delete finished (drive capacity changed)
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Name,
    From,
    Deleted,
    Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Job {
    Restore,
    Purge,
}

/// Pending confirmation.
struct Ask {
    job: Job,
    items: Vec<RecycledItem>,
    /// The whole recycle bin (different wording)
    all: bool,
}

impl Ask {
    /// Dialog title, message and confirm button label.
    fn text(&self) -> (String, String, String) {
        let n = self.items.len();
        let count = format_count(n);
        let (title, body, ok) = match (self.job, self.all) {
            (Job::Purge, true) => (
                t!("recycle.confirm_empty_title"),
                tn!("recycle.confirm_empty", n),
                t!("recycle.empty_bin"),
            ),
            (Job::Purge, false) => (
                t!("recycle.confirm_purge_title"),
                if let [one] = self.items.as_slice() {
                    t!("recycle.confirm_purge_one", name = one.name)
                } else {
                    t!("recycle.confirm_purge_many", count = count)
                },
                t!("recycle.purge"),
            ),
            (Job::Restore, _) => (
                t!("recycle.confirm_restore_all_title"),
                tn!("recycle.confirm_restore_all", n),
                t!("recycle.restore_all"),
            ),
        };
        (title.into_owned(), body.into_owned(), ok.into_owned())
    }
}

pub(crate) struct RecycleBin {
    shell: Arc<dyn Shell>,
    focus: FocusHandle,
    owner: Option<WindowRef>,
    items: Vec<RecycledItem>,
    /// A listing has finished (don't say "empty" before that)
    loaded: bool,
    /// `items` is a whole listing, not the first part of one still coming in or cut short.
    complete: bool,
    /// The listing running now, if any.
    listing: Option<Listing>,
    /// Why the bin couldn't be listed, shown in place of the list while it has no items.
    error: Option<SharedString>,
    selected: BTreeSet<usize>,
    /// Last clicked row: anchor for Shift ranges and arrow keys
    cursor: Option<usize>,
    sort: (Column, bool),
    scroll: UniformListScrollHandle,
    scrollbar_drag: ScrollbarDrag,
    ask: Option<Ask>,
    /// The open context menu: where it was opened, and the window it is drawn in (`popup.rs`).
    menu: Option<(Point<Pixels>, crate::popup::Single)>,
    notice: Option<SharedString>,
    /// Why the last restore or permanent delete failed (some items or all), or why a listing
    /// stopped partway, until closed
    failure: Option<SharedString>,
    /// Listing request counter; what an older listing still sends is dropped
    serial: u32,
    /// The search box in the page's title row, and the filter it drives (#559).
    search: Entity<SearchBox>,
    filter: ItemFilter,
    /// The rows the filter shows: indexes into `items`, ascending. `None` shows every item.
    shown: Option<Arc<[usize]>>,
    /// Changes with `items` (a new listing or order), so the filter matches the new list.
    revision: u64,
    /// Redraws the progress toast as the operation center polls the job, and follows a restore or
    /// permanent delete starting and ending (also one started by an earlier page); the search box.
    _subscriptions: [Subscription; 3],
}

/// The restore or permanent delete running now, with its progress. Kept by the operation rather
/// than the page, so closing and reopening the page while the bin empties can't start emptying the
/// same items again.
#[derive(Default)]
struct Running(Option<(Job, Arc<OpProgress>)>);

impl gpui::Global for Running {}

/// A listing of the bin running in the background.
struct Listing {
    serial: u32,
    /// Tells the listing thread to stop reading (a newer listing replaced it, or the page closed).
    stop: Arc<AtomicBool>,
    /// `None`: the items go into the list as they come, since it showed none. Otherwise they are
    /// gathered here and replace the list once all are in, so a reload never shows half a list.
    pending: Option<Vec<RecycledItem>>,
}

/// What the listing thread sends the page.
enum Listed {
    Items(Vec<RecycledItem>),
    /// The listing ended: whole, or with why not.
    Done(Result<(), String>),
}

/// The batches a listing sends the page are at least this far apart (but the first), so a big
/// bin is sorted into the list a few times a second rather than for every few items read.
const BATCH_EVERY: Duration = Duration::from_millis(150);

/// Gathers what the listing thread reads into the batches it sends: the first at once, then at
/// most one per [`BATCH_EVERY`], and what is left at the end.
#[derive(Default)]
struct Batcher {
    held: Vec<RecycledItem>,
    /// When the last batch went.
    sent: Option<Instant>,
}

impl Batcher {
    /// Adds what was just read; returns the batch to send now, if one is due.
    fn add(&mut self, items: Vec<RecycledItem>, now: Instant) -> Option<Vec<RecycledItem>> {
        self.held.extend(items);
        let due = self
            .sent
            .is_none_or(|at| now.saturating_duration_since(at) >= BATCH_EVERY);
        if !due || self.held.is_empty() {
            return None;
        }
        self.sent = Some(now);
        Some(std::mem::take(&mut self.held))
    }

    /// What is left to send once the listing ended.
    fn rest(self) -> Option<Vec<RecycledItem>> {
        (!self.held.is_empty()).then_some(self.held)
    }
}

/// What the listing sent since the page last looked: the items, and its end if that came too. A
/// listing thread that went away without saying how it ended (it died) ended with an empty
/// error.
fn gather(
    first: Result<Listed, flume::RecvError>,
    rx: &flume::Receiver<Listed>,
) -> (Vec<RecycledItem>, Option<Result<(), String>>) {
    let mut items = Vec::new();
    let mut next = first.ok();
    loop {
        match next {
            Some(Listed::Items(more)) if items.is_empty() => items = more,
            Some(Listed::Items(more)) => items.extend(more),
            Some(Listed::Done(result)) => return (items, Some(result)),
            None => return (items, Some(Err(String::new()))),
        }
        next = match rx.try_recv() {
            Ok(listed) => Some(listed),
            Err(flume::TryRecvError::Empty) => return (items, None),
            Err(flume::TryRecvError::Disconnected) => None,
        };
    }
}

impl EventEmitter<RecycleEvent> for RecycleBin {}

impl Drop for RecycleBin {
    /// A listing still running stops reading once the page is gone.
    fn drop(&mut self) {
        if let Some(listing) = &self.listing {
            listing.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl Focusable for RecycleBin {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RecycleBin {
    pub(crate) fn new(shell: Arc<dyn Shell>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let ops = cx.observe_global::<OpCenter>(|_: &mut Self, cx| {
            if Self::busy(cx).is_some() {
                cx.notify();
            }
        });
        let running = cx.observe_global::<Running>(|this: &mut Self, cx| {
            // Finished: show what is left.
            if Self::busy(cx).is_none() {
                this.reload(cx);
            }
            cx.notify();
        });
        let page = cx.weak_entity();
        let search = cx.new(|cx| SearchBox::new(page, window, cx));
        let searched = cx.subscribe_in(&search, window, ItemFilter::on_box_event::<Self>);
        let mut this = Self {
            shell,
            focus,
            owner: Explorer::owner_from(window),
            items: Vec::new(),
            loaded: false,
            complete: false,
            listing: None,
            error: None,
            selected: BTreeSet::new(),
            cursor: None,
            // Most recently deleted first: usually what you're looking for.
            sort: (Column::Deleted, false),
            scroll: UniformListScrollHandle::new(),
            scrollbar_drag: ScrollbarDrag::default(),
            ask: None,
            menu: None,
            notice: None,
            failure: None,
            serial: 0,
            search,
            filter: ItemFilter::default(),
            shown: None,
            revision: 0,
            _subscriptions: [ops, running, searched],
        };
        this.reload(cx);
        this
    }

    /// The restore or permanent delete running now, from this page or an earlier one.
    fn busy(cx: &App) -> Option<Job> {
        cx.try_global::<Running>()?.0.as_ref().map(|(job, _)| *job)
    }

    /// Progress of the permanent delete running now (drawn as a toast, with Cancel).
    fn progress(cx: &App) -> Option<Arc<OpProgress>> {
        match &cx.try_global::<Running>()?.0 {
            Some((Job::Purge, progress)) => Some(Arc::clone(progress)),
            _ => None,
        }
    }

    /// Lists the bin again unless a listing is running already (window activation: another
    /// program may have changed the bin). The running one is recent enough; starting over on every
    /// activation kept a big bin from ever being shown (#660).
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.listing.is_none() {
            self.reload(cx);
        }
    }

    /// Lists the bin in the background, in place of a listing still running (F5, after a restore
    /// or permanent delete). The items come a batch at a time: into the list at once while it
    /// shows none, otherwise gathered and swapped in whole. Selection is kept by item.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.listing.take() {
            old.stop.store(true, Ordering::Relaxed);
        }
        self.serial = self.serial.wrapping_add(1);
        let serial = self.serial;
        let stop = Arc::new(AtomicBool::new(false));
        let into_view = self.items.is_empty();
        if into_view {
            self.complete = false;
        }
        self.listing = Some(Listing {
            serial,
            stop: Arc::clone(&stop),
            pending: (!into_view).then(Vec::new),
        });
        let shell = Arc::clone(&self.shell);
        let (tx, rx) = flume::unbounded();
        spawn_thread("recycle-list", move || {
            let mut batcher = Batcher::default();
            let result = shell.recycle_bin(&mut |items| {
                if stop.load(Ordering::Relaxed) {
                    return false;
                }
                match batcher.add(items, Instant::now()) {
                    // A page that is gone stops the reading.
                    Some(batch) => tx.send(Listed::Items(batch)).is_ok(),
                    None => true,
                }
            });
            if let Some(rest) = batcher.rest() {
                let _ = tx.send(Listed::Items(rest));
            }
            let _ = tx.send(Listed::Done(result.map_err(|e| e.to_string())));
        });
        cx.spawn(async move |this, cx| {
            loop {
                let first = rx.recv_async().await;
                let (items, done) = gather(first, &rx);
                let more = this
                    .update(cx, |this, cx| this.listed(serial, items, done, cx))
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        })
        .detach();
    }

    /// Takes what listing `serial` sent: `items`, and how it ended if it did. Returns whether
    /// more is to come.
    fn listed(
        &mut self,
        serial: u32,
        items: Vec<RecycledItem>,
        done: Option<Result<(), String>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(listing) = self.listing.as_mut().filter(|l| l.serial == serial) else {
            // Replaced by a newer listing: what this one sends is dropped.
            return false;
        };
        let into_view = match &mut listing.pending {
            Some(pending) => {
                pending.extend(items);
                None
            }
            None => Some(items),
        };
        if let Some(items) = into_view.filter(|items| !items.is_empty()) {
            // Items to show: an earlier listing's error no longer stands in for them.
            self.error = None;
            self.relist(|all| all.extend(items), cx);
        }
        let Some(result) = done else {
            cx.notify();
            return true;
        };
        let pending = self.listing.take().and_then(|listing| listing.pending);
        self.loaded = true;
        match result {
            Ok(()) => {
                self.error = None;
                if let Some(items) = pending {
                    self.relist(|all| *all = items, cx);
                }
                self.complete = true;
            }
            Err(why) => {
                // No reply (the thread died) is an error without text.
                let why: SharedString = if why.is_empty() {
                    t!("ops.crashed").into_owned().into()
                } else {
                    why.into()
                };
                // What was listed stays, with the error in a toast; with nothing to show, the
                // error shows in its place.
                if self.items.is_empty() {
                    self.error = Some(why);
                } else {
                    self.failure = Some(why);
                }
            }
        }
        cx.notify();
        false
    }

    /// The page shows "Loading": the first listing hasn't ended, and has shown nothing yet. A
    /// listing after that (window activation) keeps "empty" or the error up until it has more to
    /// show, rather than flashing "Loading".
    fn shows_loading(&self) -> bool {
        self.items.is_empty() && self.error.is_none() && !self.loaded
    }

    /// Restore all and Empty are offered: nothing else runs, and the list is the whole bin (they
    /// act on all of it, as their confirmations say).
    fn whole_bin_offered(&self, cx: &App) -> bool {
        Self::busy(cx).is_none() && self.complete && !self.items.is_empty()
    }

    /// Changes the items with `change`, then sorts them by the current order, keeping selections
    /// that still exist. While filtered, the rows shown follow their items into the new list until
    /// the filter has matched it (at once for a short list), so a row never stands for another
    /// item. A batch added to a sorted list costs about one pass over it (the sort finds the
    /// sorted part as a run).
    fn relist(&mut self, change: impl FnOnce(&mut Vec<RecycledItem>), cx: &mut Context<Self>) {
        let chosen: BTreeSet<String> = self
            .selected
            .iter()
            .filter_map(|&ix| self.items.get(ix).map(|item| item.now.clone()))
            .collect();
        let cursor = self
            .cursor
            .and_then(|ix| self.items.get(ix).map(|item| item.now.clone()));
        let shown: Option<std::collections::HashSet<String>> = self.shown.as_ref().map(|rows| {
            rows.iter()
                .filter_map(|&ix| self.items.get(ix).map(|item| item.now.clone()))
                .collect()
        });
        change(&mut self.items);
        self.sort_items();
        self.revision = self.revision.wrapping_add(1);
        self.selected = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| chosen.contains(&item.now))
            .map(|(ix, _)| ix)
            .collect();
        self.cursor = cursor.and_then(|now| self.items.iter().position(|item| item.now == now));
        self.shown = shown.map(|shown| {
            self.items
                .iter()
                .enumerate()
                .filter(|(_, item)| shown.contains(&item.now))
                .map(|(ix, _)| ix)
                .collect()
        });
        if self.filter.is_active() {
            ItemFilter::refilter(self, cx);
        }
    }

    /// Rows in the list: every item, or the ones the filter shows.
    fn row_count(&self) -> usize {
        match &self.shown {
            Some(rows) => rows.len(),
            None => self.items.len(),
        }
    }

    /// The item shown at `row`.
    fn item_at(&self, row: usize) -> Option<usize> {
        match &self.shown {
            Some(rows) => rows.get(row).copied(),
            None => (row < self.items.len()).then_some(row),
        }
    }

    /// The row item `ix` is shown at (`None`: filtered out).
    fn row_of(&self, ix: usize) -> Option<usize> {
        match &self.shown {
            Some(rows) => rows.binary_search(&ix).ok(),
            None => (ix < self.items.len()).then_some(ix),
        }
    }

    /// The items shown, in order.
    fn shown_items(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.row_count()).filter_map(|row| self.item_at(row))
    }

    fn sort_items(&mut self) {
        let (column, ascending) = self.sort;
        self.items.sort_by(|a, b| {
            let order = match column {
                Column::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                Column::From => a.from.cmp(&b.from),
                Column::Deleted => a.deleted.cmp(&b.deleted),
                Column::Size => a.size.cmp(&b.size),
            };
            let order = if ascending { order } else { order.reverse() };
            // Ties by name so the order is stable.
            order.then_with(|| a.name.cmp(&b.name))
        });
    }

    fn set_sort(&mut self, column: Column, cx: &mut Context<Self>) {
        let ascending = if self.sort.0 == column {
            !self.sort.1
        } else {
            // Name and location ascending; date and size newest/largest first.
            matches!(column, Column::Name | Column::From)
        };
        self.sort = (column, ascending);
        // Keep the same items selected after re-sorting.
        self.relist(|_| {}, cx);
        cx.notify();
    }

    fn click_row(&mut self, ix: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        let m = event.modifiers();
        if m.shift {
            // Over the rows shown: items filtered out between the two stay out.
            let to = self.row_of(ix).unwrap_or(0);
            let from = self.cursor.and_then(|c| self.row_of(c)).unwrap_or(to);
            let (lo, hi) = (from.min(to), from.max(to));
            if !m.control {
                self.selected.clear();
            }
            let range: Vec<usize> = (lo..=hi).filter_map(|row| self.item_at(row)).collect();
            self.selected.extend(range);
        } else if m.control {
            if !self.selected.remove(&ix) {
                self.selected.insert(ix);
            }
            self.cursor = Some(ix);
        } else {
            self.selected = BTreeSet::from([ix]);
            self.cursor = Some(ix);
        }
        self.notice = None;
        cx.notify();
    }

    fn open_menu(&mut self, ix: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        if Self::busy(cx).is_some() {
            return;
        }
        // Right-click on an unselected row selects only it (like the file list).
        if !self.selected.contains(&ix) {
            self.selected = BTreeSet::from([ix]);
            self.cursor = Some(ix);
        }
        self.menu = Some((position, crate::popup::Single::new()));
        self.notice = None;
        cx.notify();
    }

    fn chosen(&self) -> Vec<RecycledItem> {
        self.selected
            .iter()
            .filter_map(|&ix| self.items.get(ix).cloned())
            .collect()
    }

    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let rows = self.row_count();
        if rows == 0 || self.ask.is_some() {
            return;
        }
        let last = rows - 1;
        let next = match (self.cursor.and_then(|ix| self.row_of(ix)), down) {
            (None, _) => 0,
            (Some(row), true) => (row + 1).min(last),
            (Some(row), false) => row.saturating_sub(1),
        };
        let Some(ix) = self.item_at(next) else {
            return;
        };
        self.cursor = Some(ix);
        self.selected = BTreeSet::from([ix]);
        self.scroll.scroll_to_item(next, ScrollStrategy::Top);
        cx.notify();
    }

    /// Ctrl+A: every item shown.
    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected = self.shown_items().collect();
        cx.notify();
    }

    /// Esc unwinds one level at a time (dialog -> menu -> selection -> filter -> leave the page).
    fn close(&mut self, cx: &mut Context<Self>) {
        if self.ask.take().is_some() || self.menu.take().is_some() {
            cx.notify();
        } else if !self.selected.is_empty() {
            self.selected.clear();
            cx.notify();
        } else if self.filter.is_active() {
            self.search.update(cx, SearchBox::clear);
        } else {
            cx.emit(RecycleEvent::Close);
        }
    }

    fn restore_chosen(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let items = self.chosen();
        self.run(Job::Restore, items, cx);
    }

    fn ask_purge_chosen(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let items = self.chosen();
        self.ask(Job::Purge, items, false, cx);
    }

    fn ask(&mut self, job: Job, items: Vec<RecycledItem>, all: bool, cx: &mut Context<Self>) {
        if items.is_empty() || Self::busy(cx).is_some() {
            cx.notify();
            return;
        }
        self.ask = Some(Ask { job, items, all });
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.ask.take() {
            self.run(ask.job, ask.items, cx);
        }
    }

    fn open_origin(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(item) = self.chosen().into_iter().next() {
            cx.emit(RecycleEvent::OpenFolder(item.from));
        }
        cx.notify();
    }

    /// Restore or permanently delete in the background, then reload and report the count in the
    /// command bar. A permanent delete is Arke's own (no Windows dialogs): it is listed in the
    /// operation center and shows a progress toast with Cancel; failures stay in an error toast.
    fn run(&mut self, job: Job, items: Vec<RecycledItem>, cx: &mut Context<Self>) {
        if items.is_empty() || Self::busy(cx).is_some() {
            return;
        }
        self.notice = None;
        self.failure = None;
        let shell = Arc::clone(&self.shell);
        let owner = self.owner;
        let count = items.len();
        let (center_job, progress) = if job == Job::Purge {
            let subject = items.first().map(|item| (item.name.clone(), count));
            let (id, progress) = OpCenter::begin(cx, PURGE_VERB, subject);
            (Some(id), progress)
        } else {
            (None, Arc::new(OpProgress::default()))
        };
        cx.set_global(Running(Some((job, Arc::clone(&progress)))));
        cx.notify();
        let (tx, rx) = flume::bounded(1);
        spawn_thread("recycle-op", move || {
            let result = match job {
                Job::Restore => shell.recycle_restore(&items, owner),
                Job::Purge => shell.recycle_purge(&items, &progress),
            };
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            let result = rx.recv_async().await;
            // Cancelled after some items failed or with one half deleted: both are said.
            let stopped = matches!(result, Ok(Err(ShellError::Stopped { .. })));
            let result = match result {
                Ok(result) => result.map_err(|e| e.to_string()),
                // The thread died without an answer.
                Err(_) => Err(t!("ops.crashed").into_owned()),
            };
            // Recorded even if the page was closed meanwhile.
            cx.update(|cx| {
                cx.set_global(Running(None));
                if let Some(id) = center_job {
                    OpCenter::finish(cx, id, PURGE_VERB, &result);
                }
            });
            let _ = this.update(cx, |this, cx| {
                this.notice = match &result {
                    Ok(OpOutcome::Done) => Some(
                        match job {
                            Job::Restore => tn!("recycle.restored", count),
                            Job::Purge => tn!("recycle.purged", count),
                        }
                        .into_owned()
                        .into(),
                    ),
                    Ok(OpOutcome::Cancelled) => match job {
                        Job::Purge => {
                            Some(t!("ops.cancelled", op = t!(PURGE_VERB)).into_owned().into())
                        }
                        // The user canceled in the Windows dialog; no need to say it again.
                        Job::Restore => None,
                    },
                    Err(_) if stopped => {
                        Some(t!("ops.cancelled", op = t!(PURGE_VERB)).into_owned().into())
                    }
                    Err(_) => None,
                };
                this.failure = result.err().map(|why| {
                    if stopped {
                        return why.into();
                    }
                    let op = match job {
                        Job::Restore => t!("recycle.restore"),
                        Job::Purge => t!(PURGE_VERB),
                    };
                    t!("ops.failed", op = op, error = why).into_owned().into()
                });
                this.selected.clear();
                this.cursor = None;
                this.reload(cx);
                cx.emit(RecycleEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub(crate) fn items_for_test(&self) -> Vec<String> {
        self.items.iter().map(|item| item.name.clone()).collect()
    }

    /// Tests: the names in the rows shown (the filter's, or every item).
    #[cfg(test)]
    pub(crate) fn shown_for_test(&self) -> Vec<String> {
        self.shown_items()
            .map(|ix| self.items[ix].name.clone())
            .collect()
    }

    /// Tests: the names selected, in list order.
    #[cfg(test)]
    pub(crate) fn selected_for_test(&self) -> Vec<String> {
        self.selected
            .iter()
            .map(|&ix| self.items[ix].name.clone())
            .collect()
    }

    /// Tests: whether the list has the keyboard.
    #[cfg(test)]
    pub(crate) fn list_focused_for_test(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    #[cfg(test)]
    pub(crate) fn select_for_test(&mut self, names: &[&str]) {
        self.selected = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| names.contains(&item.name.as_str()))
            .map(|(ix, _)| ix)
            .collect();
    }

    /// Tests: press a command bar button (restore, delete permanently, restore all, empty); returns
    /// whether a confirmation opened.
    #[cfg(test)]
    pub(crate) fn press_for_test(&mut self, job: Job, all: bool, cx: &mut Context<Self>) -> bool {
        match (job, all) {
            (Job::Restore, false) => self.restore_chosen(cx),
            (Job::Purge, false) => self.ask_purge_chosen(cx),
            (job, true) => self.ask(job, self.items.clone(), true, cx),
        }
        self.ask.is_some()
    }

    /// Tests: the error toast's text, the command bar status, and whether a permanent delete runs.
    #[cfg(test)]
    pub(crate) fn failure_for_test(&self) -> Option<String> {
        self.failure.as_ref().map(ToString::to_string)
    }

    #[cfg(test)]
    pub(crate) fn status_for_test(&self, cx: &App) -> String {
        self.status(cx).to_string()
    }

    #[cfg(test)]
    pub(crate) fn purging_for_test(cx: &App) -> bool {
        Self::progress(cx).is_some()
    }

    /// Tests: whether a listing runs, the page shows "Loading", the error shown in place of the
    /// list, and whether Restore all and Empty are offered.
    #[cfg(test)]
    pub(crate) fn listing_for_test(&self) -> bool {
        self.listing.is_some()
    }

    #[cfg(test)]
    pub(crate) fn loading_for_test(&self) -> bool {
        self.shows_loading()
    }

    #[cfg(test)]
    pub(crate) fn error_for_test(&self) -> Option<String> {
        self.error
            .as_ref()
            .filter(|_| self.items.is_empty())
            .map(ToString::to_string)
    }

    #[cfg(test)]
    pub(crate) fn whole_bin_for_test(&self, cx: &App) -> bool {
        self.whole_bin_offered(cx)
    }

    #[cfg(test)]
    pub(crate) fn answer_for_test(&mut self, yes: bool, cx: &mut Context<Self>) {
        if yes {
            self.confirm(cx);
        } else {
            self.ask = None;
        }
    }
}

impl Render for RecycleBin {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= from_column_from();
        let body = if let Some(error) = self.error.clone().filter(|_| self.items.is_empty()) {
            message(Icon::Trash, error, None)
        } else if self.shows_loading() {
            message(Icon::Trash, t!("recycle.loading").into_owned().into(), None)
        } else if self.items.is_empty() {
            message(
                Icon::Trash,
                t!("recycle.empty").into_owned().into(),
                Some(t!("recycle.empty_hint").into_owned().into()),
            )
        } else if self.row_count() == 0 {
            message(Icon::Search, t!("list.no_match").into_owned().into(), None)
        } else {
            let list = uniform_list(
                "recycle-rows",
                self.row_count(),
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    this.render_rows(range, wide, cx)
                }),
            )
            .track_scroll(&self.scroll)
            .pt(theme::s_4())
            .flex_1();
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(list)
                .child(crate::scrollbar::scrollbar(
                    self.scroll.0.borrow().base_handle.clone(),
                    Rc::clone(&self.scrollbar_drag),
                ))
                .into_any_element()
        };
        div()
            .id("recycle-bin")
            .a11y_list(|| t!("recycle.title").into_owned(), self.row_count())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &RecycleClose, _, cx| this.close(cx)))
            .on_action(cx.listener(|this, _: &RecycleSelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &RecyclePurge, _, cx| this.ask_purge_chosen(cx)))
            .on_action(cx.listener(|this, _: &RecycleReload, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &RecycleUp, _, cx| this.move_cursor(false, cx)))
            .on_action(cx.listener(|this, _: &RecycleDown, _, cx| this.move_cursor(true, cx)))
            .on_action(cx.listener(|this, _: &RecycleConfirm, _, cx| this.confirm(cx)))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_commands(cx))
            .when(!self.items.is_empty(), |d| {
                d.child(self.render_header(wide, cx))
            })
            .child(body)
            .children(self.render_toasts(cx))
            .children(self.render_menu(window, cx))
            .children(self.render_ask(cx))
    }
}

impl RecycleBin {
    /// Command bar status: what's running or just finished, otherwise item count and size.
    fn status(&self, cx: &App) -> SharedString {
        // While filtered: the items shown.
        let total: u64 = self.shown_items().map(|ix| self.items[ix].size).sum();
        let chosen: u64 = self
            .selected
            .iter()
            .filter_map(|&ix| self.items.get(ix))
            .map(|item| item.size)
            .sum();
        match (Self::busy(cx), &self.notice) {
            (Some(Job::Restore), _) => t!("recycle.restoring").into_owned().into(),
            (Some(Job::Purge), _) => t!("recycle.purging").into_owned().into(),
            (None, Some(notice)) => notice.clone(),
            (None, None) if self.items.is_empty() => SharedString::default(),
            (None, None) if !self.selected.is_empty() => t!(
                "recycle.selected",
                count = format_count(self.selected.len()),
                size = format_size(chosen)
            )
            .into_owned()
            .into(),
            // The first items of a big bin show while the rest is read.
            (None, None) if self.listing.as_ref().is_some_and(|l| l.pending.is_none()) => {
                tn!("recycle.listing", self.items.len()).into_owned().into()
            }
            (None, None) => tn!(
                "recycle.summary",
                self.row_count(),
                size = format_size(total)
            )
            .into_owned()
            .into(),
        }
    }

    /// Bottom right, like the file list's: the running permanent delete (progress, Cancel) and
    /// what failed (Close).
    fn render_toasts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut toasts: Vec<AnyElement> = Vec::new();
        if let Some(progress) = &Self::progress(cx) {
            // Like the file list: a short delete is only in the operation center.
            crate::op_center::ToastDelays::track(cx, "purge", true);
            let view = cx.entity_id();
            if crate::op_center::ToastDelays::shown(cx, view, "purge") {
                toasts.push(Explorer::op_toast(progress, PURGE_VERB, cx));
            }
        } else {
            crate::op_center::ToastDelays::track(cx, "purge", false);
        }
        if let Some(failure) = &self.failure {
            toasts.push(crate::explorer::error_toast(
                "recycle-error",
                failure.to_string(),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.failure = None;
                    cx.notify();
                }),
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

    /// Command bar: status on the left, actions on the right.
    fn render_commands(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status(cx);
        let idle = Self::busy(cx).is_none();
        let some = idle && !self.selected.is_empty();
        let any = self.whole_bin_offered(cx);
        div()
            .flex_none()
            .h(theme::h_ctx())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_4())
            .border_b_1()
            .border_color(theme::line())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(theme::s_8())
                    .truncate()
                    .text_color(theme::text_muted())
                    .child(status),
            )
            .child(
                command(
                    "recycle-restore",
                    Icon::Restore,
                    t!("recycle.restore"),
                    some,
                    false,
                )
                .when(some, |d| {
                    d.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.restore_chosen(cx)))
                }),
            )
            .child(
                command(
                    "recycle-purge",
                    Icon::Trash,
                    t!("recycle.purge"),
                    some,
                    true,
                )
                .when(some, |d| {
                    d.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.ask_purge_chosen(cx)))
                }),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(1.))
                    .h(theme::s_16())
                    .mx(theme::s_4())
                    .bg(theme::line()),
            )
            .child(
                command(
                    "recycle-restore-all",
                    Icon::Restore,
                    t!("recycle.restore_all"),
                    any,
                    false,
                )
                .when(any, |d| {
                    d.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.ask(Job::Restore, this.items.clone(), true, cx);
                    }))
                }),
            )
            .child(
                command(
                    "recycle-empty",
                    Icon::Trash,
                    t!("recycle.empty_bin"),
                    any,
                    true,
                )
                .when(any, |d| {
                    d.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.ask(Job::Purge, this.items.clone(), true, cx);
                    }))
                }),
            )
    }

    fn render_header(&self, wide: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(theme::h_header())
            .mx(theme::s_8())
            .px(theme::s_12())
            .gap(theme::s_12())
            .border_b_1()
            .border_color(theme::line())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(div().w(theme::icon()).flex_none())
            .child(self.header_cell(t!("col.name"), Column::Name, None, cx))
            .when(wide, |d| {
                d.child(self.header_cell(
                    t!("recycle.col_from"),
                    Column::From,
                    Some(theme::col_location()),
                    cx,
                ))
            })
            .child(self.header_cell(
                t!("recycle.col_deleted"),
                Column::Deleted,
                Some(crate::prefs::modified_width()),
                cx,
            ))
            .child(self.header_cell(
                t!("col.size"),
                Column::Size,
                Some(crate::prefs::size_width()),
                cx,
            ))
    }

    fn header_cell(
        &self,
        label: impl std::fmt::Display,
        column: Column,
        width: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.sort.0 == column;
        let arrow = active.then(|| {
            svg()
                .path(Icon::ChevronRight.path())
                .size(theme::icon_sm())
                .flex_none()
                .text_color(theme::text_muted())
                .with_transformation(gpui::Transformation::rotate(gpui::radians(
                    if self.sort.1 {
                        -std::f32::consts::FRAC_PI_2
                    } else {
                        std::f32::consts::FRAC_PI_2
                    },
                )))
        });
        let label: SharedString = label.to_string().into();
        let cell = div()
            .id(SharedString::from(format!("recycle-header-{column:?}")))
            .a11y_column_header(label.clone(), active.then_some(self.sort.1))
            .flex()
            .h_full()
            .items_center()
            .gap(theme::s_4())
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()))
            .when(active, |d| {
                d.text_color(theme::text_muted())
                    .font_weight(theme::FW_STRONG)
            })
            .child(label)
            .children(arrow)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_sort(column, cx);
            }));
        match width {
            Some(w) if column == Column::Size => cell.w(w).flex_none().justify_end(),
            Some(w) => cell.w(w).flex_none(),
            None => cell.flex_1().min_w_0(),
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        wide: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let full_dates = crate::prefs::full_dates();
        range
            .filter_map(|row| {
                let ix = self.item_at(row)?;
                let item = self.items.get(ix)?;
                let selected = self.selected.contains(&ix);
                let kind = if item.is_dir {
                    FileKind::Folder
                } else {
                    let ext = item
                        .name
                        .rsplit_once('.')
                        .map_or("", |(_, ext)| ext)
                        .to_lowercase();
                    kind_for_extension(&ext)
                };
                let deleted = item.deleted.map_or_else(String::new, |time| {
                    if full_dates {
                        self.shell.format_time(time)
                    } else {
                        self.shell.format_time_short(time)
                    }
                });
                let size = if item.is_dir && item.size == 0 {
                    String::new()
                } else {
                    format_size(item.size)
                };
                // The outer box fills the list width with side margins; the inner one is the row
                // (columns aligned with the header).
                let label = || item_a11y_label(item, &deleted, &size);
                let row = div()
                    .id(("recycle-row", ix))
                    .a11y_item(row, selected, self.cursor == Some(ix), label)
                    .relative()
                    .w_full()
                    .h(theme::h_row())
                    .px(theme::s_12())
                    .gap(theme::s_12())
                    .flex()
                    .items_center()
                    .rounded(theme::r_8())
                    .when(selected, |d| d.bg(theme::selection()))
                    .when(!selected, |d| d.hover(|s| s.bg(theme::wash())))
                    .child(kind_icon(kind, theme::icon()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(item.name.clone())),
                    )
                    .when(wide, |d| {
                        d.child(
                            div()
                                .w(theme::col_location())
                                .flex_none()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                // Elide the start of long paths; the last folder is what matters.
                                .text_ellipsis_start()
                                .text_color(theme::text_muted())
                                .child(SharedString::from(item.from.display().to_string())),
                        )
                    })
                    .child(
                        div()
                            .w(crate::prefs::modified_width())
                            .flex_none()
                            .text_color(theme::text_muted())
                            .child(deleted),
                    )
                    .child(
                        div()
                            .w(crate::prefs::size_width())
                            .flex_none()
                            .flex()
                            .justify_end()
                            .text_color(theme::text_muted())
                            .child(size),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.click_row(ix, event, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_menu(ix, event.position, cx);
                        }),
                    );
                Some(
                    div()
                        .w_full()
                        .px(theme::s_8())
                        .child(row)
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// Context menu: restore, open original location (single selection), delete permanently. It
    /// is drawn in a window of its own (`popup.rs`); what stays here is the scrim that closes it.
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (position, popup) = self.menu.as_mut()?;
        let at = crate::popup::to_screen(window, *position);
        popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            |this: &mut Self| this.menu.as_mut().map(|(_, popup)| popup),
            |this, _, _, cx| Some(this.menu_panel(cx)),
            |this, _, cx| {
                this.menu = None;
                cx.notify();
            },
            window,
            cx,
        );
        let viewport = window.viewport_size();
        let scrim = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("recycle-menu-scrim")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.menu = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.menu = None;
                            cx.notify();
                        }),
                    ),
            ),
        )
        .with_priority(1);
        Some(scrim.into_any_element())
    }

    /// The context menu's rows, drawn in its own window.
    fn menu_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let one = self.selected.len() == 1;
        div()
            .id("recycle-menu")
            .role(gpui::Role::Menu)
            .occlude()
            .w(menu_w())
            .p(theme::s_4())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .child(
                menu_row(
                    "recycle-menu-restore",
                    Icon::Restore,
                    t!("recycle.restore"),
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.restore_chosen(cx))),
            )
            .when(one, |d| {
                d.child(
                    menu_row(
                        "recycle-menu-origin",
                        Icon::Open,
                        t!("recycle.open_from"),
                        false,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_origin(cx))),
                )
            })
            .child(
                div()
                    .h(px(1.))
                    .mx(theme::s_4())
                    .my(theme::s_2())
                    .bg(theme::line()),
            )
            .child(
                menu_row("recycle-menu-purge", Icon::Trash, t!("recycle.purge"), true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.ask_purge_chosen(cx))),
            )
            .with_animation(
                "recycle-menu-appear",
                crate::motion::menu_enter(),
                crate::motion::fade_in,
            )
            .into_any_element()
    }

    /// Confirmation dialog over the page: Enter confirms, Esc or clicking outside cancels.
    fn render_ask(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ask = self.ask.as_ref()?;
        let (title, body, ok) = ask.text();
        let danger = ask.job == Job::Purge;
        Some(
            deferred(
                div()
                    .id("recycle-veil")
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme::veil())
                    .occlude()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.ask = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id("recycle-ask")
                            .a11y(gpui::Role::AlertDialog, title.clone())
                            .w(crate::theme::scaled_px(420.))
                            .p(theme::s_20())
                            .flex()
                            .flex_col()
                            .gap(theme::s_12())
                            .rounded(theme::r_12())
                            .bg(theme::overlay())
                            .shadow(theme::elev_3())
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .text_size(theme::fs_15())
                                    .font_weight(theme::FW_STRONG)
                                    .child(title),
                            )
                            .child(div().text_color(theme::text_muted()).child(body))
                            .child(
                                div()
                                    .pt(theme::s_8())
                                    .flex()
                                    .justify_end()
                                    .gap(theme::s_8())
                                    .child(
                                        dialog_button(
                                            "recycle-ask-cancel",
                                            t!("confirm.cancel").into_owned().into(),
                                            false,
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.ask = None;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        dialog_button("recycle-ask-ok", ok.into(), true, danger)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _, cx| this.confirm(cx),
                                            )),
                                    ),
                            ),
                    )
                    // The veil and the dialog fade in together.
                    .with_animation("recycle-ask-appear", crate::motion::enter(), |el, t| {
                        crate::motion::slide_in(el, t, 0., 0.)
                    }),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}

/// The search box on the Recycle Bin filters it, by name and by original location.
impl FilterPage for RecycleBin {
    fn filter_target(&self) -> Option<FilterTarget> {
        Some(FilterTarget::Items)
    }

    fn search_scope(&self) -> (Icon, SharedString) {
        (Icon::Trash, t!("recycle.title").into_owned().into())
    }

    fn search_placeholder(&self) -> SharedString {
        t!("recycle.search_placeholder").into_owned().into()
    }

    fn search_box(&self) -> Option<Entity<SearchBox>> {
        Some(self.search.clone())
    }
}

impl FilterItems for RecycleBin {
    /// The name fuzzily, as a folder's names; the original location by the words typed.
    const FIELDS: &'static [FieldMatch] = &[FieldMatch::Fuzzy, FieldMatch::Words];

    fn item_filter(&mut self) -> &mut ItemFilter {
        &mut self.filter
    }

    fn filter_revision(&self) -> u64 {
        self.revision
    }

    fn filter_rows(&self) -> Vec<Box<[String]>> {
        self.items
            .iter()
            .map(|item| vec![item.name.clone(), item.from.display().to_string()].into_boxed_slice())
            .collect()
    }

    /// Items filtered out leave the selection and the cursor, as in a folder, so Restore and
    /// Delete only ever act on rows that show.
    fn show_filtered(
        &mut self,
        shown: Option<Arc<[usize]>>,
        new_query: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(rows) = &shown {
            self.selected.retain(|ix| rows.binary_search(ix).is_ok());
            if self
                .cursor
                .is_some_and(|ix| rows.binary_search(&ix).is_err())
            {
                self.cursor = None;
            }
        }
        self.shown = shown;
        if new_query {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.notice = None;
        cx.notify();
    }

    /// Enter: on to the list, like Down (there is nothing to open here).
    fn filter_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_to_list(true, window, cx);
    }

    fn filter_to_list(&mut self, select_first: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if select_first
            && self.cursor.is_none()
            && let Some(first) = self.item_at(0)
        {
            self.cursor = Some(first);
            self.selected = BTreeSet::from([first]);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }
}

/// Screen reader name of a row: name, original location, date deleted and size.
fn item_a11y_label(item: &RecycledItem, deleted: &str, size: &str) -> String {
    let from = item.from.display().to_string();
    crate::a11y::item_label(&item.name, &[from.as_str(), deleted, size])
}

/// Centered message (loading, empty, unreadable).
fn message(icon: Icon, title: SharedString, hint: Option<SharedString>) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::s_8())
        .child(
            svg()
                .path(icon.path())
                .size(crate::theme::scaled_px(40.))
                .text_color(theme::text_disabled()),
        )
        .child(
            div()
                .text_size(theme::fs_15())
                .text_color(theme::text_muted())
                .child(title),
        )
        .children(hint.map(|hint| {
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(hint)
        }))
        .into_any_element()
}

/// Command bar button: icon plus label, dimmed when disabled. The same look as the actions in a
/// folder's context bar: quiet, and red only under the pointer when it deletes.
fn command(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    enabled: bool,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    use crate::components::{Button, ButtonVariant};
    Button::new(id, label.to_string())
        .icon(icon)
        .variant(if danger {
            ButtonVariant::QuietDanger
        } else {
            ButtonVariant::Quiet
        })
        .disabled(!enabled)
        .into_div()
}

fn menu_row(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    let color = if danger {
        theme::danger()
    } else {
        theme::text()
    };
    div()
        .id(id)
        .a11y_lazy(gpui::Role::MenuItem, || label.to_string())
        .h(theme::h_ctl())
        .px(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .rounded(theme::r_4())
        .cursor_pointer()
        .text_color(color)
        .hover(|s| s.bg(theme::wash_strong()))
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon())
                .text_color(if danger {
                    theme::danger()
                } else {
                    theme::text_muted()
                }),
        )
        .child(label.to_string())
}

fn dialog_button(
    id: &'static str,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> RecycledItem {
        RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
            name: name.to_owned(),
            from: PathBuf::from(r"C:\o"),
            deleted: None,
            size: 1,
            is_dir: false,
        }
    }

    /// #660: the first batch goes at once, so the page shows it; then a few a second, and what
    /// is left at the end.
    #[test]
    fn batches_go_at_once_then_a_few_times_a_second() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let sent = |batch: Option<Vec<RecycledItem>>| batch.map(|b| b.len());
        let every = BATCH_EVERY.as_millis() as u64;
        let mut batcher = Batcher::default();
        assert_eq!(
            sent(batcher.add(vec![item("a")], start)),
            Some(1),
            "at once"
        );
        assert_eq!(sent(batcher.add(vec![item("b")], at(10))), None);
        assert_eq!(sent(batcher.add(vec![item("c")], at(20))), None);
        assert_eq!(sent(batcher.add(vec![item("d")], at(every))), Some(3));
        assert_eq!(
            sent(batcher.add(Vec::new(), at(3 * every))),
            None,
            "nothing held"
        );
        assert_eq!(
            sent(batcher.add(vec![item("e")], at(3 * every + 1))),
            Some(1)
        );
        assert_eq!(sent(batcher.add(vec![item("f")], at(3 * every + 2))), None);
        assert_eq!(sent(batcher.rest()), Some(1), "the rest at the end");
        assert!(Batcher::default().rest().is_none());
    }

    /// #660: what the listing sent is taken together, and a listing thread that went away
    /// without saying how it ended ends the listing (with an error), never leaving it running.
    #[test]
    fn a_listing_ends_even_when_its_thread_dies() {
        let (tx, rx) = flume::unbounded();
        assert!(tx.send(Listed::Items(vec![item("a")])).is_ok());
        assert!(tx.send(Listed::Items(vec![item("b")])).is_ok());
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [item("a"), item("b")]);
        assert_eq!(done, None, "more to come");

        assert!(tx.send(Listed::Items(vec![item("c")])).is_ok());
        assert!(tx.send(Listed::Done(Ok(()))).is_ok());
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [item("c")]);
        assert_eq!(done, Some(Ok(())));

        assert!(tx.send(Listed::Items(vec![item("d")])).is_ok());
        drop(tx);
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [item("d")]);
        assert_eq!(done, Some(Err(String::new())), "died after sending");
        let (items, done) = gather(rx.recv(), &rx);
        assert!(items.is_empty());
        assert_eq!(done, Some(Err(String::new())), "died before sending");
    }
}
