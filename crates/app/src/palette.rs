// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Ctrl+Shift+P: the command palette (`commands.rs`).
//!
//! Candidates are all runnable commands, fuzzy-matched by name (`arke_core::filter::rank_paths`),
//! most recently used first. Enter runs the highlighted command; Esc closes.

use arke_core::filter::rank_paths;
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, HighlightStyle,
    KeyBinding, SharedString, StyledText, Subscription, Window, actions, div, prelude::*, svg,
};

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};

actions!(palette, [PaletteUp, PaletteDown]);

const CONTEXT: &str = "LocationPalette";
/// Max rows when searching commands
const COMMAND_ROWS: usize = 10;

pub(crate) fn bind_keys(cx: &mut App) {
    let ctx = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", PaletteUp, ctx),
        KeyBinding::new("down", PaletteDown, ctx),
    ]);
}

/// A command the palette can run, in the order to list them (recent first).
#[derive(Clone, Debug)]
pub(crate) struct Command {
    pub(crate) id: &'static str,
    pub(crate) label: String,
    /// Its key, as shown
    pub(crate) shortcut: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum PaletteEvent {
    Chosen(&'static str),
    Dismissed,
}

impl EventEmitter<PaletteEvent> for LocationPalette {}

#[derive(Clone)]
struct Row {
    id: &'static str,
    label: String,
    highlights: Vec<std::ops::Range<usize>>,
    /// Commands: the key that runs it
    shortcut: Option<String>,
}

pub(crate) struct LocationPalette {
    input: Entity<TextInput>,
    commands: Vec<Command>,
    rows: Vec<Row>,
    pub(crate) highlighted: usize,
    _subscriptions: Vec<Subscription>,
}

impl LocationPalette {
    pub(crate) fn new(commands: Vec<Command>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new(t!("palette.placeholder").to_string(), cx));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Changed => this.refresh(cx),
                InputEvent::Confirm => this.choose(window, cx),
                InputEvent::Cancel => cx.emit(PaletteEvent::Dismissed),
            });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let mut this = Self {
            input,
            commands,
            rows: Vec::new(),
            highlighted: 0,
            _subscriptions: vec![subscription],
        };
        this.refresh(cx);
        this
    }

    #[cfg(test)]
    pub(crate) fn row_labels(&self) -> Vec<String> {
        self.rows.iter().map(|r| r.label.clone()).collect()
    }

    /// Tests: the key shown on each row.
    #[cfg(test)]
    pub(crate) fn row_shortcuts(&self) -> Vec<Option<String>> {
        self.rows.iter().map(|r| r.shortcut.clone()).collect()
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).committed_text();
        let query = query.trim();
        let query = query.strip_prefix('>').unwrap_or(query).trim();
        let labels: Vec<String> = self.commands.iter().map(|c| c.label.clone()).collect();
        self.rows = rank_paths(&labels, query)
            .into_iter()
            .take(COMMAND_ROWS)
            .map(|m| {
                let command = &self.commands[m.index];
                Row {
                    id: command.id,
                    label: command.label.clone(),
                    highlights: m.highlights,
                    shortcut: command.shortcut.clone(),
                }
            })
            .collect();
        self.highlighted = 0;
        cx.notify();
    }

    fn choose(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.highlighted) else {
            return;
        };
        cx.emit(PaletteEvent::Chosen(row.id));
    }

    fn up(&mut self, _: &PaletteUp, _: &mut Window, cx: &mut Context<Self>) {
        self.highlighted = self.highlighted.saturating_sub(1);
        cx.notify();
    }

    fn down(&mut self, _: &PaletteDown, _: &mut Window, cx: &mut Context<Self>) {
        self.highlighted = (self.highlighted + 1).min(self.rows.len().saturating_sub(1));
        cx.notify();
    }

    fn render_row(&self, ix: usize, row: &Row, cx: &mut Context<Self>) -> impl IntoElement {
        let on = ix == self.highlighted;
        let tag = row.shortcut.as_deref().unwrap_or("");
        let icon = crate::assets::tinted(Icon::Menu, theme::icon(), theme::text_muted());
        let mark = HighlightStyle {
            color: Some(theme::signal().into()),
            font_weight: Some(theme::FW_STRONG),
            ..HighlightStyle::default()
        };
        let name = styled(&row.label, 0..row.label.len(), &row.highlights, mark);
        let height = theme::s_32() + theme::s_4();
        div()
            .id(("palette-row", ix))
            .a11y_lazy(gpui::Role::ListBoxOption, || {
                crate::a11y::item_label(&row.label, &[tag])
            })
            .aria_selected(on)
            .aria_position_in_set(ix)
            .relative()
            .h(height)
            .mx(theme::s_4())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_12())
            .rounded(theme::r_8())
            .cursor_pointer()
            // The panel owns the keyboard, so the highlighted row looks like a focused list's
            // selection: the accent wash.
            .when(on, |d| d.bg(theme::list_selection(true)))
            .when(!on, |d| d.hover(|s| s.bg(theme::wash())))
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .font_weight(theme::FW_STRONG)
                            .child(name),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(tag.to_owned()),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.highlighted = ix;
                this.choose(window, cx);
            }))
    }

    /// Footer: key hints.
    fn render_footer() -> impl IntoElement {
        let hint = |key: &'static str, text: String| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(theme::s_6())
                .child(crate::components::Keycap::new(key))
                .child(text)
        };
        div()
            .h(theme::s_32() + theme::s_4())
            .px(theme::s_16())
            .flex()
            .items_center()
            .gap(theme::s_16())
            .border_t_1()
            .border_color(theme::line())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(hint("Enter", t!("palette.hint_run").to_string()))
            .child(hint("Esc", t!("palette.hint_close").to_string()))
    }
}

/// Keep only highlights inside `range`, rebased to `range.start`.
fn clip(
    highlights: &[std::ops::Range<usize>],
    range: std::ops::Range<usize>,
) -> Vec<std::ops::Range<usize>> {
    highlights
        .iter()
        .filter_map(|r| {
            let start = r.start.max(range.start);
            let end = r.end.min(range.end);
            (start < end).then(|| start - range.start..end - range.start)
        })
        .collect()
}

/// `text[range]` with match highlights.
fn styled(
    text: &str,
    range: std::ops::Range<usize>,
    highlights: &[std::ops::Range<usize>],
    mark: HighlightStyle,
) -> StyledText {
    let marks = clip(highlights, range.clone());
    StyledText::new(SharedString::from(text[range].to_owned()))
        .with_highlights(marks.into_iter().map(move |r| (r, mark)))
}

impl Focusable for LocationPalette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Render for LocationPalette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| self.render_row(ix, row, cx).into_any_element())
            .collect();
        let count = self.rows.len();
        div()
            .id("location-palette")
            .debug_selector(|| "location-palette".to_owned())
            .a11y(gpui::Role::Dialog, t!("palette.placeholder"))
            .a11y_announce(|| {
                let row = self.rows.get(self.highlighted)?;
                Some(row.label.clone())
            })
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .w(crate::theme::width_for_text(640.))
            .max_w(window.viewport_size().width - theme::s_16() * 2.)
            .flex()
            .flex_col()
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .overflow_hidden()
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            // Clicks on the panel don't close it (only the backdrop does).
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(crate::theme::height_for_text(52., 1., 15.))
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .text_size(theme::fs_15())
                    .border_b_1()
                    .border_color(theme::line())
                    .child(
                        svg()
                            .path(Icon::Search.path())
                            .size(theme::icon())
                            .flex_none()
                            .text_color(theme::text_subtle()),
                    )
                    .child(div().flex_1().min_w_0().child(self.input.clone())),
            )
            .child(
                div()
                    .id("palette-results")
                    .role(gpui::Role::ListBox)
                    .aria_label(t!("a11y.results"))
                    .aria_size_of_set(count)
                    .py(theme::s_4())
                    .flex()
                    .flex_col()
                    .when(rows.is_empty(), |d| {
                        d.child(
                            div()
                                .h(theme::s_32() + theme::s_4())
                                .px(theme::s_16())
                                .flex()
                                .items_center()
                                .text_color(theme::text_subtle())
                                .child(t!("palette.no_match").to_string()),
                        )
                    })
                    .children(rows),
            )
            .child(Self::render_footer())
    }
}

#[cfg(test)]
mod label_tests {
    use super::clip;

    #[test]
    fn clips_highlights_to_a_part() {
        let clipped = clip(&[0..2, 5..9, 12..13], 4..10);
        assert_eq!(clipped.len(), 1);
        assert_eq!(clipped.first(), Some(&(1..5)));
        assert_eq!(clip(&[3..6, 20..21], 4..10).first(), Some(&(0..2)));
    }
}
