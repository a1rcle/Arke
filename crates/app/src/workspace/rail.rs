//! The collapsed sidebar (#91, #122): a narrow column of icons, toggled with Ctrl+B or the button at
//! its top. Home, the quick access folders, the pinned folders, the Recycle Bin and the Shelf, the
//! drives (as their letters), the vertical tabs and Settings stay one click away, with their names
//! on hover.
//!
//! Resting the pointer on the column opens the full sidebar over the content until the pointer
//! leaves it, like a browser's collapsed vertical tabs (right click the column to turn that off).
//! Clicking the Shelf opens it the same way, since its items need the full width.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, MouseButton, MouseDownEvent, MouseMoveEvent,
    Window, deferred, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::sidebar::{Sidebar, SidebarAction, display_name};
use super::{NewTab, ToggleSidebar, TooltipBelowExt as _, Workspace};

/// The full sidebar opened over the collapsed one: whether it is open, the hover changes that
/// open and close it after a rest, and the copy fading out once it closed. Only this module reads
/// or changes it; the rest of the window asks [`Peek::is_open`].
#[derive(Default)]
pub(super) struct Peek {
    /// The collapsed sidebar is open over the content (pointer resting on it, or the Shelf
    /// clicked in it).
    open: bool,
    /// Bumped by every hover change, so a pending open or close that is no longer wanted drops.
    hover: u64,
    /// A close is pending (the pointer left the open sidebar).
    closing: bool,
    /// The open-over-the-content sidebar just closed and fades out (serial, for the animation id).
    ghost: Option<u64>,
    ghost_task: Option<gpui::Task<()>>,
}

impl Peek {
    /// The full sidebar is open over the collapsed one.
    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    /// A hover change: a pending open or close from before it drops. Returns the change's
    /// ticket, which a pending open or close checks with [`Self::is_current`].
    const fn bump(&mut self) -> u64 {
        self.hover += 1;
        self.hover
    }

    /// No hover change came after the one that gave `ticket`.
    const fn is_current(&self, ticket: u64) -> bool {
        self.hover == ticket
    }
}

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::drop_policy::{Role, Target as DropTarget};
use crate::explorer::{DropPlace, Explorer, TakesDrops as _, kind_icon};
use crate::settings::{SettingsStore, SidebarSection};
use crate::shell::PlaceKind;
use crate::theme;
use arke_core::filetype::FileKind;

/// Side of a rail button.
const BUTTON: f32 = 36.;

/// Height of `n` buttons stacked with their gaps.
fn buttons_h(n: f32) -> gpui::Pixels {
    px(BUTTON) * n + theme::s_2() * (n - 1.).max(0.)
}
/// How long the pointer must rest, still, on the column before the full sidebar opens over the
/// content. Moving restarts it and a click cancels it: someone heading for a drive or a tab gets
/// there and clicks without the sidebar opening under the pointer.
const PEEK_OPEN: Duration = Duration::from_millis(500);
/// How long the pointer can be outside the open sidebar before it closes (a slip past its edge
/// doesn't close it).
const PEEK_CLOSE: Duration = Duration::from_millis(200);

/// One square button of the rail: an icon, its name on hover.
fn rail_button(
    id: impl Into<ElementId>,
    icon: AnyElement,
    label: &str,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    rail_button_tip(id, icon, label, label.to_owned(), selected)
}

/// One square button of the rail with a custom hover tooltip (e.g. including a shortcut).
fn rail_button_tip(
    id: impl Into<ElementId>,
    icon: AnyElement,
    label: &str,
    tip: String,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector({
            let label = label.to_owned();
            move || format!("rail {label}")
        })
        .a11y_button(label.to_owned())
        .aria_selected(selected)
        .relative()
        .size(px(BUTTON))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .cursor_pointer()
        .when(selected, |d| d.bg(theme::selection()))
        .when(!selected, |d| d.hover(|s| s.bg(theme::wash())))
        .child(icon)
        .tooltip(crate::workspace::tooltip(tip))
}

fn icon(icon: Icon, selected: bool) -> AnyElement {
    svg()
        .path(icon.path())
        .size(theme::icon())
        .flex_none()
        .text_color(if selected {
            theme::text()
        } else {
            theme::text_muted()
        })
        .into_any_element()
}

/// A thin line between groups of buttons.
fn divider() -> AnyElement {
    div()
        .flex_none()
        .w(crate::theme::scaled_px(24.))
        .h(px(1.))
        .my(theme::s_4())
        .bg(theme::line())
        .into_any_element()
}

/// "C:" for `C:\`; the root's own text otherwise.
fn drive_letter(root: &Path) -> String {
    let text = root.to_string_lossy();
    text.trim_end_matches('\\').to_owned()
}

impl Workspace {
    /// Ctrl+B or the sidebar button: the setting is kept, so the next window starts the same way.
    pub(super) fn toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let peeking = self
            .sidebar
            .update(cx, |s, _| std::mem::take(&mut s.peek.open));
        let collapsing = !theme::sidebar_collapsed();
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.sidebar_collapsed = collapsing, cx);
        });
        self.slide_sidebar(collapsing, peeking, cx);
    }

    /// The column takes its new width at once, so the panes beside it are laid out once, in their
    /// final size, and nothing waits on the motion. Only the full sidebar moves: collapsing, it
    /// slides back into the column of icons as it fades (drawn over the content, inert, for
    /// `motion::EXIT`); expanding, it slides out from there (`motion::ease_out_soft` over
    /// `motion::BASE`, styled in place, so it takes clicks throughout). Expanding the
    /// sidebar that was already open over the content leaves it where it is. Instant with Windows
    /// animations off.
    fn slide_sidebar(&mut self, collapsing: bool, peeking: bool, cx: &mut Context<Self>) {
        if collapsing {
            self.fade_out_peek(cx);
        } else if !peeking {
            self.sidebar.update(cx, |s, _| s.expand_cue.fire());
        }
        cx.notify();
    }

    /// How far the full sidebar travels sliding into or out of the column of icons: from its own
    /// right edge to the column's.
    pub(super) fn drawer_travel() -> f32 {
        f32::from(theme::sidebar_full_width() - theme::rail_w())
    }

    /// The button that collapses or expands the sidebar of window `ws`.
    pub(super) fn sidebar_toggle(ws: gpui::WeakEntity<Self>) -> gpui::Stateful<gpui::Div> {
        let label = if theme::sidebar_collapsed() {
            t!("sidebar.expand")
        } else {
            t!("sidebar.collapse")
        }
        .into_owned();
        div()
            .id("sidebar-toggle")
            .debug_selector(|| "sidebar-toggle".to_owned())
            .a11y_button(label.clone())
            .aria_keyshortcuts("Ctrl+B")
            .size(theme::h_ctl())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash_strong()))
            .child(icon(Icon::Sidebar, false))
            // Below the button like Back and Forward beside it, not at the mouse (#246).
            .tooltip_below(format!("{label} (Ctrl+B)"))
            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = ws.update(cx, |this, cx| {
                    this.toggle_sidebar(&ToggleSidebar, window, cx);
                });
            })
    }

    /// The pointer entered, moved over or left the column: open the full sidebar over the content
    /// once it has rested there, still, for a moment (when that is on). Moving again, clicking or
    /// leaving before then cancels it.
    fn rail_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        let ticket = self.sidebar.update(cx, |s, _| s.peek.bump());
        if !hovered
            || self.sidebar.read(cx).peek.open
            || !SettingsStore::global(cx).read(cx).settings.sidebar_peek
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PEEK_OPEN).await;
            let _ = this.update(cx, |this, cx| {
                if this.sidebar.read(cx).peek.is_current(ticket) && theme::sidebar_collapsed() {
                    this.sidebar.update(cx, |s, _| s.peek.open = true);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pointer moved anywhere in the window: past the open sidebar's edge it closes after a
    /// moment; back over it, it stays.
    pub(super) fn peek_pointer_moved(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.sidebar.read(cx).peek.open {
            return;
        }
        // A favorite being dragged out of it to be removed: it stays until the drag ends.
        let outside = e.position.x > theme::sidebar_full_width()
            && !self.sidebar.read(cx).favorite_drag.pin_dragging;
        if !outside {
            // Cancels a pending close.
            self.sidebar.update(cx, |s, _| s.peek.bump());
            return;
        }
        if self.sidebar.read(cx).peek.closing {
            return;
        }
        self.sidebar.update(cx, |s, _| s.peek.closing = true);
        let ticket = self.sidebar.update(cx, |s, _| s.peek.bump());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PEEK_CLOSE).await;
            let _ = this.update(cx, |this, cx| {
                this.sidebar.update(cx, |s, _| s.peek.closing = false);
                if this.sidebar.read(cx).peek.is_current(ticket) {
                    this.sidebar.update(cx, |s, _| s.peek.open = false);
                    this.fade_out_peek(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The full sidebar went away (the pointer left the one open over the content, or Ctrl+B
    /// collapsed it): draw it sliding back into the column of icons as it fades, for
    /// `motion::EXIT`.
    fn fade_out_peek(&mut self, cx: &mut Context<Self>) {
        if !crate::motion::enabled() {
            return;
        }
        let serial = self.sidebar.read(cx).peek.ghost.unwrap_or(0) + 1;
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(crate::motion::EXIT + Duration::from_millis(20))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sidebar.read(cx).peek.ghost == Some(serial) {
                    this.sidebar.update(cx, |s, _| s.peek.ghost = None);
                    cx.notify();
                }
            });
        });
        self.sidebar.update(cx, |s, _| {
            s.peek.ghost = Some(serial);
            s.peek.ghost_task = Some(task);
        });
    }

    /// Right click on the column: turn opening on hover on or off.
    pub(super) fn set_sidebar_peek(on: bool, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_peek = on, cx));
    }
}

/// The column of icons, the full sidebar opened over it, and the title row of the full sidebar:
/// drawn by the sidebar, what they do to the window going through [`Sidebar::on_window`].
impl Sidebar {
    /// Vertical tabs: the sidebar top row has the Arke mark, then back, forward and refresh for the
    /// active pane (like Arc); the rest is window drag area. The mark sits on the sidebar's icon
    /// column; no name, since the taskbar and Alt+Tab already show it.
    pub(super) fn render_brand_row(&self, cx: &App) -> Option<gpui::Div> {
        use crate::explorer::{GoBack, GoForward, Refresh, ghost_button, ghost_button_signal};
        let view = self.props.view.clone()?;
        let (can_back, can_forward, can_refresh) = view.read(cx).nav_state();
        // With animations off, a refresh that just landed tints the button instead (#612).
        let refreshed = view.read(cx).refresh_tinted();
        let nav = move |run: fn(&mut Explorer, &mut Window, &mut Context<Explorer>)| {
            let view = view.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |e, cx| run(e, window, cx));
            }
        };
        let props = &self.props;
        let (back_tip, forward_tip) = props.nav_tips.clone();
        Some(
            div()
                .w(theme::sidebar_full_width())
                .h(theme::h_bar())
                .flex_none()
                .flex()
                .items_center()
                .gap(theme::s_2())
                // Same left edge as the sidebar items below.
                .pl(theme::s_12())
                .child(crate::brand::sidebar_mark())
                .child(
                    if props.settings_open
                        || props.whats_new_open
                        || ((props.recycle_open || props.home_open) && !can_back)
                    {
                        // With Settings open, or a page with nothing before it, back closes the
                        // page and shows the folder under it. Home and the Recycle Bin with a
                        // history before them step through it like any other location.
                        ghost_button(
                            "back",
                            Icon::ArrowLeft,
                            true,
                            t!("nav.back"),
                            self.on_window(|this, _: &ClickEvent, window, cx| {
                                this.close_settings(
                                    &super::settings_panel::CloseSettings,
                                    window,
                                    cx,
                                );
                                this.close_recycle(window, cx);
                                this.close_home(window, cx);
                                this.close_whats_new(window, cx);
                            }),
                        )
                        .into_any_element()
                    } else {
                        // Hovering here during a drag goes back after a countdown, an escape hatch
                        // for a wrong spring-open.
                        div()
                            .on_mouse_down(MouseButton::Right, self.history_menu(true))
                            .child(crate::spring::back_target(
                                "sidebar",
                                crate::spring::Target::Workspace(self.workspace.clone()),
                                can_back,
                                ghost_button(
                                    "back",
                                    Icon::ArrowLeft,
                                    can_back,
                                    back_tip,
                                    nav(|e, w, cx| e.go_back(&GoBack, w, cx)),
                                ),
                                cx,
                            ))
                            .into_any_element()
                    },
                )
                .child(
                    div()
                        .on_mouse_down(MouseButton::Right, self.history_menu(false))
                        .child(ghost_button(
                            "forward",
                            Icon::ArrowRight,
                            can_forward,
                            forward_tip,
                            nav(|e, w, cx| e.go_forward(&GoForward, w, cx)),
                        )),
                )
                .child(ghost_button_signal(
                    "refresh",
                    Icon::Refresh,
                    refreshed,
                    can_refresh,
                    t!("nav.refresh"),
                    nav(|e, w, cx| e.refresh(&Refresh, w, cx)),
                ))
                .child(
                    super::drag_area_of("brand", self.workspace.clone())
                        .h_full()
                        .flex_1()
                        .min_w_0(),
                )
                .child(
                    div()
                        .pr(theme::s_8())
                        .child(Workspace::sidebar_toggle(self.workspace.clone())),
                ),
        )
    }

    /// Right click on a back or forward button outside the panes: lists the active pane's
    /// folders.
    fn history_menu(
        &self,
        back: bool,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        self.on_window(move |this, e: &MouseDownEvent, _, cx| {
            let view = this.active_view().clone();
            this.open_history_menu(&view, back, e.position, cx);
        })
    }

    /// The collapsed sidebar.
    pub(super) fn render_rail(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let horizontal = Workspace::horizontal_tabs(cx);
        let home_open = self.props.home_open;
        let settings_open = self.props.settings_open;
        let peek = SettingsStore::global(cx).read(cx).settings.sidebar_peek;
        // Hidden sections (#323) leave the rail as they leave the full sidebar.
        let hidden = |section| super::sidebar::section_hidden(section, cx);
        let (home_hidden, this_pc_hidden) =
            (hidden(SidebarSection::Home), hidden(SidebarSection::ThisPc));
        let mut places = self.rail_tiles(cx);
        if !places.is_empty() {
            places.push(divider());
        }
        places.extend(self.rail_pins(cx));
        let drives = if this_pc_hidden {
            Vec::new()
        } else {
            self.rail_drives(cx)
        };
        if !drives.is_empty() {
            places.push(divider());
            places.extend(drives);
        }
        let tabs: Vec<AnyElement> = if horizontal {
            Vec::new()
        } else {
            (0..self.props.tabs.rows.len())
                .map(|ix| self.rail_tab(ix))
                .collect()
        };
        let menu = vec![(
            if peek {
                t!("sidebar.peek_off")
            } else {
                t!("sidebar.peek_on")
            }
            .into_owned()
            .into(),
            SidebarAction::SetSidebarPeek(!peek),
        )];
        div()
            .id("sidebar-rail")
            .debug_selector(|| "sidebar-rail".to_owned())
            .a11y(gpui::Role::Navigation, t!("a11y.sidebar"))
            .w(theme::rail_w())
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(theme::s_2())
            // The last button's bottom lines up with the paper's.
            .pb(theme::paper_gap())
            .on_hover(self.on_window(|this, hovered: &bool, _, cx| {
                this.rail_hovered(*hovered, cx);
            }))
            // The rest starts over with every move; a press is a pick, not a rest.
            .on_mouse_move(self.on_window(|this, _: &gpui::MouseMoveEvent, _, cx| {
                this.rail_hovered(true, cx);
            }))
            // Heard before the button under the pointer takes the press.
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, _| {
                this.peek.bump();
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(e.position, menu.clone(), cx);
                }),
            )
            // The toggle sits where the title row is.
            .child(
                div()
                    .h(theme::h_bar())
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(Workspace::sidebar_toggle(self.workspace.clone())),
            )
            // Back and forward, which the full sidebar has in its title row.
            .children(self.rail_nav(cx))
            .when(!home_hidden, |d| d.child(self.rail_home(home_open)))
            // Places and tabs each scroll on their own when the window is short, like the full
            // sidebar.
            .child(super::sidebar::scrolling(
                div()
                    .id("rail-places")
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::s_2()),
                places,
                &self.rail_places_scroll,
                div().w_full().flex_initial().min_h(buttons_h(2.)),
            ))
            .when(!horizontal, |d| {
                d.children(self.rail_tab_list(tabs, &self.rail_tabs_scroll, cx))
            })
            .child(div().flex_1().min_h(theme::s_8()))
            .child(self.rail_settings(settings_open, cx))
    }

    /// Home: open (Ctrl: in a new tab); while it is shown it stays, closing no tab (#581).
    fn rail_home(&self, home_open: bool) -> AnyElement {
        rail_button(
            "rail-home",
            icon(Icon::KfHome, home_open),
            &t!("home.title"),
            home_open,
        )
        .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
            this.open_home(e.modifiers().control, window, cx);
        }))
        .on_mouse_down(
            MouseButton::Middle,
            self.on_window(|this, _: &MouseDownEvent, window, cx| {
                this.open_page_in_background(super::pages::PageKind::Home, window, cx);
            }),
        )
        .into_any_element()
    }

    /// Settings, with a dot for a new version where the full sidebar shows "Update available".
    fn rail_settings(&self, settings_open: bool, cx: &App) -> AnyElement {
        rail_button(
            "rail-settings",
            icon(Icon::Settings, settings_open),
            &t!("settings.title"),
            settings_open,
        )
        .children(update_dot(cx))
        .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
            if settings_open {
                this.close_settings(&super::settings_panel::CloseSettings, window, cx);
            } else {
                this.open_settings(&super::settings_panel::OpenSettings, window, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Middle,
            self.on_window(|this, _: &MouseDownEvent, window, cx| {
                this.open_page_in_background(super::pages::PageKind::Settings, window, cx);
            }),
        )
        .into_any_element()
    }

    /// The vertical tabs (scrolling on their own) and the New tab button.
    fn rail_tab_list(
        &self,
        tabs: Vec<AnyElement>,
        scroll: &gpui::ScrollHandle,
        cx: &App,
    ) -> [AnyElement; 3] {
        // Up to two tabs stay in view however short the window gets; one tab keeps only its own
        // height, leaving the rest to the places above.
        let keep = tabs.len().clamp(1, 2) as f32;
        [
            divider(),
            super::sidebar::scrolling(
                div()
                    .id("rail-tabs")
                    .a11y(gpui::Role::TabList, t!("sidebar.tabs"))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::s_2()),
                tabs,
                scroll,
                div()
                    .w_full()
                    .flex_initial()
                    .flex_shrink(super::sidebar::TABS_GIVE_WAY)
                    .min_h(buttons_h(keep)),
            )
            .into_any_element(),
            {
                let (tip, key) = super::tabs::new_tab_tooltip(cx);
                rail_button_tip(
                    "rail-new-tab",
                    icon(Icon::Plus, false),
                    &t!("sidebar.new_tab"),
                    tip,
                    false,
                )
                .when_some(key, gpui::StatefulInteractiveElement::aria_keyshortcuts)
                .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                    this.new_tab(&NewTab, window, cx);
                }))
                .into_any_element()
            },
        ]
    }

    /// The quick access folders, the current one lit. Those the full sidebar draws as tiles go
    /// with Favorites when it is hidden (#323, #463); hiding Home leaves them.
    fn rail_tiles(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let current = self.here(cx);
        let list_hidden = super::sidebar::section_hidden(SidebarSection::Favorites, cx);
        let favorites = if list_hidden {
            Vec::new()
        } else {
            self.favorites(cx)
        };
        favorites
            .into_iter()
            .enumerate()
            .map(|(ix, (path, label, kf_icon))| {
                let here = current.as_deref() == Some(path.as_path());
                let tint = crate::assets::tinted(
                    kf_icon,
                    theme::icon(),
                    if here {
                        theme::signal()
                    } else {
                        theme::text_muted()
                    },
                );
                self.rail_folder(
                    ("rail-tile", ix),
                    tint.into_any_element(),
                    &label,
                    path,
                    here,
                    cx,
                )
            })
            .collect()
    }

    /// A button that opens a folder here (middle click: in a new tab). Files dropped on it go
    /// into the folder, and a drag resting on it opens it, as the drop policy says.
    fn rail_folder(
        &self,
        id: impl Into<ElementId>,
        icon_el: AnyElement,
        label: &str,
        path: PathBuf,
        here: bool,
        cx: &App,
    ) -> AnyElement {
        let place = DropPlace::folder(
            path.as_path(),
            Role::Rail,
            Workspace::tab_target(&self.workspace),
        )
        .key(format!("rail:{}", path.display()));
        let (open, background) = (path.clone(), path);
        rail_button(id, icon_el, label, here)
            .children(place.spring_bar(cx))
            .drop_target(place)
            .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                this.open_clicked(open.clone(), e.modifiers(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(move |this, e: &MouseDownEvent, window, cx| {
                    this.open_middle_clicked(background.clone(), e.modifiers, window, cx);
                }),
            )
            .into_any_element()
    }

    /// The pinned list: pinned folders, then the Recycle Bin (when pinned) and the Shelf. With
    /// Favorites hidden (#323) only the Shelf stays, as in the full sidebar, unless it is hidden
    /// too.
    fn rail_pins(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // Named first, with the settings borrowed rather than the names copied on every frame:
        // drawing the buttons needs `cx` to itself.
        let hidden_shelf = SettingsStore::global(cx)
            .read(cx)
            .settings
            .is_hidden(SidebarSection::Shelf);
        let (pinned, recycle_pinned): (Vec<(PathBuf, String)>, bool) = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            if settings.is_hidden(SidebarSection::Favorites) {
                (Vec::new(), false)
            } else {
                // A favorite's own name (#259) shows here too.
                let named = settings
                    .pinned
                    .iter()
                    .map(|path| {
                        let label = settings
                            .favorite_names
                            .get(&crate::place_names::key(path))
                            .cloned()
                            .unwrap_or_else(|| display_name(path));
                        (path.clone(), label)
                    })
                    .collect();
                (named, settings.recycle_pinned)
            }
        };
        let current = self.here(cx);
        let mut out = Vec::new();
        for (ix, (path, label)) in pinned.into_iter().enumerate() {
            let here = current.as_deref() == Some(path.as_path());
            out.push(self.rail_folder(
                ("rail-pin", ix),
                kind_icon(FileKind::Folder, theme::icon()),
                &label,
                path,
                here,
                cx,
            ));
        }
        if recycle_pinned {
            let open = self.props.recycle_open;
            out.push(
                rail_button(
                    "rail-recycle",
                    icon(Icon::Trash, open),
                    &t!("recycle.title"),
                    open,
                )
                // Files dropped on it are recycled (Shift: deleted permanently).
                .drop_target(DropPlace::new(
                    DropTarget::RecycleBin,
                    Workspace::tab_target(&self.workspace),
                ))
                .on_click(self.on_window(|this, e: &ClickEvent, window, cx| {
                    this.open_recycle(e.modifiers().control, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    self.on_window(|this, _: &MouseDownEvent, window, cx| {
                        this.open_page_in_background(super::pages::PageKind::Recycle, window, cx);
                    }),
                )
                .into_any_element(),
            );
        }
        if !hidden_shelf {
            out.push(self.rail_shelf(cx));
        }
        out
    }

    /// The Shelf: files dropped on it join the shelf; a click opens the full sidebar with the
    /// shelf's items, which need its width.
    fn rail_shelf(&self, cx: &mut App) -> AnyElement {
        let held = crate::shelf::ShelfStore::global(cx).read(cx).shelf().len();
        rail_button(
            "rail-shelf",
            icon(Icon::Shelf, false),
            &t!("shelf.title"),
            false,
        )
        .when(held > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(2.))
                    .right(px(1.))
                    .min_w(crate::theme::scaled_px(14.))
                    .h(crate::theme::scaled_px(14.))
                    .px(crate::theme::scaled_px(3.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::R_FULL)
                    .bg(theme::wash_strong())
                    .text_size(theme::fs_11())
                    .text_color(theme::text_muted())
                    .child(arke_core::format::format_count(held)),
            )
        })
        // Files dropped on it join the shelf.
        .drop_target(Workspace::shelf_drop_place(
            "rail-shelf",
            self.workspace.clone(),
        ))
        .on_click(self.on_window(|this, _: &ClickEvent, _, cx| {
            if !this.sidebar.read(cx).shelf_open {
                this.toggle_shelf(cx);
            }
            this.sidebar.update(cx, |s, _| s.peek.bump());
            this.sidebar.update(cx, |s, _| s.peek.open = true);
            cx.notify();
        }))
        .into_any_element()
    }

    /// The drives, local and network, as their letters.
    fn rail_drives(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let current = self.here(cx);
        let Some(view) = self.props.view.clone() else {
            return Vec::new();
        };
        // Named first, with the places and the names borrowed rather than copied on every frame:
        // drawing the buttons needs `cx` to itself.
        let drives: Vec<(PathBuf, String)> = {
            let names = &SettingsStore::global(cx).read(cx).settings.place_names;
            view.read(cx)
                .places
                .iter()
                .filter(|p| matches!(p.kind, PlaceKind::Drive { .. }))
                .map(|place| {
                    let label = crate::place_names::place_label(names, place);
                    (place.path.clone(), label)
                })
                .collect()
        };
        drives
            .into_iter()
            .enumerate()
            .map(|(ix, (path, label))| {
                let here = current.as_deref() == Some(path.as_path());
                let letter = div()
                    .text_size(theme::fs_12())
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if here {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .child(drive_letter(&path))
                    .into_any_element();
                self.rail_folder(("rail-drive", ix), letter, &label, path, here, cx)
            })
            .collect()
    }

    /// Back and forward for the active tab, dimmed when there is nowhere to go.
    fn rail_nav(&self, cx: &App) -> Option<gpui::Div> {
        use crate::explorer::{GoBack, GoForward};
        let view = self.props.view.clone()?;
        let (can_back, can_forward, _) = view.read(cx).nav_state();
        let button = |id: &'static str, glyph: Icon, label: String, enabled: bool| {
            div()
                .id(id)
                .a11y_button(label.clone())
                .a11y_disabled(!enabled)
                .size(px(BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::r_8())
                .when(enabled, |d| {
                    d.cursor_pointer().hover(|s| s.bg(theme::wash()))
                })
                .child(
                    svg()
                        .path(glyph.path())
                        .size(theme::icon())
                        .text_color(if enabled {
                            theme::text_muted()
                        } else {
                            theme::text_disabled()
                        }),
                )
                .tooltip(crate::workspace::tooltip(label))
        };
        let forward_view = view.clone();
        let (back_tip, forward_tip) = self.props.nav_tips.clone();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(
                    button("rail-back", Icon::ArrowLeft, back_tip, can_back)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |e, cx| e.go_back(&GoBack, window, cx));
                        })
                        .on_mouse_down(MouseButton::Right, self.history_menu(true)),
                )
                .child(
                    button("rail-forward", Icon::ArrowRight, forward_tip, can_forward)
                        .on_click(move |_, window, cx| {
                            forward_view.update(cx, |e, cx| e.go_forward(&GoForward, window, cx));
                        })
                        .on_mouse_down(MouseButton::Right, self.history_menu(false)),
                ),
        )
    }

    /// One vertical tab in the rail: its folder or page icon, its name on hover.
    fn rail_tab(&self, ix: usize) -> AnyElement {
        let tabs = &self.props.tabs;
        let Some(tab) = tabs.rows.get(ix) else {
            return div().into_any_element();
        };
        let active = ix == tabs.active;
        let title = tab.titles.get(tab.active_pane).cloned().unwrap_or_default();
        let icon_el = match tab.page {
            Some(page_icon) => icon(page_icon, active),
            None => kind_icon(FileKind::Folder, theme::icon()),
        };
        rail_button(("rail-tab", ix), icon_el, &title, active)
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                this.activate(ix, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(move |this, _: &MouseDownEvent, window, cx| {
                    // Pinned tabs don't close by accident, as in the full sidebar.
                    if !this.tabs.get(ix).is_some_and(|t| t.pinned) {
                        this.close_tab(ix, window, cx);
                    }
                }),
            )
            .into_any_element()
    }

    /// The full sidebar over the content while the collapsed one is open (painted after the panes,
    /// so it covers them). It slides out from behind the column and back into it when the pointer
    /// leaves (or the sidebar was just collapsed), fading like the other panels over the content.
    pub(super) fn render_peek(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !theme::sidebar_collapsed() {
            return None;
        }
        let frame = || {
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(theme::sidebar_full_width())
        };
        if self.peek.open {
            let body = self.peek_body(cx);
            return Some(
                deferred(
                    frame()
                        .id("sidebar-peek")
                        .debug_selector(|| "sidebar-peek".to_owned())
                        .occlude()
                        // The window's own listener doesn't see moves over this cover: coming back
                        // here must still cancel a pending close.
                        .on_mouse_move(self.on_window(|this, e: &MouseMoveEvent, _, cx| {
                            this.peek_pointer_moved(e, cx);
                        }))
                        .child(Self::peek_entering(body)),
                )
                .with_priority(1)
                .into_any_element(),
            );
        }
        let serial = self.peek.ghost?;
        let body = self.peek_body(cx);
        let travel = Workspace::drawer_travel();
        Some(
            deferred(
                frame()
                    .debug_selector(|| "sidebar-leaving".to_owned())
                    .child(gpui::AnimationExt::with_animation(
                        body,
                        ElementId::NamedInteger("sidebar-peek-out".into(), serial),
                        crate::motion::exit(),
                        move |el, t| crate::motion::slide_out(el, t, -travel, 0.),
                    ))
                    // Inert while it fades: a cover takes the pointer.
                    .child(
                        div()
                            .id("sidebar-peek-cover")
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .occlude(),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// The open-over-the-content sidebar sliding out from behind the column of icons, its right
    /// edge starting at the column's ([`motion::drawer`](crate::motion::drawer)).
    fn peek_entering(body: gpui::Div) -> AnyElement {
        if !crate::motion::enabled() {
            return body.into_any_element();
        }
        let travel = Workspace::drawer_travel();
        gpui::AnimationExt::with_animation(
            body,
            "sidebar-peek-in",
            crate::motion::drawer(),
            move |el, t| crate::motion::slide_in(el, t, -travel, 0.),
        )
        .into_any_element()
    }

    fn peek_body(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::frame_solid())
            .border_r_1()
            .border_color(theme::line())
            .shadow(theme::elev_float())
            .children(self.render_brand_row(cx))
            .children(self.render_home_button(cx))
            .child(self.render_places_and_tabs(cx))
            .child(self.render_sidebar_footer(cx))
    }
}

/// The new-version dot on the Settings button.
fn update_dot(cx: &App) -> Option<AnyElement> {
    crate::update::UpdateState::has_news(cx).then(|| {
        div()
            .absolute()
            .top(crate::theme::scaled_px(6.))
            .right(crate::theme::scaled_px(6.))
            .size(crate::theme::scaled_px(7.))
            .rounded(theme::R_FULL)
            .bg(theme::signal())
            .into_any_element()
    })
}
