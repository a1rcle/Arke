//! Dual pane: splitting a tab and merging two, the panes' layout, and drawing the area under the
//! title row with the divider between the panes and their shared preview.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{AnyElement, Context, MouseDownEvent, MouseMoveEvent, Window, div, prelude::*, px};
use rust_i18n::t;

use super::{DraggedTab, Tab, Workspace};
use crate::explorer::PaneInfo;
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// Minimum width of each side in dual pane.
fn pane_min() -> gpui::Pixels {
    crate::theme::scaled_px(420.)
}

impl Workspace {
    /// Splits a tab into two panes, opening `path` on the right as the active side.
    pub(crate) fn split(
        &mut self,
        tab_ix: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_ix).is_none_or(Tab::is_split) {
            return;
        }
        let pane = self.make_pane(path, None, Instant::now(), window, cx);
        self.split_cue.0 = Some(pane.view.entity_id());
        self.split_cue.1.fire();
        let tab = &mut self.tabs[tab_ix];
        tab.panes.push(pane);
        tab.active_pane = 1;
        tab.ratio = 0.5;
        self.active = tab_ix;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Unsplits, keeping `keep`. The other side becomes its own tab next to it, so nothing is
    /// lost: the left side before the right one, the order they had on screen.
    pub(super) fn unsplit(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_ix) else {
            return;
        };
        if !tab.is_split() {
            return;
        }
        let keep = keep.min(1);
        let other = tab.panes.remove(1 - keep);
        tab.active_pane = 0;
        tab.synced = false;
        let pinned = tab.pinned;
        if tab.compare.take().is_some() {
            for pane in [&tab.panes[0], &other] {
                pane.view.update(cx, |e, cx| e.set_compare(None, cx));
            }
        }
        // The other side stays next to it, pinned too if this tab was.
        let mut split_off = Tab::new(other);
        split_off.pinned = pinned;
        if keep == 1 {
            self.tabs.insert(tab_ix, split_off);
            self.active = tab_ix + 1;
        } else {
            self.tabs.insert(tab_ix + 1, split_off);
            self.active = tab_ix;
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Drops tab `from` on the right half of the content area: merges it with tab `into` as a split, `from` on the right.
    fn merge_tabs(
        &mut self,
        from: usize,
        into: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == into
            || from >= self.tabs.len()
            || into >= self.tabs.len()
            || self.tabs[from].is_split()
            || self.tabs[into].is_split()
        {
            return;
        }
        let moved = self.tabs.remove(from);
        let into = if from < into { into - 1 } else { into };
        self.tabs[into].synced = false;
        let tab = &mut self.tabs[into];
        tab.panes.extend(moved.panes);
        tab.active_pane = 1;
        tab.ratio = 0.5;
        self.active = into;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Before paint, gives each pane its layout info (split, active, the other side's folder).
    pub(super) fn sync_panes(&mut self, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        let split = tab.is_split();
        // Split view shows one preview for the tab, at its right end, following the active side.
        let shared = if split && tab.view().read(cx).display.preview_pane {
            let mins = [0, 1].map(|i| tab.panes[i].view.read(cx).bare_list_width());
            crate::explorer::shared_preview(
                self.last_viewport_width,
                self.panes_width_hint(),
                tab.ratio,
                mins,
                crate::prefs::preview_width(),
            )
        } else {
            None
        };
        let reserve = shared.map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let paths: Vec<Option<PathBuf>> = tab
            .panes
            .iter()
            .map(|p| p.view.read(cx).current_path().map(Path::to_path_buf))
            .collect();
        let last = tab.panes.len() - 1;
        for (i, pane) in tab.panes.iter().enumerate() {
            let info = PaneInfo {
                split,
                active: i == tab.active_pane,
                peer: if split {
                    paths[1 - i.min(1)].clone()
                } else {
                    None
                },
                synced: split && tab.synced && !tab.pinned,
                comparing: split && tab.compare.is_some(),
                pair_toggles: split && i == last,
                share: match (split, i) {
                    (false, _) => 1.,
                    (true, 0) => tab.ratio,
                    (true, _) => 1. - tab.ratio,
                },
                reserve,
                trailing: shared.is_some() && i == last,
                preview_host: shared.filter(|_| i == tab.active_pane),
            };
            pane.view.update(cx, |e, cx| e.set_pane_info(info, cx));
        }
        self.shared_preview = shared;
    }

    /// The divider between the panes moved: they share what the tab's preview leaves at that
    /// ratio, each keeping at least `pane_min()` so the top bar and columns don't get crushed.
    fn drag_pane_gutter(&mut self, x: gpui::Pixels, window: &Window, cx: &mut Context<Self>) {
        let reserve = self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let width = window.viewport_size().width - theme::sidebar_width() - reserve;
        let ratio = (x - theme::sidebar_width()) / width;
        let min = (pane_min() / width).min(0.5);
        self.tabs[self.active].ratio = ratio.clamp(min, 1. - min);
        cx.notify();
    }

    /// The title row (search box, window buttons) over the tab's panes. The active pane draws it,
    /// with its own search box; it spans both panes of a split, so splitting doesn't move it.
    pub(super) fn render_panes(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let view = self.active_view().clone();
        let title = self.title_layout.clone();
        let title_row = view.update(cx, |e, cx| e.render_title_row(&title, window, cx));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(title_row)
            .children(self.tab_strip_under_bar(window, cx))
            .child(self.render_pane_area(window, cx))
            .into_any_element()
    }

    fn render_pane_area(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[self.active];
        if !tab.is_split() {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(tab.panes[0].view.clone())
                .into_any_element();
        }
        // Zero-width divider; the hit area extends left into the gap between the two papers,
        // centered on it.
        let gap = theme::paper_gap();
        let hit = div()
            .absolute()
            .top_0()
            .bottom(gap)
            .left(-gap / 2. - theme::s_6())
            .w(theme::s_12())
            .flex()
            .items_center()
            .justify_center();
        let pill = div()
            .w(crate::theme::scaled_px(3.))
            .h(theme::s_32() + theme::s_8())
            .rounded(theme::R_FULL)
            .bg(theme::line_strong());
        let handle = Splitter::new("pane-gutter", gpui::CursorStyle::ResizeColumn)
            .round(true)
            .dragging(self.dividers.panes)
            .on_start(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.dividers.panes = true;
                cx.notify();
            }))
            // Double click resets to 50/50.
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.tabs[this.active].ratio = 0.5;
                cx.notify();
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                this.drag_pane_gutter(e.position.x, window, cx);
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if std::mem::take(&mut this.dividers.panes) {
                    cx.notify();
                }
            }))
            .render(hit, pill);
        let gutter = div().relative().w(px(0.)).h_full().child(handle);
        // The divider's ratio applies to what the shared preview leaves. The right pane's box runs
        // on under the preview, and the preview sits on top of it.
        let reserve = self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let shared = self.shared_preview.and_then(|shared| {
            let host = tab.view().clone();
            let preview = host.update(cx, |e, cx| e.render_shared_preview(window, cx))?;
            Some(
                div()
                    .absolute()
                    .top_0()
                    .bottom(gap)
                    .right(gap)
                    .w(shared.width)
                    .child(preview),
            )
        });
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .h_full()
                    .w((self.panes_width_hint() - reserve) * tab.ratio)
                    .flex_none()
                    .child(tab.panes[0].view.clone()),
            )
            .child(gutter)
            .child(self.render_split_right(tab, window))
            .children(shared)
            .into_any_element()
    }

    /// The right pane of a split tab. Just split, it slides in from the right as it fades in,
    /// already laid out (the left pane has its new width at once) and taking clicks.
    fn render_split_right(&self, tab: &Tab, window: &Window) -> gpui::Div {
        let right = &tab.panes[1].view;
        let pane = div().h_full().flex_1().min_w_0().child(right.clone());
        if self.split_cue.0 == Some(right.entity_id()) {
            let ease = crate::motion::ease_out;
            self.split_cue
                .1
                .slide(pane, window, ease, crate::motion::SLIDE_LG, 0.)
        } else {
            pane
        }
    }

    /// While dragging a tab over the content area, the right half is a drop zone for split view (Arc's split gesture).
    pub(super) fn render_split_drop_zone(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let from = self.tab_drag.tab?;
        let into = self.active;
        if from == into
            || self.tabs.get(from).is_none_or(Tab::is_split)
            || self.tabs[into].is_split()
        {
            return None;
        }
        let title = self.tabs[from].view().read(cx).tab_title();
        Some(
            div()
                .id("split-drop-zone")
                .absolute()
                .top(if Self::horizontal_tabs(cx) {
                    theme::h_bar() + theme::h_bar()
                } else {
                    theme::h_bar()
                })
                .bottom(theme::paper_gap())
                .right(theme::paper_gap())
                .w((self.panes_width_hint() - theme::paper_gap()) / 2.)
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::r_paper())
                .border_2()
                .border_color(theme::signal_line())
                .bg(theme::signal_wash())
                .text_color(theme::text())
                .font_weight(theme::FW_STRONG)
                .child(t!("split.drop_here", name = title).to_string())
                .drag_over::<DraggedTab>(|s, _, _, _| s.border_color(theme::signal()))
                .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                    // The tab may already have moved during the drag; use its current index.
                    let from = this.tab_drag.tab.take().unwrap_or(dragged.ix);
                    this.merge_tabs(from, into, window, cx);
                }))
                .into_any_element(),
        )
    }

    /// Content area width (right of the sidebar), from the last painted viewport width.
    fn panes_width_hint(&self) -> gpui::Pixels {
        self.last_viewport_width - theme::sidebar_width()
    }
}
