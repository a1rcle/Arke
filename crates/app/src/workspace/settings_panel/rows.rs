//! The rows and controls every settings page is built from: cards, groups, switches, dropdowns
//! and expanders, drawn with `arke_ui::components`. Each row notes itself for the search as it is
//! built (`search.rs`), and a row whose setting differs from its default puts its "↺" before its
//! control (`reset.rs`).

use std::borrow::Cow;
use std::rc::Rc;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, ClickEvent, Context, Entity, SharedString,
    UniformListScrollHandle, WeakEntity, Window, anchored, canvas, deferred, div, point,
    prelude::*, px, svg, uniform_list,
};
use rust_i18n::t;

use super::{SettingsPanel, reset, search};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop as _;
use crate::settings::{Settings, SettingsStore};
use crate::text_input::TextInput;
use crate::theme;

/// Minimum row height on every settings page (one or two lines of text), matching Windows 11
/// Settings.
pub(in crate::workspace) fn card_min_h() -> gpui::Pixels {
    crate::theme::scaled_px(64.)
}
/// Width of the icon column at the start of each row, so titles line up whatever the icon.
pub(in crate::workspace) fn icon_col() -> gpui::Pixels {
    crate::theme::scaled_px(20.)
}

/// What selecting a dropdown option does (change a setting, or act, like resizing a journal).
pub(super) type Applier = std::rc::Rc<dyn Fn(&mut App)>;

/// Font for each option's label, by option index (the font list draws each name in its font).
pub(super) type OptionFont = std::rc::Rc<dyn Fn(usize) -> Option<SharedString>>;

/// Open dropdown: its id, keyboard cursor, and per-option appliers for arrow keys and Enter.
pub(super) struct Dropdown {
    pub(super) id: &'static str,
    pub(super) cursor: usize,
    /// Whether the cursor is shown: only once an arrow key moved it. Opened with the mouse, the
    /// row under the pointer is the only one lit, as in a Windows combo box; the current row lit
    /// next to the hovered one read as two selections.
    pub(super) keyboard: bool,
    pub(super) options: Vec<Applier>,
    /// The window its list is drawn in (`popup.rs`).
    pub(super) popup: crate::popup::Single,
    /// Where a right-click opened it (a row's menu), in the window; `None` opens it under the
    /// control it belongs to.
    pub(super) at: Option<gpui::Point<gpui::Pixels>>,
}

/// Draws an open dropdown's list.
pub(super) type PanelBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// Slide distance for the page's small animations (dropdowns, expanders, category changes). See
/// `motion.rs`.
pub(super) const ANIM_SLIDE: f32 = crate::motion::NUDGE;

pub(super) fn anim() -> Animation {
    crate::motion::enter()
}

/// Minimum width of dropdown buttons and lists.
pub(super) fn dropdown_min_w() -> gpui::Pixels {
    crate::theme::scaled_px(148.)
}
pub(super) fn dropdown_max_h() -> gpui::Pixels {
    crate::theme::scaled_px(340.)
}
/// Lists longer than this only build the rows in view (hundreds of fonts, each in its own font).
pub(super) const LONG_LIST: usize = 12;
/// Width of the font list, which shows a sample next to each name.
pub(super) fn font_list_w() -> gpui::Pixels {
    crate::theme::scaled_px(380.)
}

/// Context for drawing controls: the open dropdown, who to update, and the viewport size
/// (the outside layer has to cover it).
pub(in crate::workspace) struct Ui {
    /// Open dropdown and the keyboard cursor in it, while shown.
    pub(super) open: Option<(&'static str, Option<usize>)>,
    /// The view whose dropdown this is.
    pub(super) view: WeakEntity<SettingsPanel>,
    pub(super) viewport: gpui::Size<gpui::Pixels>,
    pub(super) list_scroll: UniformListScrollHandle,
    /// The scrollbar of that list.
    pub(super) list_scrollbar: crate::scrollbar::ScrollbarDrag,
    /// The open dropdown puts its list here.
    pub(super) panel: Rc<std::cell::RefCell<Option<PanelBuilder>>>,
    /// Every dropdown records where its button is.
    pub(super) buttons:
        Rc<std::cell::RefCell<std::collections::HashMap<&'static str, gpui::Bounds<gpui::Pixels>>>>,
}

/// Opens (`Some`) or closes the dropdown.
pub(super) fn set_dropdown(
    view: &WeakEntity<SettingsPanel>,
    dropdown: Option<Dropdown>,
    cx: &mut App,
) {
    let _ = view.update(cx, |this, cx| {
        this.dropdown = dropdown;
        cx.notify();
    });
}

/// Changes a setting: applies now, saves in the background shortly after.
pub(in crate::workspace) fn set(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
}

/// A line under a card's title row for one more of its choices: lined up with the title, without
/// an icon of its own.
pub(super) fn sub_row(title: Cow<'static, str>, control: AnyElement) -> AnyElement {
    sub_row_with(title, None, control)
}

/// [`sub_row`] with a second line under the title.
pub(super) fn sub_row_with(
    title: Cow<'static, str>,
    desc: Option<Cow<'static, str>>,
    control: AnyElement,
) -> AnyElement {
    let a11y = crate::a11y::active();
    let title = SharedString::from(title.into_owned());
    let spoken = desc.as_ref().map(|d| SharedString::from(d.to_string()));
    let lit = search::note(&title, spoken.as_deref());
    let reset = reset::take_reset(false);
    let row = div()
        .pl(theme::s_16() + icon_col() + theme::s_16())
        .pr(theme::s_16())
        .pb(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .when(a11y, |d| {
            d.child(crate::a11y::described_scope(title.clone(), spoken))
        })
        .child(row_text(title, desc.map(row_desc)))
        .children(reset)
        .child(div().flex_none().child(control))
        .when(a11y, |d| d.child(crate::a11y::end_label_scope()));
    search::light(row, lit)
}

/// A text box for an external program's command line (`external.rs`), as wide as the update
/// route's.
pub(super) fn command_field((input, focused): (&Entity<TextInput>, bool)) -> AnyElement {
    crate::components::field_frame(focused)
        .w(theme::scaled_px(240.))
        .child(input.clone())
        .into_any_element()
}

/// A settings group: small heading, one box, hairlines between rows, as in Windows 11 Settings.
pub(in crate::workspace) fn group(
    title: Option<Cow<'static, str>>,
    rows: Vec<AnyElement>,
) -> AnyElement {
    group_with(title, None, rows)
}

/// [`group`] with a one-line note under the heading (outside the box, so every row in the box
/// keeps the same row format).
pub(in crate::workspace) fn group_with(
    title: Option<Cow<'static, str>>,
    note: Option<Cow<'static, str>>,
    rows: Vec<AnyElement>,
) -> AnyElement {
    let rows = rows.into_iter().enumerate().map(|(ix, row)| {
        div()
            .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
            .child(row)
    });
    let title = title.map(|t| SharedString::from(t.into_owned()));
    let lit = title
        .as_ref()
        .and_then(|t| search::note(t, note.as_deref()));
    let heading = (title.is_some() || note.is_some()).then(|| {
        let heading = div()
            .pt(theme::s_16())
            .pb(theme::s_8())
            .px(theme::s_4())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .children(title.map(|t| {
                // A heading screen readers can jump between (#322).
                div()
                    .id(SharedString::from(format!("group-title-{t}")))
                    .a11y(gpui::Role::Heading, t.clone())
                    .aria_level(2)
                    .text_size(theme::fs_13())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text_muted())
                    .child(t)
            }))
            .children(note.map(|n| {
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(SharedString::from(n.into_owned()))
            }));
        search::light(heading, lit)
    });
    div()
        .flex()
        .flex_col()
        .children(heading)
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(theme::r_8())
                .bg(theme::card())
                .border_1()
                .border_color(theme::line())
                .overflow_hidden()
                .children(rows),
        )
        .into_any_element()
}

/// A settings row: icon, name (and short description), control on the right. Used inside [`group`].
pub(in crate::workspace) fn card(
    icon: Icon,
    title: impl Into<SharedString>,
    desc: Option<Cow<'static, str>>,
    control: AnyElement,
) -> AnyElement {
    let spoken = desc.as_ref().map(|d| SharedString::from(d.to_string()));
    row_with(icon, title.into(), desc.map(row_desc), spoken, control)
}

/// The one row layout every settings page uses: icon column, title over an optional second line,
/// control on the right; at least [`card_min_h()`] tall and vertically centered.
pub(in crate::workspace) fn row(
    icon: Icon,
    title: SharedString,
    desc: Option<AnyElement>,
    control: AnyElement,
) -> AnyElement {
    row_with(icon, title, desc, None, control)
}

/// [`row`] with the second line as text too, which screen readers read with the control.
pub(super) fn row_with(
    icon: Icon,
    title: SharedString,
    desc: Option<AnyElement>,
    spoken: Option<SharedString>,
    control: AnyElement,
) -> AnyElement {
    // The switch or dropdown on the right is named after the row for screen readers.
    let a11y = crate::a11y::active();
    let lit = search::note(&title, spoken.as_deref());
    let reset = reset::take_reset(false);
    let row = div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .when(a11y, |d| {
            d.child(crate::a11y::described_scope(title.clone(), spoken))
        })
        .child(row_icon(icon, theme::text_muted()))
        .child(row_text(title, desc))
        .children(reset)
        .child(div().flex_none().child(control))
        .when(a11y, |d| d.child(crate::a11y::end_label_scope()));
    search::light(row, lit)
}

/// A row whose choices are drawn under its title rather than beside it (the theme's tiles, the
/// accent's swatches): the title row as [`card`] with the name of the `chosen` one on its right,
/// where the choices don't show their names, and `body` under it, lined up with the title.
pub(super) fn row_over(
    icon: Icon,
    title: impl Into<SharedString>,
    desc: Option<Cow<'static, str>>,
    chosen: Option<String>,
    body: AnyElement,
) -> AnyElement {
    let chosen = div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .children(chosen)
        .into_any_element();
    div()
        .flex()
        .flex_col()
        .child(card(icon, title, desc, chosen))
        .child(
            div()
                .pl(theme::s_16() + icon_col() + theme::s_16())
                .pr(theme::s_16())
                .pb(theme::s_16())
                .child(body),
        )
        .into_any_element()
}

/// A row whose control is a set of chips: they wrap to more lines as the row narrows, and the
/// title keeps a third of the row, instead of the chips staying on one line and squeezing the
/// title to a letter a line (#313, with a wider fallback font or a narrow window).
pub(super) fn wrapping_card(
    id: &'static str,
    icon: Icon,
    title: impl Into<SharedString>,
    desc: Option<Cow<'static, str>>,
    control: AnyElement,
) -> AnyElement {
    let title = title.into();
    let a11y = crate::a11y::active();
    let spoken = desc.as_ref().map(|d| SharedString::from(d.to_string()));
    let lit = search::note(&title, spoken.as_deref());
    let reset = reset::take_reset(false);
    let row = div()
        .debug_selector(move || id.to_owned())
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .when(a11y, |d| {
            d.child(crate::a11y::described_scope(title.clone(), spoken))
        })
        .child(row_icon(icon, theme::text_muted()))
        .child(row_text(title, desc.map(row_desc)).min_w(gpui::relative(1. / 3.)))
        .children(reset)
        .child(div().min_w_0().child(control))
        .when(a11y, |d| d.child(crate::a11y::end_label_scope()));
    search::light(row, lit)
}

/// Icon centered in the fixed icon column.
pub(in crate::workspace) fn row_icon(icon: Icon, color: gpui::Rgba) -> gpui::Div {
    div()
        .w(icon_col())
        .flex_none()
        .flex()
        .justify_center()
        .child(
            svg()
                .path(icon.path())
                .flex_none()
                .size(theme::icon())
                .text_color(color),
        )
}

/// Title and an optional second line.
pub(in crate::workspace) fn row_text(title: SharedString, desc: Option<AnyElement>) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(title)
        .children(desc)
}

/// Second line of a row: a short description or status.
pub(in crate::workspace) fn row_desc(text: Cow<'static, str>) -> AnyElement {
    div()
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(SharedString::from(text.into_owned()))
        .into_any_element()
}

/// Dropdown for picking one of a few options. The button shows the current value; the list checks the selected one.
/// While open, an invisible layer covers the rest so an outside click only closes the menu.
pub(in crate::workspace) fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, Cow<'static, str>)],
    current: T,
    apply: impl Fn(&mut Settings, T) + Clone + 'static,
    ui: &Ui,
) -> AnyElement {
    choice_with(
        id,
        options,
        current,
        move |value, cx| {
            let apply = apply.clone();
            set(cx, move |st| apply(st, value));
        },
        None,
        ui,
    )
}

/// [`choice`] where picking runs `pick` (not necessarily a setting), and `fonts` optionally gives
/// each option's label its own font.
#[expect(
    clippy::too_many_lines,
    reason = "Button, list and outside layer are parts of one control; splitting them makes it harder to read"
)]
pub(in crate::workspace) fn choice_with<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, Cow<'static, str>)],
    current: T,
    pick: impl Fn(T, &mut App) + Clone + 'static,
    fonts: Option<OptionFont>,
    ui: &Ui,
) -> AnyElement {
    let (open, cursor) = match ui.open {
        Some((open, cursor)) if open == id => (true, cursor),
        _ => (false, None),
    };
    let at = options
        .iter()
        .position(|(value, _)| *value == current)
        .unwrap_or(0);
    let label = options
        .iter()
        .find(|(value, _)| *value == current)
        .map_or_default(|(_, label)| label.to_string());
    let label_font = fonts.as_ref().and_then(|font| font(at));
    let view = ui.view.clone();
    let long = options.len() > LONG_LIST;
    let button = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_combo(label.clone(), open)
        .key_stop()
        .h(theme::h_ctl())
        .min_w(dropdown_min_w())
        .pl(theme::s_12())
        .pr(theme::s_8())
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_12())
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line_strong())
        .cursor_pointer()
        .when(open, |d| d.bg(theme::wash_strong()))
        .when(!open, |d| {
            d.bg(theme::wash()).hover(|s| s.bg(theme::wash_strong()))
        })
        .child(
            div()
                .when_some(label_font, gpui::Styled::font_family)
                .child(label),
        )
        .child(
            svg()
                .path(Icon::ChevronRight.path())
                .flex_none()
                .size(theme::icon_sm())
                .text_color(theme::text_subtle())
                .with_transformation(gpui::Transformation::rotate(gpui::radians(
                    std::f32::consts::FRAC_PI_2,
                ))),
        );
    // Hand the per-option actions to the keyboard handling: the open list's, and the closed
    // button's, whose arrow keys pick the neighbouring option as a Windows combo box does (#322).
    let appliers: std::rc::Rc<[Applier]> = options
        .iter()
        .map(|(value, _)| {
            let value = *value;
            let pick = pick.clone();
            std::rc::Rc::new(move |cx: &mut App| pick(value, cx)) as Applier
        })
        .collect();
    // Opens the list; `keyboard` when a key or a screen reader opened it (the cursor shows).
    let open_list = {
        let view = view.clone();
        let scroll = ui.list_scroll.clone();
        let appliers = std::rc::Rc::clone(&appliers);
        std::rc::Rc::new(move |keyboard: bool, cx: &mut App| {
            // A long list opens scrolled to the current choice.
            if long {
                scroll.scroll_to_item(at, gpui::ScrollStrategy::Center);
            }
            set_dropdown(
                &view,
                Some(Dropdown {
                    id,
                    cursor: at,
                    keyboard,
                    options: appliers.to_vec(),
                    popup: crate::popup::Single::new(),
                    at: None,
                }),
                cx,
            );
        })
    };
    let button = button
        .on_click({
            let open_list = std::rc::Rc::clone(&open_list);
            // Opened by Space or Enter: the keyboard cursor shows in the list.
            move |event: &ClickEvent, _, cx| open_list(event.is_keyboard(), cx)
        })
        .on_key_down({
            let open_list = std::rc::Rc::clone(&open_list);
            let appliers = std::rc::Rc::clone(&appliers);
            move |event: &gpui::KeyDownEvent, _, cx| {
                // An open list has its own keys (`DropdownUp` and the others).
                if open {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let mods = event.keystroke.modifiers;
                if (mods.alt && key == "down" && !mods.control && !mods.shift && !mods.platform)
                    || (key == "f4" && !mods.modified())
                {
                    cx.stop_propagation();
                    open_list(true, cx);
                    return;
                }
                if mods.modified() {
                    return;
                }
                let Some(to) = crate::components::dropdown::step(at, appliers.len(), key) else {
                    return;
                };
                cx.stop_propagation();
                if to != at
                    && let Some(apply) = appliers.get(to)
                {
                    apply(cx);
                }
            }
        })
        .a11y_on_expand({
            let view = view.clone();
            move |want, _, cx| {
                if want && !open {
                    open_list(true, cx);
                } else if !want && open {
                    set_dropdown(&view, None, cx);
                }
            }
        });
    // Where each button is, for its list to open under it.
    let buttons = std::rc::Rc::clone(&ui.buttons);
    let button = div().relative().child(button).child(
        canvas(
            move |bounds, _, _| {
                buttons.borrow_mut().insert(id, bounds);
            },
            |_, (), _, _| {},
        )
        // Pinned to the corner: without insets an absolute child sits where it would flow, here
        // below the button, and the list opened a button's height too low.
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    );
    if !open {
        return div().child(button).into_any_element();
    }
    let count = options.len();
    let rows: std::rc::Rc<Vec<(T, SharedString)>> = std::rc::Rc::new(
        options
            .iter()
            .map(|(value, label)| (*value, SharedString::from(label.to_string())))
            .collect(),
    );
    let row = {
        let view = view.clone();
        move |ix: usize| {
            let (value, label) = rows[ix].clone();
            let on = value == current;
            let font = fonts.as_ref().and_then(|font| font(ix));
            let view = view.clone();
            let pick = pick.clone();
            crate::components::DropdownOption::new((id, ix), label.clone())
                .selector(format!("{id}-{ix}"))
                .selected(on)
                .highlighted(cursor == Some(ix))
                .position(ix, count)
                .map(|row| match font {
                    // Font list: the name and a sample, both in that font.
                    Some(font) => row.content(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(theme::s_16())
                            .font_family(font)
                            .child(div().min_w_0().truncate().child(label))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::text_subtle())
                                    .child(t!("settings.font_sample").into_owned()),
                            ),
                    ),
                    None => row,
                })
                .on_click(move |_, _, cx| {
                    pick(value, cx);
                    set_dropdown(&view, None, cx);
                })
        }
    };
    let row = std::rc::Rc::new(row);
    let list_scroll = ui.list_scroll.clone();
    let list_scrollbar = std::rc::Rc::clone(&ui.list_scrollbar);
    // At least as wide as its button, like a Windows combo box, so the edges it is lined up with
    // match.
    let min_w = ui
        .buttons
        .borrow()
        .get(id)
        .map_or_else(dropdown_min_w, |b| b.size.width.max(dropdown_min_w()));
    // The list is drawn in a window of its own (`popup.rs`), under the button and past the
    // window's edge when it has to be; `SettingsPanel::sync_dropdown_popup` opens it.
    *ui.panel.borrow_mut() = Some(std::rc::Rc::new(move |_: &mut Window, _: &mut App| {
        let row = std::rc::Rc::clone(&row);
        let list = if long {
            // Only the rows in view are built, each in its own font.
            let height = (theme::h_ctl_md() * count as f32).min(dropdown_max_h() - theme::s_8());
            div()
                .relative()
                .w(font_list_w())
                .child(
                    uniform_list((id, usize::MAX - 3), count, move |range, _, _| {
                        range
                            .map(|ix| row(ix).into_any_element())
                            .collect::<Vec<_>>()
                    })
                    .track_scroll(&list_scroll)
                    .h(height),
                )
                // The same scrollbar as the other long lists, over the rows.
                .child(crate::scrollbar::scrollbar(
                    list_scroll.0.borrow().base_handle.clone(),
                    std::rc::Rc::clone(&list_scrollbar),
                ))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .children((0..count).map(|ix| row(ix)))
                .into_any_element()
        };
        crate::components::Dropdown::new((id, usize::MAX - 1), count)
            .scrolls(!long)
            .max_h(dropdown_max_h())
            .min_w(min_w)
            .child(list)
            .into_any_element()
    }));
    div()
        .child(button)
        .child(scrim(id, ui.viewport, view))
        .into_any_element()
}

/// The invisible layer over the page while a dropdown or a row's menu is open: a click outside
/// the list only closes it.
pub(super) fn scrim(
    id: &'static str,
    viewport: gpui::Size<gpui::Pixels>,
    view: WeakEntity<SettingsPanel>,
) -> AnyElement {
    deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .id((id, usize::MAX))
                .w(viewport.width)
                .h(viewport.height)
                .occlude()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    set_dropdown(&view, None, cx);
                }),
        ),
    )
    .with_priority(1)
    .into_any_element()
}

/// Expandable card. The whole header (icon, name, description, current value, chevron) is clickable;
/// options appear below when expanded.
pub(in crate::workspace) fn expander(
    id: &'static str,
    icon: Icon,
    title: impl Into<SharedString>,
    desc: Cow<'static, str>,
    summary: AnyElement,
    open: bool,
    body: AnyElement,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    expander_spoken(id, icon, title, (desc, None), summary, open, body, cx)
}

/// [`expander`] whose current value a screen reader reads with the header, before the
/// description: a state, such as Updates' "Arke is up to date" (#322).
pub(in crate::workspace) fn expander_spoken(
    id: &'static str,
    icon: Icon,
    title: impl Into<SharedString>,
    (desc, spoken): (Cow<'static, str>, Option<String>),
    summary: AnyElement,
    open: bool,
    body: AnyElement,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let title: SharedString = title.into();
    let lit = search::note(&title, Some(&*desc));
    // The header is the control: after a reset the keyboard goes back to it.
    let reset = reset::take_reset(true);
    let card = div()
        .flex()
        .flex_col()
        .child(
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .a11y_lazy(gpui::Role::Button, || title.to_string())
                .a11y_node({
                    let desc = match spoken {
                        Some(value) => format!("{value}. {desc}"),
                        None => desc.to_string(),
                    };
                    move |node| node.set_description(desc)
                })
                .a11y_open_close(open, cx.entity().downgrade(), move |this, _, cx| {
                    this.toggle_card(id, cx);
                })
                .key_stop()
                .min_h(card_min_h())
                .px(theme::s_16())
                .py(theme::s_12())
                .flex()
                .items_center()
                .gap(theme::s_16())
                .cursor_pointer()
                .hover(|s| s.bg(theme::wash()))
                .child(row_icon(icon, theme::text_muted()))
                .child(row_text(title, Some(row_desc(desc))))
                .children(reset)
                .child(div().flex_none().child(summary))
                .child(
                    svg()
                        .path(Icon::ChevronRight.path())
                        .flex_none()
                        .size(theme::icon_sm())
                        .text_color(theme::text_subtle())
                        .with_transformation(gpui::Transformation::rotate(gpui::radians(
                            if open {
                                -std::f32::consts::FRAC_PI_2
                            } else {
                                std::f32::consts::FRAC_PI_2
                            },
                        ))),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_card(id, cx))),
        )
        .when(open, |d| {
            d.child(
                div()
                    .border_t_1()
                    .border_color(theme::line())
                    .p(theme::s_16())
                    .child(body)
                    .with_animation((id, 0usize), anim(), |el, t| {
                        crate::motion::slide_in(el, t, 0., -ANIM_SLIDE)
                    }),
            )
        });
    search::light(card, lit)
}

/// A settings row's switch (the Switch component), a Tab stop, setting `toggle` when flipped.
pub(crate) fn switch(
    id: &'static str,
    on: bool,
    toggle: impl Fn(&mut Settings) + 'static,
) -> AnyElement {
    switch_with(id, on, toggle, (true, false))
}

/// [`switch`] that Tab doesn't stop at and a click doesn't focus, for a flyout over the folder:
/// the keys stay with the folder (the view options' tree switch). `claim`: read as focused, the
/// flyout having the keyboard on it (#322).
pub(crate) fn flyout_switch(
    id: &'static str,
    on: bool,
    toggle: impl Fn(&mut Settings) + 'static,
    claim: bool,
) -> AnyElement {
    switch_with(id, on, toggle, (false, claim))
}

/// `stop`: a Tab stop; `claim`: read as focused (see [`flyout_switch`]).
fn switch_with(
    id: &'static str,
    on: bool,
    toggle: impl Fn(&mut Settings) + 'static,
    (stop, claim): (bool, bool),
) -> AnyElement {
    crate::components::Switch::new(id, on)
        .when(stop, crate::components::Switch::key_stop)
        .claim(claim)
        .on_toggle(move |_, _, cx| set(cx, &toggle))
        .into_any_element()
}

pub(in crate::workspace) fn text_button(
    id: &'static str,
    label: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    crate::components::Button::new(id, label.to_string())
        .in_row()
        .key_stop()
        .on_click(on_click)
        .into_any_element()
}

/// A section that only matters while `on`: otherwise dimmed, and a cover takes the clicks. The
/// wheel still goes through, so the page scrolls with the pointer over it.
pub(super) fn needs(on: bool, section: AnyElement) -> AnyElement {
    if on {
        return section;
    }
    div()
        .relative()
        .child(div().opacity(0.45).child(section))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .block_mouse_except_scroll()
                .cursor_default(),
        )
        .into_any_element()
}
