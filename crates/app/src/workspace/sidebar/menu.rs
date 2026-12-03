//! The sidebar's menus (a folder's, a favorite's, a tab's, the window's, the back and
//! forward history's): their rows, and the panel they are drawn in.

use std::path::Path;

use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, MouseDownEvent, Pixels, Point,
    SharedString, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::tree::place_default_name;
use super::{SidebarAction, SidebarRow, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::kind_icon;
use crate::settings::{FAVORITES_MAX, SettingsStore};
use crate::shell::PlaceKind;
use crate::theme::{self, UiFont as _};
use crate::workspace::{Tab, Workspace};

#[cfg(test)]
use std::path::PathBuf;

/// Where a folder's menu was opened, for [`Workspace::folder_menu`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum MenuFor {
    /// A row of the tree under This PC or Network, or a drive or network card on Home; `depth` 0
    /// is the place itself.
    Tree { depth: usize },
    /// A favorite in the sidebar: a tile, a row of a name too long for one, a pinned list row.
    Favorite,
    /// A favorite card on Home (Home shows the tiles only).
    HomeFavorite,
}

/// The icon on the left of a menu row, as the file list's menu has one on each of Arke's own
/// rows. `None`: the row keeps the icon's room empty.
const fn menu_glyph(action: &SidebarAction) -> Option<Icon> {
    use SidebarAction as A;
    Some(match action {
        A::OpenInNewTab(_) | A::OpenRecycleInNewTab => Icon::TabOpen,
        A::TogglePin(_) | A::SetRecyclePinned(_) | A::TogglePinTab(_) => Icon::Pin,
        A::MoveToList(_) => Icon::ViewList,
        A::MoveToTiles(_) => Icon::ViewGrid,
        A::RenamePlace(_) | A::RenameFavorite(_) => Icon::Rename,
        A::OpenTerminal(_) => Icon::Terminal,
        A::OpenInExplorer(_) => Icon::Explorer,
        A::CopyPath(_) => Icon::CopyPath,
        A::Properties(..) => Icon::Info,
        A::OpenFile(_) => Icon::Open,
        A::RevealFile(_) | A::ShelfReveal(_) | A::HistoryJump { .. } | A::TimelineStep { .. } => {
            Icon::Folder
        }
        A::EjectDrive(_) => Icon::ArrowUp,
        A::FormatDrive(_) => Icon::Drive,
        A::DiskCleanup(_) => Icon::Trash,
        A::DisconnectDrive(_) => Icon::Power,
        A::MapDrive => Icon::NetDrive,
        A::ToggleSearchNetwork(_) => Icon::Search,
        A::RequireSecure(_) => Icon::Globe,
        A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::ShelfRemove(_)
        | A::ShelfClear
        | A::CloseTab(_)
        | A::CloseSide(_) => Icon::Close,
        A::DuplicateTab(_) => Icon::TabNew,
        A::ReopenClosedTab => Icon::Restore,
        A::Unsplit(_) => Icon::Split,
        A::ShelfToHere { is_move: false } => Icon::Copy,
        A::ShelfToHere { is_move: true } => Icon::Cut,
        A::WindowMinimize => Icon::WinMin,
        A::WindowMaximize => Icon::WinMax,
        A::WindowRestore => Icon::WinRestore,
        A::WindowClose => Icon::WinClose,
        A::OpenSettings => Icon::Settings,
        A::SetSidebarPeek(_) => Icon::Sidebar,
        A::HideSection(_) => Icon::EyeOff,
        A::ShowSection(_, true) | A::ToggleFollow(true) => Icon::Check,
        A::ShowSection(_, false)
        | A::ToggleFollow(false)
        | A::CloseOtherTabs(_)
        | A::CloseAllTabs => return None,
    })
}

/// A line goes above row `ix`: it starts another group than the row above.
fn line_before(items: &[SidebarRow], ix: usize) -> bool {
    ix.checked_sub(1)
        .and_then(|above| items.get(above))
        .zip(items.get(ix))
        .is_some_and(|((_, a), (_, b))| menu_group(a) != menu_group(b))
}

/// Rows of one group stay together and a line parts the groups, as in the file list's menu: a
/// menu is built in this order, so the lines fall where the kind of action changes.
const fn menu_group(action: &SidebarAction) -> u8 {
    use SidebarAction as A;
    match action {
        A::OpenInNewTab(_)
        | A::OpenRecycleInNewTab
        | A::OpenFile(_)
        | A::RevealFile(_)
        | A::ShelfReveal(_) => 0,
        A::TogglePin(_)
        | A::SetRecyclePinned(_)
        | A::MoveToList(_)
        | A::MoveToTiles(_)
        | A::RenamePlace(_)
        | A::RenameFavorite(_) => 1,
        A::DisconnectDrive(_)
        | A::EjectDrive(_)
        | A::FormatDrive(_)
        | A::DiskCleanup(_)
        | A::ToggleSearchNetwork(_)
        | A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::RequireSecure(_)
        | A::MapDrive => 2,
        A::OpenTerminal(_) | A::OpenInExplorer(_) | A::CopyPath(_) | A::Properties(..) => 3,
        A::TogglePinTab(_) | A::DuplicateTab(_) => 4,
        A::CloseTab(_) | A::CloseOtherTabs(_) | A::CloseAllTabs | A::ReopenClosedTab => 5,
        A::Unsplit(_) | A::CloseSide(_) => 6,
        A::WindowMinimize | A::WindowMaximize | A::WindowRestore | A::WindowClose => 7,
        A::OpenSettings => 8,
        A::ShelfToHere { .. } => 9,
        A::ShelfClear | A::ShelfRemove(_) => 10,
        A::HistoryJump { .. } | A::TimelineStep { .. } => 11,
        A::SetSidebarPeek(_) => 12,
        A::ShowSection(..) => 13,
        A::ToggleFollow(_) => 14,
        // A heading's own Hide, kept apart from the sections list under it (#465).
        A::HideSection(_) => 15,
    }
}

/// Whether `path` is the drive Windows runs from (`%SystemDrive%`).
fn is_system_drive(path: &Path) -> bool {
    std::env::var("SystemDrive").is_ok_and(|d| {
        path.to_string_lossy()
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(d.trim_end_matches('\\'))
    })
}

/// The menu of a recent file on Home. "Open file location" goes to it in Arke, as the same row
/// does for a shortcut in the file list (File Explorer's rows say "Windows File Explorer").
pub(in crate::workspace) fn file_menu(path: &Path) -> Vec<SidebarRow> {
    let path = path.to_path_buf();
    vec![
        row(t!("menu.open"), SidebarAction::OpenFile(path.clone())),
        row(
            t!("menu.open_file_location"),
            SidebarAction::RevealFile(path.clone()),
        ),
        row(t!("menu.copy_path"), SidebarAction::CopyPath(path.clone())),
        row(
            t!("menu.properties"),
            SidebarAction::Properties(path, false),
        ),
    ]
}

pub(in crate::workspace) struct SidebarMenu {
    position: Point<Pixels>,
    items: Vec<(SharedString, SidebarAction)>,
    /// The tabs when it opened: rows name tabs by index, so a tab opened or closed meanwhile
    /// would make them act on the wrong one; the menu closes instead.
    tabs: Vec<u64>,
    /// The window it is drawn in (`popup.rs`).
    popup: crate::popup::Single,
}

/// The second, dimmer text of a menu row: the folder a history entry is in.
fn menu_detail(action: &SidebarAction) -> Option<SharedString> {
    match action {
        SidebarAction::HistoryJump { loc, .. } | SidebarAction::TimelineStep { loc, .. } => loc
            .as_folder()
            .and_then(arke_core::path::parent)
            .map(|p| p.display().to_string().into()),
        _ => None,
    }
}

impl Workspace {
    /// The menu of a favorite in the sidebar, on a tile or in the list.
    pub(super) fn favorite_menu(&self, path: &Path, cx: &mut Context<Self>) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Favorite, cx)
    }

    /// The menu of a folder, wherever it is: the tree, a favorite (tile, list row or card on
    /// Home), a drive or network card on Home. One builder, so the same folder has the same rows
    /// in the same order everywhere, and drives only add their own:
    /// open in a new tab | favorites (add or remove, move, rename) | drive or network place
    /// (disconnect, eject, format, cleanup, search, forget) | Terminal, File Explorer, copy path,
    /// properties.
    /// Built when the menu opens, not each time the row is drawn.
    #[expect(clippy::too_many_lines, reason = "the groups of rows, top to bottom")]
    pub(in crate::workspace) fn folder_menu(
        &self,
        path: &Path,
        at: MenuFor,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        let place = path.to_path_buf();
        let store = SettingsStore::global(cx);
        let view = self.active_view().read(cx);
        let places = &view.places;
        let settings = &store.read(cx).settings;
        let favorite = matches!(at, MenuFor::Favorite | MenuFor::HomeFavorite);
        // The place itself (a drive, a network place, a favorite), not a folder in its tree.
        let top = !matches!(at, MenuFor::Tree { depth } if depth > 0);
        let mut items = vec![row(
            t!("sidebar.open_in_new_tab"),
            SidebarAction::OpenInNewTab(place.clone()),
        )];

        // Favorites. "Add" and "Remove" take the same row, so it stays put either way.
        items.push(row(
            if settings.is_pinned(path, places) {
                t!("sidebar.remove_favorite")
            } else {
                t!("sidebar.add_favorite")
            },
            SidebarAction::TogglePin(place.clone()),
        ));
        let on_tiles = settings.tiles(places).iter().any(|p| p == path);
        let in_list = settings.pinned.iter().any(|p| p == path);
        if on_tiles && favorite {
            items.push(row(
                // Home shows the tiles only: there is no list below them there.
                if at == MenuFor::HomeFavorite {
                    t!("home.move_to_sidebar_list")
                } else {
                    t!("sidebar.move_to_list")
                },
                SidebarAction::MoveToList(place.clone()),
            ));
        } else if in_list && top && settings.tiles(places).len() < FAVORITES_MAX {
            items.push(row(
                t!("sidebar.move_to_tiles"),
                SidebarAction::MoveToTiles(place.clone()),
            ));
        }
        if favorite {
            // The name the favorite shows (#259), not the place's.
            items.push(row(
                t!("menu.rename"),
                SidebarAction::RenameFavorite(place.clone()),
            ));
        } else if top && place_default_name(settings, places, path).is_some() {
            items.push(row(
                t!("menu.rename"),
                SidebarAction::RenamePlace(place.clone()),
            ));
        }

        // A drive's or network place's own rows.
        if top {
            let kind = places.iter().find(|p| p.path == path).map(|p| p.kind);
            let mapped = matches!(kind, Some(PlaceKind::Drive { remote: true, .. }));
            let drive = matches!(kind, Some(PlaceKind::Drive { remote: false, .. }));
            let net_place = settings.net_places.iter().any(|p| p == path);
            if mapped {
                items.push(row(
                    t!("sidebar.disconnect_drive"),
                    SidebarAction::DisconnectDrive(place.clone()),
                ));
            }
            if drive && view.services.shell.is_ejectable(path) {
                items.push(row(
                    t!("sidebar.eject"),
                    SidebarAction::EjectDrive(place.clone()),
                ));
            }
            // A disc can't be formatted or cleaned up here: File Explorer doesn't offer either.
            if drive && !view.services.shell.is_optical(path) {
                if !is_system_drive(path) {
                    items.push(row(
                        t!("menu.format_drive"),
                        SidebarAction::FormatDrive(place.clone()),
                    ));
                }
                items.push(row(
                    t!("menu.disk_cleanup"),
                    SidebarAction::DiskCleanup(place.clone()),
                ));
            }
            if mapped || net_place {
                items.push(row(
                    if crate::global_search::is_searched(settings, path) {
                        t!("sidebar.unsearch_network")
                    } else {
                        t!("sidebar.search_network")
                    },
                    SidebarAction::ToggleSearchNetwork(place.clone()),
                ));
            }
            if net_place {
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetShare(place.clone()),
                ));
            }
            if settings.remote_places.iter().any(|p| p.url == path) {
                // Only offered once plain http was allowed for it, so the choice stays visible
                // and can be taken back (#252).
                if crate::remote_shell::insecure_http_allowed(&self.services.remotes, path) {
                    items.push(row(
                        t!("sidebar.require_secure"),
                        SidebarAction::RequireSecure(place.clone()),
                    ));
                }
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetRemote(place.clone()),
                ));
            }
        }

        // What the file list's menu has for a folder. An SFTP or WebDAV location is no folder
        // Windows can open; a bare `\\server` only lists its shares (no Terminal or Properties).
        let remote = arke_core::remote::is_remote(path);
        let server = arke_core::net::bare_server(path).is_some();
        if !remote && !server {
            items.push(row(
                t!("menu.open_terminal"),
                SidebarAction::OpenTerminal(place.clone()),
            ));
        }
        if !remote {
            items.push(row(
                t!("menu.open_in_explorer"),
                SidebarAction::OpenInExplorer(place.clone()),
            ));
        }
        items.push(row(
            t!("menu.copy_path"),
            SidebarAction::CopyPath(place.clone()),
        ));
        if !remote && !server {
            items.push(row(
                t!("menu.properties"),
                SidebarAction::Properties(place, true),
            ));
        }
        items
    }

    /// The menu of a place's row in the tree (`depth` 0) or of a folder in its tree, and of a
    /// drive or network card on Home.
    pub(in crate::workspace) fn tree_menu(
        &self,
        path: &Path,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Tree { depth }, cx)
    }

    // --- Context menu ---

    /// Tests: the entries of the menu a right click on the place's row opens.
    #[cfg(test)]
    pub(crate) fn place_menu_labels_for_test(
        &self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        self.tree_menu(path, 0, cx)
            .into_iter()
            .map(|(label, _)| label.to_string())
            .collect()
    }

    /// Tests: "Rename" picked from the place's menu.
    #[cfg(test)]
    pub(crate) fn rename_place_from_menu_for_test(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_sidebar_action(SidebarAction::RenamePlace(path.to_path_buf()), window, cx);
    }

    /// Tests: `items` as their menu draws them: each label, its key on the right in brackets,
    /// and `-` for a line between two groups.
    #[cfg(test)]
    fn drawn_for_test(&self, items: &[SidebarRow], cx: &App) -> Vec<String> {
        let mut out = Vec::new();
        for (ix, (label, action)) in items.iter().enumerate() {
            if line_before(items, ix) {
                out.push("-".to_owned());
            }
            out.push(match self.menu_shortcut(action, cx) {
                Some(key) => format!("{label} [{key}]"),
                None => label.to_string(),
            });
        }
        out
    }

    /// Tests: the menu of folder `path` as drawn (`drawn_for_test`), opened from the tree at
    /// `depth` (`Some`), from a favorite in the sidebar (`None`), or from a card on Home (`home`).
    #[cfg(test)]
    pub(crate) fn folder_menu_drawn_for_test(
        &self,
        path: &Path,
        depth: Option<usize>,
        home: bool,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        let at = match (depth, home) {
            (_, true) => MenuFor::HomeFavorite,
            (None, false) => MenuFor::Favorite,
            (Some(depth), false) => MenuFor::Tree { depth },
        };
        let items = self.folder_menu(path, at, cx);
        self.drawn_for_test(&items, cx)
    }

    /// Tests: tab `ix`'s menu as drawn (`drawn_for_test`).
    #[cfg(test)]
    pub(crate) fn tab_menu_drawn_for_test(&self, ix: usize, cx: &App) -> Vec<String> {
        self.drawn_for_test(&self.tab_menu(ix, cx), cx)
    }

    /// Tests: the open menu's rows as drawn (`drawn_for_test`).
    #[cfg(test)]
    pub(crate) fn open_menu_drawn_for_test(&self, cx: &App) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(self.drawn_for_test(&menu.items, cx))
    }

    #[cfg(test)]
    pub(in crate::workspace) fn sidebar_menu_action_for_test(
        &self,
        ix: usize,
    ) -> Option<SidebarAction> {
        let tabs = self.tab_ids();
        self.menu
            .as_ref()
            .filter(|m| m.tabs == tabs)?
            .items
            .get(ix)
            .map(|(_, a)| a.clone())
    }

    pub(in crate::workspace) fn open_sidebar_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<(SharedString, SidebarAction)>,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.tab_ids();
        self.menu = Some(SidebarMenu {
            position,
            items,
            tabs,
            popup: crate::popup::Single::new(),
        });
        cx.stop_propagation();
        cx.notify();
    }

    /// The open menu is a back or forward menu with `pane`'s folders.
    pub(in crate::workspace) fn menu_lists_history_of(&self, pane: gpui::EntityId) -> bool {
        self.menu.as_ref().is_some_and(|m| {
            m.items
                .iter()
                .any(|(_, a)| matches!(a, SidebarAction::HistoryJump { pane: p, .. } if *p == pane))
        })
    }

    /// The labels of the open menu (a tab's, a place's, the back or forward history).
    #[cfg(test)]
    pub(crate) fn menu_labels(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(menu.items.iter().map(|(l, _)| l.to_string()).collect())
    }

    /// The second line of each row of the open menu ("" for none).
    #[cfg(test)]
    pub(crate) fn menu_details(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(
            menu.items
                .iter()
                .map(|(_, a)| menu_detail(a).map_or_default(|d| d.to_string()))
                .collect(),
        )
    }

    /// Which rows of the open menu have a check.
    #[cfg(test)]
    pub(crate) fn menu_checks(&self) -> Option<Vec<bool>> {
        let menu = self.menu.as_ref()?;
        Some(
            menu.items
                .iter()
                .map(|(_, a)| {
                    matches!(
                        a,
                        SidebarAction::ShowSection(_, true) | SidebarAction::ToggleFollow(true)
                    )
                })
                .collect(),
        )
    }

    /// The window the open menu is drawn in.
    #[cfg(test)]
    pub(crate) fn menu_window(&self) -> Option<gpui::AnyWindowHandle> {
        self.menu.as_ref()?.popup.window()
    }

    fn tab_ids(&self) -> Vec<u64> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    /// Closes the open menu if tabs were opened or closed since it opened (before paint, and
    /// before running a row).
    pub(in crate::workspace) fn drop_stale_menu(&mut self) {
        // Once a frame: the tabs are only listed while a menu is open.
        if self.menu.is_some() {
            let tabs = self.tab_ids();
            if self.menu.as_ref().is_some_and(|m| m.tabs != tabs) {
                self.menu = None;
            }
        }
    }

    /// While the tab, sidebar or history menu is open, what stays in the window: closing it on a
    /// press anywhere in the window. The menu is drawn in a window of its own (`popup.rs`).
    pub(in crate::workspace) fn render_sidebar_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_mut()?;
        let at = crate::popup::to_screen(window, menu.position);
        menu.popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            |this: &mut Self| this.menu.as_mut().map(|m| &mut m.popup),
            Self::sidebar_menu_panel,
            |this, _, cx| {
                this.menu = None;
                cx.notify();
            },
            window,
            cx,
        );
        Some(
            div()
                .absolute()
                .size_0()
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// The key or click shown on the right of a menu row, as the file list's menu shows its
    /// keys: Ctrl+click for "Open in new tab" (nothing else tells it), and the tab and window
    /// keys as they are set in Settings.
    fn menu_shortcut(&self, action: &SidebarAction, cx: &App) -> Option<SharedString> {
        use SidebarAction as A;
        let store = SettingsStore::try_global(cx);
        let key = |id: &str| {
            let overrides = store
                .as_ref()
                .map_or_else(Default::default, |s| s.read(cx).settings.shortcuts.clone());
            crate::commands::find(id)
                .and_then(|c| crate::commands::shown_key(c, &overrides))
                .map(SharedString::from)
        };
        match action {
            A::OpenInNewTab(_) | A::OpenRecycleInNewTab => {
                Some(t!("menu.ctrl_click").into_owned().into())
            }
            // The key works on the active tab: the whole tab unless it is split, else its active
            // side.
            A::CloseTab(ix)
                if *ix == self.active && !self.tabs.get(*ix).is_some_and(Tab::is_split) =>
            {
                key("close_tab")
            }
            A::CloseSide(ix) if *ix == self.active => key("close_tab"),
            A::ReopenClosedTab => key("reopen_closed_tab"),
            A::OpenSettings => key("open_settings"),
            A::WindowClose => Some("Alt+F4".into()),
            _ => None,
        }
    }

    /// The tab, sidebar or history menu's panel, drawn in its own window. It looks like the file
    /// list's menu: an icon on each row, the key on the right, lines between groups of rows.
    #[expect(
        clippy::too_many_lines,
        reason = "one row builder, shared by every sidebar menu"
    )]
    fn sidebar_menu_panel(
        &mut self,
        max_h: Pixels,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let owner = menu.popup.owner();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(menu.items.len() * 2);
        for (ix, (label, action)) in menu.items.iter().enumerate() {
            if line_before(&menu.items, ix) {
                rows.push(
                    div()
                        .h(px(1.))
                        .my(theme::s_4())
                        .mx(theme::s_8())
                        .bg(theme::line())
                        .into_any_element(),
                );
            }
            let action = action.clone();
            let folder = matches!(
                action,
                SidebarAction::HistoryJump { .. } | SidebarAction::TimelineStep { .. }
            );
            // Where a history folder is, so two folders of the same name tell apart.
            let detail = menu_detail(&action);
            let shortcut = self.menu_shortcut(&action, cx);
            // A shown section's row in the menu of the sidebar's empty space has its check.
            let checked = matches!(
                action,
                SidebarAction::ShowSection(_, true) | SidebarAction::ToggleFollow(true)
            );
            // A history folder is drawn as a folder; the other rows get their command's icon.
            let glyph = if folder { None } else { menu_glyph(&action) };
            let mark = div()
                .size(theme::icon())
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(folder, |d| {
                    d.child(kind_icon(FileKind::Folder, theme::icon()))
                })
                .children(glyph.map(|glyph| {
                    svg()
                        .path(glyph.path())
                        .size(theme::icon())
                        .text_color(theme::text_muted())
                }));
            rows.push(
                div()
                    .id(("sidebar-menu-item", ix))
                    .a11y_menu_item(label.clone(), true, checked, false)
                    .when_some(
                        shortcut.clone(),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .h(theme::h_ctl_sm() + theme::s_4())
                    .mx(theme::s_4())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash()))
                    .child(mark)
                    .child(
                        div()
                            .when(folder, gpui::Styled::flex_none)
                            .when(!folder, |d| d.flex_1().min_w_0().truncate())
                            .child(label.clone()),
                    )
                    .when_some(detail, |d, detail| {
                        d.child(
                            div()
                                .min_w_0()
                                .max_w(crate::theme::scaled_px(320.))
                                .truncate()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .child(detail),
                        )
                    })
                    .when_some(shortcut, |d, s| {
                        d.child(
                            div()
                                .flex_none()
                                .pl(theme::s_16())
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(s),
                        )
                    })
                    .on_click(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, _: &ClickEvent, window, cx| {
                            this.drop_stale_menu();
                            if this.menu.is_some() {
                                this.run_sidebar_action(action.clone(), window, cx);
                            }
                            cx.notify();
                        },
                    ))
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("sidebar-menu")
                .role(gpui::Role::Menu)
                .occlude()
                // As wide as the file list's menu at least.
                .min_w(crate::theme::scaled_px(240.))
                .max_h(max_h)
                .overflow_y_scroll()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_14())
                .text_color(theme::text())
                .children(rows)
                // Like the list's context menu: fades in, again for each new menu.
                .with_animation(
                    gpui::ElementId::Name(format!("sidebar-menu-{:?}", menu.position).into()),
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element(),
        )
    }

    /// Right click on the draggable title bar area: Arke's window menu instead of the Windows system menu.
    pub(crate) fn open_window_menu(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let size = if window.is_maximized() {
            (t!("window.restore"), SidebarAction::WindowRestore)
        } else {
            (t!("window.maximize"), SidebarAction::WindowMaximize)
        };
        let items = vec![
            (
                t!("window.minimize").to_string().into(),
                SidebarAction::WindowMinimize,
            ),
            (size.0.to_string().into(), size.1),
            (
                t!("window.close").to_string().into(),
                SidebarAction::WindowClose,
            ),
            (
                t!("settings.menu").to_string().into(),
                SidebarAction::OpenSettings,
            ),
        ];
        self.open_sidebar_menu(position, items, cx);
    }

    // --- Tabs ---

    pub(super) fn tab_menu(&self, ix: usize, cx: &App) -> Vec<(SharedString, SidebarAction)> {
        let pinned = self.tabs.get(ix).is_some_and(|t| t.pinned);
        let split = self.tabs.get(ix).is_some_and(Tab::is_split);
        // The tab's folder can go in the sidebar's favorites (the same as a folder's own menu:
        // the tiles, then the list below once they are full).
        let folder = self
            .tabs
            .get(ix)
            .map(Tab::view)
            .filter(|view| self.page_title(view.entity_id()).is_none())
            .and_then(|view| view.read(cx).display_path().map(Path::to_path_buf))
            .map(|path| {
                let places = &self.active_view().read(cx).places;
                let favorite = SettingsStore::try_global(cx)
                    .is_some_and(|s| s.read(cx).settings.is_pinned(&path, places));
                (
                    if favorite {
                        t!("sidebar.remove_favorite")
                    } else {
                        t!("sidebar.add_favorite")
                    }
                    .to_string()
                    .into(),
                    SidebarAction::TogglePin(path),
                )
            });
        let mut items = vec![
            (
                if pinned {
                    t!("sidebar.unpin_tab")
                } else {
                    t!("sidebar.pin_tab")
                }
                .to_string()
                .into(),
                SidebarAction::TogglePinTab(ix),
            ),
            (
                t!("sidebar.duplicate_tab").to_string().into(),
                SidebarAction::DuplicateTab(ix),
            ),
        ];
        items.extend(folder);
        // Its key (Ctrl+W) is on the right of the row (`menu_shortcut`).
        items.push(row(t!("sidebar.close_tab"), SidebarAction::CloseTab(ix)));
        // Pinned tabs are spared by both, so offer them only when they would close something.
        let others = self
            .tabs
            .iter()
            .enumerate()
            .any(|(i, t)| i != ix && !t.pinned);
        if others {
            items.push((
                t!("sidebar.close_other_tabs").to_string().into(),
                SidebarAction::CloseOtherTabs(ix),
            ));
        }
        if self.tabs.iter().any(|t| !t.pinned) && self.tabs.len() > 1 {
            items.push((
                t!("sidebar.close_all_tabs").to_string().into(),
                SidebarAction::CloseAllTabs,
            ));
        }
        if !self.closed.is_empty() {
            items.push((
                t!("sidebar.reopen_closed_tab").to_string().into(),
                SidebarAction::ReopenClosedTab,
            ));
        }
        if split {
            items.push((
                t!("sidebar.unsplit").to_string().into(),
                SidebarAction::Unsplit(ix),
            ));
            items.push((
                t!("sidebar.close_side").to_string().into(),
                SidebarAction::CloseSide(ix),
            ));
        }
        items
    }
}

#[cfg(test)]
impl Workspace {
    /// A sidebar folder's "Open in new tab" (also Ctrl+click on it).
    pub(crate) fn sidebar_open_in_new_tab_for_test(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_sidebar_action(SidebarAction::OpenInNewTab(path), window, cx);
    }

    /// Labels of tab `ix`'s context menu.
    /// Opens tab `ix`'s context menu, as a right click on the tab does.
    pub(crate) fn open_tab_menu_for_test(&mut self, ix: usize, cx: &mut Context<Self>) {
        let items = self.tab_menu(ix, cx);
        self.open_sidebar_menu(
            gpui::point(crate::theme::scaled_px(100.), crate::theme::scaled_px(100.)),
            items,
            cx,
        );
    }

    pub(crate) fn tab_menu_labels_for_test(&self, ix: usize, cx: &App) -> Vec<String> {
        self.tab_menu(ix, cx)
            .into_iter()
            .map(|(label, _)| label.to_string())
            .collect()
    }

    /// Picks the entry labeled `label` in tab `ix`'s context menu.
    pub(crate) fn run_tab_menu_for_test(
        &mut self,
        ix: usize,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, action)) = self
            .tab_menu(ix, cx)
            .into_iter()
            .find(|(l, _)| l.as_ref() == label)
        else {
            panic!("no {label:?} in the tab menu");
        };
        self.run_sidebar_action(action, window, cx);
    }

    /// The entries of the menu a right click on a favorite (tile or list row) opens.
    pub(crate) fn favorite_menu_labels_for_test(
        &self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        self.favorite_menu(path, cx)
            .into_iter()
            .map(|(label, _)| label.to_string())
            .collect()
    }

    /// "Rename" picked from a favorite's menu.
    pub(crate) fn rename_favorite_from_menu_for_test(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_sidebar_action(
            SidebarAction::RenameFavorite(path.to_path_buf()),
            window,
            cx,
        );
    }

    /// "Remove from sidebar" picked from the Recycle Bin row's menu.
    pub(crate) fn unpin_recycle_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_sidebar_action(SidebarAction::SetRecyclePinned(false), window, cx);
    }

    /// Picks the row labeled `label` in the open sidebar menu.
    pub(crate) fn run_open_menu_for_test(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = self
            .menu
            .as_ref()
            .and_then(|m| m.items.iter().find(|(l, _)| l.as_ref() == label))
            .map_or_else(
                || panic!("no {label:?} in the open menu"),
                |(_, action)| action.clone(),
            );
        self.run_sidebar_action(action, window, cx);
    }
}
