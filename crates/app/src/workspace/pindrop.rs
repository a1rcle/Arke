//! Adding folders to the sidebar by drag: a tab, folders from a list or a pane, or folders from
//! Explorer dropped on the favorite tiles or the Pinned list go in where the insertion mark shows.
//!
//! - What a file drag does over the favorites is the drop policy's to say (`drop_policy.rs`): a
//!   tile or a pinned row takes files into its folder, and only thin bands at its edges, the gaps
//!   between the tiles, the Favorites heading and the "Add to favorites" slot add the dragged
//!   folders there. The places are the sidebar's (`Workspace::favorite_drop_place` and the
//!   others); this module turns the policy's answer into the insertion mark ([`PinTarget`]),
//!   finds out which of the paths another program drags are folders ([`check_folders`]), and
//!   adds them.
//! - A tab has nothing to drop into a folder, so all of a tile or row inserts it (either half).
//! - Over the tiles a drag that can add gets a wash and a dashed "Add to favorites" slot after the
//!   last one: what the drop does, and the end of the row to drop on.
//! - Where a tab would go in is reported on each mouse move ([`report`]) and holds for a few
//!   pixels, across the gaps between tiles and rows ([`current`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, DragMoveEvent, ExternalPaths, Global, IntoElement, Pixels, Point,
    SharedString, Styled, Window, div, prelude::*, px,
};
use rust_i18n::t;

use super::{DraggedTab, Workspace};
use crate::explorer::drop_policy::{Folders, Highlight, Insert, Op, Source, Target, Zone};
use crate::explorer::{DraggedFiles, FileDrag};
use crate::settings::{PinSlot, SettingsStore};
use crate::theme;

/// The favorites' lists, as their drop places name them (`DropPlace::item`).
pub(crate) const TILES: u32 = 0;
pub(crate) const LIST: u32 = 1;

/// How far the cursor may move from where an insertion point was reported and still drop there:
/// the gaps between tiles and rows are narrower.
const REACH: f32 = 6.;

/// Where the dragged folders would go in, as last reported. One drag at a time, app-wide.
#[derive(Default)]
struct PinDrop {
    slot: Option<PinSlot>,
    at: Point<Pixels>,
    /// A drag that can add a favorite is over the tiles: they show the "Add to favorites" slot.
    over_tiles: bool,
    /// The item the cursor is over and which side of it gets the insertion mark.
    mark: Option<Mark>,
    /// Which of the paths dragged in from Explorer are folders, checked in the background.
    external: Option<ExternalCheck>,
}

/// The background check of a drag from Explorer: which of `paths` are folders. `folders` is
/// `None` until the answer arrives. It belongs to the drag it was started for: [`clear`] drops it.
/// The drop policy reads it ([`external_folders`]).
struct ExternalCheck {
    paths: Vec<PathBuf>,
    folders: Option<Vec<PathBuf>>,
}

/// How many of the paths dragged in from Explorer the hover check looks at. A longer drag isn't
/// checked and keeps showing the insertion marks.
const CHECK_CAP: usize = 64;

/// Where dragged folders would be added to the sidebar and the insertion mark shown for it, as of
/// this frame. Only this module sets it, once a frame ([`PinTarget::update`]); the sidebar reads
/// it to draw the marks.
#[derive(Default)]
pub(super) struct PinTarget {
    slot: Option<PinSlot>,
    mark: Option<Mark>,
}

impl PinTarget {
    /// Takes where the drag is this frame: a tab's as reported here, or a file drag's as the
    /// drop policy answered for the place under the pointer.
    pub(super) fn update(&mut self, window: &Window, cx: &App) {
        let (slot, mark) = fresh(window, cx)
            .or_else(|| file_insert(window, cx))
            .map_or((None, None), |(slot, mark)| (Some(slot), mark));
        self.slot = slot;
        self.mark = mark;
    }

    /// Where dragged folders would be added, if anywhere.
    pub(super) const fn slot(&self) -> Option<PinSlot> {
        self.slot
    }

    /// Where the insertion mark shows, if one does.
    pub(super) const fn mark(&self) -> Option<Mark> {
        self.mark
    }
}

/// Where the insertion mark goes: item `ix` of `area`, at its start (`before`) or end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mark {
    pub(super) area: PinArea,
    pub(super) ix: usize,
    pub(super) before: bool,
}

// Not observed: drawn only while a drag is active, when GPUI refreshes the window on every mouse
// move; the background answer about folders ([`check_folders`]) refreshes the windows itself.
impl Global for PinDrop {}

/// The two areas folders can be added to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PinArea {
    Tiles,
    List,
}

impl PinArea {
    const fn slot(self, ix: usize) -> PinSlot {
        match self {
            Self::Tiles => PinSlot::Tile(ix),
            Self::List => PinSlot::List(ix),
        }
    }
}

/// Where folders the drop policy adds `at` item `ix` of `area` go in.
pub(super) const fn slot_at(area: PinArea, ix: usize, at: Insert) -> PinSlot {
    match at {
        Insert::Before | Insert::Here => area.slot(ix),
        Insert::After => area.slot(ix + 1),
    }
}

/// Where a file drag over the favorites would add its folders, and its mark, as the drop policy
/// answered for the place under the pointer.
fn file_insert(window: &Window, cx: &App) -> Option<(PinSlot, Option<Mark>)> {
    let place = crate::explorer::hovered_at(window.mouse_position(), cx)?;
    let Highlight::Insert(at) = place.decision.highlight else {
        return None;
    };
    let (list, ix) = place.item?;
    let area = if list == TILES {
        PinArea::Tiles
    } else {
        PinArea::List
    };
    let mark = match at {
        Insert::Before => Some(Mark {
            area,
            ix,
            before: true,
        }),
        Insert::After => Some(Mark {
            area,
            ix,
            before: false,
        }),
        Insert::Here => None,
    };
    Some((slot_at(area, ix, at), mark))
}

/// The insertion point over an item at `start` (`len` long, along the area's axis) for a tab at
/// `pos`: before it (`ix`) or after it, by halves.
fn zone(start: f32, len: f32, pos: f32, ix: usize) -> Option<usize> {
    if len <= 0. {
        return None;
    }
    if (pos - start) / len < 0.5 {
        Some(ix)
    } else {
        Some(ix + 1)
    }
}

/// Reports where a drag at `at` would go in (`None`: nowhere). Returns whether that changed.
fn report(slot: Option<PinSlot>, mark: Option<Mark>, at: Point<Pixels>, cx: &mut App) -> bool {
    let state = cx.default_global::<PinDrop>();
    let changed = state.slot != slot || state.mark != mark;
    state.slot = slot;
    state.mark = mark.filter(|_| slot.is_some());
    state.at = at;
    changed
}

/// The last report, if the cursor is still near where it was made.
fn fresh(window: &Window, cx: &App) -> Option<(PinSlot, Option<Mark>)> {
    let state = cx.try_global::<PinDrop>()?;
    let at = window.mouse_position();
    let near = (state.at.x - at.x).abs() <= px(REACH) && (state.at.y - at.y).abs() <= px(REACH);
    state.slot.filter(|_| near).map(|slot| (slot, state.mark))
}

/// Where a tab or a favorite let go at the cursor would go in, if it is near where that was last
/// reported.
pub(crate) fn current(window: &Window, cx: &App) -> Option<PinSlot> {
    fresh(window, cx).map(|(slot, _)| slot)
}

/// The drag ended or was dropped.
pub(super) fn clear(cx: &mut App) {
    if cx.has_global::<PinDrop>() {
        cx.remove_global::<PinDrop>();
    }
}

pub(super) fn over_tiles(cx: &App) -> bool {
    cx.try_global::<PinDrop>().is_some_and(|s| s.over_tiles)
}

/// The dragged tab's card line over the favorites (the tiles or the list): the drop policy's line
/// for adding it.
pub(crate) fn action_label() -> SharedString {
    let key = crate::explorer::drop_policy::Label::AddFavorite.key();
    t!(key).into_owned().into()
}

/// Whether a drag carries something the favorites can add: folders (as the drop policy says), a
/// tab showing one, a favorite.
pub(super) trait PinDrag: 'static {
    fn adds(&self, ws: &Workspace, cx: &App) -> bool;

    /// The paths whose kinds [`Self::edges`] waits to learn, if any: checked in the background,
    /// once per drag ([`Workspace::check_hover`]).
    fn to_check(&self) -> Option<&[PathBuf]> {
        None
    }
}

impl PinDrag for DraggedTab {
    fn adds(&self, ws: &Workspace, cx: &App) -> bool {
        let source = Source::Tab {
            folder: ws.dragged_tab_folder(cx).is_some(),
        };
        crate::explorer::decide_other(source, Target::FavoritesGap, Zone::Middle).op
            == Op::AddFavorite
    }
}

impl PinDrag for DraggedFiles {
    fn adds(&self, _: &Workspace, cx: &App) -> bool {
        FileDrag::files(self, cx).is_some_and(|drag| drag.adds_favorites())
    }
}

/// A favorite moved within the sidebar (a tile taken out of the grid, or a list entry): over the
/// list it goes in above or below the row, like a tab.
impl PinDrag for super::sidebar::DraggedPin {
    fn adds(&self, _: &Workspace, _: &App) -> bool {
        true
    }
}

impl PinDrag for ExternalPaths {
    fn adds(&self, _: &Workspace, cx: &App) -> bool {
        FileDrag::external(self, cx).adds_favorites()
    }

    fn to_check(&self) -> Option<&[PathBuf]> {
        let paths = self.paths();
        (paths.len() <= CHECK_CAP
            && !crate::platform::sys::is_virtual_drop(paths)
            && !crate::platform::sys::is_shell_drop(paths))
        .then_some(paths)
    }
}

/// Whether the paths another program drags are all folders, as far as [`check_folders`] has found
/// out: [`Folders::Unknown`] until it has answered for these very paths.
pub(crate) fn external_folders(paths: &[PathBuf], cx: &App) -> Folders {
    let checked = cx
        .try_global::<PinDrop>()
        .and_then(|s| s.external.as_ref())
        .filter(|c| c.paths.as_slice() == paths)
        .and_then(|c| c.folders.as_ref());
    match checked {
        Some(folders) if !folders.is_empty() && folders.len() == paths.len() => Folders::All,
        Some(_) => Folders::NotAll,
        None => Folders::Unknown,
    }
}

/// A drag from another program is over a place that may add its folders to the favorites: finds
/// out which of its `paths` are folders, in the background, once per drag (the answer is kept
/// until the drag ends, [`clear`]). A drag too long to check stays unknown, and adds nothing.
pub(crate) fn check_folders(paths: Vec<PathBuf>, fs: Arc<dyn arke_core::Fs>, cx: &mut App) {
    if paths.len() > CHECK_CAP {
        return;
    }
    let known = cx.try_global::<PinDrop>().and_then(|s| s.external.as_ref());
    if known.is_some_and(|c| c.paths == paths) {
        return;
    }
    cx.default_global::<PinDrop>().external = Some(ExternalCheck {
        paths: paths.clone(),
        folders: None,
    });
    let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
    let checked = paths.clone();
    crate::explorer::spawn_thread("pin-hover-check", move || {
        let _ = tx.send(folders_among(&*fs, &checked));
    });
    cx.spawn(async move |cx| {
        if let Ok(folders) = rx.recv_async().await {
            cx.update(|cx| {
                // Not the drag it was for any more: ended, or another one began.
                let answered = {
                    let state = cx.default_global::<PinDrop>();
                    match state.external.as_mut().filter(|c| c.paths == paths) {
                        Some(check) => {
                            check.folders = Some(folders);
                            true
                        }
                        None => false,
                    }
                };
                if answered {
                    cx.refresh_windows();
                }
            });
        }
    })
    .detach();
}

/// The folders among `paths` (a drive root counts), in order. Reads metadata: off the UI thread.
fn folders_among(fs: &dyn arke_core::Fs, paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|p| p.parent().is_none() || fs.stat(p).is_ok_and(|e| e.is_dir_like()))
        .cloned()
        .collect()
}

impl Workspace {
    /// The folder of the tab being dragged, unless a page (Home, Settings) covers it.
    pub(super) fn dragged_tab_folder(&self, cx: &App) -> Option<PathBuf> {
        let tab = self.tabs.get(self.tab_drag.tab?)?;
        let view = tab.view();
        if self.page_title(view.entity_id()).is_some() {
            return None;
        }
        view.read(cx).display_path().map(Path::to_path_buf)
    }

    /// A drag moved over the favorites: starts the check of what it carries, unless it is under
    /// way or done for this drag ([`check_folders`]).
    fn check_hover<T: PinDrag>(&self, e: &DragMoveEvent<T>, cx: &mut Context<Self>) {
        let Some(paths) = e.drag(cx).to_check().map(<[PathBuf]>::to_vec) else {
            return;
        };
        check_folders(paths, Arc::clone(&self.services.fs), cx);
    }

    /// A tab moved over item `ix` of `area` (drawn at `bounds`): reports where it would go in.
    pub(super) fn pin_hover<T: PinDrag>(
        &mut self,
        area: PinArea,
        ix: usize,
        e: &DragMoveEvent<T>,
        cx: &mut Context<Self>,
    ) {
        let (pos, b) = (e.event.position, e.bounds);
        if !b.contains(&pos) {
            return;
        }
        let slot = if e.drag(cx).adds(self, cx) {
            let (start, len, at) = match area {
                PinArea::Tiles => (b.left(), b.size.width, pos.x),
                PinArea::List => (b.top(), b.size.height, pos.y),
            };
            zone(start.into(), len.into(), at.into(), ix)
        } else {
            None
        };
        let mark = slot.map(|i| Mark {
            area,
            ix,
            before: i == ix,
        });
        if report(slot.map(|i| area.slot(i)), mark, pos, cx) {
            cx.notify();
        }
    }

    /// A tab moved over something that inserts at `slot` as a whole (the "Pinned" heading, the
    /// "Add to favorites" slot).
    pub(super) fn pin_hover_at<T: PinDrag>(
        &mut self,
        slot: PinSlot,
        e: &DragMoveEvent<T>,
        cx: &mut Context<Self>,
    ) {
        if !e.bounds.contains(&e.event.position) {
            return;
        }
        let slot = e.drag(cx).adds(self, cx).then_some(slot);
        if report(slot, None, e.event.position, cx) {
            cx.notify();
        }
    }

    /// A drag moved over the tile grid or away from it: the grid shows the "Add to favorites" slot
    /// while something that can be added is over it.
    pub(super) fn tiles_hover<T: PinDrag>(&mut self, e: &DragMoveEvent<T>, cx: &mut Context<Self>) {
        let inside = e.bounds.contains(&e.event.position);
        if inside {
            self.check_hover(e, cx);
        }
        let over = inside && e.drag(cx).adds(self, cx);
        let state = cx.default_global::<PinDrop>();
        if state.over_tiles != over {
            state.over_tiles = over;
            cx.notify();
        }
    }

    /// Adds `paths` at `slot`, in order.
    pub(super) fn pin_paths(&mut self, paths: &[PathBuf], slot: PinSlot, cx: &mut Context<Self>) {
        clear(cx);
        if paths.is_empty() {
            return;
        }
        let places = Arc::clone(&self.active_view().read(cx).places);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    let mut at = slot;
                    for path in paths {
                        at = match st.insert_pin(path, at, &places) {
                            PinSlot::Tile(ix) => PinSlot::Tile(ix + 1),
                            PinSlot::List(ix) => PinSlot::List(ix + 1),
                        };
                    }
                },
                cx,
            );
        });
        cx.notify();
    }

    /// The dragged tab dropped on a pin area at the cursor: its folder is added there.
    pub(super) fn drop_tab_to_pin_area(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let slot = current(window, cx);
        let folder = self.dragged_tab_folder(cx);
        self.tab_drag.tab = None;
        let (Some(slot), Some(folder)) = (slot, folder) else {
            clear(cx);
            cx.notify();
            return false;
        };
        self.pin_paths(&[folder], slot, cx);
        true
    }
}

/// The insertion mark: a short accent bar beside a tile (`vertical`) or a line over a row,
/// placed in the item's `relative` wrapper at its start (`before`) or end.
pub(super) fn insertion_mark(vertical: bool, before: bool) -> AnyElement {
    let bar = div().absolute().rounded(theme::R_FULL).bg(theme::signal());
    let bar = if vertical {
        let bar = bar.top(theme::s_4()).bottom(theme::s_4()).w(px(2.));
        if before {
            bar.left(px(-3.))
        } else {
            bar.right(px(-3.))
        }
    } else {
        let bar = bar.left(theme::s_4()).right(theme::s_4()).h(px(2.));
        if before {
            bar.top(px(-2.))
        } else {
            bar.bottom(px(-2.))
        }
    };
    bar.debug_selector(|| "pin-insertion-mark".to_owned())
        .into_any_element()
}

/// The drop handler for a tab, added where [`current`] says. (Files are the drop policy's:
/// their places are `DropPlace`s.)
pub(super) trait PinDrops: Sized {
    /// A tab let go here is pinned, in window `ws`.
    fn with_pin_drops(self, ws: &gpui::WeakEntity<Workspace>) -> Self;
}

impl PinDrops for gpui::Stateful<gpui::Div> {
    fn with_pin_drops(self, ws: &gpui::WeakEntity<Workspace>) -> Self {
        let ws = ws.clone();
        self.on_drop(move |_: &DraggedTab, window, cx| {
            let _ = ws.update(cx, |this, cx| this.drop_tab_to_pin_area(window, cx));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Insert, PinArea, PinSlot, slot_at, zone};

    #[test]
    fn tabs_insert_on_either_half() {
        // A tile 80 wide at 100.
        assert_eq!(zone(100., 80., 139., 3), Some(3));
        assert_eq!(zone(100., 80., 141., 3), Some(4));
        assert_eq!(zone(100., 0., 100., 3), None);
    }

    #[test]
    fn folders_go_in_where_the_mark_is() {
        assert_eq!(slot_at(PinArea::Tiles, 3, Insert::Before), PinSlot::Tile(3));
        assert_eq!(slot_at(PinArea::List, 3, Insert::After), PinSlot::List(4));
        assert_eq!(slot_at(PinArea::List, 0, Insert::Here), PinSlot::List(0));
    }
}
