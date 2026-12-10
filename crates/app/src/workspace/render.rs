//! Drawing the window: the frame with the sidebar column, the page or the panes, the overlays over
//! them, and the tabs on top.

use gpui::{
    AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, MouseUpEvent, Window, div,
    prelude::*, px,
};
use rust_i18n::t;

use super::tooltips::note_menu_open;
use super::{
    CompareFolders, DuplicateTab, NewTab, OpenSetupGuide, OpenTerminal, OpenWorkspaces,
    SelectDifferences, ToggleSyncBrowsing, TooltipBelowExt as _, Workspace, drag_area, sidebar,
    tabmove, tabstrip, update_page, welcome,
};
use crate::a11y::A11yExt as _;
use crate::theme::{self, UiFont as _};

impl Render for Workspace {
    #[expect(
        clippy::too_many_lines,
        reason = "the window's element tree reads top to bottom"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        crate::frame_probe::frame_started();
        crate::a11y::sync(window);
        {
            let sidebar = self.sidebar.read(cx);
            sidebar.keys.focused.set(sidebar.focus.is_focused(window));
        }
        // Only the first frame times the start.
        let start_clock = std::mem::take(&mut self.start_clock);
        self.last_viewport_width = window.viewport_size().width;
        self.sync_window_title(window, cx);
        self.publish_api_state(window, cx);
        self.drop_stale_menu();
        note_menu_open(window, self.menu.is_some());
        let sidebar_menu = self.render_sidebar_menu(window, cx);
        // The settings dropdown's list shown last frame draws again after this one: with the rows
        // the page draws now, or not at all once its dropdown (or the page) closed, and its window
        // goes.
        if let Some(popup) = self.dropdown_window.take() {
            App::defer(cx, move |cx| {
                let _ = popup.update(cx, |_, window, _| window.refresh());
            });
        }
        self.after_drag(window, cx);
        self.tab_drag.frame();
        self.sidebar.update(cx, |s, cx| {
            s.favorite_drag.frame();
            s.pin_target.update(window, cx);
        });
        self.tab_layout.borrow_mut().clear();
        self.sync_locks(cx);
        self.sync_panes(cx);
        self.settings_follow_navigation(cx);
        self.recycle_follow_navigation(cx);
        self.home_follow_navigation(cx);
        self.sync_history_pages(cx);
        self.whats_new_follow_navigation(cx);
        Self::whats_new_on_startup(window, cx);
        self.save_session_if_changed(window, cx);
        self.refresh_compare(cx);
        let horizontal = Self::horizontal_tabs(cx);
        // What the sidebar draws from the window, as of this frame: it redraws only if that
        // changed.
        let props = self.sidebar_props(cx);
        self.sidebar.update(cx, |s, cx| s.set_props(props, cx));
        // Left column: title row (window drag area) and sidebar, or the column of icons it
        // collapses to. The sidebar draws itself, as a view of its own.
        let left = div()
            .id("sidebar-column")
            .debug_selector(|| "sidebar-column".to_owned())
            .w(theme::sidebar_width())
            .flex_none()
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .child(self.sidebar.clone());
        let body = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .child(left)
            // Settings and Recycle Bin pages replace the panes; the sidebar stays.
            .child(match self.render_settings_page(window, cx) {
                Some(page) => page,
                None => match self.render_recycle_page(window, cx) {
                    Some(page) => page,
                    None => match self.render_home_page(window, cx) {
                        Some(page) => page,
                        None => {
                            if let Some(page) = self.render_whats_new_page(window, cx) {
                                page
                            } else {
                                self.hand_start_clock(start_clock, cx);
                                self.render_panes(window, cx)
                            }
                        }
                    },
                },
            })
            .children(self.render_sidebar_edge(cx));
        let root = div().id("workspace").key_context("Workspace");
        // Where no place under the pointer takes a drop, the drag card and the cursor of a drag
        // from another program say so.
        crate::explorer::report_nothing(root, crate::explorer::drop_policy::Target::Nothing)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::frame())
            .text_color(theme::text())
            .ui_font()
            .text_size(theme::fs_14())
            // First, so it hears every mouse event before the elements do.
            .child(self.held_buttons.watch())
            .child(self.touch_hold.watch())
            .when(
                self.dividers.panes || self.dividers.sidebar,
                gpui::Styled::cursor_col_resize,
            )
            .when(
                self.sidebar.read(cx).places_divider.is_some(),
                gpui::Styled::cursor_row_resize,
            )
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(|this, _: &DuplicateTab, window, cx| {
                this.duplicate_tab(this.active, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTerminal, _, cx| {
                let view = this.active_view().clone();
                view.update(cx, |e, _| e.open_terminal(&[]));
            }))
            .on_action(cx.listener(Self::new_window))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::focus_next_region))
            .on_action(cx.listener(Self::focus_prev_region))
            .on_action(cx.listener(Self::focus_next_stop))
            .on_action(cx.listener(Self::focus_prev_stop))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                this.peek_pointer_moved(e, cx);
            }))
            .on_action(cx.listener(Self::open_command_palette))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::close_active))
            .on_action(cx.listener(Self::reopen_closed_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(|this, _: &ToggleSyncBrowsing, _, cx| {
                this.toggle_sync(this.active, cx);
            }))
            .on_action(cx.listener(|this, _: &CompareFolders, _, cx| {
                this.toggle_compare(this.active, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectDifferences, _, cx| {
                this.select_differences(this.active, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenWorkspaces, window, cx| {
                this.open_workspaces(window, cx);
            }))
            .on_action(|_: &OpenSetupGuide, window, cx| welcome::open_guide(None, window, cx))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, a: &crate::explorer::FocusComputerSearch, window, cx| {
                this.page_key(window, cx, |e, window, cx| e.focus_computer_search(a, window, cx));
            }))
            .on_action(cx.listener(|this, a: &crate::explorer::FocusSearch, window, cx| {
                this.page_key(window, cx, |e, window, cx| e.focus_search(a, window, cx));
            }))
            .on_action(cx.listener(|this, a: &crate::explorer::FocusFilter, window, cx| {
                // A page with a search box of its own (the Recycle Bin, Home) keeps the key
                // (#559); otherwise the page steps aside for the folder under it (#77).
                if !this.focus_page_search(window, cx) {
                    this.page_key(window, cx, |e, window, cx| e.focus_filter(a, window, cx));
                }
            }))
            .on_action(cx.listener(|this, a: &crate::explorer::FocusPathBar, window, cx| {
                // Home has the path bar too (#479): the key edits it there, and Home stays.
                if let Some(home) = this.home_focus(cx) {
                    let view = this.active_view().clone();
                    view.update(cx, |e, cx| e.edit_path_on_home(home, window, cx));
                    return;
                }
                this.page_key(window, cx, |e, window, cx| e.focus_path_bar(a, window, cx));
            }))
            .on_action(cx.listener(|this, a: &crate::explorer::GoUp, window, cx| {
                this.page_key(window, cx, |e, window, cx| e.go_up(a, window, cx));
            }))
            // Back and forward on a page, as the mouse buttons there: the pane steps through its
            // history, pages included.
            .on_action(cx.listener(|this, a: &crate::explorer::GoBack, window, cx| {
                let view = this.active_view().clone();
                view.update(cx, |e, cx| e.go_back(a, window, cx));
            }))
            .on_action(cx.listener(|this, a: &crate::explorer::GoForward, window, cx| {
                let view = this.active_view().clone();
                view.update(cx, |e, cx| e.go_forward(a, window, cx));
            }))
            .capture_action(cx.listener(|this, _: &crate::explorer::GoBack, window, cx| {
                if Self::across_tabs(cx) {
                    cx.stop_propagation();
                    this.step_timeline(true, window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &crate::explorer::GoForward, window, cx| {
                if Self::across_tabs(cx) {
                    cx.stop_propagation();
                    this.step_timeline(false, window, cx);
                }
            }))
            // Mouse back/forward act on release, like File Explorer and browsers (#497).
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, window, cx| {
                let MouseButton::Navigate(direction) = event.button else {
                    return;
                };
                if crate::press_guard::is_cancel(event) {
                    return;
                }
                let back = direction == gpui::NavigationDirection::Back;
                if Self::across_tabs(cx) {
                    cx.stop_propagation();
                    this.step_timeline(back, window, cx);
                }
            }))
            // A two-finger touchpad swipe anywhere in the window goes back or forward (#70).
            .on_scroll(cx.listener(Self::on_swipe))
            // Mouse back/forward anywhere in the window (the sidebar, the tab list, Home and the
            // other pages) move the active tab; over a list the pane itself handles them (#8).
            .on_mouse_up(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    let view = this.active_view().clone();
                    view.update(cx, |e, cx| e.go_back(&crate::explorer::GoBack, window, cx));
                }),
            )
            .on_mouse_up(
                MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    let view = this.active_view().clone();
                    view.update(cx, |e, cx| {
                        e.go_forward(&crate::explorer::GoForward, window, cx);
                    });
                }),
            )
            // Pressing or releasing Ctrl/Shift/Alt during a drag updates the drop action shown on the drag card.
            .on_modifiers_changed(|_, window, cx| {
                if cx.has_active_drag() {
                    window.refresh();
                }
            })
            .child(body)
            .children(self.render_split_drop_zone(cx))
            // Horizontal tabs: the pin zone floats under the start of the strip, where the pinned
            // tabs are, without moving the tabs.
            .when(horizontal, |d| {
                d.children(self.pin_drop_zone(cx).map(|zone| {
                    // An opaque card under the accent wash, since it covers the panes (and keeps
                    // the drop from reaching what is under it). The strip is under the title row,
                    // right of the sidebar.
                    div()
                        .occlude()
                        .absolute()
                        .top(theme::h_bar() * 2. + theme::s_4())
                        .left(theme::sidebar_width() + theme::s_8())
                        .w(theme::sidebar_full_width() - theme::s_16())
                        .rounded(theme::r_8())
                        .bg(theme::overlay())
                        .shadow(theme::elev_float())
                        .child(zone)
                }))
            })
            .children(self.render_drag_out_watch(cx))
            .children(Self::render_drag_end_watch(cx))
            .children(self.render_tab_drop_watch(cx))
            .children(sidebar_menu)
            .children(welcome::welcome_card(window, cx))
            .children(update_page::update_notice(cx))
            .children(self.dialogs.net())
            .children(self.dialogs.archive_password())
            .children(self.saved.panel())
            .children(self.palette.open.as_ref().map(|(palette, _)| {
                // Ctrl+T: clicking the backdrop closes it.
                let veil = div()
                    .id("palette-veil")
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pt(crate::theme::scaled_px(96.))
                    // A light scrim over the whole window (sidebar and title bar too), like
                    // Quick Look; it occludes so the list underneath shows no hover.
                    .occlude()
                    .bg(theme::scrim())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            this.dismiss_palette(window, cx);
                        }),
                    )
                    // Ctrl+T panel slides down and fades in (with the veil).
                    .child(crate::motion::appear(
                        div().child(palette.clone()),
                        "palette-appear",
                        0.,
                        -crate::motion::SLIDE,
                    ));
                crate::motion::appear(veil, "palette-veil-appear", 0., 0.)
            }))
            // Dismissed: the veil and panel fade out together, inert.
            .children(
                self.palette.closing
                    .as_ref()
                    .filter(|_| self.palette.open.is_none())
                    .map(|ghost| {
                        gpui::AnimationExt::with_animation(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .flex_col()
                                .items_center()
                                .pt(crate::theme::scaled_px(96.))
                                .bg(theme::scrim())
                                .child(crate::motion::inert(div().child(ghost.value.clone()))),
                            ghost.id("palette-leave"),
                            crate::motion::exit(),
                            |el, t| crate::motion::slide_out(el, t, 0., 0.),
                        )
                    }),
            )
            .children(crate::frame_probe::marker())
    }
}

impl Workspace {
    /// Horizontal tabs: tabs on the top row like a browser, caption buttons on the far right.
    /// Tabs on top: the strip under the title row (of the panes, or of the page shown instead).
    pub(super) fn tab_strip_under_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Self::horizontal_tabs(cx).then(|| self.render_tab_strip(window, cx).into_any_element())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the strip's layout, read top to bottom"
    )]
    fn render_tab_strip(&self, _window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The active tab's highlight travels to the new one when it changes (#605).
        let active = self.tabs.get(self.active).map(|t| t.id);
        self.sidebar.read(cx).tabs_glide.target(active.as_ref());
        let tabs: Vec<AnyElement> = (0..self.tabs.len())
            .map(|ix| {
                // Pinned tabs are narrow and don't shrink, like a browser's.
                let pinned = self.tabs[ix].pinned;
                div()
                    .when(pinned, |d| d.w(crate::theme::scaled_px(132.)).flex_none())
                    // Down to a width that keeps the titles apart (#533); past that the strip
                    // scrolls.
                    .when(!pinned, |d| {
                        d.w(crate::theme::scaled_px(200.))
                            .min_w(crate::theme::scaled_px(tabstrip::TAB_MIN_W))
                            .flex_shrink(1.)
                    })
                    .child({
                        let strip_close = self.strip_close_shown(ix);
                        self.sidebar
                            .update(cx, |s, cx| s.render_tab(ix, strip_close, cx))
                    })
                    .into_any_element()
            })
            .collect();
        // The active tab is scrolled into view each time it changes (opened, switched to with keys).
        let scroll = &self.strip.scroll;
        // Again when the strip changes width (the window was made narrower, say).
        let reveal = (self.active, scroll.bounds().size.width);
        if self.strip.revealed.get() != Some(reveal) {
            // Once the tabs were laid out (the first frame after opening has no places yet).
            if scroll.bounds_for_item(self.active).is_some() {
                self.strip.revealed.set(Some(reveal));
                scroll.scroll_to_item(self.active);
            } else if reveal.1 <= px(0.) {
                // Not laid out yet: once more next frame (never in a loop).
                cx.notify();
            }
        }
        // Tabs cut off: scroll buttons at both ends of the tabs say so and step to them (#541).
        let edges = tabstrip::StripEdges::of(scroll);
        div()
            .id("tab-strip")
            .debug_selector(|| "tab-strip".to_owned())
            .relative()
            .child(self.tab_area_recorder(tabmove::AreaPart::Strip))
            .a11y(gpui::Role::TabList, self.tabs_label(cx))
            // Dropping a tab between tabs or on the empty space to the right moves it to the end.
            .on_drop(cx.listener(Self::drop_tab_at_end))
            .h(theme::h_bar())
            .pl(theme::s_8())
            .pr(theme::s_8())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .when(edges.overflow, |d| {
                d.child(Self::strip_scroll_button(false, edges.back, cx))
            })
            // Under the tabs: where the active tab's highlight travels.
            .child(self.sidebar.read(cx).tabs_glide.layer(scroll.clone()))
            // A drag resting at either end scrolls the tabs that way.
            .children(crate::explorer::edge_scroller(
                scroll.clone(),
                crate::explorer::ScrollAxis::Horizontal,
                cx,
            ))
            // Too many tabs to fit: they scroll sideways (the wheel scrolls them too) instead of
            // the last ones being cut off.
            .child(
                div()
                    .id("tab-strip-tabs")
                    .debug_selector(|| "tab-strip-tabs".to_owned())
                    .flex()
                    .items_center()
                    .gap(theme::s_4())
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(scroll)
                    .children(tabs),
            )
            .when(edges.overflow, |d| {
                d.child(Self::strip_scroll_button(true, edges.forward, cx))
            })
            .child({
                let (tip, key) = super::tabs::new_tab_tooltip(cx);
                div()
                    .id("strip-new-tab")
                    .a11y_button(t!("sidebar.new_tab"))
                    .when_some(key, gpui::StatefulInteractiveElement::aria_keyshortcuts)
                    .size(theme::h_ctl())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash_strong()))
                    .child(
                        gpui::svg()
                            .path(crate::assets::Icon::Plus.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.new_tab(&NewTab, window, cx);
                    }))
                    .tooltip_below(tip)
            })
            .child(
                drag_area("strip-drag", cx)
                    .flex_1()
                    .min_w(theme::s_32())
                    .h_full(),
            )
            // The saved workspace this window shows, muted before its button (#269).
            .children(
                self.workspace_label(cx)
                    .map(|label| label.max_w(crate::theme::scaled_px(160.))),
            )
            .child(Self::workspaces_button(cx.entity().downgrade()))
            .child(sidebar::tab_layout_button(true))
            // After the tabs, so it reads their layout of this frame.
            .child(self.strip_watch(edges))
    }
}
