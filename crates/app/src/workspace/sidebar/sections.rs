//! The sidebar's sections: each one's heading, which collapses the section and hides it,
//! the rows dropping in under a heading just expanded, and the menu of the sidebar's empty
//! space that brings hidden sections back (#323).

use std::rc::Rc;

use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Div, MouseButton, MouseDownEvent,
    SharedString, Stateful, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::{Sidebar, SidebarAction, SidebarEvent, SidebarRow, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::{SettingsStore, SidebarSection};
use crate::theme;
use crate::workspace::Workspace;
use crate::workspace::sidebar_keys::NavRow;

impl Sidebar {
    /// The rows of `section` from `start` on: just expanded by its heading, they drop in under it
    /// like a folder's in the tree.
    pub(in crate::workspace) fn drop_in(
        &self,
        section: SidebarSection,
        items: &mut Vec<AnyElement>,
        start: usize,
    ) {
        let (cued, cue) = &self.section_cue;
        if *cued != Some(section) {
            return;
        }
        let Some(t) = self.cue_progress(cue) else {
            return;
        };
        let rows: Vec<AnyElement> = items.drain(start..).collect();
        items.extend(crate::motion::drop_in(rows, t));
    }

    /// A section's heading. A click collapses the section to it or expands it again
    /// (remembered), like File Explorer's groups. The chevron at its right shows on hover, and
    /// always while collapsed so the section doesn't seem to be gone. `buttons` sit before the
    /// chevron and keep their clicks to themselves. Callers add the drops the heading takes.
    pub(super) fn section_header(
        &self,
        section: SidebarSection,
        collapsed: bool,
        buttons: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (id, title) = section_id(section);
        let (cued, cue) = &self.section_cue;
        let turning = (*cued == Some(section) && cue.live_at(std::time::Instant::now()))
            .then(|| cue.serial());
        let turn = move |t: f32| {
            gpui::Transformation::rotate(gpui::percentage(if collapsed {
                0.25 * (1. - t)
            } else {
                0.25 * t
            }))
        };
        let glyph = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .text_color(theme::text_subtle());
        let glyph = match turning {
            Some(serial) => glyph
                .with_animation(
                    gpui::ElementId::Name(format!("{id}-chev-{serial}").into()),
                    crate::motion::fast(),
                    move |s, t| s.with_transformation(turn(t)),
                )
                .into_any_element(),
            None => glyph.with_transformation(turn(1.)).into_any_element(),
        };
        let header = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_button(title.clone())
            .a11y_open_close(!collapsed, cx.entity().downgrade(), move |this, _, cx| {
                this.toggle_section(section, cx);
            })
            .group(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            // The chevron follows the title, so the heading's buttons keep the right edge and
            // line up across sections whether or not the chevron shows.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .child(section_label(id, section_icon(section), title))
                    .child(
                        div()
                            .h(theme::h_row_side())
                            .ml(-theme::s_4())
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(!collapsed, |d| {
                                d.invisible().group_hover(id, gpui::Styled::visible)
                            })
                            .child(glyph),
                    ),
            )
            .when(!buttons.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        // A click on a button doesn't collapse the section too.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(buttons),
                )
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_section(section, cx);
            }))
            // Home, Favorites, This PC and Network can be hidden (#323, #387); the menu also
            // brings them back (#465), as a right click elsewhere on the sidebar does.
            .when(HIDEABLE.contains(&section), |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                        // Taken here, as opening the menu took it: the press is this heading's.
                        cx.stop_propagation();
                        let items = section_menu(section, cx);
                        cx.emit(SidebarEvent::OpenMenu {
                            position: e.position,
                            items,
                        });
                    }),
                )
            });
        self.nav_row(
            header,
            SharedString::from(format!("section-{id}")),
            false,
            move || NavRow {
                depth: 0,
                expanded: Some(!collapsed),
                open: Rc::new(move |this, _, cx| this.toggle_section(section, cx)),
                expand: Some(Rc::new(move |this, want, cx| {
                    if want == collapsed {
                        this.toggle_section(section, cx);
                    }
                })),
            },
            self.workspace.clone(),
        )
    }

    /// Collapses a section or expands it again (remembered). This PC expanded again catches up
    /// with the current folder.
    pub(super) fn toggle_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        self.section_cue.0 = Some(section);
        self.section_cue.1.fire();
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.toggle_collapsed(section), cx);
        });
        cx.notify();
    }
}

/// Section heading: its icon, then its title, a row as tall as the sidebar's rows in every
/// density. `id` names the icon's debug selector (`{id}-icon`).
pub(super) fn section_label(
    id: &'static str,
    icon: Icon,
    text: impl Into<SharedString>,
) -> impl IntoElement {
    let text: SharedString = text.into();
    div()
        .flex_none()
        .h(theme::h_row_side())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .px(theme::s_8())
        // Section heading (like Files): item size, semibold and full ink, so the groups read as
        // headings rather than captions; the weight alone sets them apart from the items. The
        // icon is plain and muted, so it marks the group without competing with the colored
        // place icons of the rows.
        .text_size(theme::fs_14())
        .font_weight(theme::FW_STRONG)
        .text_color(theme::text())
        .child(
            svg()
                .debug_selector(move || format!("{id}-icon"))
                .path(icon.path())
                .flex_none()
                .size(theme::icon())
                .text_color(theme::text_muted()),
        )
        .child(text)
}

/// The hairline that sets a section apart from what is above it. Not part of the heading, so
/// it takes no clicks and the keyboard cursor's outline stays on the heading's row.
pub(super) fn section_rule(id: &'static str) -> AnyElement {
    div()
        .debug_selector(move || format!("{id}-rule"))
        .flex_none()
        .h(theme::side_rule_h())
        .px(theme::s_8())
        .flex()
        .items_center()
        .child(div().w_full().h(px(1.)).bg(theme::line()))
        .into_any_element()
}

/// A section heading's element id (also its debug selector and hover group) and title.
pub(super) fn section_id(section: SidebarSection) -> (&'static str, SharedString) {
    let (id, title) = match section {
        // Home has its row, not a heading.
        SidebarSection::Home => ("open-home", t!("home.title")),
        // Kept from when the heading only labelled the pinned list.
        SidebarSection::Favorites => ("pin-list-label", t!("sidebar.favorites")),
        SidebarSection::ThisPc => ("this-pc-header", t!("sidebar.this_pc")),
        SidebarSection::Network => ("network-header", t!("sidebar.network")),
        // The Shelf's row, not a heading; the name is what the menu of the empty space lists.
        SidebarSection::Shelf => ("shelf-row", t!("shelf.title")),
    };
    (id, title.into_owned().into())
}

/// The icon before a section's title: a pin for what was pinned, a drive for This PC, a globe
/// for the network.
const fn section_icon(section: SidebarSection) -> Icon {
    match section {
        SidebarSection::Home => Icon::KfHome,
        SidebarSection::Favorites => Icon::Pin,
        SidebarSection::ThisPc => Icon::Drive,
        SidebarSection::Network => Icon::Globe,
        SidebarSection::Shelf => Icon::Shelf,
    }
}

/// The sections that can be hidden (#323, #387), in the order the menu of the sidebar's empty
/// space lists them.
const HIDEABLE: [SidebarSection; 5] = [
    SidebarSection::Home,
    SidebarSection::Favorites,
    SidebarSection::Shelf,
    SidebarSection::ThisPc,
    SidebarSection::Network,
];

/// The menu of a hideable section's heading (or Home's row): Hide, then the menu of the
/// sidebar's empty space, so a hidden section can be brought back from any heading (#465).
pub(in crate::workspace) fn section_menu(section: SidebarSection, cx: &App) -> Vec<SidebarRow> {
    let mut items = vec![row(
        t!("sidebar.hide_section"),
        SidebarAction::HideSection(section),
    )];
    items.extend(Workspace::sidebar_space_menu(cx));
    items
}

/// Whether a section of the sidebar is hidden (#323).
pub(in crate::workspace) fn section_hidden(section: SidebarSection, cx: &App) -> bool {
    SettingsStore::try_global(cx).is_some_and(|s| s.read(cx).settings.is_hidden(section))
}

impl Workspace {
    /// Hides a section of the sidebar or shows it again (#323). Its room goes to the tabs below.
    pub(super) fn show_section(section: SidebarSection, shown: bool, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.set_hidden(section, !shown), cx);
        });
    }

    /// The menu of the sidebar's empty space (#323): the sections that can be hidden, checked
    /// while shown, then "Expand to open folder" (#416), then the Recycle Bin once it was removed
    /// from the favorites, which had no way back there but its page's pin button (#308).
    pub(super) fn sidebar_space_menu(cx: &App) -> Vec<SidebarRow> {
        let mut items: Vec<SidebarRow> = HIDEABLE
            .into_iter()
            .map(|section| {
                (
                    section_id(section).1,
                    SidebarAction::ShowSection(section, !section_hidden(section, cx)),
                )
            })
            .collect();
        let follow =
            SettingsStore::try_global(cx).is_some_and(|s| s.read(cx).settings.sidebar_follow);
        items.push(row(
            t!("sidebar.follow_folder"),
            SidebarAction::ToggleFollow(follow),
        ));
        if SettingsStore::try_global(cx).is_some_and(|s| !s.read(cx).settings.recycle_pinned) {
            items.push(row(
                t!("sidebar.add_recycle"),
                SidebarAction::SetRecyclePinned(true),
            ));
        }
        items
    }

    /// Collapses a section or expands it again. This PC expanded again catches up with the
    /// current folder.
    fn toggle_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.toggle_section(section, cx));
        cx.notify();
    }
}
