//! The parts of a row: the name as shown and its rename box, icons and thumbnails, the size,
//! date and location cells, and the row's wash.

use rust_i18n::t;
use std::cell::Cell;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::filetype::{FileKind, file_kind};
use arke_core::format::format_size;
use arke_core::path::NameError;
use gpui::{
    AnyElement, App, Entity, MouseButton, ObjectFit, Pixels, RenderImage, SharedString, Window,
    anchored, deferred, div, img, prelude::*, px, svg,
};

use super::super::told_highlight;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::text_input::TextInput;
use crate::theme;

/// Widest the rename problem message gets before wrapping.
fn rename_balloon_w() -> gpui::Pixels {
    crate::theme::scaled_px(440.)
}

/// Display name: with extensions hidden, files show only the stem (folders and dot-names
/// unchanged).
/// Name as displayed: the file name only (nested tree rows are named by their relative path),
/// without the extension unless `show_ext`.
pub(crate) fn shown_name(entry: &Entry, show_ext: bool) -> SharedString {
    let name = arke_core::tree::leaf(&entry.name);
    if show_ext || entry.is_dir_like() {
        return SharedString::from(name.to_owned());
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => SharedString::from(name[..dot].to_owned()),
        _ => SharedString::from(name.to_owned()),
    }
}

/// A list row's highlight: its selection background, cursor ring, hover wash and drop target.
/// It stays [`theme::row_wash_inset`] inside the row at the top and bottom, so neighbouring
/// highlighted rows keep a gap, as in File Explorer (#448), while the whole row stays the pointer
/// target. It lies under the row's content and follows the row's hover and the drag over it
/// through the row's `group`; `drop_ok` is the row's own answer to that drag (`None`: the row
/// isn't a drop target).
pub(in crate::explorer) fn row_wash(
    ix: usize,
    group: &SharedString,
    is_selected: bool,
    is_cursor: bool,
    focused: bool,
    drop_ok: Option<Rc<Cell<bool>>>,
) -> gpui::Div {
    let inset = theme::row_wash_inset();
    div()
        .debug_selector(move || format!("row-wash-{ix}"))
        .absolute()
        .left_0()
        .right_0()
        .top(inset)
        .bottom(inset)
        .rounded(theme::r_row())
        .border_1()
        .border_color(if is_cursor && focused {
            theme::signal_line()
        } else {
            theme::clear()
        })
        .when(is_selected, |d| d.bg(theme::list_selection(focused)))
        .when(!is_selected, |d| {
            d.group_hover(group.clone(), |s| s.bg(theme::wash()))
        })
        .when_some(drop_ok, |d, drop_ok| {
            told_highlight(d, group.clone(), drop_ok)
        })
}

/// The rename box's height in a Details row `row` high: 24, or the row's height in a shorter
/// (compact) row, like Explorer's box filling its compact row.
pub(super) fn rename_box_h(row: Pixels) -> Pixels {
    row.min(theme::s_24())
}

/// Space between the rename box's edge and its text: its padding plus the 1 px border.
fn rename_inset() -> gpui::Pixels {
    crate::theme::scaled_px(4. + 1.)
}

/// Names of the entries in `range` (indexes past the end are skipped).
pub(super) fn names_in(entries: &[Entry], range: Range<usize>) -> Vec<Arc<str>> {
    range
        .filter_map(|ix| entries.get(ix).map(|e| Arc::clone(&e.name)))
        .collect()
}

/// Listener for a press on an item's name.
pub(super) type NamePress = Box<dyn Fn(&gpui::MouseDownEvent, &mut Window, &mut App)>;

/// Name text, or the inline rename box with its problem message (if any) underneath.
///
/// `in_row`: Details rows pull the box left by its inset, so the text stays exactly where the
/// name was drawn instead of jumping right when renaming starts (grid tiles center the name, so
/// they don't need it). In a tile the box spans the tile's width: tiles center their children,
/// so without a width it would shrink to its border and hide the name (#38).
///
/// `on_press`: a press on the name itself (not the space after it), for click-to-rename (#89).
pub(super) fn name_cell(
    entry: &Entry,
    rename: Option<(Entity<TextInput>, Option<NameError>)>,
    shown: SharedString,
    in_row: bool,
    on_press: Option<NamePress>,
    box_h: Pixels,
) -> AnyElement {
    match rename {
        Some((input, problem)) => div()
            .debug_selector(|| "rename-box".to_owned())
            // Tab and Shift+Tab here go to the next and previous item (`explorer/ops.rs`).
            .key_context("RenameBox")
            // Presses stay in the box: the row under it would take focus back to the list, which
            // commits the rename, and a double-click would open the file (#69).
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .relative()
            .map(|d| {
                if in_row {
                    d.flex_1().ml(-rename_inset())
                } else {
                    d.w_full().flex_none()
                }
            })
            .min_w_0()
            .h(box_h)
            // Shorter than its usual 24 (a compact row): a tighter line keeps the text whole.
            .when(box_h < theme::s_24(), |d| d.line_height(gpui::relative(theme::LH_TIGHT)))
            .px(rename_inset() - px(1.))
            .flex()
            .items_center()
            .rounded(theme::r_4())
            .bg(theme::surface())
            .border_1()
            .border_color(if problem.is_some() {
                theme::danger()
            } else {
                theme::signal_line()
            })
            // Screen readers name the box "Rename".
            .when(crate::a11y::active(), |d| {
                d.child(crate::a11y::label_scope(t!("menu.rename").into_owned().into()))
            })
            .child(input)
            .when(crate::a11y::active(), |d| {
                d.child(crate::a11y::end_label_scope())
            })
            .children(problem.map(rename_balloon))
            .into_any_element(),
        None => div()
            .flex_1()
            .min_w_0()
            .flex()
            .child(
                div()
                    .debug_selector({
                        let name = Arc::clone(&entry.name);
                        move || format!("name:{name}")
                    })
                    .min_w_0()
                    .truncate()
                    .child(shown)
                    .when_some(on_press, |d, press| {
                        d.on_mouse_down(MouseButton::Left, press)
                    }),
            )
            .into_any_element(),
    }
}

/// Why the typed name can't be used, right under the rename box like Explorer's balloon. Deferred
/// so it draws over the rows below instead of being clipped by the list.
fn rename_balloon(problem: NameError) -> impl IntoElement {
    // Zero-size anchor at the box's bottom-left corner.
    div().absolute().left_0().bottom_0().child(
        deferred(
            anchored()
                .offset(gpui::point(px(0.), theme::s_4()))
                .snap_to_window_with_margin(theme::s_8())
                .child(
                    div()
                        .id("rename-problem")
                        .a11y_live(gpui::Role::Alert, problem.to_string())
                        .occlude()
                        .max_w(rename_balloon_w())
                        .px(theme::s_8())
                        .py(theme::s_6())
                        .rounded(theme::r_8())
                        .bg(theme::overlay())
                        .shadow(theme::elev_float())
                        .border_1()
                        .border_color(theme::danger())
                        .text_size(theme::fs_12())
                        .text_color(theme::text())
                        .whitespace_normal()
                        .child(problem.to_string()),
                ),
        )
        .with_priority(1),
    )
}

/// Item visual: thumbnail or system icon if available (thumbnails fill `image_size`), else the
/// layered kind icon (`icon_size`).
pub(crate) fn entry_visual(
    entry: &Entry,
    image: Option<Arc<RenderImage>>,
    image_size: Pixels,
    icon_size: Pixels,
) -> AnyElement {
    let visual = plain_visual(entry, image, image_size, icon_size);
    if entry.is_link() {
        // Symlinks and junctions get Explorer's shortcut arrow.
        return super::super::details::with_link_badge(visual, icon_size);
    }
    visual
}

/// [`entry_visual`], except that a server's shares (`share`: the folder listed is `\\nas`) get the
/// network share icon instead of a folder.
pub(crate) fn listed_visual(
    share: bool,
    entry: &Entry,
    image: Option<Arc<RenderImage>>,
    image_size: Pixels,
    icon_size: Pixels,
) -> AnyElement {
    if share {
        return crate::assets::tinted(Icon::NetDrive, icon_size, theme::text_muted());
    }
    entry_visual(entry, image, image_size, icon_size)
}

/// The play mark on a video's frame in the icons view (#481): a small round badge in the
/// picture's bottom-right corner, on the overlay surface like the app's other badges. `frame` is
/// drawn contained in a `side` square, so the mark sits on the picture, not on the space beside
/// it. `None` for an image drawn as an icon (see `plain_visual`), and on tiles smaller than
/// large icons.
pub(super) fn video_badge(frame: &RenderImage, side: Pixels) -> Option<AnyElement> {
    let frame_size = frame.size(0);
    let (w, h) = (frame_size.width.0 as f32, frame_size.height.0 as f32);
    // Small and medium icons have no room for it beside the picture's own content.
    if frame_size.width.0 <= 64 || h <= 0. || side < theme::scaled_px(72.) {
        return None;
    }
    let side_px = f32::from(side);
    // The empty bands beside a contained picture.
    let (band_x, band_y) = if w >= h {
        (0., (side_px - side_px * h / w) / 2.)
    } else {
        ((side_px - side_px * w / h) / 2., 0.)
    };
    let mark = (side * 0.14).max(theme::s_16()).min(theme::s_24());
    let inset = theme::s_4();
    Some(
        div()
            .debug_selector(|| "video-badge".to_owned())
            .absolute()
            .right(px(band_x) + inset)
            .bottom(px(band_y) + inset)
            .size(mark)
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::R_FULL)
            .bg(theme::overlay())
            .shadow(theme::elev_tooltip())
            .child(
                svg()
                    .path(Icon::PlayBadge.path())
                    .size(mark * 0.6)
                    .text_color(theme::text()),
            )
            .into_any_element(),
    )
}

/// Whether `dir` is a server whose items are its shares (see [`listed_visual`]).
pub(crate) fn lists_shares(dir: Option<&Path>) -> bool {
    dir.and_then(arke_core::net::share_server).is_some()
}

fn plain_visual(
    entry: &Entry,
    image: Option<Arc<RenderImage>>,
    image_size: Pixels,
    icon_size: Pixels,
) -> AnyElement {
    if let Some(image) = image {
        // System icons are small squares and keep icon size; thumbnails fill the image area.
        let size = if image.size(0).width.0 <= 64 {
            icon_size
        } else {
            image_size
        };
        return img(image)
            .size(size)
            .flex_none()
            .rounded(theme::r_4())
            .object_fit(ObjectFit::Contain)
            .into_any_element();
    }
    kind_icon(file_kind(entry), icon_size)
}

/// Layered kind icon: folders are two amber layers, files are white paper, outline and a colored
/// glyph.
pub(crate) fn kind_icon(kind: FileKind, size: Pixels) -> AnyElement {
    let layer = |icon: Icon, color: gpui::Rgba| {
        svg()
            .absolute()
            .top_0()
            .left_0()
            .size(size)
            .path(icon.path())
            .text_color(color)
    };
    let base = div().relative().size(size).flex_none();
    let small = size <= small_icon();
    if kind == FileKind::Folder {
        let (back, front) = theme::folder_colors();
        if small {
            return base
                .child(layer(Icon::FolderBack, back))
                .child(layer(Icon::FolderFront, front))
                .into_any_element();
        }
        // Large: a deeper back panel, a sheet of paper peeking out and a lit front flap edge, so
        // the folder has depth next to thumbnails instead of being a flat block.
        let (deep, paper, lip) = theme::folder_depth_colors();
        return base
            .child(layer(Icon::FolderLgBack, deep))
            .child(layer(Icon::FolderLgPaper, paper))
            .child(layer(Icon::FolderLgFront, front))
            .child(layer(Icon::FolderLgLip, lip))
            .into_any_element();
    }
    let glyph = theme::file_glyph(kind);
    // Small icons: tint the paper with the kind color and enlarge the glyph around its center,
    // staying within the paper.
    let (fill, line) = match glyph {
        Some((_, color)) if small => theme::small_page_colors(color),
        _ => theme::page_colors(),
    };
    base.child(layer(Icon::PageFill, fill))
        .child(layer(Icon::PageLine, line))
        .children(glyph.map(|(icon, color)| {
            if !small {
                return layer(icon, color);
            }
            // The glyph is centered at roughly (8, 9.8) on the 16-unit canvas; scale by GLYPH_ZOOM
            // around that center.
            let big = size * GLYPH_ZOOM;
            svg()
                .absolute()
                .left(size * (-(GLYPH_ZOOM - 1.) * 0.5))
                .top(size * (-(GLYPH_ZOOM - 1.) * (9.8 / 16.)))
                .size(big)
                .path(icon.path())
                .text_color(color)
        }))
        .into_any_element()
}

/// Icons at or below this size count as small (list, Ctrl+T, menus)
fn small_icon() -> gpui::Pixels {
    crate::theme::scaled_px(20.)
}
/// Glyph scale for small icons
const GLYPH_ZOOM: f32 = 1.25;

/// Size column: files show their own size; folders use the background result (a dim "…" or the last
/// value while computing).
/// The Location column's cell, `width` wide. A path that doesn't fit loses its middle, as in
/// Explorer: the drive and the first folders stay, and so does the folder the hit is in.
pub(crate) fn location_box(width: Pixels) -> gpui::Div {
    div()
        .w(width)
        .flex_none()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
}

/// Where a search hit is, as its Location column shows it. `base` is the folder searched when
/// that isn't the one shown ("Search in this folder").
pub(in crate::explorer) fn hit_location(base: Option<&Path>, hit: &arke_core::SearchHit) -> String {
    let parent = Path::new(&*hit.rel)
        .parent()
        .filter(|p| !p.as_os_str().is_empty());
    match (base, parent) {
        (Some(base), Some(parent)) => base.join(parent).display().to_string(),
        (Some(base), None) => base.display().to_string(),
        (None, Some(parent)) => parent.display().to_string(),
        (None, None) => t!("list.here").into_owned(),
    }
}

pub(in crate::explorer) fn size_cell(
    entry: &Entry,
    folder: super::super::sizes::FolderSize,
) -> impl IntoElement {
    let (text, subtle) = size_text(entry, folder);
    div()
        .w(crate::prefs::size_width())
        .flex_none()
        .flex()
        .justify_end()
        .text_color(if subtle {
            theme::text_subtle()
        } else {
            theme::text_muted()
        })
        .child(text)
}

/// The Size column's text, and whether it's dimmed (a folder's size still being computed).
pub(in crate::explorer) fn size_text(
    entry: &Entry,
    folder: super::super::sizes::FolderSize,
) -> (String, bool) {
    use super::super::sizes::FolderSize;
    if entry.is_dir_like() {
        match folder {
            FolderSize::Known { bytes, fresh } => (format_size(bytes), !fresh),
            FolderSize::Computing => ("…".to_owned(), true),
            FolderSize::Unknown => (String::new(), false),
        }
    } else {
        (format_size(entry.size), false)
    }
}

/// Date column (modified, created) showing `text`, from [`Explorer::date_text`].
pub(crate) fn date_cell(text: SharedString, width: Pixels) -> gpui::Div {
    div()
        .w(width)
        .flex_none()
        // A narrow column cuts the text; it never draws over the next one.
        .truncate()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(text)
}

/// Cloud file state after the name, like Explorer: a cloud for online-only; inside sync roots a
/// check for local files, a filled one for "Always keep on this device", arrows while syncing and
/// a warning for files that aren't synced. Hover names the state. Reads attributes and
/// placeholder info only, never contents.
pub(super) fn cloud_badge(
    ix: usize,
    entry: &Entry,
    in_cloud: bool,
    sync: Option<arke_core::entry::CloudSync>,
) -> Option<impl IntoElement> {
    use arke_core::entry::CloudStatus as S;
    let (icon, color, tip) = match entry.cloud_status(in_cloud, sync)? {
        S::OnlineOnly => (Icon::Cloud, theme::text_subtle(), t!("cloud.online_only")),
        S::Local => (Icon::CloudLocal, theme::synced(), t!("cloud.local")),
        S::Pinned => (Icon::CloudPinned, theme::synced(), t!("cloud.pinned")),
        S::Syncing => (Icon::CloudSyncing, theme::syncing(), t!("cloud.syncing")),
        S::NotSynced => (Icon::CloudError, theme::danger(), t!("cloud.not_synced")),
    };
    Some(
        div()
            .id(("cloud-badge", ix))
            .flex_none()
            .tooltip(crate::workspace::tooltip(tip.into_owned()))
            .child(
                svg()
                    .path(icon.path())
                    .size(theme::icon())
                    .text_color(color),
            ),
    )
}
