//! The tab list's rows (the strip on top draws them too): a tab, its halves and buttons,
//! the buttons of the Tabs heading, and a tab dropped past the last.

use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Div, MouseButton, MouseDownEvent, Pixels,
    SharedString, Stateful, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::{Sidebar, here_layer, here_look};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{IconButton, IconButtonSize};
use crate::explorer::{TakesDrops as _, kind_icon};
use crate::settings::SettingsStore;
use crate::theme;
use crate::workspace::{DraggedTab, TooltipBelowExt as _, Workspace};

impl Sidebar {
    /// The active tab is scrolled into view in the vertical tab list each time it changes (opened,
    /// switched to with keys), and again when the list changes height. Only as far as needed: a
    /// tab already in view stays where it is. Uses last frame's layout, like the tab strip on top.
    pub(super) fn reveal_tab(&self, active: usize) {
        let scroll = &self.tabs_scroll;
        let reveal = (active, scroll.bounds().size.height);
        if self.tabs_revealed.get() == Some(reveal) || reveal.1 <= px(0.) {
            return;
        }
        if scroll.bounds_for_item(active).is_some() {
            self.tabs_revealed.set(Some(reveal));
            scroll.scroll_to_item(active);
        } else {
            // Just opened, so not laid out yet: once more next frame (the list is drawn, so it
            // will be, and this doesn't repeat).
            self.frame_wanted.set(true);
        }
    }
}

/// Toggles tabs between the sidebar and the top. `horizontal` is the current layout.
pub(in crate::workspace) fn tab_layout_button(horizontal: bool) -> Stateful<Div> {
    use crate::settings::TabLayout;
    let tip = if horizontal {
        t!("sidebar.tabs_to_side")
    } else {
        t!("sidebar.tabs_to_top")
    }
    .to_string();
    IconButton::new(
        "toggle-tab-layout",
        if horizontal {
            Icon::TabsSide
        } else {
            Icon::TabsTop
        },
        tip.clone(),
    )
    .size(IconButtonSize::Compact)
    .icon_color(theme::text_subtle())
    .into_div()
    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        let layout = if horizontal {
            TabLayout::Vertical
        } else {
            TabLayout::Horizontal
        };
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.tab_layout = layout, cx));
    })
    .tooltip_below(tip)
}

impl Workspace {
    /// Height the vertical tab list keeps when the sidebar runs out of room: up to three tabs.
    pub(super) fn tab_list_min_height(tabs: usize) -> Pixels {
        let shown = tabs.min(3) as f32;
        (theme::h_row_side() + theme::s_2()) * shown
    }

    /// Drops a tab onto empty space in the tab strip or list: moves it to the end.
    pub(in crate::workspace) fn drop_tab_at_end(
        &mut self,
        dragged: &DraggedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The tab may already have moved during the drag; use its current index.
        let from = self.tab_drag.tab.take().unwrap_or(dragged.ix);
        let last = self.tabs.len().saturating_sub(1);
        // The tabs after it slide over, and it glides from under the pointer to the end.
        self.tab_drag.tabs.moving();
        if let Some(tab) = self.tabs.get(from) {
            self.tab_drag
                .tabs
                .settle(tab.id, window.mouse_position(), 1.);
        }
        self.move_tab(from, last, cx);
    }
}

impl Sidebar {
    /// "+" in the Tabs heading, beside the workspaces and layout buttons (#301).
    /// It used to be a row of its own above the tabs.
    pub(super) fn new_tab_button(&self, cx: &App) -> Stateful<Div> {
        let (tip, key) = super::super::tabs::new_tab_tooltip(cx);
        IconButton::new("new-tab", Icon::Plus, t!("sidebar.new_tab").into_owned())
            .size(IconButtonSize::Compact)
            .icon_color(theme::text_subtle())
            .into_div()
            .when_some(key, gpui::StatefulInteractiveElement::aria_keyshortcuts)
            .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                this.new_tab(&super::super::NewTab, window, cx);
            }))
            .tooltip_below(tip)
    }

    /// Dual-pane tab: one row split in half, the active half tinted; clicking a half focuses that pane.
    fn tab_halves(
        &self,
        ix: usize,
        active_pane: Option<usize>,
        titles: Vec<SharedString>,
    ) -> Vec<AnyElement> {
        titles
            .into_iter()
            .enumerate()
            .map(|(pane, title)| {
                div()
                    .id(("tab-half", ix * 2 + pane))
                    .flex_1()
                    .min_w_0()
                    .h(theme::h_ctl_sm())
                    .px(theme::s_6())
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .rounded(theme::r_4())
                    .when(active_pane == Some(pane), |d| d.bg(theme::signal_wash()))
                    .child(kind_icon(FileKind::Folder, theme::icon()))
                    .child(div().min_w_0().truncate().child(title))
                    .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.activate_pane(ix, pane, window, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    fn tab_pin_button(&self, ix: usize) -> IconButton {
        IconButton::new(
            ("tab-pin", ix),
            Icon::Pin,
            t!("sidebar.unpin_tab").into_owned(),
        )
        .size(IconButtonSize::Small)
        .icon_color(theme::text_subtle())
        .tooltip(crate::workspace::tooltip(
            t!("sidebar.unpin_tab").to_string(),
        ))
        .on_click(self.on_window(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.toggle_pin(ix, cx);
        }))
    }

    fn tab_close_button(&self, ix: usize) -> IconButton {
        IconButton::new(("tab-close", ix), Icon::Close, t!("sidebar.close_tab").into_owned())
            .size(IconButtonSize::Small)
            .icon_color(theme::text_subtle())
            // Every icon-only button says what it does, as the pin beside it does.
            .tooltip(crate::workspace::tooltip(
                t!("sidebar.close_tab").to_string(),
            ))
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.close_tab(ix, window, cx);
            }))
    }

    /// One tab, in the sidebar's list or on the strip on top (tabs on top: the strip's style,
    /// wider, joined to the paper at the bottom). `strip_close` says the strip shows its close
    /// button (it is the active tab, or under the pointer).
    #[expect(
        clippy::too_many_lines,
        reason = "one tab's look, drag and menu together"
    )]
    pub(in crate::workspace) fn render_tab(
        &self,
        ix: usize,
        strip_close: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tabs = &self.props.tabs;
        let Some(tab) = tabs.rows.get(ix) else {
            return div().into_any_element();
        };
        let active = ix == tabs.active;
        let split = tab.is_split();
        let group = SharedString::from(format!("tab-{ix}"));
        let titles = tab.titles.clone();
        let close_button = self.tab_close_button(ix);
        let horizontal = Workspace::horizontal_tabs(cx);
        // Tabs on top: the close button sits over the end of the tab and takes its room from the
        // title only where it shows (the active tab, the one under the pointer), so the other
        // titles keep it (#533). The title doesn't move, its end is cut sooner.
        let floating_close = horizontal && !tab.pinned;
        let close_shown = floating_close && strip_close;
        // Sidebar tabs follow the density like the other sidebar rows (#438); the top strip's
        // tabs fill its bar and keep their height.
        let row_h = if horizontal {
            theme::h_row()
        } else {
            theme::h_row_side()
        };
        // Keyed by the tab's identity rather than its place: GPUI keeps the hover and tooltip
        // state per id, so a place-based id left a moved tab with the tooltip of the tab that
        // used to sit there.
        let row = div()
            .id(gpui::ElementId::from(("tab", tab.id)))
            .debug_selector(|| format!("tab-{ix}"))
            .group(group.clone())
            .h(if split {
                row_h + theme::s_8()
            } else if tab.pinned {
                // Pinned tabs are a tighter group at the top (compact rows are already as tight).
                theme::h_row_tight().min(row_h)
            } else {
                row_h
            })
            .when(tab.pinned, |d| d.text_size(theme::fs_13()))
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .pl(if split { theme::s_4() } else { theme::s_8() })
            .pr(if close_shown {
                theme::s_6() + super::super::tabstrip::close_room()
            } else {
                theme::s_6()
            })
            .rounded(theme::r_8())
            .cursor_pointer()
            // Slides from the old position after a reorder (the offset is relative).
            .relative()
            // The active tab shares the paper surface with the list.
            .when(active, |d| {
                // Drawn by the tab once its highlight has travelled here (#605).
                let glide = &self.tabs_glide;
                d.when(!glide.moving(), |d| d.child(here_layer()))
                    .child(glide.mark(here_look()))
                    .text_color(theme::text())
            })
            // Asked for again in the background (middle click): fades out from the accent color.
            .when_some(tab.flash, |d, serial| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme::r_8())
                        .with_animation(
                            ("tab-flash", serial as usize),
                            gpui::Animation::new(crate::motion::FLASH),
                            |el, t| el.bg(theme::blend(theme::signal_wash(), theme::clear(), t)),
                        ),
                )
            })
            .when(!active, |d| {
                d.text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
            })
            // Dragging another tab over this one reorders live (workspace/tabdrag.rs); dropping on the right half
            // of the content area opens it side by side. Files dropped on a tab go into its current folder (#32).
            .map(|d| {
                let place = self.tab_drop_place(ix);
                d.children(place.spring_bar(cx)).drop_target(place)
            })
            // A tab let go over the tabs: its slot takes it (`Self::tab_drag_shell`).
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                this.activate(ix, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(move |this, _: &MouseDownEvent, window, cx| {
                    // Pinned tabs don't close by accident; unpin first.
                    if !this.tabs.get(ix).is_some_and(|t| t.pinned) {
                        this.close_tab(ix, window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    let items = this.tab_menu(ix, cx);
                    this.open_sidebar_menu(e.position, items, cx);
                }),
            );
        // Title on the drag preview; both sides for dual pane.
        let drag_title: SharedString = titles
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<_>>()
            .join(" | ")
            .into();
        let workspace = self.workspace.clone();
        let row = row
            .a11y(gpui::Role::Tab, drag_title.clone())
            .aria_selected(active)
            // A tab's title is only the folder's name (cut off in a narrow tab): the full path is
            // on hover, in the sidebar and on the strip alike.
            .when_some(tab.tip.clone(), |d, tip| {
                d.aria_description(tip.clone()).tooltip(crate::workspace::tooltip(tip))
            });
        let row = row.on_drag(
            DraggedTab {
                ix,
                title: drag_title,
            },
            move |dragged, grab, _, cx| {
                let _ = workspace.update(cx, |ws, cx| {
                    ws.note_tabs_origin();
                    ws.tab_drag.tab = Some(dragged.ix);
                    if let Some(tab) = ws.tabs.get(dragged.ix) {
                        ws.tab_drag.tabs.lift(tab.id, grab);
                    }
                    cx.notify();
                });
                cx.new(|_| dragged.clone())
            },
        );
        let row = if split {
            row.children(self.tab_halves(ix, active.then_some(tab.active_pane), titles))
        } else {
            let title = titles.into_iter().next().unwrap_or_default();
            // Home, Settings and Recycle Bin use their own page icon.
            let icon = match tab.page {
                Some(icon) => svg()
                    .path(icon.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted())
                    .into_any_element(),
                None => kind_icon(FileKind::Folder, theme::icon()),
            };
            row.gap(theme::s_8()).child(icon).child(
                div()
                    .debug_selector(move || format!("tab-title-{ix}"))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(title),
            )
        };
        let row = if tab.pinned {
            // Pinned: a pin instead of the close button, always shown; clicking it unpins.
            row.child(self.tab_pin_button(ix))
        } else if floating_close {
            row.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(theme::s_6())
                    .flex()
                    .items_center()
                    // Shown at once where hover styles see the pointer; the title gives way from
                    // the next frame, once the strip saw the pointer there too (`strip_watch`).
                    .when(!close_shown, |d| {
                        d.invisible().group_hover(group, gpui::Styled::visible)
                    })
                    .child(close_button),
            )
        } else {
            row.child(
                // Close button only on the active tab or on hover.
                div()
                    .flex_none()
                    .when(!active, |d| {
                        d.invisible().group_hover(group, gpui::Styled::visible)
                    })
                    .child(close_button),
            )
        };
        let last_pinned = tab.pinned && tabs.rows.get(ix + 1).is_none_or(|t| !t.pinned);
        let shell = self.tab_drag_shell(ix, row);
        if last_pinned && !horizontal && ix + 1 < tabs.rows.len() {
            // A hairline under the pinned group sets it apart from the other tabs.
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(shell)
                .child(
                    div()
                        .h(px(1.))
                        .mx(theme::s_8())
                        .my(theme::s_2())
                        .bg(theme::line()),
                )
                .into_any_element()
        } else {
            shell
        }
    }
}
