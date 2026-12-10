//! The full sidebar's column: the places over the tab list, the line between them that
//! sets their heights, and the lists that scroll on their own.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, Div, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    ScrollHandle, Stateful, div, prelude::*, px,
};
use rust_i18n::t;

use super::Sidebar;
use super::sections::{section_id, section_label, section_rule};
use super::tabs::tab_layout_button;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::drop_policy::Target as DropTarget;
use crate::settings::{SettingsStore, SidebarSection};
use crate::splitter::{DragEnd, Splitter};
use crate::theme;
use crate::workspace::Workspace;
use crate::workspace::tabdrag::PlaceRow;

/// How much more readily the tab list shrinks than the places above it when the sidebar runs out
/// of room (flex shrink factors): it gives way to its minimum before the places shrink.
pub(in crate::workspace) const TABS_GIVE_WAY: f32 = 1000.;

/// `items` in `list`, scrolling on its own inside `frame` (which sets its size). A row cut off by the
/// bottom edge is dimmed, the more of it is hidden the more, so it reads as going on below rather
/// than broken. (A gradient over it can't match the Mica background.)
pub(in crate::workspace) fn scrolling(
    list: Stateful<Div>,
    items: Vec<AnyElement>,
    scroll: &ScrollHandle,
    frame: Div,
) -> Div {
    scrolling_over(None, list, items, scroll, frame)
}

/// [`scrolling`], with `under` drawn before the list, under its rows (the highlight travelling
/// to the current row, [`crate::motion::Glide::layer`]).
fn scrolling_over(
    under: Option<AnyElement>,
    list: Stateful<Div>,
    items: Vec<AnyElement>,
    scroll: &ScrollHandle,
    frame: Div,
) -> Div {
    // Row positions are laid out unscrolled (from the last frame); the edges in those terms follow
    // the current scroll. A row cut off at either edge fades by how much of it is hidden, so the
    // top reads like the bottom instead of a hard cut.
    let top = scroll.bounds().top() - scroll.offset().y;
    let edge = scroll.bounds().bottom() - scroll.offset().y;
    let items = items.into_iter().enumerate().map(|(ix, item)| {
        let cut = scroll.bounds_for_item(ix).and_then(|b| {
            if b.top() < edge && b.bottom() > edge + px(0.5) {
                Some((b.bottom() - edge) / b.size.height)
            } else if b.bottom() > top && b.top() < top - px(0.5) {
                Some((top - b.top()) / b.size.height)
            } else {
                None
            }
        });
        match cut {
            Some(hidden) => {
                let hidden = hidden.clamp(0., 1.);
                div()
                    .flex()
                    .flex_col()
                    .opacity(CUT_ROW_OPACITY.0 + CUT_ROW_OPACITY.1 * (1. - hidden))
                    .child(item)
                    .into_any_element()
            }
            None => item,
        }
    });
    frame.flex().flex_col().children(under).child(
        list.flex_initial()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .children(items),
    )
}

/// Opacity of a row cut off at the bottom of a scrolling list: base plus this much times the
/// visible fraction.
const CUT_ROW_OPACITY: (f32, f32) = (0.2, 0.5);

/// Under the sticky Home row while the places are scrolled down: a hairline with a soft shadow
/// below it, so the tiles and rows read as going on under it rather than starting cut off (on a
/// dark theme the shadow alone hardly shows). It takes no clicks.
fn scroll_shadow() -> AnyElement {
    let shade: gpui::Hsla = theme::scrim().into();
    div()
        .debug_selector(|| "sidebar-scroll-shadow".to_owned())
        .absolute()
        .top_0()
        // The sidebar's whole width, past its padding.
        .left(-theme::s_12())
        .right(-theme::s_8())
        .h(theme::s_8())
        .border_t_1()
        .border_color(theme::line())
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(shade, 0.),
            gpui::linear_color_stop(gpui::Hsla { a: 0., ..shade }, 1.),
        ))
        .into_any_element()
}

impl Sidebar {
    /// The places, then the tabs with their heading (with tabs in the sidebar).
    #[expect(
        clippy::too_many_lines,
        reason = "the places, then the tabs with their heading, read top to bottom"
    )]
    pub(in crate::workspace) fn render_places_and_tabs(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(view) = self.props.view.clone() else {
            return div().id("sidebar");
        };
        self.snap_tile_rows();
        if let Some(row) = self.keys.start_frame() {
            self.reveal_row(row);
        }
        let current = self.here(cx);
        let places = Arc::clone(&view.read(cx).places);
        let (this_pc_collapsed, this_pc_hidden, network_collapsed, network_hidden) = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            (
                settings.is_collapsed(SidebarSection::ThisPc),
                settings.is_hidden(SidebarSection::ThisPc),
                settings.is_collapsed(SidebarSection::Network),
                settings.is_hidden(SidebarSection::Network),
            )
        };
        // Places (pins, This PC, Network) and the vertical tab list each scroll on their own. When
        // they don't both fit, the tab list gives way first, down to three tabs, so opening many
        // tabs doesn't squeeze the places; only then do the places shrink too. The tabs never
        // fall below the fold, where nothing showed they were there. With room to spare, nothing
        // changes: the places take their height and the tabs follow right under them.
        let horizontal = Workspace::horizontal_tabs(cx);
        // The favorites, their list and the Shelf.
        self.favorite_drag
            .tiles
            .frame(self.favorite_drag.pin_dragging);
        self.favorite_drag
            .rows
            .frame(self.favorite_drag.pin_dragging);
        // The current folder's highlight travels to its row (or tile) when it changes (#605).
        self.places_glide.target(current.as_ref());
        let (mut items, favorites_start) = self.render_pins(current.as_deref(), cx);
        // The Shelf's rows, under the favorites unless they are folded (#648) or it is hidden
        // (#323).
        if let Some(start) = favorites_start {
            if !SettingsStore::global(cx)
                .read(cx)
                .settings
                .is_hidden(SidebarSection::Shelf)
            {
                let shelf_rows = self.render_shelf(cx);
                items.extend(
                    shelf_rows
                        .into_iter()
                        .enumerate()
                        .map(|(ix, row)| self.favorite_drag.rows.item(PlaceRow::Shelf(ix), row)),
                );
            }
            self.drop_in(SidebarSection::Favorites, &mut items, start);
        }
        let pins_end = items.len();
        // After the favorites are drawn: whether the current folder is one of them is known.
        if !this_pc_collapsed && !this_pc_hidden {
            self.schedule_follow(current.as_ref(), &places, cx);
        }
        if this_pc_hidden {
            // Hidden (#323): no row of the current folder to scroll to.
            self.here_row.set(None);
        } else {
            if !items.is_empty() {
                items.push(section_rule(section_id(SidebarSection::ThisPc).0));
            }
            items.push(
                self.section_header(SidebarSection::ThisPc, this_pc_collapsed, Vec::new(), cx)
                    .into_any_element(),
            );
            if !this_pc_collapsed {
                let start = items.len();
                self.render_this_pc(&places, current.as_deref(), network_hidden, &mut items, cx);
                self.drop_in(SidebarSection::ThisPc, &mut items, start);
            }
        }
        // Hidden (#387): no heading, rows or add button.
        if !network_hidden {
            self.render_network(
                &places,
                current.as_deref(),
                network_collapsed,
                &mut items,
                cx,
            );
        }
        // Under the favorites, rows move with them: a row more or less in the list moves them all.
        if self.favorite_drag.rows.wanted() {
            let after: Vec<AnyElement> = items.drain(pins_end..).collect();
            items.extend(
                after
                    .into_iter()
                    .enumerate()
                    .map(|(ix, row)| self.favorite_drag.rows.item(PlaceRow::After(ix), row)),
            );
        }
        // The tiles and rows went under the Home row: a shadow there says so.
        let scrolled = self.places_scroll.offset().y < px(-0.5);
        let places = div()
            .id("sidebar-places")
            .flex()
            .flex_col()
            .gap(theme::s_2());
        // The line between the places and the tabs dragged (now, or before): the places take
        // at most that height, as far as the tabs' three rows leave room.
        let split = (!horizontal).then(|| self.places_split(cx)).flatten();
        let places_area = scrolling_over(
            Some(self.places_glide.layer(self.places_scroll.clone())),
            places,
            items,
            &self.places_scroll,
            div()
                .debug_selector(|| "sidebar-places-frame".to_owned())
                // With tabs on top there is nothing below, so the places fill the sidebar.
                .when(horizontal, gpui::Styled::flex_1)
                .when(!horizontal, gpui::Styled::flex_initial)
                // The dragged height is an upper limit: shorter places leave the line right under
                // them (#453), and it goes back down as they grow. Style only, one layout pass.
                .when_some(split, gpui::Styled::max_h)
                // At least two rows stay visible, so it's clear this part scrolls too.
                .min_h(theme::h_row_side() * 2.),
        )
        .relative()
        .when(scrolled, |d| d.child(scroll_shadow()))
        // A drag resting near the top or bottom scrolls the places.
        .children(crate::explorer::edge_scroller(
            self.places_scroll.clone(),
            crate::explorer::ScrollAxis::Vertical,
            cx,
        ))
        // The same scrollbar as the tab list's (#427), in the gutter beside the rows and only
        // while the places don't fit.
        .child(
            crate::scrollbar::scrollbar(self.places_scroll.clone(), Rc::clone(&self.places_bar))
                .right(px(2.) - theme::s_8()),
        );
        let keys_here = self.keys.focused.get();
        let sidebar = div().id("sidebar");
        // Where nothing under the pointer takes a drop in the sidebar, the drop policy says so.
        let sidebar = crate::explorer::report_nothing(sidebar, DropTarget::SidebarSpace)
            .a11y(gpui::Role::Tree, t!("a11y.sidebar"))
            .key_context("Sidebar")
            // Only while the keyboard is here (F6): a click in the sidebar leaves it in the list.
            .when(keys_here, |d| d.track_focus(&self.focus))
            .on_action(self.on_window(Workspace::sidebar_up))
            .on_action(self.on_window(Workspace::sidebar_down))
            .on_action(self.on_window(Workspace::sidebar_first))
            .on_action(self.on_window(Workspace::sidebar_last))
            .on_action(self.on_window(Workspace::sidebar_in))
            .on_action(self.on_window(Workspace::sidebar_out))
            .on_action(self.on_window(Workspace::sidebar_open))
            .on_action(self.on_window(Workspace::sidebar_leave))
            .relative()
            .children(self.pin_out_watch(cx))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pl(theme::s_12())
            .pr(theme::s_8())
            .pb(theme::s_8())
            .gap(theme::s_2())
            // A right click that no row, tab or heading takes (the space below the tabs, between
            // rows, the Network and Tabs headings): shows hidden sections again (#323).
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(|this, e: &MouseDownEvent, _, cx| {
                    let items = Workspace::sidebar_space_menu(cx);
                    this.open_sidebar_menu(e.position, items, cx);
                }),
            )
            .child(places_area);
        if horizontal {
            return sidebar;
        }
        let sidebar = sidebar.child(self.render_places_split(cx));
        let layout = &self.props.tabs.layout;
        // The tabs don't collapse: they are what's open (hiding the whole sidebar makes room).
        // New tab is a button in the heading, so the row it took goes to the tabs (#301).
        let header = div()
            .debug_selector(|| "tabs-header".to_owned())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            // Fixed, so the pin zone taking its place doesn't move the tabs; a row tall in every
            // density, like the other headings.
            .h(theme::h_row_side())
            .child(super::super::tabmove::area_recorder(
                layout,
                super::super::tabmove::AreaPart::ListHead,
            ))
            .map(|d| match self.pin_drop_zone() {
                // Dragging an unpinned tab: the heading turns into the pin zone.
                Some(zone) => d.child(zone.flex_1().min_w_0()),
                None => d
                    // The saved workspace this window shows, muted after the heading (#269). The
                    // line above is the split between the places and the tabs, so no rule here.
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .child(section_label(
                                "tabs-header",
                                Icon::TabsSide,
                                t!("sidebar.tabs"),
                            ))
                            .children(
                                super::super::saved::workspace_label_of(
                                    self.props.workspace_name.clone(),
                                )
                                .map(|label| label.pr(theme::s_8())),
                            ),
                    )
                    .child(self.new_tab_button(cx))
                    .child(Workspace::workspaces_button(self.workspace.clone()))
                    .child(tab_layout_button(false)),
            });
        let sidebar = sidebar.child(header);
        let sidebar = {
            let tabs = &self.props.tabs;
            let active = tabs.rows.get(tabs.active).map(|t| t.id);
            self.tabs_glide.target(active.as_ref());
            let rows: Vec<AnyElement> = (0..tabs.rows.len())
                .map(|ix| self.render_tab(ix, false, cx))
                .collect();
            let tab_count = rows.len();
            self.reveal_tab(tabs.active);
            sidebar.child(
                scrolling_over(
                    Some(self.tabs_glide.layer(self.tabs_scroll.clone())),
                    div()
                        .id("tab-list")
                        .a11y(
                            gpui::Role::TabList,
                            super::super::saved::tabs_label_of(self.props.workspace_name.clone()),
                        )
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        // Dropping in the gaps between tabs moves the tab to the end.
                        .on_drop(self.on_window(Workspace::drop_tab_at_end)),
                    rows,
                    &self.tabs_scroll,
                    // Keeps up to three tabs in view however short the window gets.
                    div()
                        .debug_selector(|| "sidebar-tabs-frame".to_owned())
                        .flex_initial()
                        .flex_shrink(TABS_GIVE_WAY)
                        .min_h(Workspace::tab_list_min_height(tab_count)),
                )
                .relative()
                // A drag resting near the top or bottom scrolls the tabs.
                .children(crate::explorer::edge_scroller(
                    self.tabs_scroll.clone(),
                    crate::explorer::ScrollAxis::Vertical,
                    cx,
                ))
                // The file list's scrollbar (#323), only while the tabs don't fit. It sits in the
                // gutter between the tabs and the sidebar's edge, so it doesn't cover their close
                // buttons.
                .child(
                    crate::scrollbar::scrollbar(
                        self.tabs_scroll.clone(),
                        Rc::clone(&self.tabs_bar),
                    )
                    .right(px(2.) - theme::s_8()),
                ),
            )
        };
        // Dropping in the empty space below the last tab moves it to the end.
        sidebar.child(
            div()
                .id("tab-list-end")
                .debug_selector(|| "tab-list-end".to_owned())
                .relative()
                .child(super::super::tabmove::area_recorder(
                    &self.props.tabs.layout,
                    super::super::tabmove::AreaPart::ListEnd,
                ))
                .flex_1()
                .min_h(theme::s_32())
                .on_drop(self.on_window(Workspace::drop_tab_at_end)),
        )
    }

    /// The places' height set by dragging the line above the tabs: while dragged, else as saved.
    /// `None`: the room is shared by itself.
    fn places_split(&self, cx: &mut App) -> Option<Pixels> {
        if let Some((_, _, height)) = self.places_divider {
            return Some(height);
        }
        let saved = SettingsStore::global(cx).read(cx).settings.sidebar_split;
        (saved > 0.).then(|| px(saved * theme::scale_pct() as f32 / 100.))
    }

    /// The line between the places and the tabs (vertical tabs): dragged, it sets how tall the
    /// places are, as the pinned tabs' line in Firefox does; double-clicked, the room is shared
    /// by itself again. Always a faint line, so it can be found; brighter under the mouse.
    fn render_places_split(&self, cx: &mut Context<Self>) -> AnyElement {
        // Easy to take hold of: the whole strip, not only the line drawn in it.
        let hit = div().flex_none().h(px(9.)).flex().items_center();
        let line = div()
            .w_full()
            .mx(theme::s_8())
            .h(px(2.))
            .rounded(theme::R_FULL)
            .bg(theme::line());
        Splitter::new("sidebar-split", gpui::CursorStyle::ResizeRow)
            .round(true)
            .dragging(self.places_divider.is_some())
            .on_start(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                let height = this.places_scroll.bounds().size.height;
                this.places_divider = Some((e.position.y, height, height));
                cx.notify();
            }))
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.places_divider = None;
                SettingsStore::global(cx)
                    .update(cx, |s, cx| s.update(|st| st.sidebar_split = 0., cx));
                cx.notify();
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if let Some((from_y, from_h, _)) = this.places_divider {
                    let height = (from_h + e.position.y - from_y).max(px(0.));
                    this.places_divider = Some((from_y, from_h, height));
                    cx.notify();
                }
            }))
            .on_end(self.on_window(|this, _: &DragEnd, _, cx| this.finish_split_drag(cx)))
            .render(hit, line)
            .into_any_element()
    }
}
