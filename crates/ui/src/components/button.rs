//! Text buttons: the small outlined and filled buttons of settings rows, cards and bars, and the
//! larger ones of dialogs.

use gpui::{
    AnyView, App, ClickEvent, Div, ElementId, SharedString, Stateful, StyleRefinement, Window, div,
    prelude::*, svg,
};

use super::{ClickHandler, TooltipBuilder};
use crate::a11y::{self, A11yExt as _};
use crate::assets::Icon;
use crate::keynav::KeyStop;
use crate::theme;

/// How a [`Button`] looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Filled with the accent: the action a card or dialog suggests (Install, OK, Connect).
    Primary,
    /// Outlined: every other action (Cancel, Reset, Browse, Remove).
    #[default]
    Standard,
    /// Text only until the pointer is on it: an action that shouldn't compete with the others
    /// (the welcome guide's Skip).
    Subtle,
    /// Filled in the danger color: the OK of a dialog that deletes or removes.
    Danger,
    /// Outlined in the danger color: opens something destructive without shouting next to the
    /// other cards ("Remove Arke from this PC").
    DangerOutline,
}

impl ButtonVariant {
    /// Whether the button is filled (its text is in the color drawn on the accent).
    const fn filled(self) -> bool {
        matches!(self, Self::Primary | Self::Danger)
    }
}

/// How big a [`Button`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    /// A small control with 12 px text: buttons in settings rows, cards and bars.
    #[default]
    Small,
    /// A full control height in the text size around it: a dialog's buttons.
    Regular,
}

/// A text button, with an optional icon before the text.
///
/// The common case is `Button::new(id, label).on_click(...)`: a small outlined button, as in the
/// settings rows. Screen readers read it as a button named by its text.
#[derive(IntoElement)]
#[must_use]
pub struct Button {
    id: ElementId,
    label: SharedString,
    icon: Option<Icon>,
    variant: ButtonVariant,
    size: ButtonSize,
    disabled: bool,
    key_stop: bool,
    in_row: bool,
    selector: Option<String>,
    on_click: Option<ClickHandler>,
    tooltip: Option<TooltipBuilder>,
    refine: StyleRefinement,
}

impl Button {
    /// A button reading `label`. `id` is its element id, and the debug selector tests find it by.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            variant: ButtonVariant::default(),
            size: ButtonSize::default(),
            disabled: false,
            key_stop: false,
            in_row: false,
            selector: None,
            on_click: None,
            tooltip: None,
            refine: StyleRefinement::default(),
        }
    }

    /// How it looks (outlined by default).
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// How big it is (small by default).
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// An icon before the text.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Greyed out and inert: no hover, no click, not a Tab stop, and read as unavailable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A stop of the page's Tab order ([`crate::keynav`]): Space and Enter press it, and a ring
    /// shows when it has the keyboard. Settings pages and their dialogs use this.
    pub fn key_stop(mut self) -> Self {
        self.key_stop = true;
        self
    }

    /// Sits in a settings row: screen readers read the row's title with the text ("What's new,
    /// View"), as the text alone doesn't say what it acts on (see
    /// [`crate::a11y::A11yExt::a11y_row_button`]).
    pub fn in_row(mut self) -> Self {
        self.in_row = true;
        self
    }

    /// The debug selector tests find it by, when it isn't the id.
    pub fn selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
        self
    }

    /// What a click (or Space and Enter on a [`Self::key_stop`]) runs.
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// The tooltip shown while the pointer rests on it, built by the caller.
    pub fn tooltip(mut self, build: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(build));
        self
    }

    /// The button as the `div` it draws, for what the app adds itself (a tooltip below it, a
    /// toolbar's key handling). A click handler added to it runs even while disabled.
    pub fn into_div(self) -> Stateful<Div> {
        let Self {
            id,
            label,
            icon,
            variant: style,
            size,
            disabled,
            key_stop,
            in_row,
            selector,
            on_click,
            tooltip,
            refine,
        } = self;
        let enabled = !disabled;
        let selector = selector.unwrap_or_else(|| id.to_string());
        // The icon lights up with the text under the pointer.
        let group = icon.map(|_| SharedString::from(format!("button-{selector}")));
        let mut el = div().id(id).debug_selector(move || selector);
        el = if in_row {
            // One node edit per element (see `a11y`): the row's name and the disabled state in one.
            let text = label.clone();
            el.a11y_button(label.clone()).a11y_node(move |node| {
                a11y::name_row_button(node, &text);
                if disabled {
                    node.set_disabled();
                }
            })
        } else {
            el.a11y_button(label.clone()).a11y_disabled(disabled)
        };
        let mut el = el
            .when(key_stop && enabled, KeyStop::key_stop)
            .when_some(group.clone(), InteractiveElement::group)
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::r_8())
            .map(|d| match size {
                ButtonSize::Small => d
                    .h(theme::h_ctl_sm())
                    .px(theme::s_12())
                    .text_size(theme::fs_12()),
                ButtonSize::Regular => d.h(theme::h_ctl()).px(theme::s_16()),
            })
            .when(icon.is_some(), |d| d.gap(theme::s_6()))
            .map(|d| match style {
                ButtonVariant::Primary => d.bg(theme::signal()).text_color(theme::on_signal()),
                ButtonVariant::Danger => d.bg(theme::danger()).text_color(theme::on_signal()),
                ButtonVariant::Standard => d.border_1().border_color(theme::line_strong()),
                ButtonVariant::Subtle => d.text_color(theme::text_muted()),
                ButtonVariant::DangerOutline => d
                    .border_1()
                    .border_color(theme::danger())
                    .text_color(theme::danger()),
            })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| match style {
                        ButtonVariant::Primary | ButtonVariant::Danger => s.opacity(0.9),
                        ButtonVariant::Standard => s.bg(theme::wash()),
                        ButtonVariant::Subtle => s.bg(theme::wash()).text_color(theme::text()),
                        ButtonVariant::DangerOutline => s.bg(theme::danger_surface()),
                    })
                    .when_some(on_click, |d, handler| {
                        d.on_click(move |event, window, cx| handler(event, window, cx))
                    })
            })
            // Filled buttons fade, as the network dialog's OK while it connects; the others grey
            // their text, as the operations list's buttons.
            .when(disabled && style.filled(), |d| d.opacity(0.6))
            .when(disabled && !style.filled(), |d| {
                d.text_color(theme::text_disabled())
            })
            .children(icon.map(|icon| {
                svg()
                    .path(icon.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(icon_color(style, disabled))
                    .when_some(group.filter(|_| enabled && !style.filled()), |s, group| {
                        s.group_hover(group, move |s| {
                            s.text_color(if style == ButtonVariant::DangerOutline {
                                theme::danger()
                            } else {
                                theme::text()
                            })
                        })
                    })
            }))
            .child(label)
            .when_some(tooltip, |d, build| d.tooltip(move |window, cx| build(window, cx)));
        el.style().refine(&refine);
        el
    }
}

/// The icon's color at rest: the text's on a fill, muted beside outlined or plain text.
fn icon_color(style: ButtonVariant, disabled: bool) -> gpui::Rgba {
    match style {
        _ if disabled && !style.filled() => theme::text_disabled(),
        ButtonVariant::Primary | ButtonVariant::Danger => theme::on_signal(),
        ButtonVariant::DangerOutline => theme::danger(),
        ButtonVariant::Standard | ButtonVariant::Subtle => theme::text_muted(),
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.into_div()
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{Count, aria, click, open, tab_and_press};

    fn counted(count: &Count, disabled: bool) -> impl Fn() -> gpui::AnyElement + 'static {
        let count = count.clone();
        move || {
            let count = count.clone();
            Button::new("save", "Save")
                .disabled(disabled)
                .key_stop()
                .on_click(move |_, _, _| count.hit())
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_runs_the_handler(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, false));
        click(cx, "save");
        assert_eq!(count.get(), 1);
    }

    #[gpui::test]
    fn a_disabled_button_ignores_clicks_and_keys(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, true));
        click(cx, "save");
        tab_and_press(cx, "space");
        assert_eq!(count.get(), 0);
    }

    #[gpui::test]
    fn space_and_enter_press_a_key_stop(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, false));
        tab_and_press(cx, "space");
        assert_eq!(count.get(), 1);
        tab_and_press(cx, "enter");
        assert_eq!(count.get(), 2);
    }

    #[gpui::test]
    fn screen_readers_read_a_button_by_its_text(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            Button::new("ok", "Connect")
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Regular)
                .into_any_element()
        });
        assert!(aria(cx, "Connect").contains("\"role\": \"Button\""));
    }

    #[gpui::test]
    fn a_row_button_is_read_with_the_row_title(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            gpui::div()
                .child(crate::a11y::label_scope("What's new".into()))
                .child(Button::new("view", "View").in_row())
                .child(crate::a11y::end_label_scope())
                .into_any_element()
        });
        assert!(aria(cx, "What's new, View").contains("\"role\": \"Button\""));
    }
}
