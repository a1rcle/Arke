//! Drawing the window: the title bar, the item at the top with its quick actions, the cards
//! in one or two columns, and the footer.

use arke_core::filetype::{FileKind, file_kind};
use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, Focusable, IntoElement, ObjectFit, Render,
    Window, WindowControlArea, div, img, prelude::*, px, svg,
};
use rust_i18n::t;

use super::cards::button;
use super::window::window_title;
use super::{
    CONTEXT, EST_ACTIONS, EST_FOOTER, EST_GAP, EST_LINE, EST_NAME, EST_TITLE, HERO_H, Properties,
    is_drive_root, sc,
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{caption_buttons, kind_icon};
use crate::theme::{self, UiFont as _};

/// From this width on the cards sit in two columns, below it in one.
const TWO_COLUMNS_FROM: f32 = 680.;
/// Picture or icon of the item at the top.
const HERO: gpui::Pixels = px(96.);

impl Focusable for Properties {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A small action under the name: icon and label.
fn action(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    crate::components::Button::new(id, label.to_string())
        .icon(icon)
        .in_row()
        .on_click(on_click)
        .into_any_element()
}

impl Properties {
    /// The picture or icon, the name, what is worth knowing about the item and the quick actions.
    #[expect(
        clippy::too_many_lines,
        reason = "one layout: picture, name and summary"
    )]
    fn hero(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        let loaded = self.loaded.as_ref();
        let single = self.single();
        let drive = self.is_drive();
        let picture = loaded.is_some_and(|l| l.picture);
        let inner: AnyElement = match (loaded.and_then(|l| l.icon.clone()), single) {
            (Some(image), _) if picture => img(image)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            (Some(image), _) => img(image).size(px(56.)).into_any_element(),
            (None, Some(_)) if drive => svg()
                .path(Icon::Drive.path())
                .size(px(56.))
                .text_color(theme::text_muted())
                .into_any_element(),
            (None, Some(row)) => kind_icon(file_kind(&row.entry), px(60.)),
            (None, None) => kind_icon(
                if !self.rows().is_empty() && self.rows().iter().all(|r| r.entry.is_dir_like()) {
                    FileKind::Folder
                } else {
                    FileKind::Other
                },
                px(60.),
            ),
        };
        let thumb = div()
            .id("props-hero")
            .debug_selector(|| "props-hero".to_owned())
            .size(HERO)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .rounded(theme::r_12())
            .bg(theme::card())
            .border_1()
            .border_color(theme::line())
            .when(picture, |d| d.shadow(theme::elev_1()))
            .child(inner);
        let editable = single.is_some_and(|r| !is_drive_root(&r.path));
        let title: AnyElement = if editable {
            div()
                .id("props-name")
                .debug_selector(|| "props-name".to_owned())
                .w_full()
                .min_w_0()
                .h(theme::h_ctl())
                .px(theme::s_8())
                .flex()
                .items_center()
                .rounded(theme::r_8())
                .bg(theme::surface())
                .border_1()
                .border_color(if self.name_error.is_some() {
                    theme::danger()
                } else {
                    theme::line_strong()
                })
                .text_size(theme::fs_15())
                // The field is named "Name" for screen readers (`text_input.rs`).
                .when(crate::a11y::active(), |d| {
                    d.child(crate::a11y::label_scope(t!("col.name").into_owned().into()))
                })
                .child(self.name_input.clone())
                .when(crate::a11y::active(), |d| {
                    d.child(crate::a11y::end_label_scope())
                })
                .into_any_element()
        } else {
            let text = match (single, loaded.and_then(|l| l.drive.as_ref())) {
                (_, Some(d)) if !d.label.is_empty() => format!("{} ({})", d.label, self.name),
                (Some(_), _) => self.name.clone(),
                _ => tn!("props.items", self.targets.len()).into_owned(),
            };
            div()
                .w_full()
                .min_w_0()
                .text_size(theme::fs_20())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text())
                .truncate()
                .child(text)
                .into_any_element()
        };
        let lines = self.summary();
        let actions = self.actions(cx);
        let height = (EST_NAME
            + lines.len() as f32 * EST_LINE
            + actions.as_ref().map_or(0., |(_, h)| h + 8.))
        .max(HERO_H);
        let element = div()
            .flex()
            .items_start()
            .gap(theme::s_16())
            .child(thumb)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_6())
                    .child(title)
                    .when_some(self.name_error.as_ref(), |d, e| {
                        d.child(
                            div()
                                .id("props-name-error")
                                .debug_selector(|| "props-name-error".to_owned())
                                .a11y_live(gpui::Role::Alert, e.clone())
                                .text_size(theme::fs_12())
                                .text_color(theme::danger())
                                .child(e.clone()),
                        )
                    })
                    .children(lines.into_iter().map(|line| {
                        div()
                            .text_size(theme::fs_13())
                            .text_color(theme::text_muted())
                            .child(line)
                    }))
                    .children(actions.map(|(a, _)| div().pt(theme::s_4()).child(a))),
            )
            .into_any_element();
        (element, height)
    }

    /// Open, Copy path, ... for what is shown.
    fn actions(&self, cx: &mut Context<Self>) -> Option<(AnyElement, f32)> {
        self.loaded.as_ref()?;
        let single = self.single();
        let mut row = div().flex().flex_wrap().gap(theme::s_8());
        if let Some(item) = single {
            row = row.child(action(
                "props-act-open",
                Icon::Open,
                t!("props.act_open"),
                cx.listener(|this, _: &ClickEvent, _, cx| this.open_item(cx)),
            ));
            if item.entry.is_dir_like() && !self.is_drive() {
                row = row.child(action(
                    "props-act-tab",
                    Icon::TabOpen,
                    t!("menu.open_in_new_tab"),
                    cx.listener(|this, _: &ClickEvent, _, cx| this.open_in_new_tab(cx)),
                ));
            } else if !item.entry.is_dir_like() {
                row = row.child(action(
                    "props-act-with",
                    Icon::OpenWith,
                    t!("props.act_open_with"),
                    cx.listener(|this, _: &ClickEvent, window, _| this.change_app(window)),
                ));
            }
        }
        row = row.child(action(
            "props-act-copy",
            Icon::CopyPath,
            t!("menu.copy_path"),
            cx.listener(|this, _: &ClickEvent, _, _| this.copy_path()),
        ));
        if let Some(item) = single {
            if item.entry.is_dir_like() && !self.is_drive() {
                let pinned = self.is_favorite(cx);
                row = row.child(action(
                    "props-act-fav",
                    Icon::Pin,
                    if pinned {
                        t!("props.act_unfavorite")
                    } else {
                        t!("props.act_favorite")
                    },
                    cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_favorite(cx)),
                ));
            } else if !item.entry.is_dir_like() {
                let path = item.path.clone();
                row = row.child(action(
                    "props-act-show",
                    Icon::External,
                    t!("props.act_show"),
                    cx.listener(move |_, _: &ClickEvent, _, cx| Self::reveal(&path, cx)),
                ));
            }
        }
        let error = self.action_error.as_ref().map(|e| {
            div()
                .id("props-action-error")
                .debug_selector(|| "props-action-error".to_owned())
                .text_size(theme::fs_12())
                .text_color(theme::danger())
                .child(e.clone())
        });
        let height = EST_ACTIONS + if error.is_some() { 20. } else { 0. };
        Some((
            div()
                .flex()
                .flex_col()
                .gap(theme::s_6())
                .child(row)
                .children(error)
                .into_any_element(),
            height,
        ))
    }

    fn title_bar(&self, window: &Window) -> AnyElement {
        let title = window_title(&self.targets);
        div()
            .flex_none()
            .h(px(EST_TITLE))
            .flex()
            .items_center()
            .child(
                div()
                    .id("props-titlebar")
                    .window_control_area(WindowControlArea::Drag)
                    .flex_1()
                    .h_full()
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        svg()
                            .path(Icon::Info.path())
                            .size(theme::icon())
                            .flex_none()
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_13())
                            .text_color(theme::text_muted())
                            .child(title),
                    ),
            )
            .child(div().pr(theme::s_8()).child(caption_buttons(window)))
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .px(theme::s_16())
            .py(theme::s_12())
            .flex()
            .flex_col()
            .gap(theme::s_6())
            .when_some(self.native_error.as_ref(), |d, e| {
                d.child(
                    div()
                        .id("props-native-error")
                        .debug_selector(|| "props-native-error".to_owned())
                        .text_size(theme::fs_12())
                        .text_color(theme::danger())
                        .child(e.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(button(
                        "props-native",
                        t!("props.windows_properties"),
                        cx.listener(|this, _: &ClickEvent, window, _| {
                            this.windows_properties(window);
                        }),
                    ))
                    .child(button(
                        "props-close",
                        t!("props.close"),
                        cx.listener(|this, _: &ClickEvent, window, _| this.close_window(window)),
                    )),
            )
            .into_any_element()
    }
}

impl Render for Properties {
    #[expect(
        clippy::too_many_lines,
        reason = "one layout: hero, the two columns of cards, footer"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        let columns = f32::from(window.bounds().size.width) >= sc(TWO_COLUMNS_FROM);
        self.columns.set(if columns { 2 } else { 1 });
        let mut estimate = EST_TITLE + EST_FOOTER + 8. + 32.;
        let body = if self.loaded.is_some() {
            let (hero, hero_h) = self.hero(cx);
            estimate += hero_h + EST_GAP;
            let mut left: Vec<(AnyElement, f32)> = vec![self.general_card(cx)];
            let mut right: Vec<(AnyElement, f32)> = Vec::new();
            right.extend(self.time_card());
            // A drive has no attributes to set here.
            let security = (!self.is_drive()).then(|| self.security_card(cx));
            let space = self.space_card();
            if columns && space.is_none() {
                // No space card: the attributes go under the times, so the two sides stay level.
                right.extend(security);
            } else {
                left.extend(security);
                right.extend(space);
            }
            let stack = |cards: Vec<(AnyElement, f32)>| {
                let height = cards.iter().map(|(_, h)| h).sum::<f32>();
                let element = div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_12())
                    .children(cards.into_iter().map(|(c, _)| c));
                (element, height)
            };
            let (left, left_h) = stack(left);
            let (right, right_h) = stack(right);
            let grid = if columns {
                estimate += left_h.max(right_h);
                div()
                    .flex()
                    .items_start()
                    .gap(theme::s_16())
                    .child(
                        left.id("props-col-left")
                            .debug_selector(|| "props-col-left".to_owned())
                            .flex_1()
                            .min_w_0(),
                    )
                    .when(right_h > 0., |d| {
                        d.child(
                            right
                                .id("props-col-right")
                                .debug_selector(|| "props-col-right".to_owned())
                                .flex_1()
                                .min_w_0(),
                        )
                    })
            } else {
                estimate += left_h + right_h + if right_h > 0. { EST_GAP } else { 0. };
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_12())
                    .child(
                        left.id("props-col-left")
                            .debug_selector(|| "props-col-left".to_owned()),
                    )
                    .when(right_h > 0., |d| d.child(right))
            };
            div()
                .flex()
                .flex_col()
                .gap(theme::s_12())
                .child(hero)
                .child(grid)
                .into_any_element()
        } else {
            estimate += 120.;
            div()
                .text_size(theme::fs_13())
                .text_color(theme::text_muted())
                .child(t!("props.calculating").to_string())
                .into_any_element()
        };
        // Worked out in sizes at 100%.
        self.estimate.set(sc(estimate));
        self.fit_window(window, cx);
        div()
            .id("properties")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::close))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::frame())
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            .child(self.title_bar(window))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .mx(theme::s_8())
                    .rounded(theme::r_12())
                    .bg(theme::paper())
                    .overflow_hidden()
                    .child(
                        div()
                            .id("props-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .p(theme::s_16())
                            .child(body),
                    ),
            )
            .child(self.footer(cx))
    }
}
