//! Adding folders to the sidebar by drag: a tab, folders from a list or a pane, or folders from
//! Explorer dropped on the favorite tiles or the Pinned list go in where the insertion mark shows.
//!
//! - Tiles and pinned folders also take files (moved or copied into them). For folders, the edges
//!   of a tile (its left and right quarters) or a pinned row (top and bottom quarters) insert, and
//!   the middle drops into the folder as before. A tab has nothing to drop into a folder, so all of
//!   a tile or row inserts.
//! - Over the tiles they get a wash and a dashed "Add to favorites" slot after the last one: what
//!   the drop does, and the end of the row to drop on.
//! - Files can't be favorites: they get no mark, and the tiles take them into their folders.
//! - Where the drag would go in is reported on each mouse move ([`report`]) and holds for a few
//!   pixels, across the gaps between tiles and rows ([`current`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, DragMoveEvent, ExternalPaths, Global, IntoElement, Pixels, Point,
    SharedString, Styled, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::{DraggedTab, Workspace};
use crate::assets::Icon;
use crate::explorer::DraggedFiles;
use crate::settings::{PinSlot, SettingsStore};
use crate::theme;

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
/// A drop decides from it at once ([`Workspace::drop_external_to_pin`]).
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
    /// Takes where the drag is this frame.
    pub(super) fn update(&mut self, window: &Window, cx: &App) {
        self.slot = current(window, cx);
        self.mark = current_mark(window, cx);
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

/// The insertion point over an item at `start` (`len` long, along the area's axis) for a cursor
/// at `pos`: before it (`ix`) or after it. With `edges` only the outer quarters insert; the
/// middle (`None`) drops into the folder.
fn zone(start: f32, len: f32, pos: f32, ix: usize, edges: bool) -> Option<usize> {
    if len <= 0. {
        return None;
    }
    let at = (pos - start) / len;
    if edges {
        if at < 0.25 {
            Some(ix)
        } else if at > 0.75 {
            Some(ix + 1)
        } else {
            None
        }
    } else if at < 0.5 {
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

/// Where a drop at the cursor would go in, if it is near where that was last reported.
pub(crate) fn current(window: &Window, cx: &App) -> Option<PinSlot> {
    fresh(window, cx).map(|(slot, _)| slot)
}

/// Where the insertion mark shows this frame.
fn current_mark(window: &Window, cx: &App) -> Option<Mark> {
    fresh(window, cx).and_then(|(_, mark)| mark)
}

/// Whether the cursor is where dropped folders would be added to the sidebar (not into a folder).
pub(crate) fn inserting(window: &Window, cx: &App) -> bool {
    current(window, cx).is_some()
}

/// The drag ended or was dropped.
pub(super) fn clear(cx: &mut App) {
    if cx.has_global::<PinDrop>() {
        cx.remove_global::<PinDrop>();
    }
}

fn over_tiles(cx: &App) -> bool {
    cx.try_global::<PinDrop>().is_some_and(|s| s.over_tiles)
}

/// The drag card's line over the favorites (the tiles or the list): what dropping there does.
pub(crate) fn action_label() -> SharedString {
    t!("sidebar.add_favorite").into_owned().into()
}

/// What can be added from a drag: `None` when it carries none (files, a tab showing a page);
/// otherwise whether only the item edges insert (`true`, folders that could also drop into it).
pub(super) trait PinDrag: 'static {
    fn edges(&self, ws: &Workspace, cx: &App) -> Option<bool>;

    /// The paths whose kinds [`Self::edges`] waits to learn, if any: checked in the background,
    /// once per drag ([`Workspace::check_hover`]).
    fn to_check(&self) -> Option<&[PathBuf]> {
        None
    }
}

impl PinDrag for DraggedTab {
    fn edges(&self, ws: &Workspace, cx: &App) -> Option<bool> {
        ws.dragged_tab_folder(cx).map(|_| false)
    }
}

impl PinDrag for DraggedFiles {
    fn edges(&self, _: &Workspace, cx: &App) -> Option<bool> {
        self.folders(cx).map(|_| true)
    }
}

/// A favorite moved within the sidebar (a tile taken out of the grid, or a list entry): over the
/// list it goes in above or below the row, like a tab.
impl PinDrag for super::sidebar::DraggedPin {
    fn edges(&self, _: &Workspace, _: &App) -> Option<bool> {
        Some(false)
    }
}

impl PinDrag for ExternalPaths {
    fn edges(&self, _: &Workspace, cx: &App) -> Option<bool> {
        if crate::platform::sys::is_virtual_drop(self.paths())
            || crate::platform::sys::is_shell_drop(self.paths())
        {
            return None;
        }
        // What a program extracted to the temp folder for the drag (7-Zip and others) is deleted
        // once the drop returns: never a favorite (#13). The whole item takes it into its folder.
        if crate::explorer::in_temp_folder(self.paths().iter().take(CHECK_CAP)) {
            return None;
        }
        // Once checked, files are not added: the whole item takes them into its folder. Until
        // then (and for a drag too long to check) they may be folders, which the edges insert.
        let none_are_folders = cx
            .try_global::<PinDrop>()
            .and_then(|s| s.external.as_ref())
            .is_some_and(|c| {
                c.folders.as_ref().is_some_and(Vec::is_empty)
                    && self.paths().iter().take(CHECK_CAP).eq(c.paths.iter())
            });
        (!none_are_folders).then_some(true)
    }

    fn to_check(&self) -> Option<&[PathBuf]> {
        let paths = self.paths();
        (paths.len() <= CHECK_CAP
            && !crate::platform::sys::is_virtual_drop(paths)
            && !crate::platform::sys::is_shell_drop(paths))
        .then_some(paths)
    }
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
    /// way or done for this drag. The answer is kept in [`PinDrop`] until the drag ends.
    fn check_hover<T: PinDrag>(&mut self, e: &DragMoveEvent<T>, cx: &mut Context<Self>) {
        let paths = {
            let cx: &App = cx;
            let Some(paths) = e.drag(cx).to_check() else {
                return;
            };
            let known = cx.try_global::<PinDrop>().and_then(|s| s.external.as_ref());
            if known.is_some_and(|c| c.paths == paths) {
                return;
            }
            paths.to_vec()
        };
        cx.default_global::<PinDrop>().external = Some(ExternalCheck {
            paths: paths.clone(),
            folders: None,
        });
        let fs = Arc::clone(&self.services.fs);
        let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
        let checked = paths.clone();
        crate::explorer::spawn_thread("pin-hover-check", move || {
            let _ = tx.send(folders_among(&*fs, &checked));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(folders) = rx.recv_async().await {
                let _ = this.update(cx, |_, cx| {
                    // Not the drag it was for any more: ended, or another one began.
                    let state = cx.default_global::<PinDrop>();
                    if let Some(check) = state.external.as_mut().filter(|c| c.paths == paths) {
                        let none = folders.is_empty();
                        check.folders = Some(folders);
                        // Nothing to add: the mark and slot shown so far go at once.
                        if none {
                            state.slot = None;
                            state.mark = None;
                            state.over_tiles = false;
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// A drag moved over item `ix` of `area` (drawn at `bounds`): reports where it would go in.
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
        self.check_hover(e, cx);
        let slot = e.drag(cx).edges(self, cx).and_then(|edges| {
            let (start, len, at) = match area {
                PinArea::Tiles => (b.left(), b.size.width, pos.x),
                PinArea::List => (b.top(), b.size.height, pos.y),
            };
            zone(start.into(), len.into(), at.into(), ix, edges)
        });
        let mark = slot.map(|i| Mark {
            area,
            ix,
            before: i == ix,
        });
        if report(slot.map(|i| area.slot(i)), mark, pos, cx) {
            cx.notify();
        }
    }

    /// A drag moved over something that inserts at `slot` as a whole (the "Pinned" heading, the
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
        self.check_hover(e, cx);
        let slot = e.drag(cx).edges(self, cx).map(|_| slot);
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
        let over = inside && e.drag(cx).edges(self, cx).is_some();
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

    /// Folders dropped on a pin area at the cursor: added there. `false` (nothing done) when the
    /// cursor isn't where they would be added.
    pub(super) fn drop_files_to_pin(
        &mut self,
        dragged: &DraggedFiles,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(slot), Some(folders)) = (current(window, cx), dragged.folders(cx)) else {
            return false;
        };
        crate::spring::note_drop(cx);
        self.pin_paths(&folders, slot, cx);
        true
    }

    /// Paths from Explorer dropped on a pin area at the cursor: the folders among them are added
    /// there. Decided now, while the drop is under way (#13): the keys and the effects the source
    /// allows only hold until it returns, and a program that extracted the files to the temp
    /// folder deletes them then. `false` (nothing done) when they aren't added: the cursor isn't
    /// where they would be, they are in the temp folder (never favorites), or the hover check
    /// found no folder among them. Over an item (`over_folder`), its own drop then takes them into
    /// its folder at once, as on its middle.
    pub(super) fn drop_external_to_pin(
        &mut self,
        paths: &ExternalPaths,
        over_folder: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(slot) = current(window, cx) else {
            return false;
        };
        let dropped = paths.paths();
        if crate::explorer::in_temp_folder(dropped) {
            return false;
        }
        // What the hover check found for these very paths, if it has answered.
        let checked = cx
            .try_global::<PinDrop>()
            .and_then(|s| s.external.as_ref())
            .filter(|c| c.paths.as_slice() == dropped)
            .and_then(|c| c.folders.clone());
        match checked {
            Some(folders) if folders.is_empty() => false,
            Some(folders) => {
                self.pin_paths(&folders, slot, cx);
                true
            }
            // Not answered yet, or too many to check: an item takes them into its folder.
            None if over_folder => false,
            // The heading or the "Add to favorites" slot only adds: the folders among them go in
            // once known. Nothing is done with the files, so the source returning doesn't matter.
            None => {
                clear(cx);
                let paths = dropped.to_vec();
                let fs = Arc::clone(&self.services.fs);
                let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
                crate::explorer::spawn_thread("pin-check", move || {
                    let _ = tx.send(folders_among(&*fs, &paths));
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(folders) = rx.recv_async().await {
                        let _ = this.update(cx, |this, cx| this.pin_paths(&folders, slot, cx));
                    }
                })
                .detach();
                true
            }
        }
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

    /// The "Add to favorites" slot after the last tile while something that can be added is over
    /// the tiles. `count` is the number of favorites (its slot), `drawn` the tiles in the grid.
    /// It takes the rest of the last row, or a row of its own when its name doesn't fit there,
    /// so the name is never cut (a single cell is too narrow for it in any language).
    pub(super) fn render_add_favorite_slot(
        &self,
        count: usize,
        drawn: usize,
        layout: super::sidebar::TileLayout,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, bool)> {
        // One sign at a time: at a tile's edge the insertion mark says where it goes.
        let marked = self.pin_target.slot().is_some()
            && self
                .pin_target
                .mark()
                .is_some_and(|m| m.area == PinArea::Tiles);
        // A favorite dragged from the list: the tiles show it can go up there from the start of
        // the drag, not only once it is over them (it becomes a tile on entering one).
        // Only one that started in the list: a tile dragged down into the list leaves the tiles
        // just closing its gap, nothing to add there.
        let from_list = self.tab_drag.pin_dragging
            && cx.has_active_drag()
            && self.tab_drag.pin_from_list()
            && !self.tab_drag.started_on_tile();
        if !(over_tiles(cx) || from_list) || marked {
            return None;
        }
        let hot = self.pin_target.slot() == Some(PinSlot::Tile(count));
        let slot = PinSlot::Tile(count);
        // A favorite from the list is one already: it moves up, not in.
        let label = if from_list {
            t!("sidebar.move_to_tiles")
        } else {
            t!("sidebar.add_favorite")
        }
        .into_owned();
        let per_row = u16::try_from(layout.per_row()).unwrap_or(3);
        let free = per_row - u16::try_from(drawn % usize::from(per_row)).unwrap_or(0);
        let cells = f32::from(free);
        let room = self.tile_size(layout).width * cells + theme::s_4() * (cells - 1.)
            - theme::s_4() * 3.
            - theme::icon_sm();
        let fits = cx
            .text_system()
            .line_wrapper(theme::ui_font_at(gpui::FontWeight::NORMAL), theme::fs_11())
            .should_truncate_line(&label, room, "", gpui::TruncateFrom::End)
            .is_none();
        // A row of its own when it doesn't fit beside the last tiles.
        let own_row = !fits || free == per_row;
        // For a favorite taken from the list, a row of its own would push the list down under
        // the pointer the moment it is taken: the tiles just wash over instead
        // (`Workspace::list_invites_tiles`), and take it on any tile.
        if from_list && own_row && !over_tiles(cx) {
            return None;
        }
        Some((
            div()
                .id("tile-add-favorite")
                .debug_selector(|| "tile-add-favorite".to_owned())
                .col_span(if fits { free } else { per_row })
                .h(super::sidebar::tile_height(layout.large()))
                .flex()
                .items_center()
                .justify_center()
                .gap(theme::s_4())
                .px(theme::s_4())
                .rounded(theme::r_8())
                .border_1()
                .border_dashed()
                .border_color(if hot {
                    theme::signal()
                } else {
                    theme::signal_line()
                })
                .when(hot, |d| d.bg(theme::signal_wash()))
                .text_size(theme::fs_11())
                .text_color(theme::text())
                .child(
                    svg()
                        .path(Icon::Plus.path())
                        .flex_none()
                        .size(theme::icon_sm())
                        .text_color(theme::signal()),
                )
                .child(div().min_w_0().truncate().child(label))
                .on_drag_move(
                    cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                        this.pin_hover_at(slot, e, cx);
                    }),
                )
                .on_drag_move(cx.listener(
                    move |this, e: &DragMoveEvent<super::sidebar::DraggedPin>, _, cx| {
                        this.pin_hover_at(slot, e, cx);
                    },
                ))
                .on_drag_move(
                    cx.listener(move |this, e: &DragMoveEvent<DraggedFiles>, _, cx| {
                        this.pin_hover_at(slot, e, cx);
                    }),
                )
                .on_drag_move(
                    cx.listener(move |this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                        this.pin_hover_at(slot, e, cx);
                    }),
                )
                .with_pin_drops(cx)
                .into_any_element(),
            own_row,
        ))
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

/// Drop handlers for folders, a tab or paths from Explorer added where [`current`] says.
pub(super) trait PinDrops: Sized {
    fn with_pin_drops(self, cx: &mut Context<Workspace>) -> Self;
}

impl PinDrops for gpui::Stateful<gpui::Div> {
    fn with_pin_drops(self, cx: &mut Context<Workspace>) -> Self {
        self.on_drop(cx.listener(|this, dragged: &DraggedFiles, window, cx| {
            this.drop_files_to_pin(dragged, window, cx);
        }))
        .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
            this.drop_external_to_pin(paths, false, window, cx);
        }))
        .on_drop(cx.listener(|this, _: &DraggedTab, window, cx| {
            this.drop_tab_to_pin_area(window, cx);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::zone;

    #[test]
    fn folder_drops_insert_at_the_edges_and_tabs_anywhere() {
        // A tile 80 wide at 100: the outer quarters insert before or after it.
        assert_eq!(zone(100., 80., 110., 3, true), Some(3));
        assert_eq!(
            zone(100., 80., 140., 3, true),
            None,
            "the middle drops into it"
        );
        assert_eq!(zone(100., 80., 175., 3, true), Some(4));
        // A tab inserts on either half.
        assert_eq!(zone(100., 80., 139., 3, false), Some(3));
        assert_eq!(zone(100., 80., 141., 3, false), Some(4));
        assert_eq!(zone(100., 0., 100., 3, false), None);
    }
}
