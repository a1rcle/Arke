//! Settings › Appearance: theme, material, accent, tint, the background image, then the font,
//! size, tabs and language. The page's own state is the accent and image boxes, the image's
//! thumbnail and the installed fonts.

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable as _, SharedString,
    Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::rows::{
    OptionFont, Ui, card, choice, choice_with, expander, group, row, set, sub_row, switch,
    text_button,
};
use super::tiles::{Held, THEME_TILE, look_tile, pick, radio_group, theme_tiles};
use super::{Browse, Page, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::keynav::KeyStop as _;
use crate::settings::{
    Accent, DarkShade, Density, Language, LastTabAction, Material, NewTabAction, Settings,
    SettingsStore, TabLayout, ThemeMode, Tint,
};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::chosen_accent;

#[expect(
    clippy::too_many_lines,
    reason = "the page's cards, in the order shown"
)]
pub(super) fn draw(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    let Page {
        s,
        panel: page,
        ui,
        window,
    } = *p;
    // Whether a tile group has the focus, and by keyboard (the picked tile shows the ring).
    let keys = |focus: &FocusHandle| {
        let focused = focus.is_focused(window);
        (focused, focused && window.last_input_was_keyboard())
    };
    let material = theme::mica_available().then(|| {
        card(
            Icon::Window,
            t!("settings.material"),
            Some(t!("settings.material_desc")),
            choice(
                "material",
                &[
                    (Material::Mica, t!("material.mica")),
                    (Material::MicaAlt, t!("material.mica_alt")),
                    (Material::Acrylic, t!("material.acrylic")),
                    (Material::Solid, t!("material.solid")),
                ],
                s.material,
                |st, v| st.material = v,
                ui,
            ),
        )
    });
    let mut appearance = vec![expander(
        "theme",
        Icon::Theme,
        t!("settings.theme"),
        t!("settings.theme_desc"),
        text_summary(theme_label(s.theme, s.dark_shade)),
        page.expanded.contains("theme"),
        theme_body(s, &page.radios[0], keys(&page.radios[0])),
        cx,
    )];
    appearance.extend(material);
    appearance.extend([
        expander(
            "accent",
            Icon::Accent,
            t!("settings.accent"),
            t!("settings.accent_desc"),
            look_summary(theme::signal(), accent_label(s.accent)),
            page.expanded.contains("accent"),
            accent_body(s, &page.accent_input, &page.radios[1], window, cx),
            cx,
        ),
        expander(
            "tint",
            Icon::Theme,
            t!("settings.tint"),
            t!("settings.tint_desc"),
            look_summary(tint_swatch(s), tint_label(s.tint)),
            page.expanded.contains("tint"),
            tint_body(s, &page.radios[2], keys(&page.radios[2])),
            cx,
        ),
        expander(
            "background",
            Icon::Image,
            t!("settings.background"),
            t!("settings.background_desc"),
            background_summary(s, page),
            page.expanded.contains("background"),
            background_body(s, page, window, cx),
            cx,
        ),
        font_card(s, &page.fonts, ui),
        // One card, each choice on a row of its own with its name (#230).
        div()
            .flex()
            .flex_col()
            .child(card(
                Icon::Density,
                t!("settings.ui_scale"),
                None,
                choice(
                    "ui-scale",
                    &theme::SCALES.map(|pct| (pct, Cow::Owned(format!("{pct}%")))),
                    s.ui_scale,
                    |st, v: u32| st.ui_scale = v,
                    ui,
                ),
            ))
            .child(sub_row(
                t!("settings.list_density"),
                choice(
                    "density",
                    &[
                        (Density::Compact, t!("density.compact")),
                        (Density::Standard, t!("density.standard")),
                        (Density::Comfortable, t!("density.comfortable")),
                    ],
                    s.density,
                    |st, v| st.density = v,
                    ui,
                ),
            ))
            .into_any_element(),
        tabs_card(s, ui),
        card(
            Icon::Globe,
            t!("settings.language"),
            None,
            choice(
                "language",
                &[
                    (Language::System, t!("settings.language_system")),
                    // Language names are written in their own language, so every locale uses the same strings.
                    (Language::ZhTw, t!("settings.language_zh")),
                    (Language::ZhCn, t!("settings.language_zh_cn")),
                    (Language::En, t!("settings.language_en")),
                    (Language::Ja, t!("settings.language_ja")),
                    (Language::De, t!("settings.language_de")),
                    (Language::Es, t!("settings.language_es")),
                    (Language::PtBr, t!("settings.language_pt_br")),
                ],
                s.language,
                |st, v| st.language = v,
                ui,
            ),
        ),
    ]);
    // Theme and colors first (material is Windows 11 only); the last five are layout.
    // The groups' headings are noted too.
    let layout = appearance.split_off(appearance.len() - 5);
    vec![
        group(Some(t!("settings.group_colors")), appearance),
        group(Some(t!("settings.group_layout")), layout),
    ]
}

/// The background image card's thumbnail.
pub(super) struct BackdropThumb {
    path: PathBuf,
    /// `None` while decoding.
    image: Option<std::sync::Arc<gpui::RenderImage>>,
    /// The file couldn't be read or decoded.
    failed: bool,
}

/// Thumbnail and preview size in the background image card.
const BACKDROP_THUMB: (f32, f32) = (160., 100.);
/// Decoded size: twice the thumbnail, for high-DPI screens.
const BACKDROP_THUMB_PX: u32 = 320;
fn slider_w() -> gpui::Pixels {
    crate::theme::scaled_px(240.)
}

/// Hue strip step in degrees and number of steps.
const HUE_STEP: f32 = 10.;
const HUE_STEPS: usize = 36;

/// Accent color for the hex input; defaults to Arke orange.
pub(super) fn accent_color(accent: Accent) -> u32 {
    chosen_accent(accent).unwrap_or(theme::ARKE_ACCENT)
}

/// Tabs: where they go, then lines under it for one tab per folder, what Ctrl+T and closing the
/// last tab do (#90), and whether the collapsed sidebar opens on a rest, all in one card.
fn tabs_card(s: &Settings, ui: &Ui) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .child(card(
            Icon::TabsSide,
            t!("settings.tabs"),
            None,
            choice(
                "tabs",
                &[
                    (TabLayout::Vertical, t!("settings.tabs_side")),
                    (TabLayout::Horizontal, t!("settings.tabs_top")),
                ],
                s.tab_layout,
                |st, v| st.tab_layout = v,
                ui,
            ),
        ))
        .child(sub_row(
            t!("settings.one_tab_per_folder"),
            switch("one-tab-per-folder", s.one_tab_per_folder, |st| {
                st.one_tab_per_folder = !st.one_tab_per_folder;
            }),
        ))
        .child(sub_row(
            t!("settings.new_tab"),
            choice(
                "new-tab",
                &[
                    (NewTabAction::GoToFolder, t!("settings.new_tab_box")),
                    (NewTabAction::Home, t!("settings.new_tab_home")),
                    (NewTabAction::CurrentFolder, t!("settings.new_tab_here")),
                ],
                s.new_tab,
                |st, v| st.new_tab = v,
                ui,
            ),
        ))
        .child(sub_row(
            t!("settings.last_tab"),
            choice(
                "last-tab",
                &[
                    (LastTabAction::CloseWindow, t!("settings.last_tab_close")),
                    (LastTabAction::Home, t!("settings.last_tab_home")),
                ],
                s.last_tab,
                |st, v| st.last_tab = v,
                ui,
            ),
        ))
        // Also on the right-click menu of the collapsed sidebar; off by default.
        .child(sub_row(
            t!("settings.sidebar_peek"),
            switch("sidebar-peek", s.sidebar_peek, |st| {
                st.sidebar_peek = !st.sidebar_peek;
            }),
        ))
        .child(sub_row(
            t!("settings.sidebar_follow"),
            switch("sidebar-follow", s.sidebar_follow, |st| {
                st.sidebar_follow = !st.sidebar_follow;
            }),
        ))
        .into_any_element()
}

/// Right side of an expander header: the current value as text.
fn text_summary(label: String) -> AnyElement {
    div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(label)
        .into_any_element()
}

/// Right side of an expander header: current color and name.
fn look_summary(color: gpui::Rgba, label: String) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(
            div()
                .size(theme::icon())
                .rounded(theme::R_FULL)
                .border_1()
                .border_color(theme::line_strong())
                .bg(color),
        )
        .child(label)
        .into_any_element()
}

/// Theme options: light, dark, and follow Windows (half light, half dark).
fn theme_body(s: &Settings, focus: &FocusHandle, held: Held) -> AnyElement {
    theme_tiles(s, focus, held, THEME_TILE)
}

/// Right side of the Theme header: the current choice.
fn theme_label(mode: ThemeMode, shade: DarkShade) -> String {
    match (mode, shade) {
        (ThemeMode::System, _) => t!("settings.theme_system"),
        (ThemeMode::Light, _) => t!("settings.theme_light"),
        (ThemeMode::Dark, DarkShade::Black) => t!("settings.theme_dark"),
        (ThemeMode::Dark, DarkShade::Gray) => t!("settings.theme_gray"),
    }
    .into_owned()
}

/// Name of the current accent: the swatch name, or the hex value for a custom color.
fn accent_label(accent: Accent) -> String {
    match accent {
        Accent::Arke => t!("accent.arke").into_owned(),
        Accent::Windows => t!("settings.accent_windows").into_owned(),
        Accent::Color(color) => color_label(color),
    }
}

fn color_label(color: u32) -> String {
    theme::ACCENT_PRESETS
        .iter()
        .find(|&&(_, preset)| preset == color)
        .map_or_else(
            || Accent::hex(color),
            |&(name, _)| accent_name(name).into_owned(),
        )
}

fn tint_label(tint: Tint) -> String {
    match tint {
        Tint::None => t!("tint.none").into_owned(),
        Tint::Accent => t!("tint.accent").into_owned(),
        Tint::Paper => t!("tint.paper").into_owned(),
        Tint::Color(color) => color_label(color),
    }
}

/// Configured background tint color (`None` is neutral gray).
fn tint_color(s: &Settings) -> Option<u32> {
    match s.tint {
        Tint::None | Tint::Paper => None,
        Tint::Accent => Some(accent_color(s.accent)),
        Tint::Color(color) => Some(color),
    }
}

/// The frame's color the background tint gives, for its summary.
fn tint_swatch(s: &Settings) -> gpui::Rgba {
    if s.tint == Tint::Paper {
        theme::paper_preview(None)
    } else {
        theme::tint_preview(tint_color(s))
    }
}

/// Accent options: a preview tile per swatch, plus custom (hue strip and hex input).
fn accent_body(
    s: &Settings,
    input: &Entity<TextInput>,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let frame = (
        theme::tint_preview(tint_color(s)),
        theme::paper_preview(tint_color(s)),
    );
    let current = s.accent;
    let focused = focus.is_focused(window);
    let held = (focused, focused && window.last_input_was_keyboard());
    let mut options = vec![(
        ("accent", 0),
        t!("accent.arke").into_owned(),
        Accent::Arke,
        theme::accent_default(),
    )];
    options.extend(
        theme::ACCENT_PRESETS
            .iter()
            .enumerate()
            .map(|(ix, &(name, color))| {
                (
                    ("accent", ix + 1),
                    accent_name(name).into_owned(),
                    Accent::Color(color),
                    theme::accent_preview(color),
                )
            }),
    );
    if let Some(system) = crate::platform::sys::system_accent() {
        options.push((
            ("accent-windows", 0),
            t!("settings.accent_windows").into_owned(),
            Accent::Windows,
            theme::accent_preview(system),
        ));
    }
    let mut picks = Vec::new();
    let mut at = None;
    let tiles = options
        .into_iter()
        .enumerate()
        .map(|(ix, (id, label, accent, preview))| {
            let selected = current == accent;
            if selected {
                at = Some(ix);
            }
            let pick = pick(move |st| st.accent = accent, held, selected);
            picks.push(Rc::clone(&pick.0));
            look_tile(id, label, selected, frame, preview, &pick)
        })
        .collect();
    let tiles = radio_group(
        "accent-tiles",
        t!("settings.accent"),
        focus,
        picks,
        at,
        tiles,
    );
    // A short code beside the swatches: a field at a small button's height and text size.
    let code = crate::components::field(input, window, cx)
        .debug_selector(|| "accent-code".to_owned())
        .w(crate::theme::scaled_px(96.))
        .h(theme::h_ctl_sm())
        .text_size(theme::fs_12());
    div()
        .flex()
        .flex_col()
        .gap(theme::s_16())
        .child(tiles)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(theme::s_12())
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(t!("settings.custom").into_owned()),
                )
                .child(hue_strip())
                .child(code),
        )
        .into_any_element()
}

/// Background tint options: neutral gray, follow accent, and a preview tile per swatch.
fn tint_body(s: &Settings, focus: &FocusHandle, held: Held) -> AnyElement {
    let accent = theme::signal();
    let current = s.tint;
    let surfaces = |color: Option<u32>| (theme::tint_preview(color), theme::paper_preview(color));
    let mut options = vec![
        (t!("tint.none").into_owned(), Tint::None, surfaces(None)),
        (
            t!("tint.accent").into_owned(),
            Tint::Accent,
            surfaces(Some(accent_color(s.accent))),
        ),
        // The sidebar and top bar as the file list, for whoever reads best on it (#576).
        (
            t!("tint.paper").into_owned(),
            Tint::Paper,
            (theme::paper_preview(None), theme::paper_preview(None)),
        ),
    ];
    options.extend(theme::ACCENT_PRESETS.iter().map(|&(name, color)| {
        (
            accent_name(name).into_owned(),
            Tint::Color(color),
            surfaces(Some(color)),
        )
    }));
    let mut picks = Vec::new();
    let mut at = None;
    let tiles = options
        .into_iter()
        .enumerate()
        .map(|(ix, (label, tint, look))| {
            let selected = current == tint;
            if selected {
                at = Some(ix);
            }
            let pick = pick(move |st| st.tint = tint, held, selected);
            picks.push(Rc::clone(&pick.0));
            look_tile(("tint", ix), label, selected, look, accent, &pick)
        })
        .collect();
    radio_group("tint-tiles", t!("settings.tint"), focus, picks, at, tiles).into_any_element()
}

/// Font: every installed font, with the default first.
fn font_card(s: &Settings, fonts: &std::rc::Rc<Vec<SharedString>>, ui: &Ui) -> AnyElement {
    let mut options: Vec<(usize, Cow<'static, str>)> = vec![(0, t!("settings.font_default"))];
    options.extend(
        fonts
            .iter()
            .enumerate()
            .map(|(ix, name)| (ix + 1, Cow::Owned(name.to_string()))),
    );
    // Fonts still loading, or the font was removed: show the configured name anyway.
    let mut current = fonts
        .iter()
        .position(|name| name.as_ref() == s.font)
        .map_or(0, |ix| ix + 1);
    if current == 0 && !s.font.is_empty() {
        current = options.len();
        options.push((current, Cow::Owned(s.font.clone())));
    }
    // Each option is drawn in its own font; "Default" in the default UI font.
    let names: std::rc::Rc<Vec<SharedString>> = std::rc::Rc::new(
        options
            .iter()
            .enumerate()
            .map(|(ix, (_, name))| {
                if ix == 0 {
                    SharedString::from(theme::DEFAULT_UI_FONT)
                } else {
                    SharedString::from(name.to_string())
                }
            })
            .collect(),
    );
    let font_of: OptionFont = {
        let names = Rc::clone(&names);
        std::rc::Rc::new(move |ix: usize| names.get(ix).cloned())
    };
    // Live sample under the name, in the chosen font.
    let sample = div()
        .text_size(theme::fs_13())
        .text_color(theme::text_muted())
        .when_some(names.get(current).cloned(), gpui::Styled::font_family)
        .child(t!("settings.font_sample").into_owned())
        .into_any_element();
    let fonts = Rc::clone(fonts);
    row(
        Icon::Font,
        t!("settings.font").into_owned().into(),
        Some(sample),
        choice_with(
            "font",
            &options,
            current,
            move |ix: usize, cx| {
                let fonts = Rc::clone(&fonts);
                set(cx, move |st| {
                    if ix == 0 {
                        st.font.clear();
                    } else if let Some(name) = fonts.get(ix - 1) {
                        st.font = name.to_string();
                    }
                });
            },
            Some(font_of),
            ui,
        ),
    )
}

/// Right side of the background image header: a small thumbnail and the file name.
fn background_summary(s: &Settings, page: &SettingsPanel) -> AnyElement {
    let name = s
        .background_image
        .as_ref()
        .and_then(|p| p.file_name())
        .map_or_else(
            || t!("settings.background_none").into_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
    let image = page.backdrop.as_ref().and_then(|t| t.image.clone());
    div()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .children(image.map(|image| {
            div()
                .w(crate::theme::scaled_px(32.))
                .h(crate::theme::scaled_px(20.))
                .flex_none()
                .rounded(theme::r_4())
                .overflow_hidden()
                .border_1()
                .border_color(theme::line())
                .child(
                    gpui::img(image)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Cover),
                )
        }))
        .child(
            div()
                .max_w(crate::theme::scaled_px(220.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(name),
        )
        .into_any_element()
}

/// Background image: thumbnail of the chosen file with Browse and Clear (or paste a path and
/// press Enter), then opacity with a live preview of the file list paper. Can also be set from an
/// image's context menu.
#[expect(
    clippy::too_many_lines,
    reason = "The card's two parts (choosing the image, then how strongly it shows) are kept together"
)]
fn background_body(
    s: &Settings,
    page: &SettingsPanel,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let (thumb_w, thumb_h) = BACKDROP_THUMB;
    let input = &page.image_input;
    let field = crate::components::field(input, window, cx).w_full();
    let thumb = page.backdrop.as_ref();
    let image = thumb.and_then(|t| t.image.clone());
    // Thumbnail, or what stands in for it: nothing chosen, still decoding, or unreadable.
    let placeholder = |icon: Icon, text: Option<String>| {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::s_4())
            .bg(theme::wash())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(
                svg()
                    .path(icon.path())
                    .size(theme::s_20())
                    .text_color(theme::text_disabled()),
            )
            .children(text)
            .into_any_element()
    };
    let thumbnail = match (s.background_image.is_some(), &image, thumb) {
        (false, _, _) => placeholder(
            Icon::Image,
            Some(t!("settings.background_none").into_owned()),
        ),
        (true, Some(image), _) => gpui::img(Arc::clone(image))
            .size_full()
            .object_fit(gpui::ObjectFit::Cover)
            .into_any_element(),
        (true, None, Some(t)) if t.failed => placeholder(
            Icon::Close,
            Some(t!("settings.background_unreadable").into_owned()),
        ),
        (true, None, _) => placeholder(Icon::Image, None),
    };
    let frame = |child: AnyElement| {
        div()
            .w(px(thumb_w))
            .h(px(thumb_h))
            .flex_none()
            .rounded(theme::r_8())
            .overflow_hidden()
            .border_1()
            .border_color(theme::line_strong())
            .child(child)
    };
    let browse = text_button(
        "background-browse",
        t!("settings.browse"),
        cx.listener(|_, _: &ClickEvent, _, cx| {
            cx.emit(SettingsEvent::Browse(Browse::BackgroundImage));
        }),
    );
    let chooser = div()
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(frame(thumbnail))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(field)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(browse)
                        .when(s.background_image.is_some(), |d| {
                            d.child(text_button(
                                "background-clear",
                                t!("settings.background_clear"),
                                |_, _, cx| set(cx, |st| st.background_image = None),
                            ))
                        }),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(t!("settings.background_hint").into_owned()),
                ),
        );
    let opacity = s.background_opacity.min(100);
    // Live preview: the file list paper with the image at this opacity under a few rows.
    let preview = {
        let line = |width: f32, color: gpui::Rgba| {
            div()
                .h(crate::theme::scaled_px(4.))
                .w(px(width))
                .rounded(theme::R_FULL)
                .bg(color)
        };
        let row = |selected: bool, width: f32| {
            div()
                .h(crate::theme::scaled_px(16.))
                .px(theme::s_6())
                .flex()
                .items_center()
                .gap(theme::s_6())
                .rounded(theme::r_4())
                .when(selected, |d| d.bg(theme::selection()))
                .child(
                    div()
                        .size(crate::theme::scaled_px(8.))
                        .rounded(theme::r_4())
                        .bg(theme::text_disabled()),
                )
                .child(line(
                    width,
                    if selected {
                        theme::text_muted()
                    } else {
                        theme::text_disabled()
                    },
                ))
        };
        div()
            .size_full()
            .relative()
            .bg(theme::surface())
            .children(image.map(|image| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .opacity(f32::from(opacity) / 100.)
                    .child(
                        gpui::img(image)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
            }))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .p(theme::s_8())
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(row(false, 70.))
                    .child(row(true, 52.))
                    .child(row(false, 84.))
                    .child(row(false, 60.))
                    .child(row(false, 76.)),
            )
            .into_any_element()
    };
    let strength = div()
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(frame(preview))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(t!("settings.background_opacity").into_owned())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_12())
                        .child(opacity_slider(opacity, Rc::clone(&page.slider_drag)))
                        .child(
                            div()
                                .w(crate::theme::scaled_px(40.))
                                .text_color(theme::text_muted())
                                .child(format!("{opacity}%")),
                        ),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(t!("settings.background_preview").into_owned()),
                ),
        );
    div()
        .flex()
        .flex_col()
        .gap(theme::s_16())
        .child(chooser)
        .child(div().h(px(1.)).bg(theme::line()))
        .child(strength)
        .into_any_element()
}

/// Opacity slider, 0 to 100 %. Press anywhere on it to jump there, drag to adjust; the setting
/// (and the list behind) follows while dragging.
fn opacity_slider(value: u8, dragging: std::rc::Rc<std::cell::Cell<bool>>) -> AnyElement {
    let value = value.min(100);
    let track = crate::slider::slider(
        f32::from(value) / 100.,
        dragging,
        // 0 to 1 in, 0 to 100 out: the cast can't truncate.
        std::rc::Rc::new(|fraction: f32, _: &mut Window, cx: &mut App| {
            set_backdrop_opacity((fraction * 100.).round() as u8, cx);
        }),
    )
    .w(slider_w());
    // A tab stop of its own: Left and Right move it by 5, Page Up and Page Down by 20, Home and
    // End to either end, as a Windows slider (#322).
    div()
        .id("backdrop-opacity")
        .a11y(
            gpui::Role::Slider,
            t!("settings.background_opacity").into_owned(),
        )
        .a11y_node(move |node| {
            node.set_numeric_value(f64::from(value));
            node.set_min_numeric_value(0.);
            node.set_max_numeric_value(100.);
            node.set_numeric_value_step(5.);
        })
        .key_stop()
        .rounded(theme::r_8())
        .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
            if event.keystroke.modifiers.modified() {
                return;
            }
            let to = match event.keystroke.key.as_str() {
                "left" | "down" => value.saturating_sub(5),
                "right" | "up" => value.saturating_add(5).min(100),
                "pagedown" => value.saturating_sub(20),
                "pageup" => value.saturating_add(20).min(100),
                "home" => 0,
                "end" => 100,
                _ => return,
            };
            cx.stop_propagation();
            set_backdrop_opacity(to, cx);
        })
        .child(track)
        .into_any_element()
}

fn set_backdrop_opacity(value: u8, cx: &mut App) {
    if SettingsStore::global(cx)
        .read(cx)
        .settings
        .background_opacity
        != value
    {
        set(cx, |st| st.background_opacity = value);
    }
}

/// Swatch name, shown as the hover tooltip.
fn accent_name(name: &str) -> Cow<'static, str> {
    match name {
        "blue" => t!("accent.blue"),
        "indigo" => t!("accent.indigo"),
        "purple" => t!("accent.purple"),
        "pink" => t!("accent.pink"),
        "red" => t!("accent.red"),
        "amber" => t!("accent.amber"),
        "green" => t!("accent.green"),
        "teal" => t!("accent.teal"),
        _ => t!("accent.graphite"),
    }
}

/// Hue strip: 36 cells, click to pick that hue.
fn hue_strip() -> impl IntoElement {
    div()
        .flex()
        .rounded(theme::R_FULL)
        .overflow_hidden()
        .children((0..HUE_STEPS).map(|ix| {
            let color = theme::accent_from_hue(ix as f32 * HUE_STEP);
            div()
                .id(("accent-hue", ix))
                .w(crate::theme::scaled_px(8.))
                .h(crate::theme::scaled_px(16.))
                .bg(theme::accent_preview(color))
                .cursor_pointer()
                .on_click(move |_, _, cx| set(cx, |s| s.accent = Accent::Color(color)))
        }))
}

impl SettingsPanel {
    /// Decodes the background image card's thumbnail on a background thread whenever the image
    /// changes (Browse, the path field, the image context menu).
    pub(super) fn sync_backdrop_thumb(&mut self, cx: &mut Context<Self>) {
        let wanted = SettingsStore::global(cx)
            .read(cx)
            .settings
            .background_image
            .clone();
        if self.backdrop.as_ref().map(|t| &t.path) == wanted.as_ref() {
            return;
        }
        // Free the old thumbnail's texture, not just the reference.
        if let Some(old) = self.backdrop.take().and_then(|t| t.image) {
            crate::media::drop_image_later(old, cx);
        }
        let Some(path) = wanted else {
            return;
        };
        self.backdrop = Some(BackdropThumb {
            path: path.clone(),
            image: None,
            failed: false,
        });
        let fs = Arc::clone(&self.fs);
        let (tx, rx) = flume::bounded(1);
        let source = path.clone();
        crate::explorer::spawn_thread("backdrop-thumb", move || {
            let thumb = fs
                .read(&source, arke_core::filetype::MAX_THUMBNAIL_SOURCE)
                .ok()
                .and_then(|bytes| {
                    arke_core::thumbs::decode_thumbnail(&bytes, BACKDROP_THUMB_PX).ok()
                });
            let _ = tx.send(thumb);
        });
        cx.spawn(async move |this, cx| {
            let Ok(thumb) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let image = thumb.and_then(crate::media::to_render_image);
                match this.backdrop.as_mut().filter(|t| t.path == path) {
                    Some(thumb) => {
                        thumb.failed = image.is_none();
                        thumb.image = image;
                    }
                    // Changed again while decoding.
                    None => {
                        if let Some(image) = image {
                            crate::media::drop_image_later(image, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Hex input: a full six-digit value applies as soon as it is typed or pasted. Enter and Esc return to the page.
    pub(super) fn on_accent_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).committed_text();
        // While typing only accept six digits, otherwise the third digit would apply as #RGB. Shorthand needs Enter.
        let complete = text.trim().trim_start_matches('#').len() == 6;
        if (complete || *event == InputEvent::Confirm)
            && let Some(color) = Accent::parse_hex(&text)
        {
            set(cx, |s| {
                if accent_color(s.accent) != color {
                    s.accent = Accent::Color(color);
                }
            });
        }
        if matches!(event, InputEvent::Confirm | InputEvent::Cancel) {
            window.focus(&self.focus, cx);
            self.sync_accent_input(window, cx);
        }
    }

    pub(super) fn on_image_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *event == InputEvent::Changed {
            return;
        }
        if *event == InputEvent::Confirm {
            // Paths pasted from Explorer's "Copy as path" are quoted.
            let text = input.read(cx).committed_text();
            let text = text.trim().trim_matches('"').trim();
            let path = (!text.is_empty()).then(|| PathBuf::from(text));
            set(cx, |s| s.background_image = path);
        }
        window.focus(&self.focus, cx);
        self.sync_accent_input(window, cx);
    }

    /// Keeps the hex input in sync when the accent changes elsewhere (swatches, hue strip). Left
    /// alone while focused. Runs whenever the settings change.
    pub(super) fn sync_accent_input(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Settings changed: the background image may be a new one.
        self.sync_backdrop_thumb(cx);
        // Same for the background image path, which the clear button and image context menu can change.
        let image = self.image_input.clone();
        if !image.focus_handle(cx).is_focused(window) {
            let text = SettingsStore::global(cx)
                .read(cx)
                .settings
                .background_image
                .as_ref()
                .map_or_default(|p| p.display().to_string());
            image.update(cx, |input, cx| {
                if input.text() != text {
                    input.set_text(text, cx);
                }
            });
        }
        let input = self.accent_input.clone();
        if input.focus_handle(cx).is_focused(window) {
            return;
        }
        let text = Accent::hex(accent_color(
            SettingsStore::global(cx).read(cx).settings.accent,
        ));
        input.update(cx, |input, cx| {
            if input.text() != text {
                input.set_text(text, cx);
            }
        });
    }
}
