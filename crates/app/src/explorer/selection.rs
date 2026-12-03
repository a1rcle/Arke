//! The list's selection and cursor: selecting by keyboard and pointer, the view mode, opening
//! items, and presses, hovers and type-ahead on the rows.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arke_core::{Entry, NavKind, SearchHit, Selection};
use gpui::{App, Context, KeyDownEvent, MouseDownEvent, Pixels, ScrollStrategy, Window};

use super::{
    AppEvent, Escape, Explorer, ExplorerEvent, ExtendFirst, ExtendLast, ExtendNext, ExtendPageDown,
    ExtendPageUp, ExtendPrev, GoUp, MoveLeft, MoveRight, OpenInNewTab, OpenLocation, OpenSelected,
    SelectAll, SelectFirst, SelectLast, SelectNext, SelectPageDown, SelectPageUp, SelectPrev,
    ShowProperties, Step, ToggleCursor, ViewColumns, ViewDetails, ViewMode, preview, spawn_thread,
};
use crate::press_guard::is_double_click;
use crate::settings::Density;
use crate::theme;

/// What a left press on item `ix` of `list` does to `selection`, the same in a folder's list
/// and in search results: Shift selects a range (keeping the rest with Ctrl), Ctrl toggles,
/// a plain press selects only the item. Returns `true` for a plain press inside a
/// multi-selection, which keeps it (it may be dragged) and narrows to the item on release.
pub(super) fn press_selection(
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

impl Explorer {
    pub(super) fn entry_count(&self) -> usize {
        self.model.as_ref().map_or(0, |m| m.entries.len())
    }

    /// Length of the displayed list (filter or search results).
    pub(super) fn list_len(&self) -> usize {
        if self.search.mode {
            self.search.results.as_ref().map_or(0, |r| r.hits.len())
        } else {
            self.view().map_or(0, |v| v.len())
        }
    }

    pub(super) const fn current_cursor(&self) -> Option<usize> {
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
    pub(super) fn extend_index(&mut self, ix: usize, cx: &mut Context<Self>) {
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

    pub(super) fn grid_active(&self) -> bool {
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
    pub(super) fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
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

    pub(super) fn view_details(&mut self, _: &ViewDetails, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Details, cx);
    }

    pub(super) fn move_left(&mut self, _: &MoveLeft, w: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn move_right(&mut self, _: &MoveRight, w: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn view_columns(&mut self, _: &ViewColumns, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Columns, cx);
    }

    /// Height taken outside the list: top bar, context bar, column header, bottom margin and list
    /// padding.
    fn list_chrome() -> Pixels {
        theme::h_bar() + theme::h_ctx() + theme::h_header() + theme::paper_gap() + theme::s_8()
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

    pub(super) fn page_rows(&self, window: &Window) -> usize {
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

    pub(super) fn select_prev(&mut self, _: &SelectPrev, w: &mut Window, cx: &mut Context<Self>) {
        if self.search_move(Step::Prev, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Prev, w), cx);
    }
    pub(super) fn select_next(&mut self, _: &SelectNext, w: &mut Window, cx: &mut Context<Self>) {
        if self.search_move(Step::Next, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Next, w), cx);
    }
    pub(super) fn select_page_up(
        &mut self,
        _: &SelectPageUp,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.turn_pdf_page(preview::PageTurn::Prev, cx) || self.search_move(Step::PageUp, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::PageUp, w), cx);
    }
    pub(super) fn select_page_down(
        &mut self,
        _: &SelectPageDown,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.turn_pdf_page(preview::PageTurn::Next, cx)
            || self.search_move(Step::PageDown, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::PageDown, w), cx);
    }
    pub(super) fn select_first(&mut self, _: &SelectFirst, w: &mut Window, cx: &mut Context<Self>) {
        if self.turn_pdf_page(preview::PageTurn::First, cx) || self.search_move(Step::First, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::First, w), cx);
    }
    pub(super) fn select_last(&mut self, _: &SelectLast, w: &mut Window, cx: &mut Context<Self>) {
        if self.turn_pdf_page(preview::PageTurn::Last, cx) || self.search_move(Step::Last, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Last, w), cx);
    }
    pub(super) fn extend_prev(&mut self, _: &ExtendPrev, w: &mut Window, cx: &mut Context<Self>) {
        // Search results with "Similar results" move by list rows, extending from hit to hit.
        if self.search_extend_move(Step::Prev, w, cx) {
            return;
        }
        self.extend_index(self.target(Step::Prev, w), cx);
    }
    pub(super) fn extend_next(&mut self, _: &ExtendNext, w: &mut Window, cx: &mut Context<Self>) {
        if self.search_extend_move(Step::Next, w, cx) {
            return;
        }
        self.extend_index(self.target(Step::Next, w), cx);
    }
    pub(super) fn extend_page_up(
        &mut self,
        _: &ExtendPageUp,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_index(self.target(Step::PageUp, w), cx);
    }
    pub(super) fn extend_page_down(
        &mut self,
        _: &ExtendPageDown,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_index(self.target(Step::PageDown, w), cx);
    }
    pub(super) fn extend_first(&mut self, _: &ExtendFirst, w: &mut Window, cx: &mut Context<Self>) {
        self.extend_index(self.target(Step::First, w), cx);
    }
    pub(super) fn extend_last(&mut self, _: &ExtendLast, w: &mut Window, cx: &mut Context<Self>) {
        self.extend_index(self.target(Step::Last, w), cx);
    }

    pub(super) fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn toggle_cursor(
        &mut self,
        _: &ToggleCursor,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search.mode {
            self.search_toggle_cursor();
            cx.notify();
        } else if let (Some(ix), Some(view)) = (self.cursor, self.view()) {
            self.selection.toggle(&view, ix);
            cx.notify();
        }
    }

    /// Esc: clears the filter first, then the selection.
    pub(super) fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn open_selected(
        &mut self,
        _: &OpenSelected,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
    pub(super) fn open_in_new_tab(
        &mut self,
        _: &OpenInNewTab,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
    pub(super) fn show_properties(
        &mut self,
        _: &ShowProperties,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut targets = self.menu_targets();
        if targets.is_empty()
            && let Some(path) = self.current_path()
        {
            targets.push((path.to_path_buf(), true));
        }
        self.open_properties(targets, cx);
    }

    /// Shift+Enter (search results): goes to the item's folder and selects it.
    pub(super) fn open_location(
        &mut self,
        _: &OpenLocation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.search.cursor {
            self.open_hit_location(ix, cx);
        }
    }

    pub(super) fn search_hit(&self, ix: Option<usize>) -> Option<Arc<SearchHit>> {
        let results = self.search.results.as_ref()?;
        results.hits.get(ix?).cloned()
    }

    /// Full path of list item `ix` and whether it's a folder.
    pub(super) fn path_at(&self, ix: usize) -> Option<(PathBuf, bool)> {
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

    pub(super) fn open_index(&mut self, ix: usize, cx: &mut Context<Self>) {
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
    pub(super) fn open_file(&self, path: PathBuf, cx: &mut App) {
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

    pub(super) fn on_row_mouse_down(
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
    pub(super) fn on_row_middle_down(&mut self, ix: usize, activate: bool, cx: &mut Context<Self>) {
        if let Some((path, true)) = self.path_at(ix) {
            cx.emit(ExplorerEvent::OpenInNewTab { path, activate });
        }
    }

    /// Type-to-select in the list. Disabled while filtering or searching, where keys go to the
    /// filter box.
    pub(super) fn on_list_key_down(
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
}
