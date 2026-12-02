//! Contents of one tab: toolbar (back/forward/up/refresh, path bar, filter box), sidebar,
//! virtualized file list (or subfolder search results) and status bar. The tab strip lives in
//! `workspace.rs`.
//!
//! Everything here runs on the UI thread and must not do file system or Shell I/O.
//! Directory I/O goes through `DirService`, search through `SearchService`, and Shell calls run
//! on background threads. Results come back over flume channels and are handled in `handle_event`.

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::filter::filter_by_query;
use arke_core::index_query::{Clock, Query};
use arke_core::net::FailKind;
use arke_core::service::resort;
use arke_core::{
    DeltaOutcome, DirModel, DirService, Entry, Fs, Gen, History, IoEvent, ListOptions, ListTiming,
    Location, NavKind, NavPage, SearchHit, SearchResults, SearchService, Selection, SortColumn,
    SortSpec, TypeAhead,
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding, KeyDownEvent,
    MouseDownEvent, Pixels, ScrollStrategy, SharedString, Subscription, Task,
    UniformListScrollHandle, Window, actions, prelude::*, px,
};

mod menu;
#[cfg(test)]
pub(crate) use menu::{
    ContextMenu as ContextMenuForTest, MenuCommand, MenuEntry as MenuEntryForTest,
};
mod checks;
mod cloud;
mod columns;
mod compare;
mod confirm;
mod conflict_dialog;
mod conflicts;
mod details;
mod dnd;
// The shared drop policy; the surfaces still decide for themselves until they are moved to it.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no drop surface asks the policy yet")
)]
pub(crate) mod drop_policy;
mod elevate;
mod filters;
mod fold;
mod folder_view;
pub(crate) mod groups;
mod icons;
mod layout;
mod localized_names;
mod markdown_view;
mod marquee;
mod op_view;
pub(crate) mod ops;
mod path_bar;
mod preview;
mod refresh_flash;
#[cfg(test)]
pub(crate) use refresh_flash::TINT as REFRESH_TINT;
pub(crate) mod scope;
mod search;
pub(crate) mod search_select;
mod search_tokens;
mod selection_totals;
mod shelf_ops;
pub(crate) mod similar;
mod sizes;
mod sortopts;
mod status_chip;
mod toolbar;
mod top_bar;
mod tree;
#[cfg(test)]
pub(crate) use sizes::FolderSize;
mod view;
mod viewopts;

pub(crate) use dnd::{
    DragPreview, DraggedFiles, DraggingOutside, PendingDragOut, RightDrag, ShelfDrag, accepts_drop,
    clear_drop_hover, drop_external_into, drop_into, drop_target_at, end_list_drag, hold_temp_drop,
    in_temp_folder, list_drag_ended, new_drop_folder, report_drop_target, report_external_target,
    stop_drag,
};
#[cfg(test)]
pub(crate) use dnd::{ListDragStart, drop_hover_for_test};
pub(crate) use icons::IconSize;
pub(crate) use layout::{SharedPreview, shared_preview};
pub(crate) use menu::{app_name, open_with_list, pin_is_submenu};
#[cfg(test)]
pub(crate) use preview::PreviewBody;
#[cfg(test)]
pub(crate) use preview::VideoShown;
#[cfg(test)]
pub(crate) use preview::{Saved, saved_since, take_built_rows_for_test};
pub(crate) use top_bar::TitleLayout;

#[cfg(test)]
pub(crate) use conflicts::Choice;
pub(crate) use ops::commit_problem;
pub(crate) use ops::{
    CopyFiles, CutFiles, DeleteFiles, NewFolder, PasteFiles, RedoFileOp, RedoStack, RenameFile,
    UndoFileOp, UndoHistory,
};
#[cfg(test)]
pub(crate) use ops::{changes_share_list, typing_problem};
pub(crate) use view::{
    caption_buttons, error_toast, ghost_button, ghost_button_signal, kind_icon, tooltip,
};
#[cfg(test)]
pub(crate) use view::{date_cell, location_box};

use crate::bench::{Bench, BenchStep};
use crate::media::MediaStore;
use crate::press_guard::is_double_click;
use crate::settings::{Density, SettingsStore};
use crate::shell::WindowRef;
use crate::shell::{Place, Shell};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use filters::{FilterKey, Filtered};

actions!(
    explorer,
    [
        SelectPrev,
        SelectNext,
        SelectPageUp,
        SelectPageDown,
        SelectFirst,
        SelectLast,
        ExtendPrev,
        ExtendNext,
        ExtendPageUp,
        ExtendPageDown,
        ExtendFirst,
        ExtendLast,
        SelectAll,
        ToggleCursor,
        Escape,
        OpenSelected,
        OpenInNewTab,
        /// Alt+Enter: the Properties window for the selection.
        ShowProperties,
        OpenLocation,
        GoUp,
        GoBack,
        GoForward,
        Refresh,
        FocusPathBar,
        FocusFilter,
        FocusSearch,
        /// Ctrl+K: the search box, searching the whole computer.
        FocusComputerSearch,
        ToggleSearchMode,
        ToggleHidden,
        /// Ctrl+Shift+C: quoted paths of the selection, one per line, or the current folder if
        /// nothing is selected.
        CopyAsPath,
        MoveLeft,
        MoveRight,
        ViewDetails,
        /// Large icons (Ctrl+Shift+2).
        ViewIcons,
        /// Extra large icons (Ctrl+Shift+1).
        ViewIconsExtraLarge,
        /// Medium icons (Ctrl+Shift+3).
        ViewIconsMedium,
        /// Small icons (Ctrl+Shift+4).
        ViewIconsSmall,
        ViewColumns,
        /// Details view: folders expand in the list (setting, also in the view options flyout).
        ToggleTree,
        CopyToPeer,
        MoveToPeer,
        FocusOtherPane,
        /// Ctrl+Shift+A: put the selection on the shelf.
        AddToShelf,
        /// Ctrl+= / Ctrl+- / Ctrl+0 in Quick Look: zoom the preview in, out, back to normal.
        LookZoomIn,
        LookZoomOut,
        LookZoomReset,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    path_bar::bind_keys(cx);
    crate::properties::bind_keys(cx);
    let list = Some("FileList");
    let root = Some("Explorer");
    let filter = Some("FilterBar");
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("pageup", SelectPageUp, list),
        KeyBinding::new("pagedown", SelectPageDown, list),
        KeyBinding::new("home", SelectFirst, list),
        KeyBinding::new("end", SelectLast, list),
        KeyBinding::new("shift-up", ExtendPrev, list),
        KeyBinding::new("shift-down", ExtendNext, list),
        KeyBinding::new("shift-pageup", ExtendPageUp, list),
        KeyBinding::new("shift-pagedown", ExtendPageDown, list),
        KeyBinding::new("shift-home", ExtendFirst, list),
        KeyBinding::new("shift-end", ExtendLast, list),
        KeyBinding::new("ctrl-a", SelectAll, list),
        KeyBinding::new("ctrl-space", ToggleCursor, list),
        KeyBinding::new("escape", Escape, list),
        KeyBinding::new("enter", OpenSelected, list),
        KeyBinding::new("ctrl-enter", OpenInNewTab, list),
        KeyBinding::new("alt-enter", ShowProperties, list),
        KeyBinding::new("shift-enter", OpenLocation, list),
        KeyBinding::new("backspace", GoUp, list),
        // Grid view: move one cell left or right (no-op in details view).
        // Details view with the folder tree on: expand/collapse.
        KeyBinding::new("left", MoveLeft, list),
        KeyBinding::new("right", MoveRight, list),
        // Dual pane: Alt+C copies and Alt+M moves to the other side (as in OneCommander). Tab and
        // Shift+Tab reach the other pane as the next and previous stop (`workspace.rs`), so
        // there is no separate key to switch (`FocusOtherPane` stays as a command).
        // Total Commander's F5/F6 are avoided on purpose: F5 is refresh on Windows, and a slip
        // would copy files.
        // Without a split these keys fall through to other handlers.
        KeyBinding::new("alt-c", CopyToPeer, list),
        KeyBinding::new("alt-m", MoveToPeer, list),
        // Only while Quick Look is open; otherwise they pass on.
        KeyBinding::new("ctrl-=", LookZoomIn, list),
        KeyBinding::new("ctrl--", LookZoomOut, list),
        KeyBinding::new("ctrl-0", LookZoomReset, list),
        // Down in the filter box moves focus to the list.
        KeyBinding::new("down", SelectNext, filter),
        KeyBinding::new("alt-up", GoUp, root),
        KeyBinding::new("alt-left", GoBack, root),
        KeyBinding::new("alt-right", GoForward, root),
        KeyBinding::new("f5", Refresh, root),
        KeyBinding::new("ctrl-r", Refresh, root),
        KeyBinding::new("ctrl-l", FocusPathBar, root),
        KeyBinding::new("alt-d", FocusPathBar, root),
        KeyBinding::new("ctrl-f", FocusFilter, root),
        KeyBinding::new("ctrl-shift-f", FocusSearch, root),
        KeyBinding::new("ctrl-k", FocusComputerSearch, root),
        KeyBinding::new("alt-s", ToggleSearchMode, root),
        KeyBinding::new("ctrl-h", ToggleHidden, root),
        KeyBinding::new("ctrl-shift-c", CopyAsPath, root),
        KeyBinding::new("ctrl-shift-a", AddToShelf, root),
    ]);
    // Same as Explorer: Ctrl+Shift+6 details, Ctrl+Shift+1/2/3/4 extra large, large, medium and
    // small icons.
    // On Windows Shift+digit produces a symbol (Shift+2 = @). KeyBinding::new doesn't map that, so
    // KeyBinding::load is needed to apply the platform keyboard mapping or the keys never match.
    let platform_bindings: Vec<KeyBinding> = [
        (
            "ctrl-shift-6",
            Box::new(ViewDetails) as Box<dyn gpui::Action>,
        ),
        ("ctrl-shift-1", Box::new(ViewIconsExtraLarge)),
        ("ctrl-shift-2", Box::new(ViewIcons)),
        ("ctrl-shift-3", Box::new(ViewIconsMedium)),
        ("ctrl-shift-4", Box::new(ViewIconsSmall)),
    ]
    .into_iter()
    .filter_map(|(keys, action)| {
        let context = gpui::KeyBindingContextPredicate::parse("Explorer")
            .ok()
            .map(std::rc::Rc::new);
        KeyBinding::load(keys, action, context, false, None, cx).ok()
    })
    .collect();
    cx.bind_keys(platform_bindings);
    scope::bind_keys(cx);
    ops::bind_keys(cx);
    confirm::bind_keys(cx);
    conflict_dialog::bind_keys(cx);
    menu::bind_keys(cx);
}

/// Delay before showing "loading" for a pending listing, so fast folders don't flash blank.
const LOADING_DELAY: Duration = Duration::from_millis(150);
/// Up to this many items, filter inline on the UI thread (microseconds) to avoid an extra frame of
/// flicker. Pages that filter their own items do the same (`page_filter.rs`).
pub(crate) const INLINE_FILTER_MAX: usize = 3_000;

/// Button on the error banner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ErrorAction {
    /// Try opening this location again.
    Retry(PathBuf),
    /// Log in to the share containing this location, then open it.
    Login(PathBuf),
    /// Run this file operation again: the items of a failed one that are worth retrying (a
    /// program had them open, say).
    RetryOp(Box<crate::shell::FileOp>),
    /// Open this archive with the app Windows has for it: Arke can't read how it is compressed
    /// (#341).
    OpenDefault(PathBuf),
    /// Run this file operation again as administrator: the items of a failed one that were
    /// refused for lack of permission (#586).
    Elevate(Box<crate::shell::FileOp>),
}

#[derive(Clone)]
pub(crate) struct Services {
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) shell: Arc<dyn Shell>,
    /// SFTP and WebDAV servers (sign-in, host keys); `fs` and `shell` already route remote
    /// paths there.
    pub(crate) remotes: Arc<arke_remote::Remotes>,
}

pub(crate) enum AppEvent {
    Io(IoEvent),
    Search(SearchResults),
    Places(Vec<Place>),
    /// Refreshed disk capacity: (root, (free, total)).
    DiskSpace(Vec<(PathBuf, (u64, u64))>),
    OpenFailed {
        path: PathBuf,
        error: crate::shell::ShellError,
    },
    ClipboardSet {
        result: Result<u32, crate::shell::ShellError>,
        cut: bool,
        count: usize,
        parent: PathBuf,
        names: std::collections::HashSet<Arc<str>>,
    },
    OpFinished {
        verb: &'static str,
        result: Result<crate::shell::OpOutcome, crate::shell::ShellError>,
        /// Boxed: the follow-up is large and events stay small.
        follow: Box<ops::OpFollowUp>,
    },
    /// A copy or move found names taken in its destination and waits for the user to say what to
    /// do about them (`conflicts.rs`, `conflict_dialog.rs`).
    ConflictAsk(Box<conflicts::Ask>),
    /// Status bar message (Ok) or error (Err), already as display text.
    Notice(Result<String, String>),
    /// Open this folder in Arke (e.g. a shortcut to a folder).
    OpenFolder(PathBuf),
    /// Go to the item's folder and select it ("Open file location" on a shortcut).
    RevealPath(PathBuf),
    /// Progress of the extraction or compression with this progress center id.
    ExtractProgress {
        job: u64,
        progress: arke_core::archive::ExtractProgress,
    },
    /// One subfolder's size finished (None if unreadable).
    FolderSize {
        dir: PathBuf,
        name: Arc<str>,
        bytes: Option<u64>,
    },
    CompressDone {
        job: u64,
        result: Result<arke_core::archive::CompressSummary, arke_core::archive::ArchiveError>,
        name: String,
        dest: PathBuf,
    },
    ExtractDone {
        job: u64,
        result: Result<arke_core::archive::ExtractSummary, arke_core::archive::ArchiveError>,
        folder: Option<String>,
    },
    /// The queued extraction or compression with this id was cancelled before it started.
    ArchiveJobDropped(u64),
    Preview {
        generation: u64,
        data: preview::PreviewData,
    },
    /// A page rendered for the preview pane's page list
    PanePdfPage(preview::RenderedPage),
    /// More of a previewed text file: its index, or lines read as they come into view.
    PreviewText {
        generation: u64,
        update: preview::TextUpdate,
    },
    /// Creation time of the previewed item, read when its entry came without one (search hits).
    PreviewCreated {
        generation: u64,
        created: std::time::SystemTime,
    },
    /// A previewed video's or audio file's details (frame size, length, bitrate).
    PreviewMedia {
        generation: u64,
        details: arke_core::media_info::MediaDetails,
    },
    /// High-resolution image for Quick Look's actual-size mode.
    ZoomImage {
        generation: u64,
        image: Option<Arc<gpui::RenderImage>>,
    },
    /// A listing, change or failure for the column view's parent column (`column` tells it apart
    /// from an earlier parent's).
    ParentIo {
        column: u64,
        event: IoEvent,
    },
    /// Link target column: where these links in the folder listed as `generation` point (`None`
    /// when unreadable).
    LinkTargets {
        generation: Gen,
        found: Vec<(Arc<str>, Option<PathBuf>)>,
    },
    /// Path bar: folders for a breadcrumb dropdown or autocomplete.
    PathFolders {
        request: u64,
        dir: PathBuf,
        /// Every folder, hidden ones included; consumers apply the hidden rules.
        folders: Vec<Entry>,
    },
    /// Listing or change for a folder expanded in the Details view tree (`explorer/tree.rs`).
    Tree {
        node: u64,
        rel: Arc<str>,
        event: IoEvent,
    },
    /// Cloud sync states of a folder's items (`explorer/cloud.rs`).
    CloudScan {
        dir: PathBuf,
        version: u64,
        scan: crate::shell::CloudScan,
    },
    /// The shell hints that the items of this folder changed (`explorer/cloud.rs`).
    CloudFolderHint(PathBuf),
    /// Which of the items `checked` of `dir` (the flag: a folder) are still uploading, or hold
    /// something uploading (#619, `explorer/cloud.rs`).
    CloudItems {
        dir: PathBuf,
        checked: Vec<(Arc<str>, bool)>,
        pending: Vec<Arc<str>>,
    },
    /// Listing the folder shown as `generation` (at `version`) again finished; `changed`: items
    /// came or went.
    CloudRechecked {
        dir: PathBuf,
        generation: Gen,
        version: u64,
        changed: bool,
        /// What the folder holds now, for the log.
        counts: cloud::CloudCounts,
    },
    /// A "Show in folder" caller selected these items of `dir` through the shell's window list
    /// (`platform/src/windows/folder_visit.rs`).
    ShellSelected {
        dir: PathBuf,
        names: Vec<Arc<str>>,
    },
    /// The Windows context menu ("Show more options" and pinned commands).
    ShellMenu(menu::ShellMenuEvent),
}

/// A text box of this pane the keyboard is in (F6, `workspace/sidebar_keys.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypingIn {
    PathBar,
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ViewMode {
    /// Details: one row per item.
    #[default]
    Details,
    /// Large icons: grid with thumbnails for images.
    Icons,
    /// Columns: parent | current folder | preview.
    Columns,
}

/// Events handled by the tab strip (`Workspace`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExplorerEvent {
    OpenInNewTab {
        path: PathBuf,
        activate: bool,
    },
    /// A pinned tab was asked to go to another folder: it stays, and `path` opens in a new tab
    /// with `select` selected there.
    LockedNav {
        path: PathBuf,
        select: Vec<Arc<str>>,
    },
    /// "New folder in…" / "New file in…" on a subfolder of a pinned tab: `dir` opens in a new
    /// tab (or the one already on it), and the item is made there.
    LockedNewItem {
        dir: PathBuf,
        kind: ops::NewItem,
    },
    /// Split or unsplit the current tab.
    ToggleSplit,
    /// This pane was clicked (becomes the active side in dual pane).
    Activated,
    /// Dual pane: switch to the other side.
    FocusOtherPane,
    /// Tab (`true`) or Shift+Tab was pressed where the pane has its own meaning for the key and
    /// has nothing to do with it: the window moves to the next or previous stop.
    StepStop(bool),
    /// A copy or move from this pane finished in `dir`, which this pane isn't showing: the other
    /// side selects `names` if it shows `dir` (Alt+C/Alt+M, drags between the panes).
    Arrived {
        dir: PathBuf,
        names: Vec<Arc<str>>,
    },
    /// A copy or move from this pane asks about the names taken where it goes. The question is
    /// drawn over this pane and the job waits for it, so the workspace brings the pane's tab
    /// forward if another one is shown (#642).
    ConflictAsked,
    /// Needs a login for this network location (Workspace opens the dialog).
    NetLogin(PathBuf),
    /// Extracting an archive needs its password (Workspace asks, then calls `extract_archive`).
    ArchivePassword(crate::archive_password::PasswordAsk),
    /// Moved to another folder (recorded in Recent).
    /// Arrived at a folder; `stepped` when the history recorded a step back to where it was.
    /// `kind` is how it got there (a history menu jump moves the timeline only once it lands).
    Navigated {
        path: PathBuf,
        stepped: bool,
        kind: NavKind,
    },
    /// Back, forward or a history jump went to a page: the workspace shows it over the tab.
    /// `kind` is how it got there (a history menu jump moves the timeline only once it lands).
    PageShown {
        page: NavPage,
        kind: NavKind,
    },
    /// Back, forward or a history jump went to the folder the page covers: the workspace closes
    /// the page.
    PageHidden {
        kind: NavKind,
    },
    /// Home picked from the path bar's drive menu: the workspace shows the Home page.
    OpenHome,
    /// A folder typed or picked in the path bar on the Home page (#479): the workspace opens it
    /// as a folder picked on Home.
    PathFromHome(PathBuf),
    /// An operation changed this remote folder (servers send no change notifications; panes
    /// showing it relist).
    RemoteChanged(PathBuf),
    /// Right-click on the empty part of the top bar (window drag area): window menu, owned by
    /// Workspace.
    WindowMenu(gpui::Point<gpui::Pixels>),
    /// "Import Arke settings" on a `.json` (the settings page is owned by Workspace).
    ImportSettings(PathBuf),
    /// Dual pane: turn synchronized browsing on or off for this tab.
    ToggleSync,
    /// Dual pane: compare the two folders, or stop comparing.
    ToggleCompare,
    /// Dual pane: select what the comparison marked, in both panes.
    SelectDifferences,
    /// F2 with nothing to rename in the list while a drive or network place is open: the
    /// workspace renames that place if it can be renamed.
    RenamePlace(PathBuf),
    /// Right-click on a folder of the path bar: the workspace shows the folder's menu, the same
    /// one as in the sidebar (a drive's has its rows and Properties too) (#257).
    FolderMenu {
        path: PathBuf,
        position: gpui::Point<Pixels>,
    },
}

/// Where this `Explorer` sits in its tab. Set by `Workspace` before every render.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about where the pane sits in its tab"
)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PaneInfo {
    /// The tab is split into two panes.
    pub(crate) split: bool,
    /// This is the active side.
    pub(crate) active: bool,
    /// Current folder of the other pane (copy/move destination).
    pub(crate) peer: Option<PathBuf>,
    /// Share of the list area width.
    pub(crate) share: f32,
    /// Split tab: room at the tab's right end taken by the shared preview (both panes get it).
    pub(crate) reserve: Pixels,
    /// Split tab: this pane's box runs on under the shared preview (the rightmost pane).
    pub(crate) trailing: bool,
    /// Split tab: this is the active side and the tab's shared preview shows its item.
    pub(crate) preview_host: Option<SharedPreview>,
    /// Dual pane: synchronized browsing is on for this tab.
    pub(crate) synced: bool,
    /// Dual pane: the folders are being compared.
    pub(crate) comparing: bool,
    /// Dual pane: the sync and compare toggles go in this pane's context bar. They act on the
    /// pair, so a split tab draws them once (the rightmost pane), not once per side.
    pub(crate) pair_toggles: bool,
}

impl Default for PaneInfo {
    fn default() -> Self {
        Self {
            split: false,
            active: true,
            peer: None,
            share: 1.,
            reserve: px(0.),
            trailing: false,
            preview_host: None,
            synced: false,
            comparing: false,
            pair_toggles: false,
        }
    }
}

impl EventEmitter<ExplorerEvent> for Explorer {}

/// A location that failed on first open with nothing to go back to. The list shows an error page
/// and the path bar keeps the path.
pub(crate) struct FailedNav {
    pub(crate) path: PathBuf,
    /// Reason text from the system, e.g. folder not found.
    pub(crate) reason: String,
}

/// What [`Explorer::page_closed`] did to the history.
pub(crate) enum PageClosed {
    /// Nothing: no page, or a folder is opening.
    Nothing,
    /// It stepped back to the folder under the page.
    Undone,
    /// It recorded a step to the folder under the page.
    Stepped,
}

struct PendingNav {
    generation: Gen,
    path: PathBuf,
    kind: NavKind,
    /// Names to select once listed (e.g. "Open file location", or the items another program
    /// asked to show selected).
    select: Vec<Arc<str>>,
    /// Per-folder view state to save or put back when this finishes.
    folder_view: folder_view::PendingView,
    /// Arriving starts the history over (the drive the folder was on is gone).
    fresh: bool,
}

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Metrics {
    pub(crate) first_frame: Option<Duration>,
    pub(crate) first_listing: Option<Duration>,
    listing_ready: bool,
    /// What this pane's first frame and listing are logged as, if anything.
    pub(crate) clock: StartClock,
    /// First frame, timed by `clock`.
    pub(crate) clock_first_frame: Option<Duration>,
    /// The listing the first frame waited for. A listing of another one (the window started on
    /// Home, and a folder was opened minutes later) isn't the start's (#343).
    timed_listing: Option<Gen>,
}

/// How a pane's first frame and first full listing are logged. A window hands its timing to the
/// pane it shows in its first frame (`Workspace::render`); every other pane is untimed, since it
/// may first be drawn hours later (a restored tab, a folder under Home).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartClock {
    #[default]
    Untimed,
    /// The window the process started with: a cold start, from process start.
    Cold(Instant),
    /// A window the resident process opened when asked: from when the request arrived.
    Request(Instant),
}

impl StartClock {
    /// A new window's: a cold start if it is the window the process started with.
    pub(crate) fn for_window(started_at: Instant) -> Self {
        if claim_cold_start(started_at) {
            Self::Cold(started_at)
        } else {
            Self::Untimed
        }
    }
}

/// When the process started (set by `main`, except for a launch in the background, which opens
/// no window). The window created with exactly this time is the first one; any other window (one
/// a resident Arke opens hours later) would log hours as a "cold start".
static PROCESS_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

pub(crate) fn mark_process_start(at: Instant) {
    let _ = PROCESS_START.set(at);
}

/// Whether a window created with `started_at` logs the cold-start timings; true at most once.
pub(crate) fn claim_cold_start(started_at: Instant) -> bool {
    static CLAIMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    PROCESS_START.get() == Some(&started_at)
        && !CLAIMED.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// When only folder sizes changed and the list is this small, resort inline (about 10k comparisons,
/// well under 1 ms).
const INLINE_SORT_MAX: usize = 1_000;

/// Returns a sorted copy. When sorting by size, `dir_sizes` supplies folder sizes.
fn sort_entries(
    entries: &[Entry],
    spec: SortSpec,
    dir_sizes: Option<&std::collections::HashMap<Arc<str>, u64>>,
) -> Vec<Entry> {
    match dir_sizes {
        Some(sizes) => spec.sorted_with_dir_sizes(entries, sizes),
        None => resort(entries, spec),
    }
}

/// What a left press on item `ix` of `list` does to `selection`, the same in a folder's list
/// and in search results: Shift selects a range (keeping the rest with Ctrl), Ctrl toggles,
/// a plain press selects only the item. Returns `true` for a plain press inside a
/// multi-selection, which keeps it (it may be dragged) and narrows to the item on release.
fn press_selection(
    selection: &mut Selection,
    list: &[Entry],
    ix: usize,
    m: gpui::Modifiers,
    click_count: usize,
) -> bool {
    let in_selection = list.get(ix).is_some_and(|e| selection.contains(&e.name));
    if m.shift {
        selection.extend_to(list, ix, m.control);
    } else if m.control {
        // Ctrl+double-click opens a folder in a new tab: its second click leaves the item
        // selected, whether the first one selected it or (already selected) unselected it.
        if !is_double_click(click_count) || !in_selection {
            selection.toggle(list, ix);
        }
    } else if in_selection && selection.len() > 1 {
        return true;
    } else {
        selection.select_only(list, ix);
    }
    false
}

/// A sort running in the background: (folder, content version, sort, folder size version, system
/// type name version) it was started with.
type SortJob = (Gen, u64, SortSpec, Option<u64>, Option<u32>);

/// What the list's current order was made with, and the background sort making the next one
/// ([`Explorer::ensure_sorted`]).
#[derive(Default)]
struct Resort {
    /// The sort running in the background.
    inflight: Option<SortJob>,
    task: Option<Task<()>>,
    /// Version of the system type names the current order was sorted with (`None`: the sort
    /// doesn't use the Type column). Names arrive after the first sort.
    type_names: Option<u32>,
    /// Folder size version the current order was sorted with (dir, content version, size
    /// version). `None` if sizes weren't used.
    sizes: Option<(Gen, u64, u64)>,
}

/// What the pane row decided on this frame that others act on (#474).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RowFold {
    /// The pane row's layout on this frame (`None` before the first).
    row: Option<fold::RowLayout>,
    /// The context menu being made was opened from "⋯": it gets what the row folded into it.
    menu_from_more: bool,
}

impl RowFold {
    /// The pane row folded Sort into "⋯".
    #[cfg(test)]
    pub(crate) fn sort_in_more(&self) -> bool {
        self.row.is_some_and(|row| row.sort_folded())
    }

    /// The pane row folded synchronized browsing and compare into "⋯".
    #[cfg(test)]
    pub(crate) fn toggles_in_more(&self) -> bool {
        self.row.is_some_and(|row| row.toggles_folded())
    }
}

pub(crate) struct Explorer {
    pub(crate) services: Services,
    events_tx: flume::Sender<AppEvent>,
    dir_service: DirService,
    /// The search below this folder or across the PC (`search.rs` keeps it).
    pub(crate) search: search::Search,
    pub(crate) model: Option<DirModel>,
    pending: Option<PendingNav>,
    pub(crate) history: History,
    /// The page the workspace shows over this pane (Home, the Recycle Bin), which is where the
    /// pane is as far as the history goes: the folder under it stays loaded. Set when a page
    /// opens or history steps to one, cleared once a folder is opened.
    page: Option<NavPage>,
    /// Back and forward button states set by the workspace when they follow the timeline
    /// across tabs (`workspace/nav.rs`); `None`: this pane's own history.
    pub(crate) global_nav: Option<(bool, bool)>,
    /// The pane is in a pinned tab, which keeps its folder: going anywhere else opens a new tab
    /// instead ([`ExplorerEvent::LockedNav`]), and its own back and forward are off. Set by the
    /// workspace.
    pub(crate) locked: bool,
    pub(crate) sort: SortSpec,
    /// Per-folder view memory as this tab sees it (`explorer/folder_view.rs`).
    folder_view: folder_view::State,
    /// The display settings this pane follows (`on_settings_changed` keeps them).
    pub(crate) display: DisplayPrefs,
    /// Folders' localized names in this listing (#370).
    pub(crate) localized: localized_names::LocalizedNames,
    /// The Details view's divider drag and link targets (`details.rs` keeps them).
    details: details::DetailsView,
    /// The column view's parent column and divider drag (`columns.rs` keeps them).
    column_view: columns::ColumnView,
    /// Alt-drop with the menu still open: files to drop and destination.
    pub(crate) pending_drop: Option<(Vec<PathBuf>, PathBuf)>,
    /// Right button down on an item, not yet a drag (see `explorer/dnd.rs`).
    pub(crate) right_press: Option<dnd::RightPress>,
    /// The list's sections: which are collapsed, and their layouts (`groups.rs` keeps them).
    sections: groups::Sections,
    /// What the list's order was made with and the sort running now (`ensure_sorted`).
    resort: Resort,
    hidden_count: usize,
    pub(crate) selection: Selection,
    /// Cursor index in the displayed list (cache of `selection.cursor()`).
    pub(crate) cursor: Option<usize>,
    /// Scroll to the cursor once it resolves (a folder opened with an item to select, an operation
    /// that names its result), and how.
    scroll_to_cursor: Option<ScrollStrategy>,
    scroll: UniformListScrollHandle,
    list_focus: FocusHandle,
    /// The path bar: its text box, folder menus and autocomplete (`path_bar.rs` keeps it).
    path_bar: path_bar::PathBar,
    /// Marquee selection in progress.
    marquee: Option<marquee::Marquee>,
    list_bounds: marquee::ListBounds,
    /// What the pane row measured of itself on the last frame (`view.rs` keeps it).
    row_slots: view::RowSlots,
    /// Where the pane row's folded Sort went (#474).
    pub(crate) row_fold: RowFold,
    /// The title row's search box width and the press-to-drag on the path bar.
    top_row: top_bar::TopRow,
    /// The pane row's buttons from the keyboard (F6).
    toolbar: toolbar::ToolbarKeys,
    /// The keyboard in the row's flyouts, Sort and View options.
    flyout: toolbar::FlyoutKeys,
    filter_input: Entity<TextInput>,
    /// What the search box holds: its tokens, then its text (without an uncommitted IME
    /// composition).
    pub(crate) query: String,
    /// The conditions shown as tokens in the search box (Type, Size, Date terms,
    /// `search_tokens.rs`); the box's text input holds the rest of the query.
    filter_terms: Vec<String>,
    /// The query's result over this folder and the filter computing it (`filters.rs` keeps
    /// it).
    filter: filters::ListFilter,
    /// The search panel under the box: its filter menu, keyboard position and whether it is
    /// open (`scope.rs` keeps it).
    panel: scope::SearchPanel,
    /// What is selected in the search results (#413), with the list's own [`Selection`].
    pub(crate) search_pick: search_select::SearchPick,
    /// "Similar results" in the search results (`similar.rs` keeps it).
    similar: similar::Similar,
    /// The "this PC" query against the index (`scope.rs` keeps it).
    pc_query: scope::PcQuery,
    typeahead: TypeAhead,
    pub(crate) view_mode: ViewMode,
    /// The Icons view's icon size and its zoom (`icons.rs` keeps them).
    pub(crate) icons: icons::IconZoom,
    /// The view options flyout (`viewopts.rs` keeps it).
    pub(crate) view_options: viewopts::ViewOptions,
    /// The sort flyout (`sortopts.rs` keeps it).
    pub(crate) sort_options: sortopts::SortOptions,
    /// Details view tree: expanded folders and their listings (`explorer/tree.rs`).
    tree: tree::Tree,
    pub(crate) media: Entity<MediaStore>,
    /// Parent window (HWND) for file operation dialogs.
    owner: Option<WindowRef>,
    pub(crate) renaming: Option<ops::Renaming>,
    /// The context menu: open, made on a right press and waiting for the release, or fading
    /// out (`menu.rs` keeps it).
    pub(crate) context_menu: menu::Menus,
    /// This tab's archive jobs and its place in the archive queue (`menu.rs` keeps them).
    pub(crate) archives: menu::Archives,
    /// What file operations wait to see in the listing (`ops.rs` keeps it).
    awaited: ops::Awaited,
    /// The only selected item, taken out of the list by a change (an editor's save that deletes the
    /// file first) and when: if it comes back under the name soon, it is selected again (#434).
    vanished_selection: Option<(Arc<str>, Instant)>,
    /// File operations running in this tab and their progress (`ops.rs` keeps them).
    pub(crate) running: ops::Running,
    /// The progress center's dropdown in the top bar (`op_view.rs` keeps it).
    pub(crate) ops_list: op_view::OpsList,
    /// The notice toast ("Copied 3 items"), what it offers and its timer (`view.rs` draws it).
    pub(crate) notice: view::Notice,
    /// The sidebar's places, shared: the sidebar, the rail and Home take them on every frame,
    /// before drawing needs `cx` to itself, and a copy of the list would be made each time.
    pub(crate) places: Arc<[Place]>,
    pub(crate) pane: PaneInfo,
    /// Dual pane folder compare: how this pane's items differ from the other side's, by name.
    /// Dropped on navigation.
    pub(crate) compare: Option<Arc<std::collections::HashMap<Arc<str>, arke_core::compare::Mark>>>,
    /// What the last presses and clicks on items left for the next one: a selection to narrow
    /// on release, a slow second click's rename, point to select's timer.
    press: Press,
    /// The preview pane was just turned on: it slides in (only then, not on every redraw).
    pub(crate) preview_cue: crate::motion::Cue,
    /// The user just picked another layout: the list brightens in.
    pub(crate) view_cue: crate::motion::Cue,
    /// Space-bar Quick Look, open or fading out (`preview.rs` keeps it).
    pub(crate) quick_look: preview::QuickLook,
    /// Tests: how many times the pane rendered (a playing video's frames must not add to it).
    #[cfg(test)]
    pub(crate) renders: u64,
    /// The confirmation dialog, open or fading out (`confirm.rs` keeps it).
    pub(crate) confirm_dialog: confirm::ConfirmDialog,
    /// Items a recycle left because they are too big for the Recycle Bin, waiting to be asked
    /// about (the dialog needs a Window; asked during render, once no other dialog is open).
    pub(crate) too_big_ask: Option<(Vec<PathBuf>, ops::OpFollowUp)>,
    /// Items copies and moves kept back because the destination can't keep some of their
    /// properties, waiting to be asked about, one operation at a time (asked like `too_big_ask`).
    pub(crate) properties_ask: Vec<ops::PropertiesAsk>,
    /// Subfolder sizes, computed in the background.
    folder_sizes: sizes::FolderSizes,
    /// The selection's totals, kept until the list or the selection changes
    /// (`selection_totals.rs`).
    sel_totals: selection_totals::TotalsCache,
    pub(crate) preview: Option<preview::Preview>,
    /// The preview pane's and Quick Look's reads, scrolling, zoom and dividers (`preview.rs` keeps
    /// them).
    pub(crate) previewer: preview::Previewer,
    /// Cloud sync states of the current folder (`explorer/cloud.rs`).
    pub(crate) cloud: cloud::CloudStates,
    /// The window, pane, preview and column sizes the last render worked out (`view.rs` keeps
    /// them).
    pub(crate) measured: view::Measured,
    /// A refresh the user asked for, and the list's fade (or the button's tint) once it lands
    /// (#612).
    refresh_flash: refresh_flash::RefreshFlash,
    pub(crate) show_loading: bool,
    pub(crate) error: Option<String>,
    /// Failed on first open: the list shows an error page instead of a toast.
    pub(crate) failed: Option<FailedNav>,
    /// The optical drive being opened (or open) holds a blank disc: the list shows a note instead
    /// of waiting to list nothing (#470).
    pub(crate) blank_disc: Option<PathBuf>,
    /// Scrollbar drag state.
    pub(crate) scrollbar_drag: crate::scrollbar::ScrollbarDrag,
    /// The same for the sideways scrollbar under Details columns wider than the pane.
    pub(crate) hscrollbar_drag: crate::scrollbar::ScrollbarDrag,
    /// Where the progress ring is drawn now (eases toward the real progress), and its next frame.
    pub(crate) ring: std::rc::Rc<op_view::RingState>,
    /// Error banner button (server unreachable: retry; login needed: log in).
    pub(crate) error_action: Option<ErrorAction>,
    /// The full list of failed items behind an operation's error toast, with the toast's text it
    /// belongs to (it only shows while that text does, #575).
    pub(crate) error_failures: Option<(String, crate::shell::FailureList)>,
    /// Showing the last cached contents of a network folder (fresh listing pending, or the server
    /// is unreachable).
    pub(crate) showing_cached: bool,
    /// Changes on every navigation; auto-retry only reopens if the user hasn't gone elsewhere.
    retry_token: u64,
    last_timing: Option<ListTiming>,
    started_at: Instant,
    pub(crate) metrics: Metrics,
    bench: Option<Bench>,
    loading_task: Option<Task<()>>,
    /// Watcher changes too many for the UI thread in a large folder, merged in the background
    delta_merge: Option<DeltaMerge>,
    _event_loop: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// The display settings a pane follows, as of the last settings change: what the list shows
/// and how ([`Explorer::on_settings_changed`] copies them and acts on the ones that change).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent settings (extensions, checkboxes, groups, thumbnails, ...), not a state machine"
)]
pub(crate) struct DisplayPrefs {
    /// Show extensions (settings).
    pub(crate) show_extensions: bool,
    /// Checkboxes next to items (settings).
    pub(crate) show_checkboxes: bool,
    /// The status row at the paper's bottom, with the item count (settings, #528).
    pub(crate) status_chip: bool,
    /// Group details view by sort column (settings).
    pub(crate) group_rows: bool,
    /// Show thumbnails in the grid (settings).
    pub(crate) show_thumbnails: bool,
    /// Read images and exe icons on network locations too (settings, off by default).
    pub(crate) network_thumbnails: bool,
    /// Names given to mapped drives and network places (settings), shown for their roots.
    pub(crate) place_names: crate::place_names::Names,
    /// Language currently used for input placeholders.
    language: crate::settings::Language,
    show_hidden: bool,
    /// Hidden-rules version the list was built with.
    hidden_rules: u32,
    /// List density (settings, shared by all tabs).
    pub(crate) density: Density,
    /// Preview pane on the right is open (settings).
    pub(crate) preview_pane: bool,
}

impl DisplayPrefs {
    fn new(settings: &crate::settings::Settings) -> Self {
        Self {
            show_extensions: settings.show_extensions,
            show_checkboxes: settings.show_checkboxes,
            status_chip: settings.status_chip,
            group_rows: settings.group_rows,
            show_thumbnails: settings.show_thumbnails,
            network_thumbnails: settings.network_thumbnails,
            place_names: settings.place_names.clone(),
            language: crate::settings::Language::System,
            show_hidden: settings.show_hidden,
            hidden_rules: arke_core::entry::hidden_rules_version(),
            density: settings.density,
            preview_pane: settings.preview_pane,
        }
    }
}

/// What presses and clicks on items leave for the handlers that run after them, and for the
/// next press or click of a quick run (`on_row_mouse_down`, `on_row_click`).
#[derive(Default)]
struct Press {
    /// The left press landed on an item, so the list's own handler doesn't start a marquee.
    row: bool,
    /// The last press landed on this item's name (set by the name, read by the item's handler,
    /// which runs after it).
    name: Option<usize>,
    /// Press inside a multi-selection: keep the selection (it may be dragged) and narrow to this
    /// item on release if no drag happened.
    narrow_to: Option<usize>,
    /// What the last single-click-mode click opened: the item and the folder it was in. A later
    /// click of the same quick run that lands on the same item in the same folder must not open
    /// it again (a file would launch twice; a folder that did not navigate is not worth a retry).
    /// A folder that did navigate never matches: the folder differs.
    last_open: Option<(PathBuf, Option<PathBuf>)>,
    /// An Alt+click just opened Properties (single-click mode); its double-click must not open a
    /// second window (#493).
    alt_props_opened: bool,
    /// A press on the name of the only selected item (#89): released without a second click, it
    /// renames once the double-click time has passed, like Explorer.
    rename: Option<Arc<str>>,
    rename_wait: Option<Task<()>>,
    /// Single-click mode, point to select: the item the pointer rests on (row, name) and the
    /// timer that selects it when the system hover time has passed (#46).
    hover_pick: Option<(usize, Arc<str>, Task<()>)>,
}

/// Path for messages: only the last two components (`…\Projects\Reports`), since a full path crowds
/// out the reason.
pub(crate) fn short_path(path: &Path) -> String {
    let parts: Vec<_> = path.components().collect();
    if parts.len() <= 3 {
        return path.display().to_string();
    }
    let tail: PathBuf = parts[parts.len() - 2..].iter().collect();
    format!("…{}{}", std::path::MAIN_SEPARATOR, tail.display())
}

/// Watcher changes being merged in the background ([`Explorer::merge_in_background`]).
struct DeltaMerge {
    generation: Gen,
    /// Changes that arrived since, applied after the merge.
    backlog: Vec<arke_core::Delta>,
    _task: Task<()>,
}

/// A button on the notice toast that isn't a file operation's Undo: the notice text it belongs
/// to, its label and what it does.
pub(crate) struct NoticeAction {
    pub(crate) text: String,
    pub(crate) label: SharedString,
    pub(crate) run: std::rc::Rc<dyn Fn(&mut App)>,
}

pub(crate) use crate::platform::spawn_thread;

/// Most folders the back and forward buttons' menu lists.
pub(crate) const HISTORY_MENU_MAX: usize = 15;

/// How long a pinned tab waits to learn whether a path typed in it is a file before opening it
/// in a new tab anyway.
const LOCKED_PROBE_WAIT: Duration = Duration::from_millis(500);

impl Explorer {
    #[expect(
        clippy::too_many_lines,
        reason = "Many fields, each needing an initial value; splitting this up would read worse"
    )]
    pub(crate) fn new(
        services: Services,
        start_path: PathBuf,
        bench: Option<Bench>,
        started_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (events_tx, dir_service, search, event_loop) = Self::start_services(&services, cx);

        let path_input = cx.new(|cx| TextInput::new(t!("path.placeholder").to_string(), cx));
        let input_focus = path_input.read(cx).focus_handle(cx);
        let filter_input = cx.new(|cx| TextInput::new(t!("filter.placeholder").to_string(), cx));
        // Thumbnail and system icon cache is shared app-wide; repaint when new images load.
        let media = MediaStore::global(&services, cx);
        let settings = SettingsStore::global(cx);
        let folder_views = crate::folder_views::FolderViewStore::global(cx);
        let subscriptions = vec![
            cx.observe(&media, |_, _, cx| cx.notify()),
            cx.observe(&settings, Self::on_settings_changed),
            cx.observe(&folder_views, Self::on_folder_views_changed),
            // Progress center changes (start, finish, periodic poll): repaint the top bar ring and
            // overlay.
            cx.observe_global::<crate::op_center::OpCenter>(|_, cx| cx.notify()),
            cx.subscribe_in(&path_input, window, Self::on_path_event),
            cx.on_blur(&input_focus, window, |this, _window, cx| {
                if this.path_bar.editing {
                    this.path_bar.editing = false;
                    this.clear_suggestions();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&filter_input, window, Self::on_filter_event),
            // Quick Look is a transient overlay: switching to another window closes it, so it's
            // never found still open (and taking over clicks) on return.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.close_quick_look(cx);
                }
            }),
        ];

        let list_focus = cx.focus_handle();
        window.focus(&list_focus, cx);
        let grid_bench = bench
            .as_ref()
            .is_some_and(|b| b.mode() == crate::bench::BenchMode::ScrollGrid);
        let defaults = {
            let s = &settings.read(cx).settings;
            (s.default_sort(), s.default_view)
        };

        let mut this = Self {
            services,
            events_tx,
            dir_service,
            search: search::Search::new(search),
            model: None,
            pending: None,
            history: History::default(),
            page: None,
            global_nav: None,
            locked: false,
            sort: defaults.0,
            // A benchmark measures a fixed view, never one saved by the user
            folder_view: folder_view::State::new(
                settings.read(cx).settings.remember_folder_views && bench.is_none(),
                folder_views.read(cx),
                defaults,
            ),
            display: DisplayPrefs::new(&settings.read(cx).settings),
            localized: localized_names::LocalizedNames::default(),
            details: details::DetailsView::new(),
            column_view: columns::ColumnView::new(),
            pending_drop: None,
            right_press: None,
            sections: groups::Sections::new(),
            resort: Resort::default(),
            hidden_count: 0,
            selection: Selection::default(),
            cursor: None,
            scroll_to_cursor: None,
            scroll: UniformListScrollHandle::new(),
            list_focus,
            path_bar: path_bar::PathBar::new(path_input),
            marquee: None,
            list_bounds: marquee::ListBounds::default(),
            row_slots: view::RowSlots::new(),
            row_fold: RowFold::default(),
            top_row: top_bar::TopRow::default(),
            toolbar: toolbar::ToolbarKeys::new(cx.focus_handle()),
            flyout: toolbar::FlyoutKeys::new(cx.focus_handle()),
            filter_input,
            query: String::new(),
            filter_terms: Vec::new(),
            filter: filters::ListFilter::default(),
            panel: scope::SearchPanel::new(cx.focus_handle()),
            search_pick: search_select::SearchPick::default(),
            similar: similar::Similar::new(),
            pc_query: scope::PcQuery::new(),
            typeahead: TypeAhead::default(),
            // The grid scroll benchmark starts in large icons.
            view_mode: if grid_bench {
                ViewMode::Icons
            } else {
                defaults.1
            },
            icons: icons::IconZoom::default(),
            view_options: viewopts::ViewOptions::new(),
            sort_options: sortopts::SortOptions::new(),
            tree: tree::Tree::new(settings.read(cx).settings.details_tree),
            media,
            owner: Self::owner_from(window),
            renaming: None,
            context_menu: menu::Menus::default(),
            archives: menu::Archives::new(),
            awaited: ops::Awaited::new(),
            vanished_selection: None,
            running: ops::Running::default(),
            ops_list: op_view::OpsList::default(),
            notice: view::Notice::new(),
            places: Arc::default(),
            pane: PaneInfo::default(),
            compare: None,
            press: Press::default(),
            preview_cue: crate::motion::Cue::default(),
            view_cue: crate::motion::Cue::default(),
            quick_look: preview::QuickLook::default(),
            #[cfg(test)]
            renders: 0,
            confirm_dialog: confirm::ConfirmDialog::new(),
            too_big_ask: None,
            properties_ask: Vec::new(),
            folder_sizes: sizes::FolderSizes::default(),
            sel_totals: selection_totals::TotalsCache::default(),
            preview: None,
            previewer: preview::Previewer::new(),
            cloud: cloud::CloudStates::default(),
            measured: view::Measured::new(),
            refresh_flash: refresh_flash::RefreshFlash::default(),
            show_loading: false,
            error: None,
            failed: None,
            blank_disc: None,
            scrollbar_drag: crate::scrollbar::ScrollbarDrag::default(),
            hscrollbar_drag: crate::scrollbar::ScrollbarDrag::default(),
            ring: std::rc::Rc::default(),
            error_action: None,
            error_failures: None,
            showing_cached: false,
            retry_token: 0,
            last_timing: None,
            started_at,
            metrics: Metrics::default(),
            bench,
            loading_task: None,
            delta_merge: None,
            _event_loop: event_loop,
            _subscriptions: subscriptions,
        };
        this.navigate(start_path, NavKind::New, cx);
        this
    }

    /// Starts background services and the foreground task that receives their results.
    fn start_services(
        services: &Services,
        cx: &mut Context<Self>,
    ) -> (flume::Sender<AppEvent>, DirService, SearchService, Task<()>) {
        let (events_tx, events_rx) = flume::unbounded::<AppEvent>();
        let io_tx = events_tx.clone();
        let mut dir_service = DirService::new(
            Arc::clone(&services.fs),
            Arc::new(move |event| {
                let _ = io_tx.send(AppEvent::Io(event));
            }),
        );
        if let Some(probe) = services.shell.net_probe() {
            dir_service = dir_service.with_probe(probe);
        }
        let search_tx = events_tx.clone();
        // Below a drive or network location in "this PC" search, its index stands in for walking
        // all of it (#563).
        let search = SearchService::with_index(
            Arc::clone(&services.fs),
            Arc::new(move |results| {
                let _ = search_tx.send(AppEvent::Search(results));
            }),
            Some(Arc::new(crate::global_search::indexed_tree)),
        );
        // Background results are handled in order on this foreground task; awaiting doesn't block
        // the UI thread.
        let event_loop = cx.spawn(async move |this, cx| {
            while let Ok(event) = events_rx.recv_async().await {
                if this
                    .update(cx, |this, cx| this.handle_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        {
            let shell = Arc::clone(&services.shell);
            let tx = events_tx.clone();
            spawn_thread("places", move || {
                let _ = tx.send(AppEvent::Places(shell.load_places()));
            });
        }

        (events_tx, dir_service, search, event_loop)
    }

    // ───────────────────────── Navigation ─────────────────────────

    /// Path to show right now: the target while navigating, so feedback is immediate.
    pub(crate) fn display_path(&self) -> Option<&Path> {
        self.pending
            .as_ref()
            .map(|p| p.path.as_path())
            .or_else(|| self.model.as_ref().map(|m| m.path.as_path()))
            .or_else(|| self.failed.as_ref().map(|f| f.path.as_path()))
    }

    pub(crate) fn current_path(&self) -> Option<&Path> {
        self.model.as_ref().map(|m| m.path.as_path())
    }

    /// Relists if this folder is shown (after another pane changed it on a server).
    pub(crate) fn reload_if_showing(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.current_path() == Some(path) {
            self.reload(cx);
        }
    }

    /// The folder shown is on an SFTP or WebDAV server.
    pub(crate) fn on_remote(&self) -> bool {
        self.display_path()
            .is_some_and(arke_core::remote::is_remote)
    }

    /// Tab title: the folder's ([`Self::folder_title`]), or "Search results in …" while search
    /// results show in its place, as File Explorer names a search tab (#562).
    pub(crate) fn tab_title(&self) -> SharedString {
        match self.search_place() {
            Some(place) => t!("search.results_in", place = place).into_owned().into(),
            None => self.folder_title(),
        }
    }

    /// The folder's name for its tab: the folder name (`C:\` for drive roots, the share name for
    /// `\server\share`), or the name given to a mapped drive or network place.
    pub(crate) fn folder_title(&self) -> SharedString {
        match self.display_path() {
            Some(p) => crate::place_names::shown_name(&self.display.place_names, p)
                .unwrap_or_else(|| tab_title_for(p))
                .into(),
            None => "Arke".into(),
        }
    }

    /// Sends a navigation request and returns immediately. The switch happens when the first result
    /// arrives.
    pub(crate) fn navigate(&mut self, path: PathBuf, kind: NavKind, cx: &mut Context<Self>) {
        self.navigate_selecting(path, kind, None, cx);
    }

    pub(crate) fn navigate_selecting(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Option<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        self.navigate_selecting_all(path, kind, select.into_iter().collect(), cx);
    }

    /// Like [`Self::navigate`], selecting every name in `select` once the folder is listed.
    pub(crate) fn navigate_selecting_all(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        // Remote URLs in one spelling (`Path::join` adds backslashes), so history and the
        // sidebar compare them right.
        let path = arke_core::remote::canonical(path);
        // A pinned tab keeps its folder (QTTabBar's locked tabs): somewhere else opens beside it.
        if kind != NavKind::Refresh && self.locked_elsewhere(&path) {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        self.go_to(path, kind, select, cx);
    }

    /// The pane keeps its folder and `path` is another one.
    fn locked_elsewhere(&self, path: &Path) -> bool {
        self.keeps_folder()
            && self
                .display_path()
                .is_some_and(|here| !same_folder(here, path))
    }

    /// The pane is pinned and has a folder to keep. One whose folder can't be shown (renamed,
    /// deleted, a drive or server gone: the error page) can be pointed somewhere else in place.
    pub(crate) const fn keeps_folder(&self) -> bool {
        self.locked && !(self.failed.is_some() || (self.model.is_none() && self.pending.is_none()))
    }

    /// A path typed in a pinned tab's path bar opens beside it. A file isn't a folder to open a
    /// tab on: it opens, and its folder shows it selected, in this tab when that is the pinned
    /// folder. Whether it is a file is asked off the UI thread; a slow answer (a sleeping server)
    /// leaves it to the new tab, which handles files itself.
    fn locked_nav(&mut self, path: PathBuf, select: Vec<Arc<str>>, cx: &mut Context<Self>) {
        let path = arke_core::remote::canonical(path);
        if arke_core::remote::is_remote(&path) || path.file_name().is_none() {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        let probe = path.clone();
        let (tx, rx) = flume::bounded(1);
        spawn_thread("locked-nav-probe", move || {
            let (stat_tx, stat_rx) = flume::bounded(1);
            spawn_thread("locked-nav-stat", move || {
                let _ = stat_tx.send(fs.stat(&probe).is_ok_and(|e| !e.is_dir_like()));
            });
            let _ = tx.send(stat_rx.recv_timeout(LOCKED_PROBE_WAIT).unwrap_or(false));
        });
        cx.spawn(async move |this, cx| {
            let is_file = rx.recv_async().await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.finish_locked_nav(path, select, is_file, cx);
            });
        })
        .detach();
    }

    fn finish_locked_nav(
        &mut self,
        path: PathBuf,
        select: Vec<Arc<str>>,
        is_file: bool,
        cx: &mut Context<Self>,
    ) {
        let file = is_file
            .then(|| Some((arke_core::path::parent(&path)?, path.file_name()?)))
            .flatten();
        let Some((parent, name)) = file else {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        };
        let name: Arc<str> = name.to_string_lossy().into();
        self.open_file(path.clone(), cx);
        if self
            .display_path()
            .is_some_and(|here| same_folder(here, &parent))
        {
            self.select_in_folder(&parent, vec![name], cx);
        } else {
            cx.emit(ExplorerEvent::LockedNav {
                path: parent,
                select: vec![name],
            });
        }
    }

    /// [`Self::navigate`] even in a pinned tab: for moves the tab can't refuse, such as leaving a
    /// drive that is being ejected.
    pub(crate) fn navigate_unlocked(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        cx: &mut Context<Self>,
    ) {
        let path = arke_core::remote::canonical(path);
        self.go_to(path, kind, Vec::new(), cx);
    }

    fn go_to(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        // A network location was opened, so the NAS is awake and global search can refresh its
        // index.
        crate::global_search::GlobalSearch::wake(&path, cx);
        // Before the request: the listing is sorted the way the target folder is shown.
        let folder_view = self.folder_view_on_navigate(&path, kind, cx);
        let generation = self.dir_service.navigate(
            path.clone(),
            ListOptions {
                sort: self.list_sort(),
                show_hidden: self.display.show_hidden,
                watch: true,
            },
        );
        self.retry_token += 1;
        if kind != NavKind::Refresh {
            // Navigated away via the sidebar or a path bar dropdown: drop the path input.
            self.path_bar.editing = false;
            self.clear_suggestions();
            self.error = None;
            self.failed = None;
            self.blank_disc = None;
            self.error_action = None;
            self.notice.text = None;
            self.renaming = None;
            self.awaited.forget();
            // Filter and search belong to the old folder, and so does a folder comparison.
            self.reset_filter(cx);
            self.compare = None;
            self.reset_collapsed_groups();

            // So does Quick Look: left open, it would pop up again over the new folder.
            self.close_quick_look(cx);
        }
        self.probe_disc(&path, cx);
        self.pending = Some(PendingNav {
            generation,
            path,
            kind,
            select,
            folder_view,
            fresh: false,
        });
        self.typeahead.reset();
        self.loading_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.generation == generation && p.kind != NavKind::Refresh)
                {
                    this.show_loading = true;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Opening a drive's root: asks, off the UI thread, whether it is an optical drive with a blank
    /// disc. Listing one takes many seconds and finds nothing, so the list shows a note for it as
    /// soon as the answer is in (#470). Other folders cost nothing, and other drives a thread
    /// that returns after one drive-type query; the listing itself never waits for it.
    fn probe_disc(&mut self, path: &Path, cx: &mut Context<Self>) {
        if path.parent().is_some() || arke_core::remote::is_remote(path) {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let root = path.to_path_buf();
        let (tx, rx) = flume::bounded(1);
        let asked = root.clone();
        spawn_thread("disc-probe", move || {
            let _ = tx.send(shell.disc_media(&asked));
        });
        cx.spawn(async move |this, cx| {
            let media = rx.recv_async().await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                let target = this.pending.as_ref().map(|p| p.path.as_path());
                let here = target.or_else(|| this.current_path()) == Some(root.as_path());
                let blank = here && media == crate::shell::DiscMedia::Blank;
                if this.blank_disc.is_some() != blank {
                    this.blank_disc = blank.then_some(root);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Open the blank disc's drive in File Explorer, which burns through its own staging area.
    pub(crate) fn burn_in_file_explorer(&self) {
        let Some(root) = self.blank_disc.clone() else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        spawn_thread("burn-in-explorer", move || {
            if let Err(e) = shell.reveal_in_explorer(&root, false) {
                log::info!("open {} in File Explorer: {e}", root.display());
            }
        });
    }

    /// Error banner button: retry, or log in with credentials and then open.
    pub(crate) fn run_error_action(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(action) = self.error_action.take() else {
            return;
        };
        self.error = None;
        match action {
            ErrorAction::Retry(path) => self.retry(path, cx),
            ErrorAction::RetryOp(op) => self.retry_op(*op, cx),
            ErrorAction::Elevate(op) => self.continue_elevated(*op, cx),
            ErrorAction::OpenDefault(path) => self.open_file(path, cx),
            ErrorAction::Login(path) => {
                // Arke's own dialog (opened by Workspace) asks for credentials and reopens this tab
                // on success.
                // Keep the message and button so they can be used again after a cancel or failure.
                let _ = window;
                self.error = Some(t!("error.login_failed", name = path.display()).into_owned());
                self.error_action = Some(ErrorAction::Login(path.clone()));
                cx.emit(ExplorerEvent::NetLogin(path));
            }
        }
        cx.notify();
    }

    /// Opens again (refreshes if it's the same location, without adding a history entry).
    fn retry(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.error = None;
        self.error_action = None;
        let kind = if self.current_path() == Some(path.as_path()) {
            NavKind::Refresh
        } else {
            NavKind::New
        };
        self.navigate(path, kind, cx);
    }

    /// While the server is unreachable, probe in the background with backoff (5, 10, 20, 30 s, up
    /// to
    /// 10 min). Reopens automatically if the server is back and the user hasn't navigated away.
    /// Only probes; doesn't relist or repeat the error.
    fn schedule_auto_retry(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // SFTP and WebDAV servers aren't probed; Retry is one click.
        if arke_core::remote::is_remote(&path) {
            return;
        }
        let Some(probe) = self.services.shell.net_probe() else {
            return;
        };
        let token = self.retry_token;
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let mut delay = Duration::from_secs(5);
            while started.elapsed() < Duration::from_mins(10) {
                cx.background_executor().timer(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
                let waiting = this
                    .update(cx, |this, _| {
                        this.retry_token == token
                            && this.error_action == Some(ErrorAction::Retry(path.clone()))
                    })
                    .unwrap_or(false);
                if !waiting {
                    return;
                }
                let (tx, rx) = flume::bounded(1);
                let probe = Arc::clone(&probe);
                let target = path.clone();
                spawn_thread("net-retry-probe", move || {
                    let up = probe
                        .unc(&target)
                        .and_then(|unc| arke_core::net::server_of(&unc))
                        .is_some_and(|server| probe.reach(&server) == arke_core::net::Reach::Up);
                    let _ = tx.send(up);
                });
                if rx.recv_async().await.unwrap_or(false) {
                    let _ = this.update(cx, |this, cx| {
                        if this.retry_token == token
                            && this.error_action == Some(ErrorAction::Retry(path.clone()))
                        {
                            log::info!("server is back, reopening {}", path.display());
                            this.retry(path.clone(), cx);
                        }
                    });
                    return;
                }
            }
        })
        .detach();
    }

    /// On returning to Arke, recheck network folders since SMB change notifications are sometimes
    /// missed. No-op for local folders.
    pub(crate) fn recheck_network(&self) {
        self.dir_service.recheck();
    }

    /// Whether the path is inside a cloud-synced folder such as OneDrive: a sync root listed in the
    /// sidebar, or one found by asking the Cloud Files API about a folder opened in this tab.
    pub(crate) fn in_cloud(&self, path: &Path) -> bool {
        self.places
            .iter()
            .any(|p| matches!(p.kind, crate::shell::PlaceKind::Cloud) && path.starts_with(&p.path))
            || self.cloud.detected(path)
    }

    /// Refreshes sidebar disk capacity (after delete or copy, on returning to Arke, after emptying
    /// the
    /// recycle bin). Only drives with capacity bars (local fixed and removable); never network
    /// drives.
    pub(crate) fn refresh_disk_space(&self) {
        let roots: Vec<PathBuf> = self
            .places
            .iter()
            .filter(|p| {
                matches!(
                    p.kind,
                    crate::shell::PlaceKind::Drive {
                        remote: false,
                        space: Some(_)
                    }
                )
            })
            .map(|p| p.path.clone())
            .collect();
        if roots.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("disk-space", move || {
            let _ = tx.send(AppEvent::DiskSpace(shell.disk_spaces(&roots)));
        });
    }

    pub(crate) fn reload_places(&self) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("places", move || {
            let _ = tx.send(AppEvent::Places(shell.load_places()));
        });
    }

    /// State for the sidebar nav buttons: (can go back, can go forward, can refresh).
    pub(crate) const fn nav_state(&self) -> (bool, bool, bool) {
        (self.can_go(true), self.can_go(false), self.model.is_some())
    }

    /// Whether this pane's own history can go back (or forward). Never in a pinned tab: its
    /// folder stays, and back from a tab opened out of it returns to it across tabs.
    pub(crate) const fn can_go(&self, back: bool) -> bool {
        !self.locked
            && if back {
                self.history.can_go_back()
            } else {
                self.history.can_go_forward()
            }
    }

    pub(crate) fn go_back(&mut self, _: &GoBack, _: &mut Window, cx: &mut Context<Self>) {
        if !self.locked {
            self.step_history(NavKind::Back, cx);
        }
    }

    /// The drive this pane was on is gone: opens `home` with nothing of the old folder left, no
    /// way back to it in the history.
    pub(crate) fn leave_removed_drive(&mut self, home: PathBuf, cx: &mut Context<Self>) {
        self.navigate_unlocked(home, NavKind::New, cx);
        if let Some(pending) = self.pending.as_mut() {
            pending.fresh = true;
        }
    }

    pub(crate) fn go_forward(&mut self, _: &GoForward, _: &mut Window, cx: &mut Context<Self>) {
        if !self.locked {
            self.step_history(NavKind::Forward, cx);
        }
    }

    /// The location a Back, Forward or Jump goes to, if the history has it.
    fn history_target(&self, kind: NavKind) -> Option<&Location> {
        match kind {
            NavKind::Back => self.history.back_target(),
            NavKind::Forward => self.history.forward_target(),
            NavKind::Jump { back: true, steps } => self.history.back_at(steps),
            NavKind::Jump { back: false, steps } => self.history.forward_at(steps),
            NavKind::New | NavKind::Refresh => None,
        }
    }

    /// Goes to the location `kind` names (Back, Forward or a Jump). A folder is navigated to
    /// and enters the history once it is listed; a page opens over the pane at once, and so does
    /// the folder under the page that is shown again (nothing to list). Returns whether it went.
    fn step_history(&mut self, kind: NavKind, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.history_target(kind).cloned() else {
            return false;
        };
        match target {
            Location::Folder(path) => {
                // The folder under the page is already shown, or still opening for the first
                // time (a tab restored on Home): nothing to list, the page just goes.
                let settled = self.model.is_none()
                    || self
                        .pending
                        .as_ref()
                        .is_none_or(|p| p.kind == NavKind::Refresh);
                let under = settled
                    && self.page.is_some()
                    && self.display_path().is_some_and(|p| same_folder(p, &path));
                if under {
                    let from = self.page.take().map(Location::Page);
                    self.history.commit(kind, from, &Location::Folder(path));
                    cx.emit(ExplorerEvent::PageHidden { kind });
                    cx.notify();
                } else {
                    self.navigate(path, kind, cx);
                }
            }
            Location::Page(page) => {
                let from = self.here();
                self.history.commit(kind, from, &Location::Page(page));
                self.page = Some(page);
                cx.emit(ExplorerEvent::PageShown { page, kind });
                cx.notify();
            }
        }
        true
    }

    /// Where the pane is for the history: the page over it, else its folder (`None` before the
    /// first folder is listed).
    fn here(&self) -> Option<Location> {
        self.current_path().map(|path| {
            self.page
                .map_or_else(|| Location::Folder(path.to_path_buf()), Location::Page)
        })
    }

    /// The workspace opened `page` over this pane. The folder (or page) it covers goes into the
    /// history like any location left behind; `start` says the page is where the tab starts, so
    /// there is nothing before it. Returns whether the history recorded a step.
    pub(crate) fn enter_page(&mut self, page: NavPage, start: bool) -> bool {
        if self.page == Some(page) {
            return false;
        }
        // The folder still opening counts: a tab restored on Home has not listed it yet.
        let from = self.display_path().map(|path| {
            self.page
                .map_or_else(|| Location::Folder(path.to_path_buf()), Location::Page)
        });
        self.page = Some(page);
        if start {
            self.history = History::default();
            return false;
        }
        let stepped = from.is_some();
        self.history
            .commit(NavKind::New, from, &Location::Page(page));
        stepped
    }

    /// The workspace shows no page over this pane now, though the pane is on one: it was closed
    /// (the Home button again, Esc, another page), so the folder under it is where the pane is.
    /// When that folder is what Back would open, closing the page is Back (Forward opens the page
    /// again); otherwise it is a step to the folder, as if opened from the page. Waits while a
    /// folder is opening, which takes the place of the page.
    pub(crate) fn page_closed(&mut self) -> PageClosed {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.kind != NavKind::Refresh)
        {
            return PageClosed::Nothing;
        }
        let Some(path) = self.current_path().map(Path::to_path_buf) else {
            return PageClosed::Nothing;
        };
        let Some(page) = self.page.take() else {
            return PageClosed::Nothing;
        };
        let folder = Location::Folder(path);
        let kind = if self.history.back_target() == Some(&folder) {
            NavKind::Back
        } else {
            NavKind::New
        };
        self.history
            .commit(kind, Some(Location::Page(page)), &folder);
        if kind == NavKind::Back {
            PageClosed::Undone
        } else {
            PageClosed::Stepped
        }
    }

    /// Puts the pane on `page` without touching the history (a tab moved here with its history
    /// and its Home page).
    pub(crate) const fn set_page(&mut self, page: Option<NavPage>) {
        self.page = page;
    }

    /// The page the pane is on, as far as the history goes.
    pub(crate) const fn page(&self) -> Option<NavPage> {
        self.page
    }

    /// Locations the back (or forward) button's menu lists, the nearest first. None in a pinned
    /// tab, whose buttons are off too.
    pub(crate) fn history_menu(&self, back: bool) -> Vec<Location> {
        self.history_list(back, HISTORY_MENU_MAX)
    }

    /// The location the back (or forward) button goes to: the top row of its menu.
    pub(crate) fn history_next(&self, back: bool) -> Option<Location> {
        self.history_list(back, 1).into_iter().next()
    }

    /// The first `limit` locations of [`Self::history_menu`].
    fn history_list(&self, back: bool, limit: usize) -> Vec<Location> {
        if self.locked {
            return Vec::new();
        }
        let entries: Box<dyn Iterator<Item = &Location>> = if back {
            Box::new(self.history.back_entries())
        } else {
            Box::new(self.history.forward_entries())
        };
        entries.take(limit).cloned().collect()
    }

    /// How far down the back (or forward) history `target` is now: `steps` if it is still there,
    /// else the nearest place it moved to (the history changed while a menu listing it was
    /// open), or `None` if it is no longer on that side.
    pub(crate) fn history_steps_to(
        &self,
        back: bool,
        steps: usize,
        target: &Location,
    ) -> Option<usize> {
        let at = |steps| {
            if back {
                self.history.back_at(steps)
            } else {
                self.history.forward_at(steps)
            }
        };
        if at(steps) == Some(target) {
            return Some(steps);
        }
        let mut entries: Box<dyn Iterator<Item = &Location>> = if back {
            Box::new(self.history.back_entries())
        } else {
            Box::new(self.history.forward_entries())
        };
        entries.position(|l| l == target).map(|ix| ix + 1)
    }

    /// Opens the `steps`-th location of the back (or forward) history (1 is what the button
    /// opens), leaving the ones passed over on the other side. Returns whether it started going
    /// there.
    pub(crate) fn go_to_history(
        &mut self,
        back: bool,
        steps: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        !self.locked && steps != 0 && self.step_history(NavKind::Jump { back, steps }, cx)
    }

    pub(crate) fn go_up(&mut self, _: &GoUp, _: &mut Window, cx: &mut Context<Self>) {
        let Some(here) = self.display_path().map(Path::to_path_buf) else {
            return;
        };
        if let Some(parent) = arke_core::path::parent(&here) {
            // From a share root (`\\server\docs`) up to the server: select the share.
            let came_from = arke_core::path::leaf_name(&here).map(Arc::from);
            self.navigate_selecting(parent, NavKind::New, came_from, cx);
        }
    }

    pub(crate) fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.folder_sizes.invalidate();
        self.revisit_cloud_folder();
        self.reload(cx);
        // Once the listing lands, the list shows it was refreshed (#612).
        self.await_refresh_flash();
        self.parent_relist();
        if self.search.mode {
            // Refresh also rewalks subfolders.
            self.search.root = None;
            self.update_search(cx);
        }
    }

    /// Selects these names when the navigation in flight finishes (a window opened for a folder
    /// with items to show selected).
    pub(crate) fn select_on_arrival(&mut self, names: Vec<Arc<str>>) {
        if let Some(pending) = &mut self.pending {
            pending.select = names;
        }
    }

    /// Selects `names` when this view shows (or is loading) `folder` ("Show in folder" arrives
    /// after the folder was opened). Returns whether it was this view's folder.
    pub(crate) fn select_in_folder(
        &mut self,
        folder: &Path,
        names: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let same = |a: &Path| {
            arke_core::takeover::within(a, folder) && arke_core::takeover::within(folder, a)
        };
        if let Some(pending) = &self.pending {
            if !same(&pending.path) {
                return false;
            }
            self.select_on_arrival(names);
            return true;
        }
        if !self.current_path().is_some_and(same) || names.is_empty() {
            return false;
        }
        let first = Arc::clone(&names[0]);
        self.selection = Selection::default();
        self.selection.select_names(names);
        self.selection.set_cursor_name(Some(first));
        self.cursor = None;
        self.scroll_to_cursor = Some(ScrollStrategy::Center);
        // The folder is already listed, so nothing else will place the cursor: do it now, which
        // also scrolls the item to the middle.
        self.resolve_cursor();
        cx.notify();
        true
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        // Navigation in flight: resend it (e.g. when toggling hidden files) instead of refreshing
        // the old folder.
        if let Some((path, kind, select)) = self
            .pending
            .as_ref()
            .map(|p| (p.path.clone(), p.kind, p.select.clone()))
        {
            self.navigate_selecting_all(path, kind, select, cx);
        } else if let Some(path) = self.current_path().map(Path::to_path_buf) {
            self.navigate(path, NavKind::Refresh, cx);
            self.tree_relist();
        }
    }

    /// Ctrl+H: changes the setting for all tabs (`on_settings_changed` relists).
    fn toggle_hidden(&mut self, _: &ToggleHidden, _: &mut Window, cx: &mut Context<Self>) {
        let show = !self.display.show_hidden;
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.show_hidden = show, cx));
    }

    // ───────────────────────── Background events ─────────────────────────

    #[expect(clippy::too_many_lines, reason = "one short arm per background event")]
    fn handle_event(&mut self, event: AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::Places(places) => {
                // The first places of a window: Quick Access pins from File Explorer (#45).
                crate::quick_access::refresh(&self.services.shell, places.clone(), cx);
                self.places = places.into();
                self.folder_view_on_places(cx);
                cx.notify();
            }
            AppEvent::DiskSpace(spaces) => {
                // A drive's new space, where it changed.
                let news = |place: &Place| match place.kind {
                    crate::shell::PlaceKind::Drive { space, .. } => spaces
                        .iter()
                        .find(|(root, _)| *root == place.path)
                        .map(|(_, now)| *now)
                        .filter(|now| space != Some(*now)),
                    _ => None,
                };
                // The list is shared with what drew it last: copied only when a space changed.
                if self.places.iter().any(|p| news(p).is_some()) {
                    for place in Arc::make_mut(&mut self.places) {
                        if let Some(now) = news(place)
                            && let crate::shell::PlaceKind::Drive { space, .. } = &mut place.kind
                        {
                            *space = Some(now);
                        }
                    }
                    cx.notify();
                }
            }
            AppEvent::OpenFailed { path, error } => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                self.error = Some(
                    t!(
                        "error.open_failed",
                        name = name.to_string_lossy(),
                        error = error
                    )
                    .into_owned(),
                );
                cx.notify();
            }
            AppEvent::OpenFolder(path) => self.navigate(path, NavKind::New, cx),
            AppEvent::RevealPath(path) => match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => self.navigate_selecting(
                    parent.to_path_buf(),
                    NavKind::New,
                    Some(name.to_string_lossy().into()),
                    cx,
                ),
                // Drive root: open it directly.
                _ => self.navigate(path, NavKind::New, cx),
            },
            AppEvent::Io(event) => self.handle_io(event, cx),
            AppEvent::CloudScan { dir, version, scan } => {
                self.handle_cloud_scan(dir, version, scan, cx);
            }
            AppEvent::CloudFolderHint(dir) => self.cloud_folder_hint(&dir),
            AppEvent::CloudItems {
                dir,
                checked,
                pending,
            } => self.handle_cloud_items(&dir, &checked, &pending, cx),
            AppEvent::CloudRechecked {
                dir,
                generation,
                version,
                changed,
                counts,
            } => {
                let recheck = cloud::Rechecked {
                    generation,
                    version,
                    changed,
                    counts,
                };
                self.cloud_rechecked(&dir, recheck, cx);
            }
            AppEvent::ShellSelected { dir, names } => {
                self.select_in_folder(&dir, names, cx);
            }
            AppEvent::Search(results) => self.handle_search(results, cx),
            AppEvent::ClipboardSet {
                result,
                cut,
                count,
                parent,
                names,
            } => self.handle_clipboard_set(result, cut, count, parent, names, cx),
            AppEvent::OpFinished {
                verb,
                result,
                follow,
            } => self.handle_op_finished(verb, result, *follow, cx),
            AppEvent::ConflictAsk(ask) => self.handle_conflict_ask(ask, cx),
            AppEvent::Notice(Ok(msg)) => {
                self.notice.text = Some(msg);
                cx.notify();
            }
            AppEvent::Notice(Err(msg)) => {
                self.error = Some(msg);
                cx.notify();
            }
            AppEvent::ExtractProgress { job, progress } => {
                self.handle_extract_progress(job, progress, cx);
            }
            AppEvent::FolderSize { dir, name, bytes } => {
                self.handle_folder_size(&dir, name, bytes, cx);
            }
            AppEvent::CompressDone {
                job,
                result,
                name,
                dest,
            } => {
                self.handle_compress_done(job, result, name, dest, cx);
            }
            AppEvent::ExtractDone {
                job,
                result,
                folder,
            } => {
                self.handle_extract_done(job, result, folder, cx);
            }
            AppEvent::ArchiveJobDropped(job) => self.handle_archive_job_dropped(job, cx),
            AppEvent::Preview { generation, data } => self.handle_preview(generation, data, cx),
            AppEvent::PanePdfPage(page) => self.handle_pane_pdf_page(page, cx),
            AppEvent::PreviewText { generation, update } => {
                self.handle_preview_text(generation, update, cx);
            }
            AppEvent::PreviewCreated {
                generation,
                created,
            } => self.handle_preview_created(generation, created, cx),
            AppEvent::PreviewMedia {
                generation,
                details,
            } => self.handle_preview_media(generation, details, cx),
            AppEvent::ZoomImage { generation, image } => {
                self.handle_zoom_image(generation, image, cx);
            }
            AppEvent::PathFolders {
                request,
                dir,
                folders,
            } => self.handle_path_folders(request, &dir, folders, cx),
            AppEvent::ParentIo { column, event } => self.handle_parent_io(column, event, cx),
            AppEvent::LinkTargets { generation, found } => {
                self.handle_link_targets(generation, found, cx);
            }
            AppEvent::ShellMenu(event) => self.handle_shell_menu_event(event, cx),
            AppEvent::Tree { node, rel, event } => self.handle_tree_io(node, &rel, event, cx),
        }
    }

    fn handle_io(&mut self, event: IoEvent, cx: &mut Context<Self>) {
        let current = self.dir_service.current_gen();
        match event {
            IoEvent::Listing {
                generation,
                path,
                entries,
                sorted_by,
                complete,
                hidden_count,
                timing,
                cached,
            } if generation == current => {
                if let Some(pending) = self.pending.take_if(|p| p.generation == generation) {
                    let folder_view = pending.folder_view;
                    let kind = pending.kind;
                    let stepped = self.commit_navigation(pending, &path, sorted_by);
                    self.folder_view_on_commit(folder_view, cx);
                    cx.emit(ExplorerEvent::Navigated {
                        path: path.clone(),
                        stepped,
                        kind,
                    });
                }
                let Some(model) = self.model.as_mut().filter(|m| m.generation == generation) else {
                    return;
                };
                let outcome = model.set_snapshot(entries, sorted_by, complete);
                self.hidden_count = hidden_count;
                self.showing_cached = cached;
                if complete {
                    self.refresh_landed(generation, cx);
                    self.last_timing = Some(timing);
                    if self.metrics.first_listing.is_none() {
                        if self.metrics.first_frame.is_some()
                            && self.metrics.timed_listing != Some(generation)
                        {
                            self.metrics.clock = StartClock::Untimed;
                        }
                        self.metrics.listing_ready = true;
                    }
                    // Full content replaced: drop selections that no longer exist (nested tree
                    // rows included, so the whole list).
                    if let Some(view) = self.view() {
                        // A selection that came with the navigation may name entries in another
                        // case (#7): take their spelling before dropping what isn't there.
                        if self.scroll_to_cursor.is_some() {
                            self.selection.adopt_case(&view);
                        }
                        self.selection.retain_existing(&view);
                    }
                }
                if outcome == DeltaOutcome::NeedsRescan {
                    self.reload(cx);
                    return;
                }
                self.after_content_change(cx);
            }
            IoEvent::ListFailed {
                generation,
                path,
                error,
                kind,
            } if generation == current => {
                self.list_failed(path, error, kind, cx);
            }
            IoEvent::Delta { generation, delta } if generation == current => {
                self.folder_contents_changed(cx);
                self.apply_folder_delta(generation, delta, cx);
            }
            IoEvent::IsFile { generation, path } if generation == current => {
                self.arrived_at_file(path, cx);
            }
            IoEvent::NeedsRescan { generation } if generation == current => {
                self.folder_contents_changed(cx);
                self.reload(cx);
            }
            // Stale results are dropped.
            _ => {}
        }
    }

    /// Changes reported by the watcher of the folder shown.
    fn apply_folder_delta(
        &mut self,
        generation: Gen,
        mut delta: arke_core::Delta,
        cx: &mut Context<Self>,
    ) {
        self.keep_localized_names(&mut delta);
        let back = self.selection_coming_back(&delta);
        // A merge is running: this one follows it, in order.
        if let Some(merge) = self
            .delta_merge
            .as_mut()
            .filter(|m| m.generation == generation)
        {
            merge.backlog.push(delta);
            return;
        }
        // With folders expanded, rows above the screen may come and go: keep the view.
        let anchor = self.scroll_anchor(None);
        let Some(model) = self.model.as_mut().filter(|m| m.generation == generation) else {
            return;
        };
        if model.delta_too_big(&delta) {
            self.merge_in_background(generation, delta, cx);
            return;
        }
        let removed = delta.removed.clone();
        if model.apply_delta(delta) == DeltaOutcome::NeedsRescan {
            self.reload(cx);
            return;
        }
        self.note_vanished_selection(&removed);
        self.selection.remove_names(&removed);
        self.after_content_change(cx);
        self.reselect_returned(back);
        self.restore_scroll_anchor(anchor);
    }

    /// The selected item named in `delta`'s upserts after it was deleted a moment ago (Word saves
    /// that way, and a slow disk can split it across two batches).
    fn selection_coming_back(&mut self, delta: &arke_core::Delta) -> Option<Arc<str>> {
        let (name, at) = self.vanished_selection.as_ref()?;
        if at.elapsed() > Duration::from_secs(2) {
            self.vanished_selection = None;
            return None;
        }
        if !delta.upserts.iter().any(|e| e.name == *name) {
            return None;
        }
        self.vanished_selection.take().map(|(name, _)| name)
    }

    /// Remembers the sole selected item when `removed` takes it out of the list.
    fn note_vanished_selection(&mut self, removed: &[Arc<str>]) {
        if self.search.mode || self.selection.len() != 1 {
            return;
        }
        if let Some(name) = self.selection.names().next()
            && removed.contains(name)
        {
            self.vanished_selection = Some((Arc::clone(name), Instant::now()));
        }
    }

    /// Selects `back` again (see [`Self::selection_coming_back`]), unless the user picked
    /// something else meanwhile.
    fn reselect_returned(&mut self, back: Option<Arc<str>>) {
        let Some(name) = back else { return };
        if !self.selection.is_empty() {
            return;
        }
        let Some(view) = self.view() else { return };
        if let Some(ix) = view.iter().position(|e| e.name == name) {
            self.selection.select_only(&view, ix);
            self.cursor = Some(ix);
        }
    }

    /// A large folder got more changes than the UI thread applies in a frame: merge them into a
    /// copy of the list on the background executor (one pass, O(n + k log k)) and swap it in,
    /// instead of listing the whole folder again. Changes arriving meanwhile wait their turn.
    fn merge_in_background(
        &mut self,
        generation: Gen,
        delta: arke_core::Delta,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.model.as_ref().filter(|m| m.generation == generation) else {
            return;
        };
        let entries = Arc::clone(&model.entries);
        let (spec, version) = (model.sorted_by, model.version);
        let removed = delta.removed.clone();
        let task = cx.spawn(async move |this, cx| {
            let merged = cx
                .background_executor()
                .spawn(async move { arke_core::model::merged(&entries, &delta, spec) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_merge(generation, version, merged, &removed, cx);
            });
        });
        self.delta_merge = Some(DeltaMerge {
            generation,
            backlog: Vec::new(),
            _task: task,
        });
    }

    fn finish_merge(
        &mut self,
        generation: Gen,
        version: u64,
        merged: Vec<Entry>,
        removed: &[Arc<str>],
        cx: &mut Context<Self>,
    ) {
        let Some(merge) = self.delta_merge.take_if(|m| m.generation == generation) else {
            return;
        };
        let anchor = self.scroll_anchor(None);
        let Some(model) = self.model.as_mut().filter(|m| m.generation == generation) else {
            return;
        };
        // The list changed meanwhile (a re-sort finished): list it again, as before.
        if !model.replace_merged(version, merged) {
            self.reload(cx);
            return;
        }
        self.selection.remove_names(removed);
        self.after_content_change(cx);
        self.restore_scroll_anchor(anchor);
        for delta in merge.backlog {
            self.apply_folder_delta(generation, delta, cx);
        }
    }

    /// The folder asked for can't be listed: stay put and say why (or show the error page).
    fn list_failed(
        &mut self,
        path: PathBuf,
        error: String,
        kind: FailKind,
        cx: &mut Context<Self>,
    ) {
        self.refresh_failed();
        let failed_nav = self.pending.take();
        let restore = failed_nav
            .as_ref()
            .is_some_and(|p| p.kind != NavKind::Refresh);
        if let Some(pending) = failed_nav {
            // Staying put: the folder still on screen gets its own view back
            self.folder_view_on_fail(pending.folder_view, cx);
        }
        self.show_loading = false;
        self.loading_task = None;
        if self.model.is_none() {
            // Nothing to go back to: the list shows an error page and the path bar keeps
            // this location.
            self.failed = Some(FailedNav {
                path: path.clone(),
                reason: error,
            });
        } else if kind == FailKind::Offline {
            // The reason names the server already; with the path in front as well, the toast
            // runs past its four lines and gets cut off.
            self.error = Some(error);
        } else {
            self.error =
                Some(t!("error.open_failed", name = short_path(&path), error = error).into_owned());
        }
        self.error_action = match kind {
            FailKind::Offline => Some(ErrorAction::Retry(path.clone())),
            FailKind::NeedsLogin => Some(ErrorAction::Login(path.clone())),
            FailKind::Other => None,
        };
        let offline = kind == FailKind::Offline;
        if offline && let Some(failed) = self.failed.as_mut() {
            failed.reason.push_str(&t!("error.auto_retry"));
        } else if offline && let Some(error) = self.error.as_mut() {
            error.push_str(&t!("error.auto_retry"));
        }
        // Navigation failed: relist the previous folder to restore watching (the old
        // watcher stopped when
        // the generation changed).
        if restore && let Some(back) = self.current_path().map(Path::to_path_buf) {
            self.navigate(back, NavKind::Refresh, cx);
        }
        // Server unreachable: reopen automatically when it comes back (e.g. VPN connects).
        if offline {
            self.schedule_auto_retry(path, cx);
        }
        cx.notify();
    }

    /// The location opened was a file (a full path typed or pasted in the path bar, a command line
    /// argument...): open it with its default app and show its folder with it selected, like
    /// Explorer.
    fn arrived_at_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let pending = self.pending.take();
        let kind = pending.as_ref().map_or(NavKind::New, |p| p.kind);
        if let Some(pending) = pending {
            self.folder_view_on_fail(pending.folder_view, cx);
        }
        self.show_loading = false;
        self.loading_task = None;
        // A refresh of a folder that has since become a file only shows the folder around it.
        let kind = if kind == NavKind::Refresh {
            NavKind::New
        } else {
            self.open_file(path.clone(), cx);
            kind
        };
        match (arke_core::path::parent(&path), path.file_name()) {
            (Some(parent), Some(name)) => {
                let name: Arc<str> = name.to_string_lossy().into();
                self.navigate_selecting(parent, kind, Some(name), cx);
            }
            // No folder to show (can't happen for a file); restore watching the current one.
            _ => {
                if let Some(back) = self.current_path().map(Path::to_path_buf) {
                    self.navigate(back, NavKind::Refresh, cx);
                }
            }
        }
        cx.notify();
    }

    fn after_content_change(&mut self, cx: &mut Context<Self>) {
        self.tree_prune();
        self.ensure_sorted(cx);
        self.ensure_filtered(cx);
        self.try_reselect_after_delete();
        self.resolve_cursor();
        cx.notify();
    }

    /// Returns whether the history recorded a step (a new folder, not back, forward or refresh).
    fn commit_navigation(&mut self, pending: PendingNav, path: &Path, sorted_by: SortSpec) -> bool {
        self.failed = None;
        let previous = self.model.as_ref().map(|m| m.path.clone());
        // Where the pane was: the page over it, else the folder.
        let from = self.here();
        let to = Location::Folder(path.to_path_buf());
        let stepped = pending.kind == NavKind::New
            && !pending.fresh
            && from.as_ref().is_some_and(|from| *from != to);
        if pending.fresh {
            self.history = History::default();
        } else {
            self.history.commit(pending.kind, from, &to);
            // A folder opened takes the place of the page over the pane. (The first folder
            // listed under a page that opened first, and a refresh, leave it.)
            if pending.kind != NavKind::Refresh && previous.is_some() {
                self.page = None;
            }
        }
        if pending.kind != NavKind::Refresh {
            // Going up selects the folder we came from; "Open file location" selects the given
            // item.
            let mut keep = pending.select;
            if keep.is_empty()
                && let Some(came_from) = previous
                    .as_deref()
                    .and_then(|prev| child_toward(path, prev))
            {
                keep.push(came_from);
            }
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            // The folder we came from goes to the middle, as in Explorer.
            self.scroll_to_cursor = (!keep.is_empty()).then_some(ScrollStrategy::Center);
            self.selection = Selection::default();
            if !keep.is_empty() {
                let first = Arc::clone(&keep[0]);
                self.selection.select_names(keep);
                self.selection.set_cursor_name(Some(first));
            }
            self.cursor = None;
            self.tree_clear();
        } else if !pending.select.is_empty() {
            // A "Show in folder" came while the refresh was listing: it asked to select these
            // once they're shown, so they are, over the selection a refresh keeps.
            let keep = pending.select;
            let first = Arc::clone(&keep[0]);
            self.scroll_to_cursor = Some(ScrollStrategy::Center);
            self.selection = Selection::default();
            self.selection.select_names(keep);
            self.selection.set_cursor_name(Some(first));
            self.cursor = None;
        }
        // Otherwise a refresh keeps the selection.
        self.model = Some(DirModel::new(
            path.to_path_buf(),
            pending.generation,
            sorted_by,
        ));
        self.filter.result = None;
        self.show_loading = false;
        self.loading_task = None;
        stepped
    }

    /// Restores the cursor by name after the contents or filter change.
    fn resolve_cursor(&mut self) {
        let Some(view) = self.view() else {
            self.cursor = None;
            return;
        };
        self.cursor = self.selection.cursor_index(&view, self.cursor);
        // Still placing a selection that came with a navigation: its names may come from a path in
        // another case than the folder's entries (#7).
        if self.cursor.is_none()
            && self.scroll_to_cursor.is_some()
            && self.selection.adopt_case(&view)
        {
            self.cursor = self.selection.cursor_index(&view, None);
        }
        if let Some(strategy) = self.scroll_to_cursor
            && let Some(ix) = self.cursor
        {
            self.scroll_to_index(ix, strategy);
            self.scroll_to_cursor = None;
        }
    }

    // ───────────────────────── Sorting ─────────────────────────

    /// The user picked a sort (column header): show it and remember it for this folder.
    pub(crate) fn set_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        self.apply_sort(sort, cx);
        self.remember_folder_view(cx);
    }

    /// The order the list is kept in: the chosen sort, plus the date sections while the list is
    /// grouped by a date with folders kept apart, so folders go into their date's section (#286).
    pub(crate) fn list_sort(&self) -> SortSpec {
        let grouped = self.display.group_rows && self.view_mode != ViewMode::Columns;
        let spec = SortSpec {
            sections: grouped.then(|| groups::day_buckets(self.services.shell.as_ref())),
            ..self.sort
        };
        if spec.date_sections().is_some() {
            spec
        } else {
            self.sort
        }
    }

    /// Shows the list in `sort` without recording it anywhere (defaults, remembered views).
    fn apply_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        self.sort = sort;
        self.tree_resort();
        self.parent_resort();
        self.ensure_sorted(cx);
        cx.notify();
    }

    /// Resorts on the background executor if the list order doesn't match the chosen sort
    /// (100k items take tens of ms, too slow for the UI thread).
    ///
    /// Sorting by size uses the background-computed folder sizes (`explorer/sizes.rs`). Resort when
    /// sizes change or when the list changes, since listings from the service carry no folder
    /// sizes.
    pub(super) fn ensure_sorted(&mut self, cx: &mut Context<Self>) {
        let Some(model) = &self.model else { return };
        let want = self
            .sort
            .uses(SortColumn::Size)
            .then(|| self.folder_sizes.revision())
            .flatten();
        let have = self
            .resort
            .sizes
            .filter(|o| (o.0, o.1) == (model.generation, model.version))
            .map(|o| o.2);
        let want_type = self
            .sort
            .uses(SortColumn::Type)
            .then(arke_core::format::type_names_version);
        let list_sort = self.list_sort();
        let key = (model.generation, model.version, list_sort, want, want_type);
        // Column and direction already match; only folder sizes (or type names) are out of date.
        let only_sizes = model.sorted_by == list_sort;
        if (only_sizes && have == want && self.resort.type_names == want_type)
            || self.resort.inflight == Some(key)
        {
            return;
        }
        // The order was sorted by folder sizes, but for an older listing.
        let listing_changed = self
            .resort
            .sizes
            .is_some_and(|o| (o.0, o.1) != (model.generation, model.version));
        if only_sizes
            && self.sort.uses(SortColumn::Size)
            && !listing_changed
            && self.folder_sizes.computing()
        {
            // Folder sizes are still coming in: the rows keep their places (sizes fill in where
            // they are) and the list reorders once, when the last one is known. Reordering as
            // each arrived made the rows jump around under the pointer. Not when the listing
            // changed meanwhile (a fresh listing knows no folder sizes, so its folders come in
            // name order): that sorts once now with the sizes known so far.
            return;
        }
        let spec = list_sort;
        let sizes = want.map(|_| self.folder_sizes.snapshot());
        let (generation, version) = (model.generation, model.version);
        if only_sizes && model.entries.len() <= INLINE_SORT_MAX {
            // Small lists sort inline (under 1 ms) so a refresh doesn't briefly show name order.
            let sorted = sort_entries(&model.entries, spec, sizes.as_deref());
            self.apply_sorted(sorted, spec, want, want_type, cx);
            return;
        }
        self.resort.inflight = Some(key);
        let entries = Arc::clone(&model.entries);
        self.resort.task = Some(cx.spawn(async move |this, cx| {
            let sorted = cx
                .background_executor()
                .spawn(async move { sort_entries(&entries, spec, sizes.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.resort.inflight = None;
                if let Some(model) = this.model.as_ref()
                    && model.generation == generation
                    && model.version == version
                    && this.list_sort() == spec
                {
                    this.apply_sorted(sorted, spec, want, want_type, cx);
                    // The user changed the sort: keep the selected item on screen. Don't scroll
                    // when only folder sizes arrived.
                    if !only_sizes && let Some(ix) = this.cursor {
                        this.scroll_to_index(ix, ScrollStrategy::Nearest);
                    }
                }
                // Resort if anything changed or the sort was switched again meanwhile.
                this.ensure_sorted(cx);
            });
        }));
    }

    /// Swaps in the sorted list. `sizes_rev` is the folder size version used (`None` if unused).
    fn apply_sorted(
        &mut self,
        sorted: Vec<Entry>,
        spec: SortSpec,
        sizes_rev: Option<u64>,
        type_rev: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.model.as_mut() else {
            return;
        };
        model.replace_sorted(Arc::new(sorted), spec);
        self.resort.type_names = type_rev;
        self.resort.sizes = sizes_rev.map(|rev| (model.generation, model.version, rev));
        self.ensure_filtered(cx);
        self.resolve_cursor();
        cx.notify();
    }

    // ───────────────────────── Filter and search ─────────────────────────

    /// The displayed list: filter results when there's a query, otherwise the whole folder.
    pub(crate) fn view(&self) -> Option<Arc<Vec<Entry>>> {
        let model = self.model.as_ref()?;
        if self.is_filtering()
            && let Some(f) = self
                .filter
                .result
                .as_ref()
                .filter(|f| f.key.0 == model.generation)
        {
            // Keep the previous result while the filter recomputes so the full list doesn't flash
            // back.
            return Some(Arc::clone(&f.entries));
        }
        if let Some(tree) = self.tree_view() {
            return Some(tree);
        }
        Some(Arc::clone(&model.entries))
    }

    /// No name and no filters to search for (blank, or `content:""` still being typed).
    pub(crate) fn nothing_to_search(&self) -> bool {
        // The clock only shifts date ranges, which doesn't change whether there are any.
        Query::parse(&self.query, Clock::default()).is_empty()
    }

    fn is_filtering(&self) -> bool {
        !self.search.mode && !self.query.trim().is_empty()
    }

    fn ensure_filtered(&mut self, cx: &mut Context<Self>) {
        if !self.is_filtering() {
            self.filter.clear();
            return;
        }
        let Some(model) = &self.model else { return };
        let key: FilterKey = (
            model.generation,
            model.version,
            model.sorted_by,
            self.query.clone(),
        );
        if self.filter.result.as_ref().is_some_and(|f| f.key == key)
            || self.filter.inflight.as_ref() == Some(&key)
        {
            return;
        }
        let entries = Arc::clone(&model.entries);
        let query = Query::parse(&self.query, crate::platform::sys::clock());
        if query.content_needle().is_some() {
            self.start_content_filter(key, entries, query, cx);
            return;
        }
        self.filter.content = None;
        if entries.len() <= INLINE_FILTER_MAX {
            let result = filter_by_query(&entries, &query).unwrap_or_default();
            self.filter.result = Some(Filtered {
                key,
                entries: Arc::new(result),
            });
            self.filter.inflight = None;
            self.filter.task = None;
            self.drop_filtered_out();
            return;
        }
        self.filter.inflight = Some(key.clone());
        self.filter.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { filter_by_query(&entries, &query).unwrap_or_default() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.filter.inflight = None;
                let current = this
                    .model
                    .as_ref()
                    .map(|m| (m.generation, m.version, m.sorted_by, this.query.clone()));
                if this.is_filtering() && current.as_ref() == Some(&key) {
                    this.filter.result = Some(Filtered {
                        key,
                        entries: Arc::new(result),
                    });
                    this.drop_filtered_out();
                    this.resolve_cursor();
                    cx.notify();
                }
                // Recompute if anything changed or the query was edited meanwhile.
                this.ensure_filtered(cx);
            });
        }));
    }

    /// A new filter result is on screen: items it hides leave the selection (and the cursor), so
    /// the selection bar, the preview and every action (delete, cut, drag, ...) only ever see
    /// visible items. They don't come back when the filter is cleared.
    fn drop_filtered_out(&mut self) {
        if !self.is_filtering() {
            return;
        }
        if let Some(view) = self.view() {
            self.selection.retain_visible(&view);
            self.press.narrow_to = None;
        }
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => {
                self.take_typed_conditions(cx);
                let query = self.box_query(cx);
                if query != self.query {
                    self.query = query;
                    self.panel.strip_open = false;
                    self.panel.menu = None;
                    self.on_query_changed(cx);
                }
            }
            InputEvent::Confirm => {
                // On "Similar results": opens or closes them.
                if self.search.mode && self.similar_focused() {
                    self.toggle_similar(cx);
                    return;
                }
                // Enter opens the item under the cursor, or the first one if there's no cursor.
                let ix = if self.search.mode {
                    self.search.cursor
                } else {
                    self.cursor
                }
                .unwrap_or(0);
                if ix < self.list_len() {
                    // A folder opens in the list: the cursor goes there, as with a click, so the
                    // search box doesn't stay focused and pop its options open (#76). So may a
                    // shortcut, which opens its folder here too.
                    let shortcut =
                        |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
                    if self
                        .path_at(ix)
                        .is_some_and(|(path, is_dir)| is_dir || shortcut(&path))
                    {
                        window.focus(&self.list_focus, cx);
                    }
                    self.open_index(ix, cx);
                }
            }
            InputEvent::Cancel => {
                self.reset_filter(cx);
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
        }
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        if self.search.mode {
            self.update_search(cx);
        } else {
            self.ensure_filtered(cx);
            self.resolve_cursor();
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Clears the filter text and leaves search mode.
    fn reset_filter(&mut self, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            self.filter_input
                .update(cx, |input, cx| input.set_text("", cx));
        }
        self.query.clear();
        self.filter_terms.clear();
        self.set_search_mode(false, cx);
        self.ensure_filtered(cx);
    }

    /// Input placeholders. They're set at creation, so reset them when the language or search mode
    /// changes.
    fn refresh_placeholders(&mut self, locale: &str, cx: &mut Context<Self>) {
        let filter = self.filter_placeholder(locale, false);
        // The next frame fits it to the box's width again.
        self.reset_placeholder_fit();
        let path = t!("path.placeholder", locale = locale).to_string();
        self.filter_input
            .update(cx, |input, cx| input.set_placeholder(filter, cx));
        self.path_bar
            .input
            .update(cx, |input, cx| input.set_placeholder(path, cx));
    }

    pub(crate) fn focus_filter(
        &mut self,
        _: &FocusFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Already in the box while searching subfolders or this PC (Ctrl+K, Ctrl+Shift+F): Ctrl+F
        // goes back to this folder, the typed text kept (#388).
        let in_box = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if in_box && self.scope() != scope::Scope::Here {
            self.set_scope(scope::Scope::Here, cx);
        } else if !in_box && self.scope() == scope::Scope::Here {
            // Opening the box: where the setting says to search (#513). A search already
            // running stays where it is.
            let wanted = SettingsStore::global(cx).read(cx).settings.search_default;
            self.set_scope(wanted, cx);
        }
        self.focus_filter_input(window, cx);
    }

    pub(crate) fn focus_search(
        &mut self,
        _: &FocusSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope(scope::Scope::Subfolders, cx);
        self.focus_filter_input(window, cx);
    }

    pub(crate) fn focus_computer_search(
        &mut self,
        _: &FocusComputerSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope(scope::Scope::Computer, cx);
        self.focus_filter_input(window, cx);
    }

    fn toggle_search_mode(
        &mut self,
        _: &ToggleSearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = if self.search.mode {
            scope::Scope::Here
        } else {
            scope::Scope::Subfolders
        };
        self.set_scope(next, cx);
        self.focus_filter_input(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn focus_list_for_test(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.list_focus, cx);
    }

    #[cfg(test)]
    pub(crate) fn filter_focused_for_test(&self, window: &Window, cx: &App) -> bool {
        self.filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }

    fn focus_filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.dismissed = false;
        self.filter_input.update(cx, TextInput::select_all_text);
        let focus = self.filter_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Down in the filter box: focus the list and select the first item (or keep the cursor).
    fn filter_to_list(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus, cx);
        if self.search.mode && self.similar_focused() {
            cx.notify();
            return;
        }
        let ix = if self.search.mode {
            self.search.cursor
        } else {
            self.cursor
        }
        .unwrap_or(0);
        self.select_index(ix, cx);
    }

    // ───────────────────────── Selection and opening ─────────────────────────

    fn entry_count(&self) -> usize {
        self.model.as_ref().map_or(0, |m| m.entries.len())
    }

    /// Length of the displayed list (filter or search results).
    fn list_len(&self) -> usize {
        if self.search.mode {
            self.search.results.as_ref().map_or(0, |r| r.hits.len())
        } else {
            self.view().map_or(0, |v| v.len())
        }
    }

    const fn current_cursor(&self) -> Option<usize> {
        if self.search.mode {
            self.search.cursor
        } else {
            self.cursor
        }
    }

    pub(crate) fn select_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        // While renaming, arrow keys belong to the input.
        if self.renaming.is_some() {
            return;
        }
        let len = self.list_len();
        if len == 0 {
            return;
        }
        let ix = ix.min(len - 1);
        if self.search.mode {
            self.search_select_only(ix);
            let row = self.search_row_of(ix);
            self.search
                .scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        } else if let Some(view) = self.view() {
            // Arrow keys never land in a collapsed section; type to select and the like open it.
            self.reveal_item(ix);
            self.selection.select_only(&view, ix);
            self.cursor = Some(ix);
            self.scroll_to_cursor = None;
            self.scroll_to_index(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Shift+arrow: select from the anchor to `ix`.
    fn extend_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            return;
        }
        if self.search.mode {
            self.search_extend(ix, cx);
            return;
        }
        let Some(view) = self.view() else { return };
        if view.is_empty() {
            return;
        }
        let ix = ix.min(view.len() - 1);
        self.selection.extend_to(&view, ix, false);
        self.drop_hidden_selection();
        self.cursor = Some(ix);
        self.scroll_to_index(ix, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn grid_active(&self) -> bool {
        self.view_mode == ViewMode::Icons && !self.search.mode
    }

    /// Scrolls to item `ix` (converted to a row in grid view).
    pub(super) fn scroll_to_index(&self, ix: usize, strategy: ScrollStrategy) {
        let row = if self.grid_active() {
            // Grouped grid scrolls by slot.
            self.grid_groups()
                .map_or_else(|| ix / self.measured.grid_cols.max(1), |g| g.slot_of(ix))
        } else {
            // Headers take rows when grouped.
            self.display_row(ix)
        };
        self.scroll.scroll_to_item(row, strategy);
    }

    /// The user picked a view mode: show it and remember it for this folder.
    pub(crate) fn pick_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        self.view_cue.fire();
        self.set_view_mode(mode, cx);
        self.remember_folder_view(cx);
    }

    /// Shows `mode` without recording it anywhere (defaults, remembered views).
    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        self.view_mode = mode;
        // Grouped by a date, folders go into the date sections only outside column view.
        self.ensure_sorted(cx);
        self.icons.recenter |= mode == ViewMode::Icons;
        if mode != ViewMode::Details {
            self.tree_clear();
        }
        if mode != ViewMode::Columns {
            // Stops the parent column's watch, also in a tab not drawn right now.
            self.column_view.close_parent();
        }
        if let Some(ix) = self.cursor {
            self.scroll_to_index(ix, ScrollStrategy::Center);
        } else {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn view_details(&mut self, _: &ViewDetails, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Details, cx);
    }

    fn move_left(&mut self, _: &MoveLeft, w: &mut Window, cx: &mut Context<Self>) {
        // Quick Look seeks a video back and turns a PDF's pages first; otherwise the Details tree
        // collapses.
        if self.video_seek_by(-preview::SEEK_STEP, cx)
            || self.turn_pdf_page(preview::PageTurn::Prev, cx)
            || self.tree_left(cx)
        {
            return;
        }
        if self.grid_active() {
            self.select_index(self.target(Step::Left, w), cx);
        } else if self.columns_active() {
            // Column view: Left goes up.
            self.go_up(&GoUp, w, cx);
        }
    }

    fn move_right(&mut self, _: &MoveRight, w: &mut Window, cx: &mut Context<Self>) {
        if self.video_seek_by(preview::SEEK_STEP, cx)
            || self.turn_pdf_page(preview::PageTurn::Next, cx)
            || self.tree_right(cx)
        {
            return;
        }
        if self.grid_active() {
            self.select_index(self.target(Step::Right, w), cx);
        } else if self.columns_active()
            && let Some(ix) = self.current_cursor()
            && self.path_at(ix).is_some_and(|(_, is_dir)| is_dir)
        {
            // Column view: Right enters the folder.
            self.open_index(ix, cx);
        }
    }

    fn view_columns(&mut self, _: &ViewColumns, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Columns, cx);
    }

    /// Height taken outside the list: top bar, context bar, column header, bottom margin and list
    /// padding.
    fn list_chrome() -> Pixels {
        theme::h_bar() + theme::h_ctx() + theme::h_header() + theme::paper_gap() + theme::s_8()
    }

    fn on_path_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.confirm_path(window, cx),
            InputEvent::Cancel => self.stop_edit_path(window, cx),
            InputEvent::Changed => self.refresh_suggestions(cx),
        }
    }

    fn on_settings_changed(&mut self, settings: Entity<SettingsStore>, cx: &mut Context<Self>) {
        let settings = settings.read(cx).settings.clone();
        // Saved SFTP locations may sign in with a key file (settings load after startup).
        for place in &settings.remote_places {
            if let Some(url) = arke_core::remote::RemoteUrl::from_path(&place.url) {
                self.services
                    .remotes
                    .set_key_file(&url, place.key_file.clone());
            }
        }
        self.display.density = settings.density;
        if settings.preview_pane && !self.display.preview_pane {
            self.preview_cue.fire();
        }
        self.display.preview_pane = settings.preview_pane;
        self.display.show_extensions = settings.show_extensions;
        self.display.show_checkboxes = settings.show_checkboxes;
        self.display.status_chip = settings.status_chip;
        if self.display.group_rows != settings.group_rows {
            self.display.group_rows = settings.group_rows;
            self.ensure_sorted(cx);
        }
        self.display.show_thumbnails = settings.show_thumbnails;
        self.display.network_thumbnails = settings.network_thumbnails;
        self.display.place_names = settings.place_names.clone();
        self.tree_setting(settings.details_tree);
        if settings.language != self.display.language {
            self.display.language = settings.language;
            // Use the language from settings rather than the global locale; main's observer may not
            // have run yet.
            self.refresh_placeholders(&settings.language.locale(), cx);
        }
        // New default sort/view: with per-folder memory on, folders without a remembered view
        // show the defaults and remembered ones keep theirs. With it off, tabs still on the old
        // defaults follow and tabs changed by hand keep theirs.
        // Folder placement always follows the setting.
        let policy = self.folder_view_settings(settings.remember_folder_views);
        let defaults = (settings.default_sort(), settings.default_view);
        if let Some((old_sort, old_view)) = self.folder_view.new_defaults(defaults) {
            use folder_view::DefaultsPolicy;
            let follow_sort = match policy {
                DefaultsPolicy::Follow => true,
                DefaultsPolicy::FollowUnchanged => self.sort.same_order(&old_sort),
                DefaultsPolicy::Keep | DefaultsPolicy::KeepSort => false,
            };
            let follow_view = match policy {
                DefaultsPolicy::Follow | DefaultsPolicy::KeepSort => true,
                DefaultsPolicy::FollowUnchanged => self.view_mode == old_view,
                DefaultsPolicy::Keep => false,
            };
            let mut sort = if follow_sort { defaults.0 } else { self.sort };
            sort.mixed = defaults.0.mixed;
            sort.always_first = defaults.0.always_first;
            if sort != self.sort {
                self.apply_sort(sort, cx);
            }
            if follow_view && defaults.1 != self.view_mode {
                self.set_view_mode(defaults.1, cx);
            }
        }
        let show_hidden = settings.show_hidden;
        // Hidden rules (dotfiles, protected system files) live in core; set them and check whether
        // they changed.
        arke_core::entry::set_hidden_rules(settings.hide_dotfiles, settings.show_protected);
        let rules = arke_core::entry::hidden_rules_version();
        // Showing hidden items applies to all tabs (global, like Explorer).
        if show_hidden != self.display.show_hidden || rules != self.display.hidden_rules {
            self.display.hidden_rules = rules;
            self.display.show_hidden = show_hidden;
            self.reload(cx);
            self.parent_relist();
            if self.search.mode {
                self.update_search(cx);
            }
        }
        cx.notify();
    }

    /// Split panes are half width, so outside compact density their rows are tighter than the
    /// density's.
    pub(crate) fn row_height(&self) -> Pixels {
        match self.display.density {
            Density::Compact => theme::h_row_compact(),
            _ if self.pane.split => theme::h_row_tight(),
            Density::Standard => theme::h_row(),
            Density::Comfortable => theme::h_row_comfortable(),
        }
    }

    fn page_rows(&self, window: &Window) -> usize {
        let height: Pixels = window.viewport_size().height - Self::list_chrome();
        ((height / self.row_height()).floor() as usize).max(1)
    }

    /// Where `step` goes, skipping the items of collapsed sections.
    fn target(&self, step: Step, window: &Window) -> usize {
        let to = self.target_unchecked(step, window);
        if !self.sections.any_collapsed() || self.search.mode {
            return to;
        }
        let forward = matches!(
            step,
            Step::Next | Step::Right | Step::PageDown | Step::First
        );
        self.skip_collapsed(to, forward)
            .or_else(|| self.skip_collapsed(to, !forward))
            .unwrap_or_else(|| self.current_cursor().unwrap_or(0))
    }

    fn target_unchecked(&self, step: Step, window: &Window) -> usize {
        let cur = self.current_cursor();
        // Grid view: up/down moves a whole row; page moves a screen of rows.
        let (stride, page) = if self.grid_active() {
            let cols = self.measured.grid_cols.max(1);
            let rows =
                ((window.viewport_size().height - Self::list_chrome()) / self.tile().h).floor();
            (cols, (rows as usize).max(1) * cols)
        } else {
            (1, self.page_rows(window))
        };
        // Grouped grid: up/down goes to the same column of the adjacent row (a section's last row
        // may be short).
        if self.grid_active()
            && let (Some(groups), Some(i)) = (self.grid_groups(), cur)
        {
            let rows = isize::try_from((page / stride).max(1)).unwrap_or(1);
            match step {
                Step::Prev => return groups.step(i, -1),
                Step::Next => return groups.step(i, 1),
                Step::PageUp => return groups.step(i, -rows),
                Step::PageDown => return groups.step(i, rows),
                _ => {}
            }
        }
        match step {
            Step::Prev => cur.map_or(0, |i| i.saturating_sub(stride)),
            Step::Next => cur.map_or(0, |i| (i + stride).min(self.list_len().saturating_sub(1))),
            Step::Left => cur.map_or(0, |i| i.saturating_sub(1)),
            Step::Right => cur.map_or(0, |i| i + 1),
            Step::PageUp => cur.map_or(0, |i| i.saturating_sub(page)),
            Step::PageDown => cur.map_or(0, |i| i + page),
            Step::First => 0,
            Step::Last => self.list_len().saturating_sub(1),
        }
    }

    fn select_prev(&mut self, _: &SelectPrev, w: &mut Window, cx: &mut Context<Self>) {
        if self.search_move(Step::Prev, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Prev, w), cx);
    }
    fn select_next(&mut self, _: &SelectNext, w: &mut Window, cx: &mut Context<Self>) {
        if self.search_move(Step::Next, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Next, w), cx);
    }
    fn select_page_up(&mut self, _: &SelectPageUp, w: &mut Window, cx: &mut Context<Self>) {
        if self.turn_pdf_page(preview::PageTurn::Prev, cx) || self.search_move(Step::PageUp, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::PageUp, w), cx);
    }
    fn select_page_down(&mut self, _: &SelectPageDown, w: &mut Window, cx: &mut Context<Self>) {
        if self.turn_pdf_page(preview::PageTurn::Next, cx)
            || self.search_move(Step::PageDown, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::PageDown, w), cx);
    }
    fn select_first(&mut self, _: &SelectFirst, w: &mut Window, cx: &mut Context<Self>) {
        if self.turn_pdf_page(preview::PageTurn::First, cx) || self.search_move(Step::First, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::First, w), cx);
    }
    fn select_last(&mut self, _: &SelectLast, w: &mut Window, cx: &mut Context<Self>) {
        if self.turn_pdf_page(preview::PageTurn::Last, cx) || self.search_move(Step::Last, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Last, w), cx);
    }
    fn extend_prev(&mut self, _: &ExtendPrev, w: &mut Window, cx: &mut Context<Self>) {
        // Search results with "Similar results" move by list rows, extending from hit to hit.
        if self.search_extend_move(Step::Prev, w, cx) {
            return;
        }
        self.extend_index(self.target(Step::Prev, w), cx);
    }
    fn extend_next(&mut self, _: &ExtendNext, w: &mut Window, cx: &mut Context<Self>) {
        if self.search_extend_move(Step::Next, w, cx) {
            return;
        }
        self.extend_index(self.target(Step::Next, w), cx);
    }
    fn extend_page_up(&mut self, _: &ExtendPageUp, w: &mut Window, cx: &mut Context<Self>) {
        self.extend_index(self.target(Step::PageUp, w), cx);
    }
    fn extend_page_down(&mut self, _: &ExtendPageDown, w: &mut Window, cx: &mut Context<Self>) {
        self.extend_index(self.target(Step::PageDown, w), cx);
    }
    fn extend_first(&mut self, _: &ExtendFirst, w: &mut Window, cx: &mut Context<Self>) {
        self.extend_index(self.target(Step::First, w), cx);
    }
    fn extend_last(&mut self, _: &ExtendLast, w: &mut Window, cx: &mut Context<Self>) {
        self.extend_index(self.target(Step::Last, w), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.search.mode {
            self.search_select_all();
            cx.notify();
            return;
        }
        if let Some(view) = self.view() {
            self.selection.select_all(&view);
            self.drop_hidden_selection();
            cx.notify();
        }
    }

    fn toggle_cursor(&mut self, _: &ToggleCursor, _: &mut Window, cx: &mut Context<Self>) {
        if self.search.mode {
            self.search_toggle_cursor();
            cx.notify();
        } else if let (Some(ix), Some(view)) = (self.cursor, self.view()) {
            self.selection.toggle(&view, ix);
            cx.notify();
        }
    }

    /// Esc: clears the filter first, then the selection.
    fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.close_view_options(cx) || self.close_sort_options(cx) {
            return;
        }
        // A video in fullscreen leaves fullscreen first, as players do; Esc again closes Quick Look.
        if self.video_leave_fullscreen(cx) {
            return;
        }
        if self.quick_look.open {
            self.toggle_quick_look(cx);
            return;
        }
        if !self.query.is_empty() || self.search.mode {
            self.reset_filter(cx);
            self.resolve_cursor();
        } else {
            self.selection.clear();
        }
        cx.notify();
    }

    fn open_selected(&mut self, _: &OpenSelected, _: &mut Window, cx: &mut Context<Self>) {
        // "Similar results" isn't an item: Enter opens or closes them.
        if self.search.mode && self.similar_focused() {
            self.toggle_similar(cx);
            return;
        }
        if let Some(ix) = self.current_cursor() {
            self.open_index(ix, cx);
        }
    }

    /// Ctrl+Enter: opens the folder under the cursor in a new tab.
    fn open_in_new_tab(&mut self, _: &OpenInNewTab, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.current_cursor()
            && let Some((path, true)) = self.path_at(ix)
        {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path,
                activate: true,
            });
        }
    }

    /// Alt+Enter: the Properties window for the selection (the folder itself when nothing is
    /// selected).
    fn show_properties(&mut self, _: &ShowProperties, _: &mut Window, cx: &mut Context<Self>) {
        let mut targets = self.menu_targets();
        if targets.is_empty()
            && let Some(path) = self.current_path()
        {
            targets.push((path.to_path_buf(), true));
        }
        self.open_properties(targets, cx);
    }

    /// Shift+Enter (search results): goes to the item's folder and selects it.
    fn open_location(&mut self, _: &OpenLocation, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.search.cursor {
            self.open_hit_location(ix, cx);
        }
    }

    fn search_hit(&self, ix: Option<usize>) -> Option<Arc<SearchHit>> {
        let results = self.search.results.as_ref()?;
        results.hits.get(ix?).cloned()
    }

    /// Full path of list item `ix` and whether it's a folder.
    fn path_at(&self, ix: usize) -> Option<(PathBuf, bool)> {
        if self.search.mode {
            let results = self.search.results.as_ref()?;
            let hit = results.hits.get(ix)?;
            Some((results.root.join(&*hit.rel), hit.entry.is_dir_like()))
        } else {
            let model = self.model.as_ref()?;
            let view = self.view()?;
            let entry = view.get(ix)?;
            Some((model.path.join(&*entry.name), entry.is_dir_like()))
        }
    }

    fn open_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self.path_at(ix) else {
            return;
        };
        if is_dir {
            self.navigate(path, NavKind::New, cx);
        } else {
            self.open_file(path, cx);
        }
    }

    /// Opens with the default app, in this view's sort order (Photos steps through the folder in
    /// it). ShellExecuteExW loads third-party shell extensions, so it runs on a dedicated STA
    /// thread. Shortcuts (`.lnk`) to folders open in Arke instead of Explorer.
    fn open_file(&self, path: PathBuf, cx: &mut App) {
        // Opened files rank first among same-name results in "This PC" search.
        crate::search_history::SearchHistory::record(&path, false, cx);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let shortcut = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        let sort = self.sort;
        spawn_thread("shell-open", move || {
            if shortcut && let Some((target, true)) = shell.shortcut_target(&path) {
                let _ = tx.send(AppEvent::OpenFolder(target));
                return;
            }
            if let Err(error) = shell.open(&path, Some(sort)) {
                let _ = tx.send(AppEvent::OpenFailed { path, error });
            }
        });
    }

    fn on_row_mouse_down(
        &mut self,
        ix: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list_was_focused = self.list_focus.is_focused(window);
        let on_name = self.press.name.take() == Some(ix);
        let on_location = self.take_location_press(ix);
        window.focus(&self.list_focus, cx);
        self.press.row = true;
        // A press decides the selection; a pending point-to-select must not undo it.
        self.press.hover_pick = None;
        let m = event.modifiers;
        self.press.rename_wait = None;
        self.press.rename = None;
        let alt_props_opened = std::mem::take(&mut self.press.alt_props_opened);
        // Explorer's slow second click: the item was already the only selection, the list
        // already had focus (the click isn't the one bringing Arke or the list back), and the
        // press is on the name.
        if on_name
            && list_was_focused
            && event.click_count == 1
            && !event.first_mouse
            && !(m.control || m.shift || m.alt || m.platform)
            && !self.search.mode
            && self.renaming.is_none()
            && !crate::prefs::single_click()
            && self.selection.len() == 1
            && let Some(entry) = self.view().and_then(|v| v.get(ix).cloned())
            && self.selection.contains(&entry.name)
        {
            self.press.rename = Some(entry.name);
        }
        if self.search.mode {
            self.search_press(ix, m, event.click_count);
        } else if let Some(view) = self.view() {
            self.press.narrow_to = None;
            if press_selection(&mut self.selection, &view, ix, m, event.click_count) {
                self.press.narrow_to = Some(ix);
            }
            if m.shift {
                self.drop_hidden_selection();
            }
            self.cursor = Some(ix);
            self.scroll_to_cursor = None;
        }
        // Double-click opens. In single-click mode, opening happens on release (`on_row_click`), so
        // don't open again here: the second click would land on whatever is under the cursor in
        // the new folder. Only the even clicks of a quick run are double-clicks.
        if is_double_click(event.click_count)
            && !m.control
            && !m.shift
            && !crate::prefs::single_click()
        {
            if m.alt {
                // Alt+double-click: Properties of the selection it is in, as in File Explorer
                // (#337). Not again if its first click already opened them (#493).
                if !alt_props_opened {
                    self.open_properties(self.menu_targets(), cx);
                }
            } else if on_location {
                // A search hit's Location: its folder, with it selected (#398).
                self.open_hit_location(ix, cx);
            } else {
                self.open_index(ix, cx);
            }
        }
        // Ctrl+double-click on a folder: a new tab, in the background; with Shift too, in front, as
        // Ctrl+click on a link in a browser (#291). Ctrl+click alone selects, as in File Explorer.
        if is_double_click(event.click_count)
            && m.control
            && let Some((path, true)) = self.path_at(ix)
        {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path,
                activate: m.shift,
            });
        }
        cx.notify();
    }

    /// The press on the selected item's name was released without a drag: rename once the
    /// double-click time has passed with no other click or key (#89).
    pub(super) fn on_row_released(
        &mut self,
        ix: usize,
        event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.press.rename.take() else {
            return;
        };
        if event.click_count() != 1
            || self
                .view()
                .and_then(|v| v.get(ix).map(|e| Arc::clone(&e.name)))
                .is_none_or(|n| n != name)
        {
            return;
        }
        let wait = crate::platform::sys::double_click_time();
        self.press.rename_wait = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.press.rename_wait = None;
                // Search results can't be renamed; a search may have started meanwhile.
                if this.renaming.is_none()
                    && !this.search.mode
                    && this.list_focus.is_focused(window)
                    && this.selection.len() == 1
                    && this.selection.contains(&name)
                {
                    this.start_rename(name, window, cx);
                }
            });
        }));
    }

    /// Single-click mode (point to select, as in File Explorer): the pointer moved over item `ix`.
    /// Starts the hover timer unless the item already waits for it or the move is a drag, a
    /// press, a modifier chord, or a finger or pen (#46).
    pub(super) fn on_row_pointer_move(
        &mut self,
        ix: usize,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = event.modifiers;
        if !crate::prefs::point_to_select()
            || event.pressed_button.is_some()
            || m.control
            || m.shift
            || m.alt
            || m.platform
            || self.search.mode
            || self.renaming.is_some()
            || self.marquee.is_some()
            || cx.has_active_drag()
            || crate::platform::sys::pointer_is_touch_or_pen()
        {
            // Not a resting pointer: whatever was pending is off.
            self.press.hover_pick = None;
            return;
        }
        let Some(name) = self
            .view()
            .and_then(|v| v.get(ix).map(|e| Arc::clone(&e.name)))
        else {
            return;
        };
        if self
            .press
            .hover_pick
            .as_ref()
            .is_some_and(|(pending, n, _)| *pending == ix && *n == name)
        {
            return;
        }
        let wait = crate::platform::sys::mouse_hover_time();
        let task = cx.spawn_in(window, {
            let name = Arc::clone(&name);
            async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.press.hover_pick = None;
                    this.pick_hovered(ix, &name, window, cx);
                });
            }
        });
        self.press.hover_pick = Some((ix, name, task));
    }

    /// The pointer left item `ix`: its pending selection is off.
    pub(super) fn on_row_pointer_left(&mut self, ix: usize) {
        if self
            .press
            .hover_pick
            .as_ref()
            .is_some_and(|(p, _, _)| *p == ix)
        {
            self.press.hover_pick = None;
        }
    }

    /// The hover time passed on item `ix` (still `name`): selects only it and moves the keyboard
    /// cursor there, so Shift+arrows extend from it. Checked again here because the buttons, keys
    /// and list can change while the timer runs.
    fn pick_hovered(&mut self, ix: usize, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let m = window.modifiers();
        if !crate::prefs::point_to_select()
            || m.control
            || m.shift
            || m.alt
            || m.platform
            || self.search.mode
            || self.renaming.is_some()
            || self.marquee.is_some()
            || cx.has_active_drag()
        {
            return;
        }
        let Some(view) = self.view() else { return };
        if view.get(ix).is_none_or(|e| &*e.name != name) {
            return;
        }
        if self.selection.len() == 1 && self.selection.contains(name) && self.cursor == Some(ix) {
            return;
        }
        self.selection.select_only(&view, ix);
        self.cursor = Some(ix);
        self.press.narrow_to = None;
        cx.notify();
    }

    /// Records a press on an item's name; the item's own press handler runs next.
    pub(super) const fn on_name_pressed(&mut self, ix: usize) {
        self.press.name = Some(ix);
    }

    /// Single-click mode: opens on release if there was no drag and no Ctrl/Shift. Every click of
    /// a quick run opens (counts 1, 2, 3...), as in File Explorer, so clicking where a folder's
    /// only subfolder shows goes down a level per click. Returns whether the click was handled.
    pub(super) fn on_row_click(
        &mut self,
        ix: usize,
        event: &gpui::ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = event.modifiers();
        let previous = self.press.last_open.take();
        if crate::prefs::single_click()
            && m.alt
            && !m.control
            && !m.shift
            && self.renaming.is_none()
        {
            // Alt+click: Properties of the selection the press made, not opening it, as in File
            // Explorer. Its double-click is two clicks, and the first one already opened the
            // window (#493).
            if !is_double_click(event.click_count()) {
                self.press.narrow_to = None;
                self.press.alt_props_opened = true;
                self.open_properties(self.menu_targets(), cx);
            }
            return true;
        }
        if !crate::prefs::single_click() || m.control || m.shift || m.alt || self.renaming.is_some()
        {
            return false;
        }
        self.press.narrow_to = None;
        let here = (
            self.path_at(ix).map(|(path, _)| path),
            self.current_path().map(Path::to_path_buf),
        );
        if event.click_count() > 1
            && let (Some(item), folder) = &here
            && previous.as_ref() == Some(&(item.clone(), folder.clone()))
        {
            // Still on what the run's previous click opened, in the same folder: don't open it
            // again.
            self.press.last_open = previous;
            return true;
        }
        if self.take_location_click(ix) {
            self.open_hit_location(ix, cx);
        } else {
            self.open_index(ix, cx);
        }
        self.press.last_open = here.0.map(|item| (item, here.1));
        true
    }

    /// A click without a drag inside a multi-selection: only item `ix` stays selected.
    pub(super) fn narrow_selection_to(&mut self, ix: usize) {
        if self.search.mode {
            self.search_select_only(ix);
        } else if let Some(view) = self.view() {
            self.selection.select_only(&view, ix);
        }
    }

    /// Middle click on a folder: a new tab in the background, in front with Ctrl (#591).
    fn on_row_middle_down(&mut self, ix: usize, activate: bool, cx: &mut Context<Self>) {
        if let Some((path, true)) = self.path_at(ix) {
            cx.emit(ExplorerEvent::OpenInNewTab { path, activate });
        }
    }

    /// Type-to-select in the list. Disabled while filtering or searching, where keys go to the
    /// filter box.
    fn on_list_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only when the list itself has focus; the rename input in the list takes its own keys.
        if !self.list_focus.is_focused(window) {
            return;
        }
        // A key between the clicks and the rename: no rename (#89).
        self.press.rename_wait = None;
        // A dialog over the list owns the keyboard (#565).
        if self.confirm_dialog.is_open() {
            return;
        }
        let ks = &event.keystroke;
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        let Some(text) = ks.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        // K plays or pauses the video Quick Look plays (Space closes Quick Look, as ever).
        // F switches it to fullscreen and back.
        if (text.eq_ignore_ascii_case("k") && self.video_toggle_play(cx))
            || (text.eq_ignore_ascii_case("f") && self.video_toggle_fullscreen(cx))
        {
            cx.stop_propagation();
            return;
        }
        if text == " " && self.search.mode && self.similar_focused() {
            self.toggle_similar(cx);
            cx.stop_propagation();
            return;
        }
        if text == " " && !self.typeahead.is_typing(Instant::now()) {
            self.space_preview(cx);
            cx.stop_propagation();
            return;
        }
        if self.search.mode || self.is_filtering() {
            return;
        }
        // The list on screen, so a match inside an expanded folder lands on its own row.
        let Some(list) = self.view() else { return };
        let found = self
            .typeahead
            .input(text, Instant::now(), &list, self.cursor);
        if let Some(ix) = found {
            self.select_index(ix, cx);
        }
        cx.stop_propagation();
    }

    // ───────────────────────── Path bar ─────────────────────────

    pub(crate) fn focus_path_bar(
        &mut self,
        _: &FocusPathBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_edit_path(window, cx);
    }

    /// Ctrl+L (or F6) on the Home page shown over this pane, whose focus is `home`: edits Home's
    /// path bar (#479). Enter goes where was typed, Esc back to the page.
    pub(crate) fn edit_path_on_home(
        &mut self,
        home: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_bar.home = Some(home);
        self.start_edit_path(window, cx);
    }

    fn start_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Home is no folder: its box starts empty rather than with the folder under it.
        let text = self
            .display_path()
            .filter(|_| !self.path_bar.on_home())
            .map_or_default(|p| p.display().to_string());
        self.path_bar.editing = true;
        self.path_bar.begin_edit(text, cx);
        let focus = self.path_bar.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Click elsewhere (empty title bar, sidebar): end path editing without navigating, and release
    /// filter box focus back to the list, same as clicking the content. The filter text stays.
    /// The path bar or the search box, when the keyboard is in one of them.
    pub(crate) fn typing_in(&self, window: &Window, cx: &App) -> Option<TypingIn> {
        if self.path_bar.editing
            && self
                .path_bar
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            Some(TypingIn::PathBar)
        } else if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            Some(TypingIn::Search)
        } else {
            None
        }
    }

    /// The search panel under the box has the keyboard.
    pub(crate) fn panel_held(&self, window: &Window) -> bool {
        self.panel.focus.is_focused(window)
    }

    /// Something over the list owns Tab: Quick Look, or an open menu or rename.
    pub(crate) const fn list_keeps_tab(&self) -> bool {
        self.quick_look.open || self.context_menu.open.is_some() || self.renaming.is_some()
    }

    pub(crate) fn cancel_path_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.path_bar.editing {
            self.stop_edit_path(window, cx);
        }
        if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            window.focus(&self.list_focus, cx);
            cx.notify();
        }
    }

    fn stop_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.path_bar.editing = false;
        self.clear_suggestions();
        self.path_bar_done(window, cx);
        cx.notify();
    }

    fn confirm_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An autocomplete item was picked with the arrow keys: go there.
        if let Some(target) = self.chosen_suggestion() {
            self.stop_edit_path(window, cx);
            self.open_from_path_bar(target, cx);
            return;
        }
        let text = self.path_bar.input.read(cx).text().to_owned();
        self.stop_edit_path(window, cx);
        // Nothing typed on Home: Home stays, as with Esc (the folder under it isn't "here").
        if self.path_bar.on_home() && text.trim().is_empty() {
            return;
        }
        // Not a path (cmd, powershell, wt, `code .`, ...): run it in the current folder, like
        // Explorer.
        if let Some(command) = self.command_in_path_bar(&text) {
            self.run_in_current_folder(command, cx);
            return;
        }
        let expanded = self.services.shell.expand_env(&text);
        let base = self
            .display_path()
            .map_or_else(|| PathBuf::from("C:\\"), Path::to_path_buf);
        if let Some(target) = arke_core::path::resolve_input(&base, &expanded) {
            // Typed in a pinned tab: it may be a file, which shouldn't get a tab of its own.
            if self.locked_elsewhere(&target) {
                self.locked_nav(target, Vec::new(), cx);
            } else {
                self.open_from_path_bar(target, cx);
            }
        }
    }

    /// The path bar holds a command rather than a path: the first word doesn't look like a path (no
    /// `\`, `/`, `:`, `%`, `~`, no leading `.`) and no subfolder here has that name.
    fn command_in_path_bar(&self, text: &str) -> Option<String> {
        // A path pasted from "Copy as path" comes in quotes; it's still a path.
        let text = arke_core::path::unquote(text);
        let first = text.split_whitespace().next()?;
        // A quoted first word is a full program path with spaces; run it as a command.
        let pathy = !first.starts_with('"')
            && (first.contains(['\\', '/', ':', '%', '~']) || first.starts_with('.'));
        if pathy {
            return None;
        }
        let folder_named = self.model.as_ref().is_some_and(|m| {
            m.entries
                .iter()
                .any(|e| e.is_dir_like() && e.name.eq_ignore_ascii_case(text))
        });
        (!folder_named).then(|| text.to_string())
    }

    fn run_in_current_folder(&mut self, command: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("run-command", move || {
            if let Err(e) = shell.run_in(&command, &dir) {
                let program = command
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.command_failed",
                    name = program,
                    error = e
                )
                .into_owned())));
            }
        });
        cx.notify();
    }

    /// Whether items in `dir` may be read for thumbnails and exe icons: yes on local disks, on
    /// network
    /// locations only if the setting is on. Folder sizes ignore this and are never computed on
    /// network locations.
    pub(super) fn media_ok(&self, dir: &Path, cx: &mut Context<Self>) -> bool {
        // Thumbnails and file icons would download every file from the server.
        if arke_core::remote::is_remote(dir) {
            return false;
        }
        let network = self.display.network_thumbnails;
        self.media.update(cx, |m, _| {
            m.media_allowed(dir) || (network && m.known_remote(dir))
        })
    }

    // ───────────────────────── Per frame ─────────────────────────

    /// Takes the window's start timing: this pane is the one its first frame shows.
    pub(crate) const fn time_start(&mut self, clock: StartClock) {
        if self.metrics.first_frame.is_none() {
            self.metrics.clock = clock;
        }
    }

    fn on_frame(&mut self, window: &mut Window, cx: &App) {
        let since_start = self.started_at.elapsed();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        if self.metrics.first_frame.is_none() {
            self.metrics.first_frame = Some(since_start);
            self.metrics.timed_listing = self
                .pending
                .as_ref()
                .map(|p| p.generation)
                .or_else(|| self.model.as_ref().map(|m| m.generation));
            if let StartClock::Cold(at) | StartClock::Request(at) = self.metrics.clock {
                self.metrics.clock_first_frame = Some(at.elapsed());
            }
            if let StartClock::Cold(at) = self.metrics.clock {
                log::info!("cold start: first frame {:.1} ms", ms(at.elapsed()));
            }
        }
        let listing_ready = self.metrics.listing_ready && self.metrics.first_listing.is_none();
        if listing_ready {
            self.metrics.first_listing = Some(since_start);
            match self.metrics.clock {
                StartClock::Cold(at) => log::info!(
                    "cold start: first full listing {:.1} ms ({} items)",
                    ms(at.elapsed()),
                    self.entry_count()
                ),
                StartClock::Request(at) => log::info!(
                    "opened on request: first frame {:.1} ms, first full listing {:.1} ms ({} items)",
                    self.metrics.clock_first_frame.map_or(-1.0, ms),
                    ms(at.elapsed()),
                    self.entry_count()
                ),
                StartClock::Untimed => {}
            }
        }

        // Scroll metrics count rows; a grid row holds several items.
        let count = if self.grid_active() {
            self.entry_count().div_ceil(self.measured.grid_cols.max(1))
        } else {
            self.entry_count()
        };
        let ready = self.metrics.first_listing.is_some();
        let Some(bench) = self.bench.as_mut() else {
            return;
        };
        match bench.on_frame(ready, count) {
            BenchStep::Continue => {}
            BenchStep::ScrollTo(row) => self.scroll.scroll_to_item_strict(row, ScrollStrategy::Top),
            BenchStep::Finish => {
                let header = format!(
                    "{}
media_loaded: {}",
                    self.bench_header(),
                    self.media.read(cx).loaded_count()
                );
                if let Some(bench) = &self.bench {
                    bench.write_report(&header);
                }
                // Close only this window. In background mode the process stays; otherwise closing
                // the last window exits.
                window.remove_window();
            }
        }
        window.request_animation_frame();
    }

    fn bench_header(&self) -> String {
        let ms = |d: Option<Duration>| d.map_or(-1.0, |d| d.as_secs_f64() * 1e3);
        // Wall clock (Unix ms) so external scripts can compare Arke and other file managers on the
        // same scale.
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let elapsed = self.started_at.elapsed();
        let unix_ms = |d: Option<Duration>| {
            d.map_or(-1.0, |d| {
                (now_unix.saturating_sub(elapsed.saturating_sub(d))).as_secs_f64() * 1e3
            })
        };
        let timing = self.last_timing.unwrap_or_default();
        format!(
            "== arke bench {}\npath: {}\nentries: {}\nfirst_frame_ms: {:.1}\nfirst_listing_ms: {:.1}\nlist_enumerate_ms: {:.1}\nlist_sort_ms: {:.1}\nlist_total_ms: {:.1}\nfirst_frame_unix_ms: {:.1}\nfirst_listing_unix_ms: {:.1}",
            crate::build_info::VERSION,
            self.current_path()
                .map_or_default(|p| p.display().to_string()),
            self.entry_count(),
            ms(self.metrics.first_frame),
            ms(self.metrics.first_listing),
            timing.enumerate.as_secs_f64() * 1e3,
            timing.sort.as_secs_f64() * 1e3,
            timing.total.as_secs_f64() * 1e3,
            unix_ms(self.metrics.first_frame),
            unix_ms(self.metrics.first_listing),
        )
    }
}

#[derive(Clone, Copy)]
enum Step {
    Prev,
    Next,
    Left,
    Right,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Focusable for Explorer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Drop for Explorer {
    fn drop(&mut self) {
        self.dir_service.cancel();
        self.search.service.stop();
    }
}

/// Whether two paths are the same folder: local ones ignoring case and separators, remote URLs
/// exactly (a server may tell `Docs` from `docs`).
pub(crate) fn same_folder(a: &Path, b: &Path) -> bool {
    if arke_core::remote::is_remote(a) || arke_core::remote::is_remote(b) {
        arke_core::remote::canonical(a.to_path_buf())
            == arke_core::remote::canonical(b.to_path_buf())
    } else {
        arke_core::takeover::same_path(a, b)
    }
}

/// Tab title for a path: its last component, the share name of a UNC root
/// (`\\wsl.localhost\Ubuntu` -> `Ubuntu`), or the whole path for drive roots.
fn tab_title_for(path: &Path) -> String {
    if let Some(name) = path.file_name() {
        return name.to_string_lossy().into_owned();
    }
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && let std::path::Prefix::UNC(_, share) | std::path::Prefix::VerbatimUNC(_, share) =
            prefix.kind()
    {
        return share.to_string_lossy().into_owned();
    }
    path.display().to_string()
}

/// The item in `dir` on the way to `inner`: going up or back to any ancestor selects the folder
/// you came from, as in File Explorer (#7). Paths compare ignoring case, like Windows does.
fn child_toward(dir: &Path, inner: &Path) -> Option<Arc<str>> {
    if inner.parent() == Some(dir) {
        return inner
            .file_name()
            .map(|n| Arc::from(n.to_string_lossy().as_ref()));
    }
    if !arke_core::takeover::within(inner, dir) || arke_core::takeover::same_path(inner, dir) {
        return None;
    }
    let dir = dir.to_string_lossy();
    let inner = inner.to_string_lossy();
    let rest = inner
        .get(dir.trim_end_matches('\\').len()..)?
        .trim_start_matches('\\');
    rest.split('\\')
        .next()
        .filter(|name| !name.is_empty())
        .map(Arc::from)
}

#[cfg(test)]
mod tab_title_tests {
    use super::tab_title_for;
    use std::path::Path;

    #[test]
    fn tab_titles_name_the_folder_share_or_drive() {
        assert_eq!(tab_title_for(Path::new(r"C:\Users\me")), "me");
        assert_eq!(tab_title_for(Path::new(r"C:\")), r"C:\");
        assert_eq!(
            tab_title_for(Path::new(r"\\wsl.localhost\Ubuntu-24.04")),
            "Ubuntu-24.04"
        );
        assert_eq!(tab_title_for(Path::new(r"\\nas\docs\")), "docs");
        assert_eq!(tab_title_for(Path::new(r"\\nas\docs\2026")), "2026");
    }
}
