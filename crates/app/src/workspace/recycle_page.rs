//! Recycle Bin page. Opened from its row in the sidebar's pinned list; replaces the panes, like Settings.
//! The page itself is in `recycle_bin.rs`; this handles open/close, the top bar, and yielding on navigation.

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, MouseButton, MouseDownEvent, Subscription,
    Window, div, prelude::*, svg,
};
use rust_i18n::t;
use std::sync::Arc;

use super::Workspace;
use super::sidebar::SidebarAction;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::page_filter::FilterPage as _;
use crate::recycle_bin::{RecycleBin, RecycleEvent};
use crate::settings::SettingsStore;
use crate::theme;

pub(super) struct RecyclePage {
    view: Entity<RecycleBin>,
    /// Tab that owns the page.
    pub(super) owner: super::pages::Owner,
    /// "Open folders in Arke" showed it after ending File Explorer's launcher (#285), with the
    /// mark's place in order: a File Explorer window on the Recycle Bin that comes anyway shows
    /// here once (`Workspace::merge_early`). Goes with the page.
    pub(super) early: Option<u64>,
    _events: Subscription,
}

impl Workspace {
    /// Whether the active tab is showing the Recycle Bin.
    pub(super) fn recycle_open(&self) -> bool {
        self.pages
            .recycle
            .as_ref()
            .is_some_and(|p| self.shows(&p.owner))
    }

    /// Switches to the tab that already has it open, otherwise opens it in a new or the current tab.
    pub(super) fn open_recycle(
        &mut self,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.pages.recycle.as_ref().map(|p| p.owner.clone());
        if self.go_to_page(existing.as_ref(), window, cx) {
            return;
        }
        if new_tab {
            self.open_page_tab(window, cx);
        } else {
            self.clear_pages_here();
        }
        self.show_recycle(new_tab, window, cx);
        let view = self.active_view().clone();
        if view.update(cx, |e, _| {
            e.enter_page(arke_core::NavPage::RecycleBin, new_tab)
        }) {
            self.note_navigation(view.entity_id(), cx);
        }
    }

    /// Shows the Recycle Bin page over the active tab (`new_tab`: the tab was opened for it).
    /// The history is the caller's: this only draws the page.
    pub(super) fn show_recycle(
        &mut self,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let view = cx.new(|cx| RecycleBin::new(shell, window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_recycle_event);
        self.pages.recycle = Some(RecyclePage {
            view,
            owner: self.owner_here(new_tab, cx),
            early: None,
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn recycle_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        use gpui::Focusable as _;
        self.pages.recycle.as_ref().map(|p| p.view.focus_handle(cx))
    }

    pub(super) fn close_recycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.pages.recycle.take() {
            self.dismiss_page(&page.owner, window, cx);
        }
    }

    fn on_recycle_event(
        &mut self,
        _: &Entity<RecycleBin>,
        event: &RecycleEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RecycleEvent::Close => self.close_recycle(window, cx),
            RecycleEvent::Changed => self.refresh_disk_space(cx),
            RecycleEvent::OpenFolder(path) => {
                self.close_recycle(window, cx);
                let path = path.clone();
                self.active_view().update(cx, |explorer, cx| {
                    explorer.navigate(path, arke_core::NavKind::New, cx);
                });
            }
        }
    }

    /// Called before paint: closes the page once its tab is gone or has navigated elsewhere.
    pub(super) fn recycle_follow_navigation(&mut self, cx: &App) {
        let Some(page) = &self.pages.recycle else {
            return;
        };
        if !self.owner_alive(&page.owner, cx) {
            self.pages.recycle = None;
        }
    }

    /// Reloads on window activation; another program may have changed the bin. A listing still
    /// running goes on rather than starting over (#660).
    pub(super) fn recycle_refresh(&self, cx: &mut App) {
        if let Some(page) = &self.pages.recycle {
            page.view.update(cx, RecycleBin::refresh);
        }
    }

    /// The Recycle Bin page as the search box's interface sees it, while the active tab shows
    /// it.
    pub(super) fn recycle_filter_page<'a>(
        &'a self,
        cx: &'a App,
    ) -> Option<&'a dyn crate::page_filter::FilterPage> {
        let page = self
            .pages
            .recycle
            .as_ref()
            .filter(|p| self.shows(&p.owner))?;
        Some(page.view.read(cx) as &dyn crate::page_filter::FilterPage)
    }

    #[cfg(test)]
    pub(crate) fn recycle_for_test(&self) -> Option<Entity<RecycleBin>> {
        self.pages.recycle.as_ref().map(|page| page.view.clone())
    }

    #[cfg(test)]
    pub(crate) fn open_recycle_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_recycle(false, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn close_recycle_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_recycle(window, cx);
    }

    /// Pinned-list row for the Recycle Bin. Click opens it here (Ctrl: new tab; middle click: a new tab behind).
    pub(super) fn render_recycle_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = self.recycle_open();
        let menu = vec![
            (
                t!("sidebar.open_in_new_tab").to_string().into(),
                SidebarAction::OpenRecycleInNewTab,
            ),
            (
                t!("sidebar.remove_favorite").to_string().into(),
                SidebarAction::SetRecyclePinned(false),
            ),
        ];
        let row = div()
            .id("open-recycle")
            .a11y(gpui::Role::TreeItem, t!("recycle.title"))
            .aria_selected(open)
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .pl(theme::s_4())
            .pr(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            // Shown in the active tab: marked like the current folder in the tree above.
            .relative()
            .when(open, |d| d.bg(theme::selection()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            // Same width as a tree chevron, so the icon lines up with the folders above.
            .child(div().size(theme::s_20()).flex_none())
            .child(
                svg()
                    .path(Icon::Trash.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pl(theme::s_4())
                    .child(t!("recycle.title").into_owned()),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                this.open_recycle(e.modifiers().control, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.open_page_in_background(super::pages::PageKind::Recycle, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(e.position, menu.clone(), cx);
                }),
            );
        self.nav_row(
            row,
            gpui::SharedString::from("recycle"),
            open,
            || super::sidebar_keys::NavRow {
                depth: 1,
                expanded: None,
                open: std::rc::Rc::new(|this, window, cx| this.open_recycle(false, window, cx)),
                expand: None,
            },
            cx,
        )
        .into_any_element()
    }

    /// Settings changes repaint the workspace, so no notify is needed.
    pub(super) fn set_recycle_pinned(pinned: bool, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.recycle_pinned = pinned, cx));
    }

    /// Recycle Bin page for the content area, or `None` when closed.
    pub(super) fn render_recycle_page(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self
            .pages
            .recycle
            .as_ref()
            .filter(|p| self.shows(&p.owner))?;
        let pinned = SettingsStore::global(cx).read(cx).settings.recycle_pinned;
        // The search box, where a folder's is (#559).
        let search = page.view.read(cx).search_box();
        let top_bar = div()
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_2())
            .pr(theme::s_8())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .px(theme::s_8())
                    .child(
                        svg()
                            .path(Icon::Trash.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .child(t!("recycle.title").into_owned()),
                    ),
            )
            .child(super::drag_area("recycle-drag", cx).flex_1().h_full())
            .children(search.map(crate::page_filter::title_slot))
            .child(super::drag_area("recycle-drag-end", cx).flex_1().h_full())
            // Unpinned from the sidebar: offer to pin it back.
            .when(!pinned, |d| {
                d.child(crate::explorer::ghost_button(
                    "recycle-pin",
                    Icon::Pin,
                    true,
                    t!("sidebar.add_favorite"),
                    |_: &ClickEvent, _: &mut Window, cx: &mut App| Self::set_recycle_pinned(true, cx),
                ))
            })
            .child(crate::explorer::caption_buttons(window));
        Some(
            div()
                .id("recycle-page")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(top_bar)
                .children(self.tab_strip_under_bar(window, cx))
                .child(
                    // Same paper surface as the file list.
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .mr(theme::paper_gap())
                        .mb(theme::paper_gap())
                        .rounded(theme::r_paper())
                        .bg(theme::paper())
                        .shadow(theme::elev_2())
                        .overflow_hidden()
                        .child(page.view.clone()),
                )
                .into_any_element(),
        )
    }
}
