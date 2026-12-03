//! Drawing an open menu: the element in the menu's own window that keeps its keys, one popup
//! window per level, and the rows, buttons and pins of a level.

use std::rc::Rc;

use gpui::{
    AnimationExt, AnyElement, AnyWindowHandle, App, ClickEvent, Context, ElementId, HighlightStyle,
    InteractiveElement, IntoElement, MouseDownEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, StyledText, UnderlineStyle, WeakEntity, Window, canvas,
    div, img, prelude::FluentBuilder, px, svg,
};
use rust_i18n::t;

use super::access::{Cues, button_key, button_text_access, click_command, drawn_text};
use super::{ContextMenu, LEVEL_STRIDE, LevelPopup, MenuCommand, MenuEntry, MenuItem};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::Explorer;
use crate::media::MenuIcon;
use crate::settings::SettingsStore;
use crate::shell::Access;
use crate::theme::{self, UiFont as _};

/// A row's text with its access key underlined, when the underlines are shown. The CJK form
/// writes the key after the text, as `(O)`, which is there whether underlined or not.
fn access_text(label: SharedString, access: Option<Access>, cues: Cues) -> AnyElement {
    let Some(access) = access else {
        return label.into_any_element();
    };
    let (text, at) = drawn_text(label, access);
    let end = at + access.key.len_utf8();
    if !cues.shown() || text.get(at..end).is_none() {
        return text.into_any_element();
    }
    let underline = HighlightStyle {
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: None,
            wavy: false,
        }),
        ..HighlightStyle::default()
    };
    StyledText::new(text)
        .with_highlights([(at..end, underline)])
        .into_any_element()
}

/// [`button_key`] drawn as a small muted letter beside the top of the icon button's icon, like a
/// superscript, with no box. It is laid over the button, so the button keeps its size and nothing
/// moves when it comes and goes. Its place is set against the icon (a box the icon's size): the
/// gap after it plus the widest letter (about 10 px) fit in the space beside the icon even in the
/// narrowest button, about 45 px with five in a 240 px menu, so it never reaches the next button.
fn key_badge(key: char, enabled: bool, command: MenuCommand) -> AnyElement {
    div()
        .debug_selector(move || format!("menu-action-key-{command:?}"))
        .absolute()
        .top(-theme::s_2())
        .left(theme::icon() + theme::s_4())
        .text_size(theme::fs_11())
        .line_height(gpui::relative(theme::LH_TIGHT))
        .text_color(if enabled {
            theme::text_muted()
        } else {
            theme::text_disabled()
        })
        .child(key.to_string())
        .into_any_element()
}

impl Explorer {
    /// While a menu is open, what stays in its own window: its keys and focus, and closing on a
    /// press anywhere in the window. Its levels are drawn in windows of their own
    /// (`render_menu_popup`), opened from here as levels open.
    pub(in crate::explorer) fn render_context_menu(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.sync_menu_popups(cx);
        let menu = self.context_menu.open.as_ref()?;
        Some(
            div()
                .id("context-menu-keys")
                .role(gpui::Role::Menu)
                .aria_label(menu_a11y_label(menu))
                .children(menu_a11y_items(menu))
                .absolute()
                .size_0()
                .key_context("ContextMenu")
                .track_focus(&menu.focus)
                .on_action(cx.listener(Self::menu_up))
                .on_action(cx.listener(Self::menu_down))
                .on_action(cx.listener(Self::menu_home))
                .on_action(cx.listener(Self::menu_end))
                .on_action(cx.listener(Self::menu_left))
                .on_action(cx.listener(Self::menu_right))
                .on_action(cx.listener(Self::menu_confirm))
                .on_action(cx.listener(Self::menu_dismiss))
                .on_key_down(cx.listener(Self::menu_key))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.close_menu(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// Opens the windows of the levels that aren't open yet. The windows of levels closed since
    /// close themselves: their content is gone (`render_menu_popup`).
    fn sync_menu_popups(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let open = &menu.open;
        let still = menu
            .popups
            .iter()
            .enumerate()
            .take_while(|(level, popup)| *level <= open.len() && popup.path[..] == open[..*level])
            .count();
        menu.popups.truncate(still);
        if menu.popups.len() > menu.open.len() || menu.opening || menu.popup_failed {
            return;
        }
        menu.opening = true;
        let this = cx.weak_entity();
        // Not now: a popup draws its level as it opens, which reads this view.
        App::defer(cx, move |cx| Self::open_menu_popups(&this, cx));
    }

    /// Opens the missing levels' windows, outer first: a submenu is placed beside its row in the
    /// window of the level before it.
    fn open_menu_popups(this: &WeakEntity<Self>, cx: &mut App) {
        while let Ok(Some((serial, path, owner, anchor, group))) =
            this.update(cx, |this, _| this.next_menu_popup())
        {
            let content: crate::popup::Content = {
                let (this, path) = (this.clone(), path.clone());
                Rc::new(move |max_h, window, cx| {
                    this.update(cx, |this, cx| {
                        this.render_menu_popup(serial, &path, max_h, window, cx)
                    })
                    .ok()
                    .flatten()
                })
            };
            let dismiss: crate::popup::Dismiss = {
                let this = this.clone();
                Rc::new(move |cx| {
                    let _ = owner.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.close_menu(window, cx))
                    });
                })
            };
            let state = crate::popup::open(owner, anchor, &group, content, dismiss, true, cx);
            let kept = this
                .update(cx, |this, _| this.keep_menu_popup(serial, path, state))
                .unwrap_or(false);
            if !kept {
                break;
            }
        }
        let _ = this.update(cx, |this, _| {
            if let Some(menu) = this.context_menu.open.as_mut() {
                menu.opening = false;
            }
        });
    }

    /// The next level to open a window for: its menu, path, owner window, place and group.
    fn next_menu_popup(
        &self,
    ) -> Option<(
        u64,
        Vec<usize>,
        AnyWindowHandle,
        crate::popup::Anchor,
        crate::popup::Group,
    )> {
        let menu = self.context_menu.open.as_ref()?;
        let level = menu.popups.len();
        let path = menu.open.get(..level)?.to_vec();
        let anchor = match level.checked_sub(1) {
            None => crate::popup::Anchor::At(menu.at.0, menu.at.1),
            Some(parent) => {
                let key = parent * LEVEL_STRIDE + path[parent];
                let geometry = Rc::downgrade(&menu.geometry);
                crate::popup::Anchor::Beside {
                    parent: Rc::downgrade(&menu.popups[parent].state),
                    row: Rc::new(move || geometry.upgrade()?.borrow().rows.get(&key).copied()),
                    pad: theme::s_4(),
                }
            }
        };
        Some((menu.serial, path, menu.owner?, anchor, menu.group.clone()))
    }

    /// Keeps the window just opened for the level at `path`, if the menu still shows that level.
    fn keep_menu_popup(
        &mut self,
        serial: u64,
        path: Vec<usize>,
        state: Option<Rc<crate::popup::PopupState>>,
    ) -> bool {
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.serial == serial)
        else {
            return false;
        };
        let Some(state) = state else {
            menu.popup_failed = true;
            return false;
        };
        if menu.popups.len() != path.len() || !menu.open.starts_with(&path) {
            return false;
        }
        menu.popups.push(LevelPopup { path, state });
        true
    }

    /// What the window of the level at `path` of menu `serial` draws: the level, or the level
    /// fading out once the menu was dismissed. `None` once it is gone, and the window closes.
    fn render_menu_popup(
        &self,
        serial: u64,
        path: &[usize],
        max_h: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let level = path.len();
        let shows = |m: &&ContextMenu| m.serial == serial && m.open.starts_with(path);
        let pinned = SettingsStore::global(cx)
            .read(cx)
            .settings
            .menu_pinned
            .clone();
        let id = path
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(".");
        if let Some(menu) = self.context_menu.open.as_ref().filter(shows) {
            // Fades in; replays when switching submenus.
            let panel = Self::render_menu_panel(menu, level, &pinned, max_h, cx);
            return Some(
                panel
                    .with_animation(
                        ElementId::Name(format!("menu-{serial}-{id}").into()),
                        crate::motion::menu_enter(),
                        crate::motion::fade_in,
                    )
                    .into_any_element(),
            );
        }
        let ghost = self
            .context_menu
            .closing
            .as_ref()
            .map(|g| &g.value)
            .filter(shows)?;
        // Dismissed: presses already go to what is below while it fades.
        crate::popup::pass_mouse_through(window);
        let panel = Self::render_menu_panel(ghost, level, &pinned, max_h, cx);
        Some(crate::motion::leave(
            panel,
            ElementId::Name(format!("menu-{serial}-{id}-leave").into()),
            0.,
            0.,
        ))
    }

    /// One menu level: frame and rows. Row and frame bounds are recorded in `geometry` after paint
    /// for submenu alignment.
    fn render_menu_panel(
        menu: &ContextMenu,
        level: usize,
        pinned: &[String],
        max_h: Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let entries = menu.level(level);
        // "More options" showing its one-time line: it doesn't come back.
        if level == 1
            && menu.pin_hint
            && menu.open.first() == menu.shell_slot.as_ref()
            && !menu.pin_hint_shown.replace(true)
        {
            cx.defer(|cx| {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.pin_hint_seen = true, cx);
                });
            });
        }
        let current = level == menu.open.len();
        let open_here = menu.open.get(level).copied();
        let marks = entries.iter().any(MenuEntry::has_mark);
        let mut rows: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| {
                let highlighted =
                    (current && menu.highlighted == Some(ix)) || open_here == Some(ix);
                Self::render_menu_row(menu, level, ix, entry, highlighted, marks, pinned, cx)
            })
            .collect();
        let footer = rows.split_off(footer_start(entries));
        let geometry = Rc::clone(&menu.geometry);
        // A level taller than the screen is capped at `max_h`: its rows scroll, and the buttons
        // at its bottom stay in view under them. One that fits lays out as a plain stack.
        div()
            .id(("context-menu", level))
            .role(gpui::Role::Menu)
            .when(level == 0, |d| d.aria_label(t!("a11y.context_menu")))
            .occlude()
            .min_w(crate::theme::scaled_px(240.))
            .max_w(crate::theme::scaled_px(420.))
            .max_h(max_h)
            .flex()
            .flex_col()
            .py(theme::s_4())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .relative()
            .child(
                canvas(
                    move |bounds, _, _| {
                        geometry.borrow_mut().panels.insert(level, bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            // Only rows in here, one child per entry, so `scroll_to_item` takes an entry's index.
            // The measuring canvas stays outside: inside, set off by the padding, it made a level
            // that fits scroll by that much.
            .child(
                div()
                    .id(("context-menu-rows", level))
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&menu.scroll(level))
                    .children(rows),
            )
            .when(!footer.is_empty(), |d| d.child(div().flex_none().children(footer)))
    }

    /// Bottom row of icon buttons: icon above label, equal widths. Resting on one closes a
    /// submenu left open by the row above, as resting on any row without a submenu does (#549).
    fn render_action_row(
        menu: &ContextMenu,
        level: usize,
        items: &[MenuItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .mx(theme::s_4())
            .flex()
            .gap(theme::s_2())
            .children(items.iter().enumerate().map(|(ix, item)| {
                let command = item.command;
                let enabled = item.enabled;
                div()
                    .id(("menu-action", ix))
                    .debug_selector(move || format!("menu-action-{command:?}"))
                    .a11y_menu_item(item.label.clone(), enabled, false, false)
                    .flex_1()
                    .py(theme::s_6())
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::s_4())
                    .rounded(theme::r_8())
                    .text_size(theme::fs_12())
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .text_color(theme::text_muted())
                            .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
                            .on_click(crate::popup::listener_in(
                                menu.owner,
                                cx,
                                move |this, event: &ClickEvent, window, cx| {
                                    this.run_menu_command(
                                        click_command(command, event.modifiers().shift),
                                        window,
                                        cx,
                                    );
                                },
                            ))
                    })
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hover_row(level, ix, false, cx);
                        }
                    }))
                    // The icon in a box of its size, which the key is placed against. Every
                    // icon button has one (`decorate`).
                    .children(item.glyph.map(|glyph| {
                        div()
                            .relative()
                            .flex_none()
                            .size(theme::icon())
                            .child(svg().path(glyph.path()).size(theme::icon()).text_color(
                                if enabled {
                                    theme::text()
                                } else {
                                    theme::text_disabled()
                                },
                            ))
                            .children(
                                button_key(item.access, menu.cues)
                                    .map(|key| key_badge(key, enabled, command)),
                            )
                    }))
                    .child(access_text(
                        item.label.clone(),
                        button_text_access(item.access),
                        menu.cues,
                    ))
            }))
            .into_any_element()
    }

    /// Pin on Windows menu rows: always visible (accent) when pinned, otherwise only on row hover.
    fn pin_button(
        key: usize,
        pin: String,
        pinned: &[String],
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let on = pinned.contains(&pin);
        div()
            .id(("menu-pin", key))
            .a11y_button(if on {
                t!("menu.unpin_command")
            } else {
                t!("menu.pin_command")
            })
            .flex_none()
            .size(crate::theme::scaled_px(22.))
            .mr(-theme::s_4())
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_4())
            .cursor_pointer()
            .when(!on, |d| d.invisible().group_hover(group.clone(), gpui::Styled::visible))
            .hover(|s| s.bg(theme::wash_strong()))
            .tooltip(crate::workspace::tooltip(if on {
                t!("menu.unpin_command")
            } else {
                t!("menu.pin_command")
            }))
            .child(svg().path(Icon::Pin.path()).size(theme::icon_sm()).text_color(if on {
                theme::signal()
            } else {
                theme::text_muted()
            }))
            // Handled here so the row doesn't run its command or close the menu.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.toggle_shell_pin(&pin, cx);
                }),
            )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "a row needs its menu, position, entry and highlight state, and draws its parts \
                  in order"
    )]
    fn render_menu_row(
        menu: &ContextMenu,
        level: usize,
        ix: usize,
        entry: &MenuEntry,
        highlighted: bool,
        marks: bool,
        pinned: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let MenuEntry::Actions(items) = entry {
            return Self::render_action_row(menu, level, items, cx);
        }
        let Some(RowParts {
            label,
            access,
            danger,
            enabled,
            icon,
            checked,
            bold,
            shortcut,
            submenu,
            command,
            glyph,
            pin,
        }) = RowParts::of(entry)
        else {
            return div()
                .h(px(1.))
                .my(theme::s_4())
                .mx(theme::s_8())
                .bg(theme::line())
                .into_any_element();
        };
        let key = level * LEVEL_STRIDE + ix;
        let geometry = Rc::clone(&menu.geometry);
        let popups = menu.group.clone();
        let mark = marks.then(|| row_mark(icon, glyph, checked));
        // Chevrons point left when this level's submenu opens to the left, and in a level that
        // itself opened to the left.
        let chevron_left = menu
            .popups
            .get(level + 1)
            .or_else(|| menu.popups.get(level))
            .is_some_and(|p| p.state.opens_left());
        let group: SharedString = format!("menu-row-{key}").into();
        let pin_button = pin.map(|pin| Self::pin_button(key, pin, pinned, group.clone(), cx));
        div()
            .id(("menu-item", key))
            .a11y_menu_item(label.clone(), enabled, checked, highlighted)
            .when(submenu, |d| {
                d.a11y_open_close(
                    menu.open.get(level) == Some(&ix),
                    cx.entity().downgrade(),
                    move |this, _, cx| this.a11y_toggle_submenu(level, ix, cx),
                )
            })
            .when_some(shortcut, gpui::StatefulInteractiveElement::aria_keyshortcuts)
            .group(group)
            .relative()
            .h(theme::h_ctl_sm() + theme::s_4())
            .mx(theme::s_4())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .when(submenu, |d| {
                d.child(
                    canvas(
                        move |bounds, _, cx| {
                            // The row moved (e.g. "Show more options" shifted down after a pin):
                            // its submenu moves along.
                            let old = geometry.borrow_mut().rows.insert(key, bounds);
                            if old != Some(bounds) {
                                popups.refresh(cx);
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .when(!enabled && !danger, |d| {
                d.text_color(theme::text_disabled())
            })
            .when(danger, |d| d.text_color(theme::danger()))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .when(highlighted, |d| d.bg(theme::wash_strong()))
                    .hover(|s| s.bg(theme::wash()))
                    .on_click(crate::popup::listener_in(
                        menu.owner,
                        cx,
                        move |this, event: &ClickEvent, window, cx| match command {
                            Some(command) => this.run_menu_command(
                                click_command(command, event.modifiers().shift),
                                window,
                                cx,
                            ),
                            None => this.click_submenu(level, ix, cx),
                        },
                    ))
            })
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                if *hovered
                    && this.pointer_has_moved(crate::popup::to_screen(window, window.mouse_position()))
                {
                    this.hover_row(level, ix, submenu && enabled, cx);
                }
            }))
            // A pointer resting on the row the menu opened under hovers it once it moves.
            .when(!menu.pointer_moved, |d| {
                d.on_mouse_move(cx.listener(
                    move |this, event: &gpui::MouseMoveEvent, window, cx| {
                        if this.pointer_has_moved(crate::popup::to_screen(window, event.position)) {
                            this.hover_row(level, ix, submenu && enabled, cx);
                        }
                    },
                ))
            })
            .children(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(bold, |d| d.font_weight(theme::FW_STRONG))
                    .child(access_text(label, access, menu.cues)),
            )
            .children(shortcut.map(|s| {
                div()
                    .flex_none()
                    .pl(theme::s_16())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(s)
            }))
            .children(pin_button)
            // Chevron points left when the submenu opens to the left.
            .when(submenu, |d| d.child(submenu_chevron(chevron_left)))
            .into_any_element()
    }
}

/// Where the part of a level that stays in view while its rows scroll begins: the row of icon
/// buttons at its end and the separator above it. `entries.len()` when it has none.
pub(super) const fn footer_start(entries: &[MenuEntry]) -> usize {
    match entries {
        [.., MenuEntry::Separator, MenuEntry::Actions(_)] => entries.len() - 2,
        [.., MenuEntry::Actions(_)] => entries.len() - 1,
        _ => entries.len(),
    }
}

/// What a row draws (separators have none).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent parts a row may draw"
)]
struct RowParts {
    label: SharedString,
    access: Option<Access>,
    enabled: bool,
    icon: Option<MenuIcon>,
    checked: bool,
    bold: bool,
    danger: bool,
    shortcut: Option<&'static str>,
    submenu: bool,
    /// Submenu rows have no command; clicking opens the submenu.
    command: Option<MenuCommand>,
    glyph: Option<Icon>,
    /// Windows menu items: pin key (row shows a pin on the right).
    pin: Option<String>,
}

/// Name of the menu level the keys move in: the context menu, or the submenu open innermost.
fn menu_a11y_label(menu: &ContextMenu) -> SharedString {
    let Some(&row) = menu.open.last() else {
        return t!("a11y.context_menu").into();
    };
    menu.level(menu.open.len() - 1)
        .get(row)
        .and_then(RowParts::of)
        .map_or_else(|| t!("a11y.context_menu").into(), |parts| parts.label)
}

/// The rows of the level the keys move in, as a screen reader is told them: items that aren't
/// drawn, under the element that has the keys, the highlighted one reported as focused.
///
/// The levels are drawn in popup windows that are never activated, and a screen reader follows
/// the focus of the active window only; the keys stay in the menu's own window, so its rows are
/// told from there too (#322).
fn menu_a11y_items(menu: &ContextMenu) -> Vec<AnyElement> {
    let mut items = Vec::new();
    for (ix, entry) in menu.level(menu.open.len()).iter().enumerate() {
        if let MenuEntry::Actions(actions) = entry {
            for (ax, item) in actions.iter().enumerate() {
                items.push(
                    div()
                        .id(("menu-a11y-action", ax))
                        .a11y_menu_item(item.label.clone(), item.enabled, false, false)
                        .into_any_element(),
                );
            }
        } else if let Some(parts) = RowParts::of(entry) {
            items.push(
                div()
                    .id(("menu-a11y-item", ix))
                    .a11y_menu_item(
                        parts.label,
                        parts.enabled,
                        parts.checked,
                        menu.highlighted == Some(ix),
                    )
                    .when(parts.submenu, |d| d.aria_expanded(false))
                    .into_any_element(),
            );
        }
    }
    items
}

impl RowParts {
    fn of(entry: &MenuEntry) -> Option<Self> {
        match entry {
            MenuEntry::Separator | MenuEntry::Actions(_) => None,
            MenuEntry::Item(it) => Some(Self {
                label: it.label.clone(),
                access: it.access,
                enabled: it.enabled,
                icon: it.icon.clone(),
                checked: it.checked,
                bold: it.bold,
                danger: it.danger,
                shortcut: it.shortcut,
                submenu: false,
                command: Some(it.command),
                glyph: it.glyph,
                pin: it.pin.clone(),
            }),
            MenuEntry::Submenu {
                label,
                access,
                enabled,
                icon,
                glyph,
                pin,
                ..
            } => Some(Self {
                label: label.clone(),
                access: *access,
                enabled: *enabled,
                icon: icon.clone(),
                checked: false,
                bold: false,
                danger: false,
                shortcut: None,
                submenu: true,
                command: None,
                glyph: *glyph,
                pin: pin.clone(),
            }),
        }
    }
}

/// Icon or check mark on the left of a row. If any row in a level has one, the whole level reserves
/// the space.
fn row_mark(icon: Option<MenuIcon>, glyph: Option<Icon>, checked: bool) -> gpui::Div {
    div()
        .size(theme::icon())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .children(icon.map(|icon| img(icon.shown()).size(theme::icon())))
        .children(glyph.filter(|_| !checked).map(|glyph| {
            svg()
                .path(glyph.path())
                .size(theme::icon())
                .text_color(theme::text_muted())
        }))
        .when(checked, |d| {
            d.child(
                svg()
                    .path(Icon::Check.path())
                    .size(theme::icon())
                    .text_color(theme::text_muted()),
            )
        })
}

/// Chevron at the right of submenu rows; points left when the submenu opens to the left.
fn submenu_chevron(left: bool) -> impl IntoElement {
    svg()
        .path(Icon::ChevronRight.path())
        .size(theme::icon())
        .flex_none()
        .text_color(theme::text_subtle())
        .when(left, |svg| {
            svg.with_transformation(gpui::Transformation::rotate(gpui::radians(
                std::f32::consts::PI,
            )))
        })
}
