//! Window root view: the frame (title row and sidebar) plus the active tab's panes.
//!
//! Layout is a frame with one sheet of paper: the sidebar and top bar are drawn on the frame and the
//! file list is the only paper. The sidebar holds favorite tiles, This PC, then Arc-style vertical tabs.
//!
//! A tab has one or two panes (dual pane, like Arc's split tabs). Each pane is an independent `Explorer`
//! with its own directory service, history and filter. Only the active tab renders; background tabs keep watching.
//!
//! Ctrl+T opens the location palette (`palette.rs`): Enter opens a new tab, Shift+Enter opens a split.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use arke_core::NavKind;
use arke_core::filetype::FileKind;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, KeyBinding, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, SharedString, Subscription, Window,
    WindowAppearance, WindowControlArea, actions, div, prelude::*, px,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::bench::Bench;
use crate::explorer::{Explorer, ExplorerEvent, PaneInfo, Services, StartClock, kind_icon};
use crate::net_dialog::NetDialogKind;
use crate::palette::{Candidate, Command, LocationPalette, PaletteEvent, Source, Target};
use crate::settings::{NewTabAction, SettingsStore, TabLayout};
use crate::shell::WindowRef;
use crate::splitter::{DragEnd, Splitter};
use crate::theme::{self, UiFont as _};

mod backup;
mod dialogs;
mod home_page;
pub(crate) mod menuprefs;
mod nav;
mod pages;
pub(crate) mod pindrop;
mod place_rename;
mod rail;
mod recycle_page;
mod report_page;
mod saved;
mod session_save;
mod settings_panel;
mod shelf_view;
mod shortcuts;
mod sidebar;
pub(crate) mod sidebar_keys;
mod tabdrag;
mod tabghost;
mod tabmove;
mod tabstrip;
// The uninstaller is Windows-only (`crate::uninstall`).
#[cfg(windows)]
mod uninstall_page;
pub(crate) mod update_page;
mod welcome;
pub(crate) mod whats_new_page;
use settings_panel::CloseSettings;
pub(crate) use settings_panel::{OpenSettings, flyout_switch};
pub(crate) use sidebar::{
    DraggedPin, leave_drive_everywhere, reload_places_everywhere, reload_remote_everywhere,
};
pub(crate) use tabmove::MovedTab;

/// The Arke window used last, where folders from other programs open as tabs (#11). gpui has no
/// window order on Windows (`window_stack` is `None` there), so each window records activation.
#[derive(Default)]
pub(crate) struct LastActiveWindow(pub(crate) Option<gpui::AnyWindowHandle>);

impl gpui::Global for LastActiveWindow {}

actions!(
    workspace,
    [
        NewTab,
        /// Another tab on this tab's folder, next to it (the tab menu's "Duplicate", #632).
        DuplicateTab,
        /// A terminal in the current folder, as the menu's "Open in Terminal" with nothing
        /// selected (#632).
        OpenTerminal,
        /// Ctrl+N: another Arke window, on the folder of this tab.
        NewWindow,
        OpenPalette,
        /// Ctrl+Shift+P: the same box, searching commands.
        OpenCommandPalette,
        CloseTab,
        NextTab,
        PrevTab,
        ReopenClosedTab,
        /// Dual pane: browsing in one side repeats in the other (Ctrl+Shift+S).
        ToggleSyncBrowsing,
        /// Dual pane: mark what differs between the two folders (Ctrl+Shift+D).
        CompareFolders,
        /// Dual pane: select the items the comparison marked, in both panes.
        SelectDifferences,
        /// The saved workspaces panel.
        OpenWorkspaces,
        /// Collapses the sidebar to a column of icons, or expands it (Ctrl+B, #91).
        ToggleSidebar,
        /// The setup guide (`workspace/welcome.rs`), again from its first step.
        OpenSetupGuide
    ]
);

/// Closed tabs remembered for Ctrl+Shift+T.
const CLOSED_TABS_MAX: usize = 20;

/// A closed tab: folder of each pane, its index, and which pane was active.
struct ClosedTab {
    paths: Vec<PathBuf>,
    at: usize,
    active_pane: usize,
    ratio: f32,
    pinned: bool,
    synced: bool,
    /// The page the tab showed, which it comes back showing (#660).
    page: Option<ClosedPage>,
}

/// A page a closed tab was showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosedPage {
    Home,
    Settings,
    Recycle,
}

/// Minimum width of each side in dual pane.
fn pane_min() -> gpui::Pixels {
    crate::theme::scaled_px(420.)
}

pub(crate) fn bind_keys(cx: &mut App) {
    settings_panel::bind_keys(cx);
    #[cfg(windows)]
    uninstall_page::bind_keys(cx);
    welcome::bind_keys(cx);
    crate::net_dialog::bind_keys(cx);
    crate::archive_password::bind_keys(cx);
    crate::recycle_bin::bind_keys(cx);
    crate::home::bind_keys(cx);
    crate::page_filter::bind_keys(cx);
    let ctx = Some("Workspace");
    cx.bind_keys([
        KeyBinding::new("ctrl-t", OpenPalette, ctx),
        KeyBinding::new("ctrl-n", NewWindow, ctx),
        KeyBinding::new("ctrl-shift-p", OpenCommandPalette, ctx),
        KeyBinding::new("ctrl-w", CloseTab, ctx),
        KeyBinding::new("ctrl-shift-t", ReopenClosedTab, ctx),
        KeyBinding::new("ctrl-f4", CloseTab, ctx),
        KeyBinding::new("ctrl-tab", NextTab, ctx),
        KeyBinding::new("ctrl-pagedown", NextTab, ctx),
        KeyBinding::new("ctrl-shift-tab", PrevTab, ctx),
        KeyBinding::new("ctrl-pageup", PrevTab, ctx),
        KeyBinding::new("ctrl-shift-s", ToggleSyncBrowsing, ctx),
        KeyBinding::new("ctrl-shift-d", CompareFolders, ctx),
        KeyBinding::new("ctrl-b", ToggleSidebar, ctx),
        KeyBinding::new("f6", sidebar_keys::FocusNextRegion, ctx),
        KeyBinding::new("shift-f6", sidebar_keys::FocusPrevRegion, ctx),
    ]);
    sidebar_keys::bind_keys(cx);
    // The folder keys also work on the pages that cover a tab (Home, Settings, the Recycle Bin,
    // What's new), which step aside for the folder under them (#77).
    for page in ["HomePage", "SettingsPage", "RecycleBin", "WhatsNewPage"] {
        let page = Some(page);
        cx.bind_keys([
            KeyBinding::new("alt-left", crate::explorer::GoBack, page),
            KeyBinding::new("alt-right", crate::explorer::GoForward, page),
            KeyBinding::new("alt-up", crate::explorer::GoUp, page),
            KeyBinding::new("ctrl-l", crate::explorer::FocusPathBar, page),
            KeyBinding::new("alt-d", crate::explorer::FocusPathBar, page),
            KeyBinding::new("ctrl-f", crate::explorer::FocusFilter, page),
            KeyBinding::new("ctrl-shift-f", crate::explorer::FocusSearch, page),
            KeyBinding::new("ctrl-k", crate::explorer::FocusComputerSearch, page),
        ]);
    }
}

struct Pane {
    view: Entity<Explorer>,
    /// Folder this pane last finished opening, to tell what kind of move the next one was
    /// (synchronized browsing repeats it in the other pane).
    last: Option<PathBuf>,
    /// The folder "Open folders in Arke" opened here after ending File Explorer's launcher (#285),
    /// and the mark's place in order ([`next_early_mark`]), until this side moves elsewhere or a
    /// File Explorer window that came anyway used it ([`Workspace::merge_early`]).
    early: Option<(PathBuf, u64)>,
    _subscriptions: [Subscription; 2],
}

struct Tab {
    /// Stable identity across reorders.
    id: u64,
    /// One pane normally, two in dual pane.
    panes: Vec<Pane>,
    active_pane: usize,
    /// Width fraction of the left pane.
    ratio: f32,
    /// Pinned tabs sit at the top of the list (always a prefix of `Workspace::tabs`), look
    /// compact, and middle click, "Close other tabs" and "Close all tabs" leave them open.
    pinned: bool,
    /// Dual pane: synchronized browsing.
    synced: bool,
    /// Dual pane: folder comparison is on (the marks live on each pane).
    compare: Option<saved::CompareState>,
}

impl Tab {
    fn view(&self) -> &Entity<Explorer> {
        &self.panes[self.active_pane].view
    }

    const fn is_split(&self) -> bool {
        self.panes.len() > 1
    }

    /// A tab with one pane.
    fn new(pane: Pane) -> Self {
        Self {
            id: tabdrag::next_tab_id(),
            panes: vec![pane],
            active_pane: 0,
            ratio: 0.5,
            pinned: false,
            synced: false,
            compare: None,
        }
    }
}

thread_local! {
    /// Folder just pinned to the list (tiles were full) and its serial, so the sidebar row flashes
    /// and shows where it went.
    static PIN_FLASH: std::cell::RefCell<Option<(PathBuf, u32)>> =
        const { std::cell::RefCell::new(None) };
    static PIN_FLASH_SERIAL: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Orders the marks "Open folders in Arke" leaves on the tabs it opens early (#285), across windows:
/// a late File Explorer window uses the newest. A count, not a clock.
static EARLY_MARKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The next (newest) early-takeover mark.
fn next_early_mark() -> u64 {
    EARLY_MARKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Flashes this sidebar list row, e.g. after pinning overflowed from the tiles into the list.
pub(crate) fn flash_pin(path: PathBuf) {
    let serial = PIN_FLASH_SERIAL.with(|s| {
        s.set(s.get().wrapping_add(1));
        s.get()
    });
    PIN_FLASH.with(|f| *f.borrow_mut() = Some((path, serial)));
}

/// Animation serial if this row should flash.
pub(crate) fn pin_flash(path: &Path) -> Option<u32> {
    PIN_FLASH.with(|f| {
        f.borrow()
            .as_ref()
            .filter(|(p, _)| p == path)
            .map(|(_, serial)| *serial)
    })
}

/// Where the item at `ix` ends up after moving an item from `from` to `to`.
const fn index_after_move(ix: usize, from: usize, to: usize) -> usize {
    if ix == from {
        to
    } else if from < ix && ix <= to {
        ix - 1
    } else if to <= ix && ix < from {
        ix + 1
    } else {
        ix
    }
}

#[cfg(test)]
mod sign_in_reopen_tests {
    use super::reopen_path_after_sign_in as reopen;
    use std::path::PathBuf;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn fills_in_the_user_that_signed_in() {
        let done = p("http://arke@127.0.0.1:63110");
        assert_eq!(
            reopen(p("http://127.0.0.1:63110/docs/a"), &done),
            p("http://arke@127.0.0.1:63110/docs/a")
        );
        assert_eq!(
            reopen(p("http://127.0.0.1:63110"), &done),
            p("http://arke@127.0.0.1:63110")
        );
        assert_eq!(
            reopen(p("http://other@127.0.0.1:63110/docs"), &done),
            p("http://arke@127.0.0.1:63110/docs")
        );
    }

    #[test]
    fn leaves_everything_else_alone() {
        let done = p("http://arke@127.0.0.1:63110/x");
        for same in [
            "http://arke@127.0.0.1:63110/docs",
            "http://127.0.0.1:63111/docs",
            "https://127.0.0.1:63110/docs",
            "http://example.com:63110/docs",
            r"\\server\share\docs",
            r"C:\docs",
        ] {
            assert_eq!(reopen(p(same), &done), p(same), "{same}");
        }
    }
}

#[cfg(test)]
mod tab_order_tests {
    use super::index_after_move;

    // Check against an actual move: every item's computed index must match.
    #[test]
    fn indices_follow_the_moved_tab() {
        for len in 1..6 {
            for from in 0..len {
                for to in 0..len {
                    let mut order: Vec<usize> = (0..len).collect();
                    let moved = order.remove(from);
                    order.insert(to, moved);
                    for ix in 0..len {
                        assert_eq!(
                            order[index_after_move(ix, from, to)],
                            ix,
                            "len {len} from {from} to {to} ix {ix}"
                        );
                    }
                }
            }
        }
    }
}

/// A tab being dragged. Over another tab it reorders; over the right half of the content area it splits.
#[derive(Clone)]
struct DraggedTab {
    ix: usize,
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Past the window's edge the tab is drawn beside the pointer instead (`tabghost`).
        if tabghost::shown() {
            return div().into_any_element();
        }
        // Over the favorites (the tiles or the list): what dropping there does.
        let pin = pindrop::current(window, cx).map(|_| {
            div()
                .flex()
                .items_center()
                .gap(theme::s_4())
                .pl(theme::s_4())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(
                    gpui::svg()
                        .path(crate::assets::Icon::Pin.path())
                        .size(theme::icon_sm())
                        .text_color(theme::signal()),
                )
                .child(pindrop::action_label())
        });
        div()
            .h(theme::h_row())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(kind_icon(FileKind::Folder, theme::icon()))
            .child(self.title.clone())
            .children(pin)
            .into_any_element()
    }
}

/// What a window does once settings are read ([`Workspace::start_from_settings`]); its tabs aren't
/// saved in the session before that, so the last session isn't overwritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Startup {
    /// Nothing, or done.
    Done,
    /// Opened without a path: go where "New windows open to" says.
    Default,
    /// The first window, opened on a folder before the settings were read: with "Last tabs" the
    /// last session comes back around it.
    AroundAsked,
}

/// The window's dividers being dragged. Each drag starts on its divider's press and ends with
/// the drag; the window shows the resize cursor meanwhile.
#[derive(Default)]
pub(crate) struct Dividers {
    /// Dragging the sidebar edge: the live width is kept in the theme and saved on release.
    pub(crate) sidebar: bool,
    /// The line between the sidebar's places and its tabs is dragged: where the pointer took it
    /// and how tall the places were then (pixels), and how tall they are now.
    pub(super) places: Option<(gpui::Pixels, gpui::Pixels, gpui::Pixels)>,
    /// Dragging the divider between the panes.
    panes: bool,
}

/// The Ctrl+T palette over the window: the one open (and the window's subscription to it), and
/// a dismissed one fading out.
#[derive(Default)]
pub(crate) struct PaletteOverlay {
    pub(crate) open: Option<(Entity<LocationPalette>, Subscription)>,
    /// The dismissed palette fading out (see `motion::Leaving`).
    closing: Option<crate::motion::Leaving<Entity<LocationPalette>>>,
}

pub(crate) struct Workspace {
    services: Services,
    tabs: Vec<Tab>,
    pub(crate) active: usize,
    /// Recently closed tabs, newest last (Ctrl+Shift+T).
    closed: Vec<ClosedTab>,
    /// The sidebar's folder trees: open folders and listed children (`sidebar.rs` keeps it).
    tree: sidebar::Tree,
    /// A tab was just split: the new right pane (its view) slides in from the right as it fades in.
    split_cue: (Option<gpui::EntityId>, crate::motion::Cue),
    sidebar_menu: Option<sidebar::SidebarMenu>,
    /// The window a settings dropdown's list was drawn in last frame, drawn again after this one.
    dropdown_window: Option<gpui::AnyWindowHandle>,
    /// The dividers being dragged: the sidebar's edge, the line above its tabs, the one between
    /// the panes.
    pub(crate) dividers: Dividers,
    /// A tab that flashes once (its id, and a serial so each flash animates anew): the folder a
    /// middle click asked for is already open there.
    tab_flash: Option<(u64, u32)>,
    /// Tabs opened in the background from the active tab's content, as a browser's "opener" run:
    /// the tab they were opened from and the last of them, so the next goes right after it. Cleared
    /// when another tab is shown.
    opener_run: Option<(u64, u64)>,
    /// The Ctrl+T palette, open or fading out.
    pub(crate) palette: PaletteOverlay,
    /// The network sign-in dialog and the archive password dialog (`dialogs.rs` keeps them).
    dialogs: dialogs::Dialogs,
    /// The Workspaces panel and the saved workspace this window shows (`saved.rs` keeps it).
    saved: saved::Saved,
    /// The pages open in this window's tabs: Home, Settings, Recycle Bin, What's new
    /// (`pages.rs` keeps them).
    pages: pages::Pages,
    /// What this window does once settings load.
    startup: Startup,
    /// Where the title row above the panes was laid out (the active pane draws it).
    title_layout: crate::explorer::TitleLayout,
    /// Mouse buttons pressed in this window, to end presses whose release went elsewhere.
    held_buttons: crate::press_guard::HeldButtons,
    /// A finger pressed and held on a touch screen, working as the mouse (#378).
    touch_hold: crate::touch_hold::TouchHold,
    /// The dragged tab beside the pointer once it is outside the window.
    tab_ghost: Option<tabghost::TabGhost>,
    /// The tab or favorite being dragged, and the animation and hit testing that reorder them
    /// (`tabdrag.rs` keeps it).
    tab_drag: tabdrag::TabDrag,
    /// Where the tabs were drawn last, for a tab dropped here from another window.
    tab_layout: Rc<std::cell::RefCell<tabmove::TabLayoutCache>>,
    /// Where dragged folders would be added to the sidebar, as of this frame (`pindrop.rs` keeps
    /// it).
    pin_target: pindrop::PinTarget,
    /// The full sidebar open over the collapsed one (`rail.rs` keeps it).
    peek: rail::Peek,
    sidebar_ui: rail::SidebarUi,
    /// The sidebar has the keyboard (F6, `sidebar_keys`).
    sidebar_focus: gpui::FocusHandle,
    /// Repaint when the shelf changes (any window may change it).
    _shelf: Subscription,
    last_viewport_width: gpui::Pixels,
    /// What the window's title was last set to: it follows the active tab, so it's kept per
    /// window, not per pane.
    window_title: String,
    /// The active tab's shared preview at the last render (split view with the preview on).
    shared_preview: Option<crate::explorer::SharedPreview>,
    _appearance: Subscription,
    /// Rechecks network folders when Arke regains focus.
    _activation: Subscription,
    /// Any key in this window closes the sidebar, tab or history menu, wherever the focus is.
    _menu_keys: Subscription,
    _settings: Subscription,
    /// Back and forward across tabs.
    nav: nav::NavState,
    /// What this window last saved of its tabs and place (`save_session_if_changed`,
    /// `remember_bounds`).
    session: session_save::SessionSave,
    /// Look version this window last rendered ([`theme::look`]).
    look_seen: u32,
    /// How this window's start is timed; handed to the pane its first frame shows.
    start_clock: StartClock,
}

impl Workspace {
    /// Rechecks disk space in every tab's sidebar; each tab has its own place list.
    pub(crate) fn refresh_disk_space(&self, cx: &App) {
        for tab in &self.tabs {
            for pane in &tab.panes {
                pane.view.read(cx).refresh_disk_space();
            }
        }
    }

    pub(crate) fn reload_all_places(&self, cx: &App) {
        for tab in &self.tabs {
            for pane in &tab.panes {
                pane.view.read(cx).reload_places();
            }
        }
    }
}

/// Where to reopen `asked` after signing in at `signed_in`: the same folder, but with the user
/// that signed in when it is on the same server and typed without that user (an address like
/// `http://host/` has no password saved under it, so asking again would never end).
pub(crate) fn reopen_path_after_sign_in(asked: PathBuf, signed_in: &Path) -> PathBuf {
    use arke_core::remote::RemoteUrl;
    let (Some(url), Some(done)) = (
        RemoteUrl::from_path(&asked),
        RemoteUrl::from_path(signed_in),
    ) else {
        return asked;
    };
    if url.scheme != done.scheme
        || url.host != done.host
        || url.port != done.port
        || url.user == done.user
    {
        return asked;
    }
    RemoteUrl {
        user: done.user,
        ..url
    }
    .to_path()
}

/// Actual accent color for the setting; `None` is the default Arke orange.
pub(crate) fn chosen_accent(accent: crate::settings::Accent) -> Option<u32> {
    match accent {
        crate::settings::Accent::Arke => None,
        // Fall back to the default if the system color cannot be read.
        crate::settings::Accent::Windows => crate::platform::sys::system_accent(),
        crate::settings::Accent::Color(color) => Some(color),
    }
}

/// Applies light/dark mode and accent. Mode priority: ARKE_THEME, then settings, then system.
/// With Mica the window frame follows too, so Mica picks up the same color.
pub(crate) fn apply_theme(window: &mut Window, cx: &mut App) {
    let forced = std::env::var("ARKE_THEME")
        .ok()
        .and_then(|v| match v.as_str() {
            "light" => Some(false),
            "dark" => Some(true),
            _ => None,
        });
    let look = SettingsStore::global(cx).read(cx).settings.clone();
    let accent = chosen_accent(look.accent);
    // Before the accent and tint: they are worked out against the dark palette.
    theme::set_dark_gray(look.dark_shade == crate::settings::DarkShade::Gray);
    theme::set_sidebar_collapsed(look.sidebar_collapsed);
    theme::set_accent(accent);
    theme::set_tint(match look.tint {
        crate::settings::Tint::None | crate::settings::Tint::Paper => None,
        crate::settings::Tint::Accent => Some(accent.unwrap_or(theme::ARKE_ACCENT)),
        crate::settings::Tint::Color(color) => Some(color),
    });
    // The sidebar and top bar in the file list's color (#576).
    theme::set_frame_paper(look.tint == crate::settings::Tint::Paper);
    crate::prefs::apply(&look);
    theme::set_font(&look.font);
    theme::set_scale(look.ui_scale);
    theme::set_sidebar_base(look.sidebar_width);
    theme::set_density(look.density);
    theme::set_backdrop(look.background_image.clone().map(|path| {
        (
            path,
            f32::from(look.background_opacity.clamp(5, 100)) / 100.,
        )
    }));
    // Material follows the setting; machines without Mica always get solid (Acrylic included).
    theme::set_mica(look.material != crate::settings::Material::Solid);
    theme::set_acrylic(look.material == crate::settings::Material::Acrylic);
    window.set_background_appearance(if theme::mica() {
        match look.material {
            crate::settings::Material::MicaAlt => gpui::WindowBackgroundAppearance::MicaAltBackdrop,
            crate::settings::Material::Acrylic => gpui::WindowBackgroundAppearance::AcrylicBackdrop,
            crate::settings::Material::Mica | crate::settings::Material::Solid => {
                gpui::WindowBackgroundAppearance::MicaBackdrop
            }
        }
    } else {
        gpui::WindowBackgroundAppearance::Opaque
    });
    let chosen = match SettingsStore::global(cx).read(cx).settings.theme {
        crate::settings::ThemeMode::Light => Some(false),
        crate::settings::ThemeMode::Dark => Some(true),
        crate::settings::ThemeMode::System => None,
    };
    let dark = forced
        .or(chosen)
        .unwrap_or_else(|| is_dark(window.appearance()));
    if dark != theme::is_dark() {
        theme::set_dark(dark);
        window.refresh();
    }
    if theme::mica()
        && let Some(hwnd) = Explorer::owner_from(window)
    {
        crate::platform::sys::set_dark_frame(hwnd, dark);
    }
}

const fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

impl Workspace {
    #[expect(
        clippy::too_many_lines,
        reason = "one initializer per field of the window's state"
    )]
    pub(crate) fn new(
        services: Services,
        start_path: PathBuf,
        start_default: bool,
        restore: Option<crate::settings::Session>,
        bench: Option<Bench>,
        started_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Mode priority: ARKE_THEME (for screenshots and tests), then settings, then system.
        apply_theme(window, cx);
        let appearance =
            cx.observe_window_appearance(window, move |this: &mut Self, window, cx| {
                this.sync_look(window, cx);
                window.refresh();
                cx.notify();
            });
        // Any key closes the sidebar, tab or history menu first: what it does (Ctrl+W, Alt+Left,
        // Backspace) may change the tabs or history the menu's rows point at. Taken before the key
        // is dispatched, so it also works with the focus outside the workspace's elements.
        let this_window = window.window_handle();
        let weak = cx.entity().downgrade();
        let menu_keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != this_window {
                return;
            }
            // Esc during a drag cancels it; spring-opened folders go back to where they were.
            // Taken here, before the list's or a menu's own Esc binding can take the key.
            if event.keystroke.key == "escape" && cx.has_active_drag() {
                crate::explorer::stop_drag(window, cx);
                window.refresh();
                cx.stop_propagation();
                return;
            }
            // The window may be closing; then there is no menu to close.
            let _ = weak.update(cx, |this, cx| {
                if this.sidebar_menu.take().is_some() {
                    cx.notify();
                }
            });
        });
        // On window activation, recheck visible network folders once. No polling; watchers cover the rest.
        let activation = cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if !window.is_window_active() {
                return;
            }
            crate::session::activated(window.window_handle(), cx);
            crate::platform::sys::sync_ui_settings(cx);
            // "Follow Windows" accent: the system color may have just changed.
            this.sync_look(window, cx);
            this.recycle_refresh(cx);
            this.home_refresh(cx);
            // A folder pinned to Quick Access in File Explorer shows up in the favorites (#45).
            let places = this.active_view().read(cx).places.to_vec();
            crate::quick_access::refresh(&this.services.shell, places, cx);
            // Another program may have added or deleted files.
            this.refresh_disk_space(cx);
            // Shelf items may have been moved or deleted outside Arke.
            let fs = Arc::clone(&this.services.fs);
            crate::shelf::ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
            // Global search: probe network locations that were unreachable last time.
            if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                global.update(cx, super::global_search::GlobalSearch::recheck_network);
            }
            if let Some(tab) = this.tabs.get(this.active) {
                for pane in &tab.panes {
                    pane.view.read(cx).recheck_network();
                }
            }
        });
        // Repaint when settings change (pins, favorites, tab layout, ...).
        let store = SettingsStore::global(cx);
        let settings = cx.observe_in(&store, window, |this: &mut Self, store, window, cx| {
            this.sync_look(window, cx);
            this.sync_accent_input(window, cx);
            this.start_from_settings(&store, window, cx);
            this.sync_nav_buttons(cx);
            cx.notify();
        });
        // Saved workspaces show in the sidebar and Ctrl+T.
        let saved_workspaces = crate::saved_workspaces::WorkspaceStore::global(cx);
        let saved_workspaces = cx.observe(&saved_workspaces, |_, _, cx| cx.notify());
        let shelf_store = crate::shelf::ShelfStore::global(cx);
        let shelf = cx.observe(&shelf_store, |_, _, cx| cx.notify());
        // Remember window position and size once moving or resizing settles.
        let bounds = cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            this.remember_bounds(window, cx);
        });
        let mut this = Self {
            closed: Vec::new(),
            services,
            tabs: Vec::new(),
            active: 0,
            tree: sidebar::Tree::default(),
            split_cue: (None, crate::motion::Cue::default()),
            sidebar_menu: None,
            dropdown_window: None,
            tab_flash: None,
            opener_run: None,
            palette: PaletteOverlay::default(),
            dialogs: dialogs::Dialogs::default(),
            saved: saved::Saved::new(saved_workspaces),
            pages: pages::Pages::default(),
            startup: if start_default {
                Startup::Default
            } else {
                Startup::Done
            },
            dividers: Dividers::default(),
            title_layout: crate::explorer::TitleLayout::default(),
            held_buttons: crate::press_guard::HeldButtons::default(),
            touch_hold: crate::touch_hold::TouchHold::default(),
            tab_ghost: None,
            tab_drag: tabdrag::TabDrag::default(),
            tab_layout: Rc::default(),
            pin_target: pindrop::PinTarget::default(),
            peek: rail::Peek::default(),
            sidebar_ui: rail::SidebarUi::default(),
            sidebar_focus: cx.focus_handle(),
            _shelf: shelf,
            last_viewport_width: crate::theme::scaled_px(1200.),
            window_title: String::new(),
            shared_preview: None,
            _appearance: appearance,
            _activation: activation,
            _menu_keys: menu_keys,
            _settings: settings,
            nav: nav::NavState::default(),
            session: session_save::SessionSave::new(bounds),
            look_seen: theme::look(),
            start_clock: StartClock::for_window(started_at),
        };
        let pane = this.make_pane(start_path, bench, started_at, window, cx);
        this.tabs.push(Tab::new(pane));
        if let Some(session) = restore {
            this.restore_session(&session, window, cx);
        }
        // Settings may already be read (a resident Arke), or finish reading before the observer
        // above was in place: then no notification comes, and the window would stay on the user
        // folder whatever Startup says (#116). Check once now; the observer covers a later read.
        if this.startup == Startup::Default {
            cx.defer_in(window, |this, window, cx| {
                let store = SettingsStore::global(cx);
                this.start_from_settings(&store, window, cx);
            });
        }
        // The first switch to another tab is a step back to this one.
        this.note_active(cx);
        this
    }

    /// Applies the configured mode and accent, and repaints everything if it differs from what this
    /// window last drew. The look is app-wide, so another window may have applied it first.
    fn sync_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        apply_theme(window, cx);
        let look = theme::look();
        if look != self.look_seen {
            self.look_seen = look;
            window.refresh();
        }
    }

    /// Restores the last session. The first tab is already open on the first pane of `session.tabs[0]`.
    fn restore_session(
        &mut self,
        session: &crate::settings::Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.restore_tabs(session, true, window, cx);
        self.restore_shown_workspace(session.workspace.as_ref(), &ids, None);
        self.active = session.active.min(self.tabs.len() - 1);
        self.keep_pins_first();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Restores the last session's tabs before the tabs open now, which stay in front: the
    /// window was opened on a folder before the settings were read.
    pub(crate) fn restore_session_before(
        &mut self,
        session: &crate::settings::Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kept = self.active_view().entity_id();
        let showing = self
            .active_view()
            .read(cx)
            .display_path()
            .map(Path::to_path_buf);
        // The folder asked for is open already: no second tab of it.
        let mut session = session.clone();
        // The tab open now, when it stands for a tab of the session's workspace.
        let mut kept_in_workspace = None;
        if let Some(path) = showing
            && let Some(ix) = session
                .tabs
                .iter()
                .position(|t| t.panes.len() == 1 && t.panes[0] == path)
        {
            let saved = session.tabs.remove(ix);
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.pinned |= saved.pinned;
            }
            if let Some(shown) = session.workspace.as_mut() {
                if shown.tabs.contains(&ix) {
                    kept_in_workspace = self.tabs.get(self.active).map(|t| t.id);
                }
                shown.tabs.retain(|&t| t != ix);
                for t in &mut shown.tabs {
                    if *t > ix {
                        *t -= 1;
                    }
                }
            }
        }
        let ids = self.restore_tabs(&session, false, window, cx);
        self.restore_shown_workspace(session.workspace.as_ref(), &ids, kept_in_workspace);
        self.keep_pins_first();
        self.active = self
            .tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == kept))
            .unwrap_or(0);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The workspace name the last session showed comes back with the tabs that came from it
    /// (#269). `ids` are the restored tabs, by session index; `kept` a tab open before that
    /// stands for one of them.
    fn restore_shown_workspace(
        &mut self,
        shown: Option<&crate::settings::SessionWorkspace>,
        ids: &[Option<u64>],
        kept: Option<u64>,
    ) {
        let Some(shown) = shown else {
            return;
        };
        let tabs: Vec<u64> = shown
            .tabs
            .iter()
            .filter_map(|&ix| ids.get(ix).copied().flatten())
            .chain(kept)
            .collect();
        if !tabs.is_empty() {
            self.saved
                .restore_shown(saved::ShownWorkspace::new(shown.name.clone(), tabs));
        }
    }

    /// Opens `session`'s tabs: from the first tab on when `reuse_first` (it is open already on
    /// the session's first folder), else as new tabs before the ones open now. Returns the id of
    /// the tab made for each of the session's tabs.
    fn restore_tabs(
        &mut self,
        session: &crate::settings::Session,
        reuse_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Option<u64>> {
        let mut next = 0;
        let mut ids = Vec::with_capacity(session.tabs.len());
        for (ix, saved) in session.tabs.iter().enumerate() {
            let Some(first) = saved.panes.first() else {
                ids.push(None);
                continue;
            };
            let tab_ix = if ix == 0 && reuse_first {
                0
            } else {
                let at = if reuse_first { self.tabs.len() } else { next };
                self.insert_tab(first.clone(), at, false, window, cx)
            };
            next = tab_ix + 1;
            if let Some(second) = saved.panes.get(1) {
                self.split(tab_ix, second.clone(), window, cx);
                if let Some(tab) = self.tabs.get_mut(tab_ix) {
                    tab.active_pane = saved.active_pane.min(1);
                    tab.ratio = saved.ratio.clamp(0.2, 0.8);
                }
            }
            if let Some(tab) = self.tabs.get_mut(tab_ix) {
                tab.pinned = saved.pinned;
                tab.synced = saved.synced && tab.is_split();
            }
            ids.push(self.tabs.get(tab_ix).map(|t| t.id));
            if saved.home {
                // Home over its folder, as it was left; back shows the folder.
                self.active = tab_ix;
                self.open_home_fresh(false, false, window, cx);
            }
            // Settings and the Recycle Bin were tabs of their own: they come back as such, in
            // their place (#598).
            match saved.page {
                Some(crate::settings::SessionPage::Settings) => {
                    self.active = tab_ix;
                    self.show_settings(window, cx);
                }
                Some(crate::settings::SessionPage::Recycle) => {
                    self.active = tab_ix;
                    self.show_recycle(true, window, cx);
                    let view = self.active_view().clone();
                    if view.update(cx, |e, _| {
                        e.enter_page(arke_core::NavPage::RecycleBin, true)
                    }) {
                        self.note_navigation(view.entity_id(), cx);
                    }
                }
                None => {}
            }
        }
        ids
    }

    /// Settings loaded: if no path was given and the start location is the last session, switch once.
    fn start_from_settings(
        &mut self,
        store: &Entity<SettingsStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.startup == Startup::Done {
            return;
        }
        let store = store.read(cx);
        if !store.loaded {
            return;
        }
        let startup = std::mem::replace(&mut self.startup, Startup::Done);
        let start = crate::update::start_location(store.settings.start_location);
        crate::update::start_handled();
        if startup == Startup::AroundAsked {
            // Opened on a folder before the settings were read: the last session comes back
            // around it, as when they are read in time (`open_explorer_window`).
            if other_explorer_windows(cx) {
                return;
            }
            if start != crate::settings::StartLocation::LastSession {
                // Only the pinned tabs come back, in front of the folder asked for.
                let pinned = store.settings.last_pinned_tabs();
                if !pinned.tabs.is_empty() {
                    self.restore_session_before(&pinned, window, cx);
                }
                return;
            }
            let mut others = store.settings.last_windows();
            let single_window = store.settings.single_window;
            if others.is_empty() {
                return;
            }
            if single_window {
                // This window takes the one used last, with the folder in front.
                let front = others.remove(0);
                self.restore_session_before(&front.session, window, cx);
                if let Some(place) = front.place {
                    crate::move_to_place(window, place, cx);
                }
            }
            if !others.is_empty() {
                let services = self.services.clone();
                let handle = window.window_handle();
                cx.defer(move |cx| crate::open_session_windows(cx, &services, others, handle));
            }
            return;
        }
        // Pinned tabs come back whatever the start location is; with the last tabs they are part
        // of the session, and another open window has them already.
        let mut pinned = None;
        if start != crate::settings::StartLocation::LastSession && !other_explorer_windows(cx) {
            pinned = Some(store.settings.last_pinned_tabs()).filter(|s| !s.tabs.is_empty());
        }
        match start {
            crate::settings::StartLocation::Home => {}
            crate::settings::StartLocation::HomePage => self.open_home_as(false, true, window, cx),
            crate::settings::StartLocation::LastFolder => {
                if let Some(last) = store.last_session_folder.clone() {
                    self.active_view()
                        .update(cx, |v, cx| v.navigate(last, NavKind::New, cx));
                }
            }
            crate::settings::StartLocation::LastSession => {
                // The last tabs are already open in another window (restoring them again would
                // duplicate them): a new window starts on Home instead (#178).
                if other_explorer_windows(cx) {
                    self.open_home_as(false, true, window, cx);
                    return;
                }
                // This window takes the one used last; the others open behind it.
                let mut others = store.settings.last_windows();
                if others.is_empty() {
                    return;
                }
                let front = others.remove(0);
                let Some(first) = front.first_folder().cloned() else {
                    return;
                };
                self.active_view()
                    .update(cx, |v, cx| v.navigate(first, NavKind::New, cx));
                self.restore_session(&front.session, window, cx);
                // Opened at the default place, before the settings said where it was.
                if let Some(place) = front.place {
                    crate::move_to_place(window, place, cx);
                }
                if !others.is_empty() {
                    let services = self.services.clone();
                    let handle = window.window_handle();
                    cx.defer(move |cx| crate::open_session_windows(cx, &services, others, handle));
                }
            }
        }
        // The start tab is in place (Home page, last folder...): the pinned tabs go in front of it
        // and it stays the active one.
        if let Some(pinned) = pinned {
            self.restore_session_before(&pinned, window, cx);
        }
    }

    /// The first window, opened on a folder before the settings were read: once they are, the last
    /// session may come back around it.
    pub(crate) fn restore_session_when_read(&mut self) {
        if self.startup == Startup::Done {
            self.startup = Startup::AroundAsked;
        }
    }

    /// A window the resident process opened on request: time its start from `received`, when
    /// the request arrived. Call before the window's first frame.
    pub(crate) const fn time_from_request(&mut self, received: Instant) {
        self.start_clock = StartClock::Request(received);
    }

    /// The window's first frame shows the active tab's panes: the active one takes the window's
    /// start timing. A page on top (Home, Settings) means no folder's start is timed.
    fn hand_start_clock(&self, clock: StartClock, cx: &mut Context<Self>) {
        if clock == StartClock::Untimed {
            return;
        }
        if let Some(view) = self.tabs.get(self.active).map(Tab::view) {
            view.update(cx, |pane, _| pane.time_start(clock));
        }
    }

    /// Active pane of each tab.
    #[cfg(test)]
    pub(crate) fn tab_views(&self) -> impl Iterator<Item = &Entity<Explorer>> {
        self.tabs.iter().map(Tab::view)
    }

    /// Tests: the active tab's shared preview at the last render.
    #[cfg(test)]
    pub(crate) const fn shared_preview_for_test(&self) -> Option<crate::explorer::SharedPreview> {
        self.shared_preview
    }

    /// All panes of the active tab.
    #[cfg(test)]
    pub(crate) fn pane_views(&self) -> Vec<Entity<Explorer>> {
        self.tabs[self.active]
            .panes
            .iter()
            .map(|p| p.view.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn active_pane(&self) -> usize {
        self.tabs[self.active].active_pane
    }

    pub(crate) fn active_view(&self) -> &Entity<Explorer> {
        self.tabs[self.active].view()
    }

    /// Tab and pane index of this `Explorer`.
    fn locate(&self, view: &Entity<Explorer>) -> Option<(usize, usize)> {
        self.tabs.iter().enumerate().find_map(|(t, tab)| {
            tab.panes
                .iter()
                .position(|p| p.view == *view)
                .map(|pane| (t, pane))
        })
    }

    fn make_pane(
        &mut self,
        path: PathBuf,
        bench: Option<Bench>,
        started_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pane {
        let services = self.services.clone();
        // The sidebar and Home draw the active tab's places: a new tab starts with the ones
        // already known, not an empty list that shows for the frames until its own load ends
        // (#588).
        let known = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.panes.get(tab.active_pane))
            .map(|pane| Arc::clone(&pane.view.read(cx).places));
        let view = cx.new(|cx| {
            let mut explorer = Explorer::new(services, path, bench, started_at, window, cx);
            if let Some(known) = known {
                explorer.places = known;
            }
            explorer
        });
        let events = cx.subscribe_in(&view, window, Self::on_explorer_event);
        // Tab titles and the sidebar follow the current folder.
        let observe = cx.observe(&view, |_, _, cx| cx.notify());
        Pane {
            view,
            last: None,
            early: None,
            _subscriptions: [events, observe],
        }
    }

    /// Tabs are on top (setting).
    fn horizontal_tabs(cx: &App) -> bool {
        cx.try_global::<crate::settings::GlobalSettings>()
            .is_some_and(|g| g.0.read(cx).settings.tab_layout == TabLayout::Horizontal)
    }

    /// A remote folder needs a login: asks for it, with the key file saved for that server.
    fn remote_login(
        &mut self,
        path: &Path,
        view: &Entity<Explorer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key_file = arke_core::remote::RemoteUrl::from_path(path).and_then(|url| {
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .remote_places
                .iter()
                .filter_map(|p| Some((arke_core::remote::RemoteUrl::from_path(&p.url)?, p)))
                .find(|(saved, _)| saved.same_origin(&url))
                .and_then(|(_, p)| p.key_file.clone())
        });
        self.open_net_dialog(
            NetDialogKind::RemoteLogin {
                url: path.to_path_buf(),
                key_file,
            },
            Some((view.clone(), path.to_path_buf())),
            window,
            cx,
        );
    }

    /// Right-click on a folder of a path bar: the sidebar's menu for it (#257). A drive or share
    /// root is the place itself, with its own rows.
    fn show_folder_menu(
        &mut self,
        path: &Path,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let depth = usize::from(path.parent().is_some());
        let items = self.folder_menu(path, sidebar::MenuFor::Tree { depth }, cx);
        self.open_sidebar_menu(position, items, cx);
    }

    /// A pane arrived at a folder: the timeline, Recent, remembered places.
    fn on_navigated(
        &mut self,
        source: &Entity<Explorer>,
        (tab_ix, pane_ix): (usize, usize),
        path: &Path,
        (stepped, kind): (bool, NavKind),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if stepped {
            self.note_navigation(source.entity_id(), cx);
        }
        // A page that gave way to this folder had the keyboard focus: the list takes it back, or
        // Alt+Left and Alt+Right would find nothing to act on. A step of the history lands here
        // before the page is dropped by a frame, and its focus handle may live on, so drop what
        // this arrival made stale first and move the focus whatever it is on now.
        let stepped_by_history = matches!(
            kind,
            NavKind::Back | NavKind::Forward | NavKind::Jump { .. }
        );
        if stepped_by_history && self.active_view().entity_id() == source.entity_id() {
            self.recycle_follow_navigation(cx);
            self.home_follow_navigation(cx);
            if !self.page_shown() {
                self.focus_active(window, cx);
            }
        } else if kind != NavKind::Refresh
            && window.focused(cx).is_none()
            && self.active_view().entity_id() == source.entity_id()
        {
            self.focus_active(window, cx);
        }
        self.history_landed(source.entity_id(), kind, cx);
        crate::search_history::SearchHistory::record(path, true, cx);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.remember(path);
                    st.remember_share(path);
                },
                cx,
            );
        });
        self.pane_navigated(tab_ix, pane_ix, path, cx);
    }

    /// History stepped onto a page, or off one back to the folder under it.
    fn on_history_page(
        &mut self,
        source: &Entity<Explorer>,
        event: &ExplorerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = match event {
            ExplorerEvent::PageShown { page, kind } => {
                self.show_history_page(source, *page, window, cx);
                *kind
            }
            ExplorerEvent::PageHidden { kind } => {
                self.hide_pages_of(source, window, cx);
                *kind
            }
            _ => return,
        };
        self.history_landed(source.entity_id(), kind, cx);
    }

    /// A remote folder changed (servers send no change notifications): every pane showing it
    /// relists.
    pub(crate) fn reload_remote(&self, path: &Path, cx: &mut Context<Self>) {
        let views: Vec<_> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.view.clone()))
            .collect();
        for view in views {
            view.update(cx, |v, cx| v.reload_if_showing(path, cx));
        }
    }

    fn on_explorer_event(
        &mut self,
        source: &Entity<Explorer>,
        event: &ExplorerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab_ix, pane_ix)) = self.locate(source) else {
            return;
        };
        match event {
            ExplorerEvent::OpenInNewTab { path, activate } => {
                self.open_child_tab(tab_ix, path.clone(), *activate, window, cx);
            }
            ExplorerEvent::LockedNav { path, select } => {
                self.open_child_tab(tab_ix, path.clone(), true, window, cx);
                if !select.is_empty() {
                    self.active_view()
                        .update(cx, |e, cx| e.select_in_folder(path, select.clone(), cx));
                }
            }
            ExplorerEvent::LockedNewItem { dir, kind } => {
                self.open_child_tab(tab_ix, dir.clone(), true, window, cx);
                let (dir, kind) = (dir.clone(), *kind);
                self.active_view()
                    .update(cx, |e, cx| e.create_on_arrival(kind, dir, cx));
            }
            ExplorerEvent::ToggleSplit => {
                if self.tabs[tab_ix].is_split() {
                    self.unsplit(tab_ix, pane_ix, window, cx);
                } else {
                    let path = source
                        .read(cx)
                        .display_path()
                        .map_or_else(home, Path::to_path_buf);
                    self.split(tab_ix, path, window, cx);
                }
            }
            ExplorerEvent::Activated => self.activate_pane(tab_ix, pane_ix, window, cx),
            // The question is drawn over the pane that asks: its tab comes forward (#642).
            ExplorerEvent::ConflictAsked if tab_ix != self.active => {
                self.activate_pane(tab_ix, pane_ix, window, cx);
            }
            ExplorerEvent::ConflictAsked => {}
            ExplorerEvent::NetLogin(path) if arke_core::remote::is_remote(path) => {
                self.remote_login(path, source, window, cx);
            }
            ExplorerEvent::ArchivePassword(ask) => self.ask_password(source, ask, window, cx),
            ExplorerEvent::NetLogin(path) => {
                // The pane that asked (`locate` found it at tab_ix, pane_ix) reopens the path.
                let view = Some(source.clone());
                // Log in to the share root (\\server\share), not a folder below it.
                let share = arke_core::net::share_root(path).unwrap_or_else(|| path.clone());
                self.open_net_dialog(
                    NetDialogKind::Login { share },
                    view.map(|v| (v, path.clone())),
                    window,
                    cx,
                );
            }
            // Record once per real navigation. Doing this in observe would make two panes trigger each other via settings.
            ExplorerEvent::PageShown { .. } | ExplorerEvent::PageHidden { .. } => {
                self.on_history_page(source, event, window, cx);
            }
            ExplorerEvent::OpenHome => self.open_home(false, window, cx),
            ExplorerEvent::PathFromHome(path) => self.path_from_home(source, path, window, cx),
            ExplorerEvent::Navigated {
                path,
                stepped,
                kind,
            } => self.on_navigated(
                source,
                (tab_ix, pane_ix),
                path,
                (*stepped, *kind),
                window,
                cx,
            ),
            ExplorerEvent::ToggleSync => self.toggle_sync(tab_ix, cx),
            ExplorerEvent::RenamePlace(path) => self.start_place_rename(path, window, cx),
            ExplorerEvent::FolderMenu { path, position } => {
                self.show_folder_menu(path, *position, cx);
            }
            ExplorerEvent::ToggleCompare => self.toggle_compare(tab_ix, cx),
            ExplorerEvent::SelectDifferences => self.select_differences(tab_ix, cx),
            ExplorerEvent::RemoteChanged(path) => self.reload_remote(path, cx),
            ExplorerEvent::WindowMenu(position) => self.open_window_menu(*position, window, cx),
            ExplorerEvent::ImportSettings(path) => {
                self.import_settings_from_menu(path.clone(), window, cx);
            }
            ExplorerEvent::FocusOtherPane => {
                self.activate_pane(tab_ix, 1 - pane_ix.min(1), window, cx);
            }
            ExplorerEvent::StepStop(forward) => {
                self.step_stop(*forward, window, cx);
            }
            ExplorerEvent::Arrived { dir, names } => {
                self.select_arrived_beside(tab_ix, pane_ix, dir, names, cx);
            }
        }
    }

    /// A copy or move from pane `pane_ix` landed in `dir`: if the other side of the split shows
    /// it, select the items there, so Copy to/Move to and drags across show their result.
    fn select_arrived_beside(
        &self,
        tab_ix: usize,
        pane_ix: usize,
        dir: &Path,
        names: &[std::sync::Arc<str>],
        cx: &mut Context<Self>,
    ) {
        let others: Vec<Entity<Explorer>> = self.tabs[tab_ix]
            .panes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != pane_ix)
            .map(|(_, p)| p.view.clone())
            .collect();
        for view in others {
            view.update(cx, |e, cx| {
                if e.current_path() == Some(dir) {
                    e.select_arrived(names.to_vec(), cx);
                }
            });
        }
    }

    // --- Tabs ---

    /// Inserts a new tab at `at`. Background tabs do not take focus.
    pub(crate) fn open_tab(
        &mut self,
        path: PathBuf,
        at: usize,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert_tab(path, at, activate, window, cx);
    }

    /// "Open in new tab" and the like: with one tab per folder (a setting, on by default), a tab
    /// already showing `path` comes forward instead of a second one opening. Asked for in the
    /// background (middle click), that tab stays where it is: a run of middle clicks isn't
    /// interrupted. Duplicate tab and New tab here always open one ([`Self::open_tab`]).
    pub(crate) fn open_folder_tab(
        &mut self,
        path: PathBuf,
        at: usize,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Self::one_tab_per_folder(cx)
            && let Some((tab, pane)) = self.tab_showing(&path, cx)
        {
            if activate {
                self.activate_pane(tab, pane, window, cx);
            } else {
                // In the background nothing would seem to happen: the tab on it flashes.
                self.flash_tab(tab, cx);
            }
            return;
        }
        self.open_tab(path, at, activate, window, cx);
    }

    /// Opens `path` in a new tab from the content of tab `opener`: it goes right after that tab,
    /// and later ones opened in the background from it go after the earlier ones, in the order
    /// they were opened. Anything not opened from a tab's content goes at the end instead.
    pub(crate) fn open_child_tab(
        &mut self,
        opener: usize,
        path: PathBuf,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(opener_id) = self.tabs.get(opener).map(|t| t.id) else {
            return;
        };
        let at = self.child_slot(opener, opener_id);
        let before = self.tabs.len();
        self.open_folder_tab(path, at, activate, window, cx);
        if self.tabs.len() > before {
            self.opener_run = if activate {
                None
            } else {
                self.tabs
                    .get(at.clamp(self.pinned_count(), self.tabs.len() - 1))
                    .map(|t| (opener_id, t.id))
            };
        }
    }

    /// Where the next tab opened from tab `opener` goes: after the last one of its run.
    fn child_slot(&self, opener: usize, opener_id: u64) -> usize {
        if opener == self.active
            && let Some((run_opener, last)) = self.opener_run
            && run_opener == opener_id
            && let Some(last_ix) = self.tabs.iter().position(|t| t.id == last)
            && last_ix > opener
        {
            return last_ix + 1;
        }
        opener + 1
    }

    fn flash_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(id) = self.tabs.get(ix).map(|t| t.id) else {
            return;
        };
        let serial = self.tab_flash.map_or(0, |(_, s)| s.wrapping_add(1));
        self.tab_flash = Some((id, serial));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn tab_flash_for_test(&self, ix: usize) -> Option<u32> {
        self.tab_flash(ix)
    }

    /// The flash serial of tab `ix`, if it is flashing.
    pub(super) fn tab_flash(&self, ix: usize) -> Option<u32> {
        let id = self.tabs.get(ix)?.id;
        self.tab_flash
            .filter(|&(flashing, _)| flashing == id)
            .map(|(_, serial)| serial)
    }

    fn one_tab_per_folder(cx: &App) -> bool {
        cx.try_global::<crate::settings::GlobalSettings>()
            .is_some_and(|g| g.0.read(cx).settings.one_tab_per_folder)
    }

    /// The tab (and side of it) showing `path`, with no page over it.
    pub(crate) fn tab_showing(&self, path: &Path, cx: &App) -> Option<(usize, usize)> {
        self.tabs.iter().enumerate().find_map(|(t, tab)| {
            tab.panes
                .iter()
                .position(|pane| {
                    self.page_title(pane.view.entity_id()).is_none()
                        && pane
                            .view
                            .read(cx)
                            .display_path()
                            .is_some_and(|p| crate::explorer::same_folder(p, path))
                })
                .map(|pane| (t, pane))
        })
    }

    /// A folder or the Recycle Bin another program asked Arke to show, in this window (#11). A tab
    /// already showing the folder is reused (repeated "Show in folder" from a browser's downloads
    /// shouldn't pile up tabs); otherwise a new tab opens at the end. `select` is selected there.
    pub(crate) fn open_external(
        &mut self,
        target: arke_core::takeover::Target,
        select: Vec<std::sync::Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use arke_core::takeover::Target;
        match target {
            Target::Folder(path) => {
                if let Some((tab, pane)) = self.tab_showing(&path, cx) {
                    self.activate_pane(tab, pane, window, cx);
                    self.active_view()
                        .update(cx, |e, cx| e.select_in_folder(&path, select, cx));
                } else {
                    let at = self.tabs.len();
                    self.open_tab(path, at, true, window, cx);
                    self.active_view()
                        .update(cx, |e, _| e.select_on_arrival(select));
                }
            }
            Target::RecycleBin => self.open_recycle(true, window, cx),
            Target::Home => self.open_home(true, window, cx),
        }
    }

    /// "Open folders in Arke" just showed `target` here after ending File Explorer's launcher
    /// (#285; [`Self::open_external`] or [`Self::show_taken_over`]): marks the side of the active
    /// tab showing it, or the Recycle Bin page. The mark lives with that tab: it goes when the tab
    /// closes or moves elsewhere, or the page closes, or a late window used it. Marked again, it
    /// becomes the newest.
    pub(crate) fn mark_early(&mut self, target: &arke_core::takeover::Target, cx: &App) {
        use arke_core::takeover::Target;
        let mark = next_early_mark();
        match target {
            Target::Folder(path) => {
                let active = self.active;
                let Some(tab) = self.tabs.get_mut(active) else {
                    return;
                };
                let Some(pane) = tab.panes.get_mut(tab.active_pane) else {
                    return;
                };
                if pane
                    .view
                    .read(cx)
                    .display_path()
                    .is_some_and(|p| crate::explorer::same_folder(p, path))
                {
                    pane.early = Some((path.clone(), mark));
                }
            }
            Target::RecycleBin => {
                if let Some(page) = &mut self.pages.recycle {
                    page.early = Some(mark);
                }
            }
            Target::Home => {}
        }
    }

    /// The newest mark here ([`Self::mark_early`]) a File Explorer window on `target` would use,
    /// to compare windows: the newest of all of them wins (`lib.rs` `merge_into_early_tab`).
    pub(crate) fn early_mark(&self, target: &arke_core::takeover::Target, cx: &App) -> Option<u64> {
        use arke_core::takeover::Target;
        match target {
            Target::Folder(path) => self.early_pane(path, cx).map(|(_, _, mark)| mark),
            Target::RecycleBin => self
                .pages
                .recycle
                .as_ref()
                .filter(|page| self.tab_of(&page.owner).is_some())
                .and_then(|page| page.early),
            Target::Home => None,
        }
    }

    /// A File Explorer window on `target` came although "Open folders in Arke" ended its launcher
    /// (#285: the launcher had handed it over already), or some other program opened it then: if a
    /// tab marked by [`Self::mark_early`] still shows it, the newest such tab comes forward with
    /// `select` selected there, and nothing else opens. The mark is used up: one launch merges at
    /// most once. False when no tab here holds such a mark.
    pub(crate) fn merge_early(
        &mut self,
        target: &arke_core::takeover::Target,
        select: Vec<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use arke_core::takeover::Target;
        match target {
            Target::Folder(path) => {
                let Some((tab, pane, _)) = self.early_pane(path, cx) else {
                    return false;
                };
                self.tabs[tab].panes[pane].early = None;
                self.activate_pane(tab, pane, window, cx);
                // No selection read from the window: what the tab has selected stays.
                if !select.is_empty() {
                    self.active_view()
                        .update(cx, |e, cx| e.select_in_folder(path, select, cx));
                }
                true
            }
            Target::RecycleBin => {
                if self.early_mark(target, cx).is_none() {
                    return false;
                }
                let Some(page) = self.pages.recycle.as_mut() else {
                    return false;
                };
                page.early = None;
                let owner = page.owner.clone();
                self.go_to_page(Some(&owner), window, cx)
            }
            Target::Home => false,
        }
    }

    /// The tab side with the newest [`Self::mark_early`] mark for `path` that still shows it with
    /// no page over it, and that mark.
    fn early_pane(&self, path: &Path, cx: &App) -> Option<(usize, usize, u64)> {
        let mark = |pane: &Pane| {
            let (early, mark) = pane.early.as_ref()?;
            let shows = crate::explorer::same_folder(early, path)
                && self.page_title(pane.view.entity_id()).is_none()
                && pane
                    .view
                    .read(cx)
                    .display_path()
                    .is_some_and(|p| crate::explorer::same_folder(p, path));
            shows.then_some(*mark)
        };
        let mut newest: Option<(usize, usize, u64)> = None;
        for (t, tab) in self.tabs.iter().enumerate() {
            for (p, pane) in tab.panes.iter().enumerate() {
                if let Some(m) = mark(pane)
                    && newest.is_none_or(|(_, _, n)| m > n)
                {
                    newest = Some((t, p, m));
                }
            }
        }
        newest
    }

    /// [`Self::open_tab`], returning where the tab went: new tabs never go among the pinned ones.
    fn insert_tab(
        &mut self,
        path: PathBuf,
        at: usize,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let pane = self.make_pane(path, None, Instant::now(), window, cx);
        let at = at.clamp(self.pinned_count(), self.tabs.len());
        self.tabs.insert(at, Tab::new(pane));
        if activate {
            self.activate(at, window, cx);
        } else {
            if at <= self.active {
                self.active += 1;
            }
            // Explorer::new focuses its own list; give focus back to the active tab.
            self.focus_active(window, cx);
        }
        cx.notify();
        at
    }

    pub(crate) fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            if ix != self.active {
                self.opener_run = None;
            }
            self.active = ix;
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    fn activate_pane(
        &mut self,
        tab_ix: usize,
        pane_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_ix) else {
            return;
        };
        if pane_ix < tab.panes.len() {
            tab.active_pane = pane_ix;
            self.active = tab_ix;
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    /// Focuses what the active tab shows: its page (Home, Settings, the Recycle Bin) when one
    /// covers the list, otherwise the list. A hidden list can't take keys, so with the list focused
    /// under a page, shortcuts such as Ctrl+W did nothing.
    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.note_active(cx);
        let focus = self
            .page_focus(cx)
            .unwrap_or_else(|| self.active_view().read(cx).focus_handle(cx));
        window.focus(&focus, cx);
    }

    /// Closes a tab (both panes in dual pane). Closing the last tab closes the window.
    pub(crate) fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            // By default the last tab closes the window, like File Explorer and browsers (#98).
            // The session keeps it, Home included, for the next start. The setting can keep the
            // window and show Home instead (#253, #255).
            if SettingsStore::global(cx).read(cx).settings.last_tab
                == crate::settings::LastTabAction::Home
            {
                // Already on Home: there is nothing left to close.
                if !self.home_open() {
                    self.remember_closed(ix, cx);
                    self.open_home_fresh(false, true, window, cx);
                }
                return;
            }
            window.remove_window();
            return;
        }
        self.remember_closed(ix, cx);
        // Dropping the tab stops its directory service, watchers and searches.
        self.tabs.remove(ix);
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Records a tab about to close, for Ctrl+Shift+T.
    fn remember_closed(&mut self, ix: usize, cx: &App) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        let paths: Vec<PathBuf> = tab
            .panes
            .iter()
            .filter_map(|p| p.view.read(cx).display_path().map(Path::to_path_buf))
            .collect();
        if paths.is_empty() {
            return;
        }
        let page = match self.tab_page(ix) {
            Some(crate::settings::SessionPage::Settings) => Some(ClosedPage::Settings),
            Some(crate::settings::SessionPage::Recycle) => Some(ClosedPage::Recycle),
            None => self.tab_has_home(ix).then_some(ClosedPage::Home),
        };
        if self.closed.len() >= CLOSED_TABS_MAX {
            self.closed.remove(0);
        }
        self.closed.push(ClosedTab {
            page,
            active_pane: tab.active_pane.min(paths.len() - 1),
            ratio: tab.ratio,
            pinned: tab.pinned,
            synced: tab.synced,
            paths,
            at: ix,
        });
    }

    /// Reopens the most recently closed tab at its old index, with both panes if it was split.
    fn reopen_closed_tab(
        &mut self,
        _: &ReopenClosedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(closed) = self.closed.pop() else {
            return;
        };
        // Settings and the Recycle Bin exist once: when one is open in another tab, that tab
        // comes forward instead of a second copy.
        let existing = match closed.page {
            Some(ClosedPage::Settings) => self.pages.settings.as_ref().map(|p| p.owner.clone()),
            Some(ClosedPage::Recycle) => self.pages.recycle.as_ref().map(|p| p.owner.clone()),
            _ => None,
        };
        if self.go_to_page(existing.as_ref(), window, cx) {
            return;
        }
        let mut paths = closed.paths.into_iter();
        let Some(first) = paths.next() else {
            return;
        };
        let mut at = self.insert_tab(first, closed.at, true, window, cx);
        if closed.pinned {
            // Back among the pinned tabs, where it was.
            self.tabs[at].pinned = true;
            at = self.move_tab(at, closed.at, cx);
            self.active = at;
        }
        if let Some(second) = paths.next() {
            self.split(at, second, window, cx);
            if let Some(tab) = self.tabs.get_mut(at) {
                tab.ratio = closed.ratio;
                tab.synced = closed.synced;
            }
            self.activate_pane(at, closed.active_pane, window, cx);
        }
        // A page tab comes back as that page (#660), in its place.
        self.active = at;
        match closed.page {
            Some(ClosedPage::Home) => self.open_home_fresh(false, false, window, cx),
            Some(ClosedPage::Settings) => self.show_settings(window, cx),
            Some(ClosedPage::Recycle) => {
                self.show_recycle(true, window, cx);
                let view = self.active_view().clone();
                if view.update(cx, |e, _| {
                    e.enter_page(arke_core::NavPage::RecycleBin, true)
                }) {
                    self.note_navigation(view.entity_id(), cx);
                }
            }
            None => {}
        }
    }

    /// Tab context menu "Duplicate": opens a tab on the same folder next to it.
    pub(crate) fn duplicate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self
            .tabs
            .get(ix)
            .and_then(|t| t.view().read(cx).display_path().map(Path::to_path_buf))
        else {
            return;
        };
        self.open_tab(path, ix + 1, true, window, cx);
    }

    /// Tab context menu "Close other tabs": keeps only `keep`. Closed tabs can be restored with Ctrl+Shift+T.
    pub(crate) fn close_other_tabs(
        &mut self,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.tabs.get(keep).map(|t| t.id) else {
            return;
        };
        self.close_unpinned_except(Some(id), window, cx);
    }

    /// Tab context menu "Close all tabs": closes every tab that isn't pinned. With nothing
    /// pinned, one tab on the home folder stays so the window doesn't close.
    pub(crate) fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pinned_count() == 0 {
            let at = self.tabs.len();
            let at = self.insert_tab(home(), at, false, window, cx);
            let id = self.tabs[at].id;
            self.close_unpinned_except(Some(id), window, cx);
        } else {
            self.close_unpinned_except(None, window, cx);
        }
    }

    /// Closes every unpinned tab except the one with id `keep`. They can be restored with
    /// Ctrl+Shift+T. The active tab stays active if it's still open, else the kept one is.
    fn close_unpinned_except(
        &mut self,
        keep: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_id = self.tabs[self.active].id;
        // Close from the back so indices stay valid; the first closed is restored last.
        for ix in (0..self.tabs.len()).rev() {
            let tab = &self.tabs[ix];
            if !tab.pinned && Some(tab.id) != keep {
                self.remember_closed(ix, cx);
                self.tabs.remove(ix);
            }
        }
        self.active = self
            .tabs
            .iter()
            .position(|t| t.id == active_id)
            .or_else(|| self.tabs.iter().position(|t| Some(t.id) == keep))
            .unwrap_or(0);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// How many tabs are pinned (they are the first ones).
    fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Pins or unpins a tab. Pinning moves it to the end of the pinned tabs, unpinning to just
    /// after them.
    pub(crate) fn toggle_pin(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        tab.pinned = !tab.pinned;
        // The flag is already flipped: the count now includes (or leaves out) this tab.
        let pinned = self.tabs.iter().filter(|t| t.pinned).count();
        let to = if self.tabs[ix].pinned {
            pinned - 1
        } else {
            pinned
        };
        self.move_tab(ix, to, cx);
        self.sync_locks(cx);
        cx.notify();
    }

    /// Pinned tabs keep their folder: their panes send moves elsewhere to a new tab. Run on
    /// pinning and before every paint (sessions, workspaces and Ctrl+Shift+T bring pins back).
    fn sync_locks(&self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            for pane in &tab.panes {
                if pane.view.read(cx).locked != tab.pinned {
                    pane.view.update(cx, |e, cx| {
                        e.locked = tab.pinned;
                        cx.notify();
                    });
                }
            }
        }
    }

    /// Restores the rule that pinned tabs come first (after loading a session or a workspace
    /// that broke it, e.g. a hand-edited file). Keeps the active tab active.
    fn keep_pins_first(&mut self) {
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        self.tabs.sort_by_key(|t| !t.pinned);
        self.active = self
            .tabs
            .iter()
            .position(|t| Some(t.id) == active_id)
            .unwrap_or(0);
    }

    /// Opens a new tab on the current folder without going through Ctrl+T.
    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.current_dir(cx);
        let at = self.tabs.len();
        self.open_tab(path, at, true, window, cx);
    }

    /// Ctrl+N: opens another window on this tab's folder. On a page (Home, Settings...) there is
    /// no folder to show, so the new window starts where any new window does.
    fn new_window(&mut self, _: &NewWindow, _: &mut Window, cx: &mut Context<Self>) {
        crate::instance::open_new_window(self.new_window_folder(cx));
    }

    fn new_window_folder(&self, cx: &App) -> Option<PathBuf> {
        if self.page_shown() {
            return None;
        }
        self.active_view()
            .read(cx)
            .display_path()
            .map(Path::to_path_buf)
    }

    fn current_dir(&self, cx: &App) -> PathBuf {
        self.active_view()
            .read(cx)
            .display_path()
            .map_or_else(home, Path::to_path_buf)
    }

    /// Ctrl+W: in split view closes only the active side, the other staying on as the tab's
    /// one pane; otherwise closes the tab.
    fn close_active(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_side(self.active, window, cx);
    }

    /// Closes the active side of a split tab (Ctrl+Shift+T brings it back as a tab of its own),
    /// or the tab itself when it isn't split.
    pub(crate) fn close_side(
        &mut self,
        tab_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix) else {
            return;
        };
        if !tab.is_split() {
            self.close_tab(tab_ix, window, cx);
            return;
        }
        let side = tab.active_pane.min(1);
        if let Some(path) = tab.panes[side]
            .view
            .read(cx)
            .display_path()
            .map(Path::to_path_buf)
        {
            if self.closed.len() >= CLOSED_TABS_MAX {
                self.closed.remove(0);
            }
            // Reopens next to the tab, on the side it was on.
            self.closed.push(ClosedTab {
                paths: vec![path],
                at: tab_ix + side,
                active_pane: 0,
                ratio: 0.5,
                pinned: false,
                synced: false,
                page: None,
            });
        }
        let tab = &mut self.tabs[tab_ix];
        // Dropping the pane stops its directory service, watchers and searches.
        let closed = tab.panes.remove(side);
        tab.active_pane = 0;
        tab.synced = false;
        if tab.compare.take().is_some() {
            for pane in [&tab.panes[0], &closed] {
                pane.view.update(cx, |e, cx| e.set_compare(None, cx));
            }
        }
        drop(closed);
        self.active = tab_ix;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        let ix = (self.active + 1) % self.tabs.len();
        self.activate(ix, window, cx);
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        let ix = (self.active + self.tabs.len() - 1) % self.tabs.len();
        self.activate(ix, window, cx);
    }

    /// Ctrl+1..8 switches to tab N, Ctrl+9 to the last tab, as in browsers.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        if !ks.modifiers.control || ks.modifiers.alt || ks.modifiers.shift {
            return;
        }
        let Ok(n) = ks.key.parse::<usize>() else {
            return;
        };
        let ix = match n {
            1..=8 => n - 1,
            9 => self.tabs.len() - 1,
            _ => return,
        };
        self.activate(ix, window, cx);
        cx.stop_propagation();
    }

    fn navigate_active(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // A pinned tab keeps what it shows, a page over it included: another folder opens beside it.
        if self.active_pinned_elsewhere(&path, cx) {
            self.open_child_tab(self.active, path, true, window, cx);
            return;
        }
        // A page over the tab gives way, even when the folder clicked is the one under it (#98);
        // the tab stays.
        self.drop_shown_page();
        let view = self.active_view().clone();
        view.update(cx, |e, cx| e.navigate(path, NavKind::New, cx));
        self.focus_active(window, cx);
    }

    /// Keeps the integration API's picture of this window fresh (`api.rs`). Runs every frame; only
    /// what each pane shows is compared, and selections are listed again only when it changed.
    fn publish_api_state(&self, window: &Window, cx: &App) {
        let hwnd = Explorer::owner_from(window).map_or(0, WindowRef::raw);
        crate::api::publish(
            window.window_handle().window_id().as_u64(),
            hwnd,
            self.active,
            &self.api_tabs(cx),
        );
    }

    /// Tests: the integration API's picture of this window.
    #[cfg(test)]
    pub(crate) fn api_state_for_test(&self, cx: &App) -> crate::api::WindowState {
        crate::api::window_state(0, self.active, &self.api_tabs(cx))
    }

    /// Tests: publishes this window's state as window `id` with HWND `hwnd`; whether it was
    /// built again (see [`crate::api::publish`]).
    #[cfg(test)]
    pub(crate) fn api_publish_for_test(&self, id: u64, hwnd: isize, cx: &App) -> bool {
        crate::api::publish(id, hwnd, self.active, &self.api_tabs(cx))
    }

    /// What the integration API reads from each tab and pane.
    fn api_tabs<'a>(&'a self, cx: &'a App) -> Vec<crate::api::TabInput<'a>> {
        use crate::api::{Page, PaneInput, TabInput};
        use crate::assets::Icon;
        self.tabs
            .iter()
            .map(|tab| TabInput {
                active_pane: tab.active_pane,
                panes: tab
                    .panes
                    .iter()
                    .map(|pane| PaneInput {
                        explorer: pane.view.read(cx),
                        // Every frame, every pane: which page, not its translated name.
                        page: self
                            .page_icon(pane.view.entity_id())
                            .map(|icon| match icon {
                                Icon::KfHome => Page::Home,
                                Icon::Trash => Page::RecycleBin,
                                _ => Page::Other,
                            }),
                    })
                    .collect(),
            })
            .collect()
    }

    /// The integration API's `open` (`api.rs`): `path` in the active pane, or in a new tab, with
    /// the items named in `select` selected once it is listed.
    pub(crate) fn api_open(
        &mut self,
        path: PathBuf,
        new_tab: bool,
        select: Vec<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_tab || self.active_pinned_elsewhere(&path, cx) {
            let at = self.tabs.len();
            if new_tab {
                self.open_tab(path.clone(), at, true, window, cx);
            } else {
                // A pinned tab keeps its folder: one beside it, or the tab already on it.
                self.open_folder_tab(path.clone(), at, true, window, cx);
            }
            if !select.is_empty() {
                self.active_view()
                    .update(cx, |e, cx| e.select_in_folder(&path, select, cx));
            }
            cx.notify();
            return;
        }
        // A page over the tab gives way, as when a folder is picked in the sidebar.
        self.drop_shown_page();
        let view = self.active_view().clone();
        let here = view
            .read(cx)
            .display_path()
            .is_some_and(|p| crate::explorer::same_folder(p, &path));
        if here {
            if !select.is_empty() {
                view.update(cx, |e, cx| e.select_in_folder(&path, select, cx));
            }
        } else {
            view.update(cx, |e, cx| {
                e.navigate_selecting_all(path, NavKind::New, select, cx);
            });
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The integration API's `run` (`api.rs`): `command` in the active pane, dispatched as the
    /// command palette does, without counting as a recently run command.
    pub(crate) fn api_run(
        &mut self,
        command: &crate::commands::Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_active(window, cx);
        let action = command.action();
        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
    }

    /// `arke.exe --search <text>`: the active pane searches the whole computer for `text`.
    pub(crate) fn search_computer(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_shown_page();
        let view = self.active_view().clone();
        view.update(cx, |e, cx| e.search_computer(text, window, cx));
        cx.notify();
    }

    /// The global hotkey (#293): the active pane's search box, set to "Search this PC", with the
    /// text it has.
    pub(crate) fn focus_computer_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_shown_page();
        let view = self.active_view().clone();
        view.update(cx, |e, cx| {
            e.focus_computer_search(&crate::explorer::FocusComputerSearch, window, cx);
        });
        cx.notify();
    }

    /// The active tab is pinned and `path` isn't its folder (a pinned tab whose folder failed to
    /// open can go elsewhere in place, see [`Explorer::keeps_folder`]).
    pub(super) fn active_pinned_elsewhere(&self, path: &Path, cx: &App) -> bool {
        let view = self.active_view().read(cx);
        let released = view.locked && !view.keeps_folder();
        self.tabs[self.active].pinned
            && !released
            && view
                .display_path()
                .is_none_or(|here| !crate::explorer::same_folder(here, path))
    }

    /// Middle click on a folder in the sidebar: a new tab in the background, in front with Ctrl
    /// (#591).
    fn open_middle_clicked(
        &mut self,
        path: PathBuf,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.tabs.len();
        self.open_folder_tab(path, at, modifiers.control, window, cx);
    }

    /// A click on a folder in the sidebar: opens it here, or with Ctrl in a new tab, in the
    /// background or with Shift too in front, as a link in a browser (#291).
    fn open_clicked(
        &mut self,
        path: PathBuf,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if modifiers.control {
            let at = self.tabs.len();
            self.open_folder_tab(path, at, modifiers.shift, window, cx);
        } else {
            self.navigate_active(path, window, cx);
        }
    }

    // --- Dual pane ---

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
    fn unsplit(&mut self, tab_ix: usize, keep: usize, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Where tab `from` may go when asked to move to `to`: pinned tabs stay among the pinned
    /// ones and the others below them.
    fn clamp_move(&self, from: usize, to: usize) -> usize {
        let pinned = self.tabs.iter().filter(|t| t.pinned).count();
        let to = to.min(self.tabs.len().saturating_sub(1));
        if self.tabs.get(from).is_some_and(|t| t.pinned) {
            to.min(pinned.saturating_sub(1))
        } else {
            to.max(pinned)
        }
    }

    /// Moves tab `from` to position `to` (after it when dragging down, before it when dragging up),
    /// kept on its side of the pinned tabs. Returns where it went. The active tab stays the same
    /// tab regardless of reordering.
    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) -> usize {
        if from >= self.tabs.len() {
            return from;
        }
        let to = self.clamp_move(from, to);
        if from == to {
            return from;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = index_after_move(self.active, from, to);
        cx.notify();
        to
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
    fn sync_panes(&mut self, cx: &mut Context<Self>) {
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

    /// Saves the sidebar width the drag ended on (if one was under way).
    pub(crate) fn finish_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.dividers.sidebar) {
            log::debug!(target: "arke::splitter", "sidebar-edge: no drag under way");
            return;
        }
        let width = theme::sidebar_base();
        log::debug!(target: "arke::splitter", "sidebar-edge: drag ended, width {width} saved");
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_width = width, cx));
        cx.notify();
    }

    /// Saves the places' height the drag of the line above the tabs ended on (at 100% scale), as
    /// tall as they were drawn: a drag past what the tabs leave stops where they stopped. A press
    /// that didn't move saves nothing.
    pub(crate) fn finish_split_drag(&mut self, cx: &mut Context<Self>) {
        let Some((_, from, to)) = self.dividers.places.take() else {
            return;
        };
        if from == to {
            cx.notify();
            return;
        }
        let drawn = f32::from(self.sidebar_ui.places_scroll.bounds().size.height);
        let base = drawn * 100. / theme::scale_pct() as f32;
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_split = base, cx));
        cx.notify();
    }

    /// Double-click on the sidebar edge: back to the default width.
    pub(crate) fn reset_sidebar_width(cx: &mut Context<Self>) {
        theme::set_sidebar_base(0.);
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_width = 0., cx));
        cx.notify();
    }

    /// Drag handle on the full sidebar's right edge (not drawn for the collapsed rail or while it
    /// peeks).
    fn render_sidebar_edge(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if theme::sidebar_collapsed() {
            return None;
        }
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(theme::sidebar_full_width() - px(4.))
            .w(px(8.));
        let line = div().h_full().w(px(2.)).mx_auto();
        Some(
            Splitter::new("sidebar-edge", gpui::CursorStyle::ResizeColumn)
                .dragging(self.dividers.sidebar)
                .on_start(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.dividers.sidebar = true;
                    log::debug!(target: "arke::splitter", "sidebar-edge: dragging");
                    cx.notify();
                }))
                .on_double_click(cx.listener(|_, _: &MouseDownEvent, _, cx| {
                    Self::reset_sidebar_width(cx);
                }))
                .on_drag(cx.listener(|_, e: &MouseMoveEvent, _, cx| {
                    let base = f32::from(e.position.x) * 100. / theme::scale_pct() as f32;
                    if theme::set_sidebar_base(base) {
                        cx.notify();
                    }
                }))
                .on_end(cx.listener(|this, _: &DragEnd, _, cx| this.finish_sidebar_drag(cx)))
                .render(hit, line)
                .into_any_element(),
        )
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

    // ───────────────────────── Ctrl+T ─────────────────────────

    /// Ctrl+T and the New tab buttons: the "Go to folder" box, or straight to a new tab with Home
    /// or on the current folder, as set in settings (#90).
    fn open_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        match SettingsStore::global(cx).read(cx).settings.new_tab {
            NewTabAction::GoToFolder => self.show_palette(false, window, cx),
            NewTabAction::Home => self.open_home_tab(window, cx),
            NewTabAction::CurrentFolder => self.new_tab(&NewTab, window, cx),
        }
    }

    /// Ctrl+Shift+P: the box for commands, or the open one switched to commands.
    fn open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.palette.open {
            Some((palette, _)) => palette.update(cx, LocationPalette::enter_commands),
            None => self.show_palette(true, window, cx),
        }
    }

    /// Runs a command from the palette: the box closes first, so it runs where focus returns to
    /// (the active pane).
    fn run_command(id: &str, window: &mut Window, cx: &mut App) {
        let Some(command) = crate::commands::find(id) else {
            return;
        };
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| crate::commands::remember(&mut s.recent_commands, id),
                cx,
            );
        });
        let action = command.action();
        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
    }

    fn show_palette(&mut self, commands: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.open.is_some() {
            return;
        }
        let current = self.current_dir(cx);
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut push =
            |label: String, icon: Option<crate::assets::Icon>, target: Target, source: Source| {
                if !candidates.iter().any(|c| c.label == label) {
                    candidates.push(Candidate {
                        label,
                        icon,
                        target,
                        source,
                    });
                }
            };
        for (ix, tab) in self.tabs.iter().enumerate() {
            if ix == self.active {
                continue;
            }
            if let Some(path) = tab.view().read(cx).display_path() {
                push(
                    path.display().to_string(),
                    None,
                    Target::Tab(ix),
                    Source::Tab,
                );
            }
        }
        // The current folder is already the first entry ("New tab here"); do not list it again.
        let recent = SettingsStore::global(cx).read(cx).settings.recent.clone();
        for path in recent.iter().filter(|p| **p != current) {
            push(
                path.display().to_string(),
                None,
                Target::Path(path.clone()),
                Source::Recent,
            );
        }
        for place in self.active_view().read(cx).places.iter() {
            push(
                place.path.display().to_string(),
                Some(sidebar::place_icon(place.kind)),
                Target::Path(place.path.clone()),
                Source::Place,
            );
        }
        // Saved workspaces last: they show once their name is typed (workspace/saved.rs).
        let saved: Vec<String> = crate::saved_workspaces::WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .list()
            .iter()
            .map(|w| w.name.clone())
            .collect();
        for name in saved {
            push(
                name.clone(),
                None,
                Target::Workspace(name),
                Source::Workspace,
            );
        }
        let shell = Arc::clone(&self.services.shell);
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let command_rows = crate::commands::palette_order(&settings.recent_commands)
            .into_iter()
            .map(|c| Command {
                id: c.id,
                label: c.label(),
                shortcut: crate::commands::shown_key(c, &settings.shortcuts),
            })
            .collect();
        let palette = cx.new(|cx| {
            let mut palette =
                LocationPalette::new(current, candidates, command_rows, shell, window, cx);
            if commands {
                palette.enter_commands(cx);
            }
            palette
        });
        let subscription = cx.subscribe_in(&palette, window, Self::on_palette_event);
        self.palette.open = Some((palette, subscription));
        cx.notify();
    }

    /// Close the palette at once (a choice was made).
    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.open = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Dismissed (Escape, clicking outside): the palette fades out.
    fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((palette, _)) = self.palette.open.take() {
            crate::motion::Leaving::start(self, palette, |this| &mut this.palette.closing, cx);
        }
        self.close_palette(window, cx);
    }

    fn on_palette_event(
        &mut self,
        _: &Entity<LocationPalette>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PaletteEvent::Chosen { target, split } = event else {
            self.dismiss_palette(window, cx);
            return;
        };
        self.close_palette(window, cx);
        let path = match target {
            Target::Tab(ix) if !split => {
                self.activate(*ix, window, cx);
                return;
            }
            Target::Tab(ix) => match self.tabs.get(*ix) {
                Some(tab) => tab
                    .view()
                    .read(cx)
                    .display_path()
                    .map_or_else(home, Path::to_path_buf),
                None => return,
            },
            Target::Path(path) => path.clone(),
            Target::Workspace(name) => {
                self.open_saved_workspace(name, window, cx);
                return;
            }
            Target::Command(id) => {
                Self::run_command(id, window, cx);
                return;
            }
        };

        if *split {
            // Already split: open on the other side.
            let tab_ix = self.active;
            if self.tabs[tab_ix].is_split() {
                let other = 1 - self.tabs[tab_ix].active_pane.min(1);
                let view = self.tabs[tab_ix].panes[other].view.clone();
                view.update(cx, |e, cx| e.navigate(path, NavKind::New, cx));
                self.activate_pane(tab_ix, other, window, cx);
            } else {
                self.split(tab_ix, path, window, cx);
            }
        } else {
            let at = self.tabs.len();
            if crate::explorer::same_folder(&path, &self.current_dir(cx)) {
                // "New tab here" asks for a second tab on this folder.
                self.open_tab(path, at, true, window, cx);
            } else {
                self.open_folder_tab(path, at, true, window, cx);
            }
        }
    }

    // --- Pane area ---

    /// The title row (search box, window buttons) over the tab's panes. The active pane draws it,
    /// with its own search box; it spans both panes of a split, so splitting doesn't move it.
    fn render_panes(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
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
}

impl Workspace {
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
}

impl Workspace {
    /// While dragging a tab over the content area, the right half is a drop zone for split view (Arc's split gesture).
    fn render_split_drop_zone(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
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

    /// When dragged files leave the window, hand off from Arke's drag to Windows drag and drop so they can
    /// land in browsers, mail, the desktop and so on. Mouse moves are only tracked while a drag is active.
    fn render_drag_out_watch(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::explorer::PendingDragOut;
        if !cx.has_active_drag() {
            if cx.has_global::<PendingDragOut>() {
                cx.remove_global::<PendingDragOut>();
            }
            return None;
        }
        if !cx.has_global::<PendingDragOut>() {
            return None;
        }
        let shell = Arc::clone(&self.services.shell);
        Some(
            gpui::canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let shell = Arc::clone(&shell);
                    let moved = Arc::clone(&shell);
                    window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, window, cx| {
                        // A finger's drag stays in Arke: Windows' drag loop reads the mouse
                        // button, which a finger doesn't hold, and would drop at once (#378).
                        if phase != gpui::DispatchPhase::Bubble
                            || e.pressed_button != Some(MouseButton::Left)
                            || cx.has_global::<crate::touch_hold::TouchPress>()
                        {
                            return;
                        }
                        let size = window.viewport_size();
                        // Over another program's window on top of Arke (a launcher toolbar, an
                        // always-on-top window) counts as outside: the drop is for it (#128).
                        let inside = e.position.x >= px(0.)
                            && e.position.y >= px(0.)
                            && e.position.x < size.width
                            && e.position.y < size.height
                            && !moved.covered_at_cursor(Explorer::owner_from(window));
                        if !inside {
                            hand_drag_to_windows(&moved, window, cx, false);
                        }
                    });
                    // Another program took the mouse in the middle of the drag (Alt+Tab, #326):
                    // the window is told the press is over (`handle_capture_changed_msg` in our
                    // GPUI patch), though the button may still be down. Windows' drag goes on
                    // across the switch, as File Explorer's does; Arke's own can't (GPUI ends it
                    // on this release), so there is nothing to come back to. Arke, now in the
                    // background, can't read the button (`GetAsyncKeyState` says up), so Windows'
                    // drag drops only once it has seen the button down itself.
                    window.on_mouse_event(move |e: &gpui::MouseUpEvent, phase, window, cx| {
                        let lost = e.click_count == 0 && e.position.x < px(-50_000.);
                        if phase == gpui::DispatchPhase::Capture
                            && lost
                            && e.button == MouseButton::Left
                            && cx.has_global::<crate::explorer::PendingDragOut>()
                            && !cx.has_global::<crate::touch_hold::TouchPress>()
                        {
                            log::info!(
                                "press lost mid-drag: the files go to Windows drag and drop"
                            );
                            hand_drag_to_windows(&shell, window, cx, true);
                        }
                    });
                },
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }

    /// While a drag runs, any release ends it whatever the drop did, and clears what the drag's
    /// card and the sidebar's marks were showing. A target that turns the drop down (a folder
    /// dropped on itself) still has GPUI take the drag, but without a redraw: the card stayed on
    /// screen (#578). Once the release has been handled, the window is drawn again.
    fn render_drag_end_watch(cx: &App) -> Option<AnyElement> {
        if !cx.has_active_drag() {
            return None;
        }
        Some(
            gpui::canvas(
                |_, _, _| (),
                |_, (), window, _| {
                    window.on_mouse_event(|_: &gpui::MouseUpEvent, phase, window, cx| {
                        if phase != gpui::DispatchPhase::Capture {
                            return;
                        }
                        window.defer(cx, |window, cx| {
                            if !cx.has_active_drag() {
                                crate::explorer::clear_drop_hover(cx);
                                pindrop::clear(cx);
                                window.refresh();
                            }
                        });
                    });
                },
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }

    /// Content area width (right of the sidebar), from the last painted viewport width.
    fn panes_width_hint(&self) -> gpui::Pixels {
        self.last_viewport_width - theme::sidebar_width()
    }
}

/// Hands the files of the current drag to Windows drag and drop, once (the drag-out data is taken):
/// the cursor left the window, or another program took the mouse mid-drag (`after_lost_press`).
fn hand_drag_to_windows(
    shell: &Arc<dyn crate::shell::Shell>,
    window: &mut Window,
    cx: &mut App,
    after_lost_press: bool,
) {
    use crate::explorer::PendingDragOut;
    if !cx.has_global::<PendingDragOut>() {
        return;
    }
    let pending = cx.remove_global::<PendingDragOut>();
    // Keep Arke's drag alive (just hidden) so it can resume if the cursor comes back.
    cx.set_global(crate::explorer::DraggingOutside);
    window.refresh();
    let shell = Arc::clone(shell);
    let handle = window.window_handle();
    // Enter the Windows drag loop only after this mouse event is handled, outside GPUI's event
    // dispatch.
    cx.spawn(async move |cx| {
        let end = match &pending.remote {
            Some(items) => shell.drag_out_remote(items, pending.image.as_ref(), after_lost_press),
            None => shell.drag_out(&pending.paths, pending.image.as_ref(), after_lost_press),
        };
        if let Err(err) = &end {
            log::warn!("drag out to another program failed: {err}");
        }
        let _ = cx.update_window(handle, |_, window, cx| {
            if cx.has_global::<crate::explorer::DraggingOutside>() {
                cx.remove_global::<crate::explorer::DraggingOutside>();
            }
            if matches!(end, Ok(crate::shell::DragOutEnd::Returned)) && cx.has_active_drag() {
                // Dragged back in: Arke's drag continues, and leaving again hands off to Windows
                // again.
                cx.set_global(pending);
            } else {
                crate::explorer::stop_drag(window, cx);
            }
            window.refresh();
        });
    })
    .detach();
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from)
}

impl Workspace {
    /// Cleanup after a drag: clears drag state and returns spring-opened folders if nothing was dropped.
    fn after_drag(&mut self, cx: &mut Context<Self>) {
        if crate::spring::needs_settle(cx) {
            cx.defer(crate::spring::settle);
        }
        if crate::explorer::list_drag_ended(cx) {
            cx.defer(crate::explorer::end_list_drag);
        }
        if !cx.has_active_drag() {
            // A favorite drag that ended with no drop (Esc, or the window losing the mouse): the
            // favorites go back the way they were.
            if self.tab_drag.pin_dragging {
                self.restore_pins(cx);
            }
            self.tab_drag.pin_dragging = false;
            self.tab_drag.tab = None;
            self.close_tab_ghost(cx);
            self.tab_drag.end_tile();
            self.tab_drag.end_spring();
            pindrop::clear(cx);
        }
    }
}

impl Render for Workspace {
    #[expect(
        clippy::too_many_lines,
        reason = "the window's element tree reads top to bottom"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::frame_probe::frame_started();
        crate::a11y::sync(window);
        self.sidebar_ui
            .keys
            .focused
            .set(self.sidebar_focus.is_focused(window));
        // Only the first frame times the start.
        let start_clock = std::mem::take(&mut self.start_clock);
        self.last_viewport_width = window.viewport_size().width;
        self.sync_window_title(window, cx);
        self.publish_api_state(window, cx);
        self.drop_stale_menu();
        note_menu_open(window, self.sidebar_menu.is_some());
        let sidebar_menu = self.render_sidebar_menu(window, cx);
        // Opened and redrawn after this frame, with the list the settings page draws in it.
        self.sync_dropdown_popup(window, cx);
        self.after_drag(cx);
        self.tab_drag.frame();
        self.tab_layout.borrow_mut().clear();
        self.pin_target.update(window, cx);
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
        // Left column: title row (window drag area) and sidebar, or the column of icons it
        // collapses to.
        let left = div()
            .id("sidebar-column")
            .debug_selector(|| "sidebar-column".to_owned())
            .w(theme::sidebar_width())
            .flex_none()
            .h_full()
            .relative()
            .flex()
            .flex_col();
        // The column takes its new width at once (see `slide_sidebar`): only the full sidebar
        // slides, so the panes are laid out once, at their new size.
        let left = left
            .when(theme::sidebar_collapsed(), |d| {
                d.child(self.render_rail(cx))
            })
            .children(self.render_peek(cx))
            .when(!theme::sidebar_collapsed(), |d| {
                d.child(self.render_full_sidebar(window, cx))
            });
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
        // A transition drawn in the sidebar (rows dropping in) is still playing.
        if self.sidebar_ui.frame_wanted.take() {
            window.request_animation_frame();
        }
        div()
            .id("workspace")
            .key_context("Workspace")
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
            .when(self.dividers.places.is_some(), gpui::Styled::cursor_row_resize)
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
            .on_action(cx.listener(Self::open_palette))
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
    /// The full sidebar in its column. Just expanded, it slides out from behind where the column of
    /// icons was (its right edge starting at the column's) while it fades in; it is in place and
    /// takes clicks from the first frame.
    fn render_full_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let body = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(self.render_brand_row(cx))
            .children(self.render_home_button(cx))
            .child(self.render_sidebar(cx))
            .child(self.render_sidebar_footer(cx));
        self.sidebar_ui.expand_cue.slide(
            body,
            window,
            crate::motion::ease_out_soft,
            -Self::drawer_travel(),
            0.,
        )
    }

    /// Vertical tabs: the sidebar top row has the Arke mark, then back, forward and refresh for the
    /// active pane (like Arc); the rest is window drag area. The mark sits on the sidebar's icon
    /// column; no name, since the taskbar and Alt+Tab already show it.
    fn render_brand_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::assets::Icon;
        use crate::explorer::{GoBack, GoForward, Refresh, ghost_button, ghost_button_signal};
        let (can_back, can_forward, can_refresh) = self.active_view().read(cx).nav_state();
        // With animations off, a refresh that just landed tints the button instead (#612).
        let refreshed = self.active_view().read(cx).refresh_tinted();
        let view = self.active_view().clone();
        let nav = move |run: fn(&mut Explorer, &mut Window, &mut Context<Explorer>)| {
            let view = view.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |e, cx| run(e, window, cx));
            }
        };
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
            .child(if self.settings_open()
                || self.whats_new_open()
                || ((self.recycle_open() || self.home_open()) && !can_back)
            {
                // With Settings open, or a page with nothing before it, back closes the page and
                // shows the folder under it. Home and the Recycle Bin with a history before them
                // step through it like any other location.
                ghost_button(
                    "back",
                    Icon::ArrowLeft,
                    true,
                    t!("nav.back"),
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_settings(&settings_panel::CloseSettings, window, cx);
                        this.close_recycle(window, cx);
                        this.close_home(window, cx);
                        this.close_whats_new(window, cx);
                    }),
                )
                .into_any_element()
            } else {
                // Hovering here during a drag goes back after a countdown, an escape hatch for a wrong spring-open.
                div()
                    .on_mouse_down(MouseButton::Right, Self::history_menu_listener(true, cx))
                    .child(crate::spring::back_target(
                        "sidebar",
                        crate::spring::Target::Workspace(cx.entity().downgrade()),
                        can_back,
                        ghost_button(
                            "back",
                            Icon::ArrowLeft,
                            can_back,
                            self.nav_tip(true, cx),
                            nav(|e, w, cx| e.go_back(&GoBack, w, cx)),
                        ),
                        cx,
                    ))
                    .into_any_element()
            })
            .child(
                div()
                    .on_mouse_down(MouseButton::Right, Self::history_menu_listener(false, cx))
                    .child(ghost_button(
                        "forward",
                        Icon::ArrowRight,
                        can_forward,
                        self.nav_tip(false, cx),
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
            .child(drag_area("brand", cx).h_full().flex_1().min_w_0())
            .child(div().pr(theme::s_8()).child(Self::sidebar_toggle(cx)))
    }

    /// Horizontal tabs: tabs on the top row like a browser, caption buttons on the far right.
    /// Tabs on top: the strip under the title row (of the panes, or of the page shown instead).
    pub(super) fn tab_strip_under_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Self::horizontal_tabs(cx).then(|| self.render_tab_strip(window, cx).into_any_element())
    }

    fn render_tab_strip(&self, _window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The active tab's highlight travels to the new one when it changes (#605).
        let active = self.tabs.get(self.active).map(|t| t.id);
        self.sidebar_ui.tabs_glide.target(active.as_ref());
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
                    .child(self.render_tab(ix, cx))
                    .into_any_element()
            })
            .collect();
        // The active tab is scrolled into view each time it changes (opened, switched to with keys).
        let scroll = &self.sidebar_ui.strip_scroll;
        // Again when the strip changes width (the window was made narrower, say).
        let reveal = (self.active, scroll.bounds().size.width);
        if self.sidebar_ui.strip_revealed.get() != Some(reveal) {
            // Once the tabs were laid out (the first frame after opening has no places yet).
            if scroll.bounds_for_item(self.active).is_some() {
                self.sidebar_ui.strip_revealed.set(Some(reveal));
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
            .child(self.sidebar_ui.tabs_glide.layer(scroll.clone()))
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
            .child(
                div()
                    .id("strip-new-tab")
                    .a11y_button(t!("sidebar.new_tab"))
                    .aria_keyshortcuts("Ctrl+T")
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
                        this.open_palette(&OpenPalette, window, cx);
                    })),
            )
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
            .child(Self::workspaces_button(cx))
            .child(sidebar::tab_layout_button(true, cx))
            // After the tabs, so it reads their layout of this frame.
            .child(self.strip_watch(edges))
    }
}

/// Window drag area (the system handles double click to maximize); right click opens Arke's window menu.
fn drag_area(id: &'static str, cx: &mut Context<Workspace>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .window_control_area(WindowControlArea::Drag)
        // Clicking empty title bar space ends path editing without blocking the window drag.
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                let view = this.active_view().clone();
                view.update(cx, |v, cx| v.cancel_path_edit(window, cx));
            }),
        )
        .on_mouse_up(
            gpui::MouseButton::Right,
            cx.listener(|this, e: &gpui::MouseUpEvent, window, cx| {
                this.open_window_menu(e.position, window, cx);
            }),
        )
}

impl Focusable for Workspace {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.page_focus(cx)
            .unwrap_or_else(|| self.active_view().read(cx).focus_handle(cx))
    }
}

/// Plain text tooltip.
pub(crate) struct Tooltip(pub(crate) SharedString);

thread_local! {
    /// Windows with a sidebar menu open (tab, history): their tooltips stay hidden, so a
    /// button's tooltip never shows over the menu it opened on a right click.
    static MENU_OPEN: std::cell::RefCell<std::collections::HashSet<gpui::WindowId>> =
        std::cell::RefCell::default();
}

fn note_menu_open(window: &Window, open: bool) {
    let id = window.window_handle().window_id();
    MENU_OPEN.with_borrow_mut(|set| {
        if open {
            set.insert(id);
        } else {
            set.remove(&id);
        }
    });
}

/// Whether another Arke window is open besides this one. Menus open in windows of their own
/// (`popup.rs`), so not every window counts.
fn other_explorer_windows(cx: &App) -> bool {
    cx.windows()
        .iter()
        .filter(|w| w.downcast::<Workspace>().is_some())
        .count()
        > 1
}

pub(crate) fn tooltips_hidden(window: &Window) -> bool {
    let id = window.window_handle().window_id();
    MENU_OPEN.with_borrow(|set| set.contains(&id))
}

/// Space between a control and a tooltip placed below it.
fn tooltip_gap() -> gpui::Pixels {
    theme::s_8()
}

/// Text tooltip that sits [`tooltip_gap()`] below its control instead of at the mouse, so it never
/// covers the neighbouring buttons in a toolbar. `pad` is the empty space above the card, from
/// where gpui puts tooltips (just below the mouse) down to the control's bottom edge plus the gap.
pub(crate) struct TooltipBelow {
    text: SharedString,
    pad: gpui::Pixels,
}

impl Render for TooltipBelow {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().when(!tooltips_hidden(window), |d| {
            d.pt(self.pad).child(tooltip_card(&self.text))
        })
    }
}

/// `.tooltip_below(text)` for toolbar controls: see [`TooltipBelow`].
pub(crate) trait TooltipBelowExt:
    gpui::StatefulInteractiveElement + gpui::ParentElement + Sized
{
    /// Shows `text` 8 px below this control. Adds an invisible probe child that records the
    /// control's bounds each frame (the tooltip builder only knows the mouse position); without
    /// a measurement yet it falls back to gpui's spot under the mouse.
    #[must_use]
    fn tooltip_below(self, text: impl Into<SharedString>) -> Self {
        let text: SharedString = text.into();
        let anchor: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>> =
            std::rc::Rc::default();
        let probe = Rc::clone(&anchor);
        self.child(
            gpui::canvas(
                move |bounds, _, _| probe.set(Some(bounds)),
                |_, (), _, _| {},
            )
            // Pinned to the corner: without insets an absolute child sits where it would flow
            // (after the control's content, or inside its padding).
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .tooltip(move |window, cx| {
            // gpui places the tooltip 1 px below the mouse.
            let top = window.mouse_position().y + px(1.);
            let pad = anchor
                .get()
                .map_or(px(0.), |b| (b.bottom() + tooltip_gap() - top).max(px(0.)));
            let text = text.clone();
            cx.new(|_| TooltipBelow { text, pad }).into()
        })
    }
}

impl<E: gpui::StatefulInteractiveElement + gpui::ParentElement> TooltipBelowExt for E {}

/// Text tooltip for `.tooltip(...)`.
pub(crate) fn tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text: SharedString = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // gpui puts a tooltip 1 px below the mouse, where the pointer's own arrow covers its
        // corner (#246). Like File Explorer's, it goes below the pointer instead.
        div().when(!tooltips_hidden(window), |d| {
            d.pt(POINTER_CLEARANCE).child(tooltip_card(&self.0))
        })
    }
}

/// How far below the mouse a tooltip starts: the height of the standard arrow pointer, which
/// Arke's interface scale doesn't change.
const POINTER_CLEARANCE: gpui::Pixels = px(20.);

/// The tooltip bubble itself. It fades in where it is, as quickly as a context menu (it only
/// shows after the pointer rested, so nothing waits on it).
fn tooltip_card(text: &SharedString) -> AnyElement {
    // Tooltips lay out at minimum size (max_w has no effect), so long text gets an explicit width to wrap.
    let long = text.chars().count() > 48;
    let card = div()
        .debug_selector(|| "tooltip-card".to_owned())
        .px(theme::s_8())
        .py(theme::s_4())
        .when(long, |d| d.w(theme::tooltip_max_w()))
        .rounded(theme::r_8())
        .bg(theme::overlay())
        .shadow(theme::elev_tooltip())
        .ui_font()
        .text_size(theme::fs_12())
        .text_color(theme::text())
        .child(text.clone());
    if !crate::motion::enabled() {
        return card.into_any_element();
    }
    gpui::AnimationExt::with_animation(
        card,
        "tooltip-in",
        crate::motion::menu_enter(),
        crate::motion::fade_in,
    )
    .into_any_element()
}
