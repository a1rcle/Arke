//! The status row (#528): the item count and, with a selection, its count and size in a thin row
//! along the bottom of each pane's paper, under the list, not in the pane row; one per pane,
//! hidden by its setting, and never over a row since the list ends above it.

use arke_core::format::format_size;
use gpui::{Bounds, Modifiers, MouseButton, Pixels, point, px, size};

use super::*;

const DIR: &str = r"C:\chip";
const OTHER: &str = r"C:\other";
const LONG: &str = r"C:\long";

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} drawn"))
}

/// A window `width` wide on [`DIR`]: two files of 12 and 30 bytes and a folder.
fn open(
    cx: &mut TestAppContext,
    width: f32,
) -> (Entity<Workspace>, Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![file("a.txt", 12), file("b.txt", 30), dir("sub")]);
    fs.insert_dir(format!(r"{DIR}\sub"), vec![]);
    fs.insert_many(OTHER, 2);
    fs.insert_many(LONG, 60);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    cx.simulate_resize(size(px(width), px(650.)));
    settle(cx);
    (ws, view, cx)
}

fn row_text(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> Option<String> {
    view.update(cx, |v, cx| v.status_chip_text_for_test(cx))
}

fn set_row(cx: &mut VisualTestContext, on: bool) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.status_chip = on, cx));
    });
    settle(cx);
}

fn select(cx: &mut VisualTestContext, view: &Entity<Explorer>, names: &[&str]) {
    view.update(cx, |v, cx| {
        v.selection.clear();
        // `select_name` replaces the selection: several go in at once.
        v.selection
            .select_names(names.iter().map(|name| Arc::<str>::from(*name)));
        cx.notify();
    });
    settle(cx);
}

/// "3 items" in a thin row across the bottom of the paper, under the list.
#[gpui::test]
fn the_row_shows_the_item_count_under_the_list(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    assert_eq!(row_text(cx, &view).as_deref(), Some("3 items"));
    let row = bounds(cx, "status-row");
    let paper = bounds(cx, "paper");
    let list = bounds(cx, "file-list");
    assert!(
        (row.left() - paper.left()).abs() <= px(1.)
            && (row.right() - paper.right()).abs() <= px(1.)
            && (row.bottom() - paper.bottom()).abs() <= px(1.),
        "along the paper's bottom: {row:?} in {paper:?}"
    );
    assert!(
        row.size.height <= crate::theme::s_24() + px(1.),
        "thin: {row:?}"
    );
    assert!(list.bottom() <= row.top() + px(0.5), "under the list");
    // Where the Name column starts: a row's left edge and its padding (`layout::row_pad_l`).
    let info = bounds(cx, "status-row-info");
    let first = bounds(cx, "row-0");
    assert!(
        (info.left() - (first.left() + crate::theme::s_12())).abs() <= px(1.),
        "lined up with the Name column: {info:?} {first:?}"
    );
    assert!(cx.debug_bounds("status-row-selection").is_none());
}

/// With files selected: their count and size after the item count; with nothing selected again,
/// the count alone.
#[gpui::test]
fn a_selection_adds_its_count_and_size(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    select(cx, &view, &["a.txt"]);
    let one = t!("sel.count", count = "1");
    assert_eq!(
        row_text(cx, &view),
        Some(format!("3 items · {one} · {}", format_size(12)))
    );
    assert!(cx.debug_bounds("status-row-selection").is_some());
    select(cx, &view, &["a.txt", "b.txt"]);
    let two = t!("sel.count", count = "2");
    assert_eq!(
        row_text(cx, &view),
        Some(format!("3 items · {two} · {}", format_size(42)))
    );
    select(cx, &view, &[]);
    assert_eq!(row_text(cx, &view).as_deref(), Some("3 items"));
}

/// Settings › Files and folders hides the row and the list takes its room; turned on again it
/// comes back.
#[gpui::test]
fn the_setting_hides_the_row(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    let with_row = bounds(cx, "file-list");
    let row = bounds(cx, "status-row");
    set_row(cx, false);
    assert!(cx.debug_bounds("status-row").is_none());
    assert_eq!(row_text(cx, &view), None);
    let without = bounds(cx, "file-list");
    assert!(
        without.size.height >= with_row.size.height + row.size.height - px(1.),
        "the list takes the row's room: {with_row:?} -> {without:?}"
    );
    set_row(cx, true);
    assert!(cx.debug_bounds("status-row").is_some());
    assert_eq!(row_text(cx, &view).as_deref(), Some("3 items"));
}

/// Split view: each pane counts its own folder, in a row under its own list.
#[gpui::test]
fn each_split_pane_has_its_own_row(cx: &mut TestAppContext) {
    let (ws, left, cx) = open(cx, 1600.);
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    right.update(cx, |e, cx| {
        e.navigate(PathBuf::from(OTHER), NavKind::New, cx);
    });
    wait_until(cx, &right, "right pane", loaded(OTHER));
    settle(cx);
    assert_eq!(row_text(cx, &left).as_deref(), Some("3 items"));
    assert_eq!(row_text(cx, &right).as_deref(), Some("2 items"));
    // A selection on one side shows in its row only.
    select(cx, &right, &["file_000000.txt"]);
    let one = t!("sel.count", count = "1");
    assert!(
        row_text(cx, &right).is_some_and(|t| t.contains(&*one)),
        "{:?}",
        row_text(cx, &right)
    );
    assert_eq!(row_text(cx, &left).as_deref(), Some("3 items"));
    // The row found is one pane's, not one across both.
    let row = bounds(cx, "status-row");
    assert!(row.size.width < px(1600.) / 2., "a row per pane: {row:?}");
}

/// Shows [`LONG`]'s 60 files: more than fit.
fn open_long(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    view.update(cx, |e, cx| {
        e.navigate(PathBuf::from(LONG), NavKind::New, cx);
    });
    wait_until(cx, &view, LONG, loaded(LONG));
    settle(cx);
    (view, cx)
}

/// The last row, whole, above the status row.
fn assert_last_row_clear(cx: &mut VisualTestContext, how: &str) {
    let last_row: &'static str = Box::leak(format!("row-{}", 59).into_boxed_str());
    let row = bounds(cx, last_row);
    let list = bounds(cx, "file-list");
    let status = bounds(cx, "status-row");
    assert!(
        row.top() >= list.top() && row.bottom() <= list.bottom() + px(0.5),
        "{how}: the last row {row:?} whole in the list {list:?}"
    );
    assert!(
        row.bottom() <= status.top() + px(0.5),
        "{how}: the last row {row:?} above the status row {status:?}"
    );
}

/// Scrolled to the end by the wheel, the last row is whole and above the status row.
#[gpui::test]
fn the_last_row_is_whole_at_the_end_by_the_wheel(cx: &mut TestAppContext) {
    let (_view, cx) = open_long(cx);
    let last_row: &'static str = Box::leak(format!("row-{}", 59).into_boxed_str());
    assert!(cx.debug_bounds(last_row).is_none(), "60 rows don't fit");
    let list = bounds(cx, "file-list").center();
    for _ in 0..10 {
        cx.simulate_event(gpui::ScrollEvent {
            position: point(list.x, list.y),
            delta: gpui::ScrollDelta::Lines(point(0., -100.)),
            ..gpui::ScrollEvent::default()
        });
        settle(cx);
    }
    assert_last_row_clear(cx, "the wheel");
}

/// End goes to the last item and scrolls it into view: whole, above the status row.
#[gpui::test]
fn the_last_row_is_whole_after_end(cx: &mut TestAppContext) {
    let (view, cx) = open_long(cx);
    // A click on the first row puts the keyboard in the list.
    let first = bounds(cx, "row-0").center();
    cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::none());
    settle(cx);
    cx.simulate_keystrokes("end");
    settle(cx);
    assert_eq!(
        view.update(cx, |v, _| v.cursor),
        Some(59),
        "End went to the last item"
    );
    assert_last_row_clear(cx, "End");
}

/// The status lines a screen reader is given, by their labels.
fn spoken_status(cx: &mut VisualTestContext) -> Vec<String> {
    settle(cx);
    let json = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("the tree is built once a screen reader is connected");
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter(|n| n["aria"]["role"].as_str() == Some("Status"))
        .filter_map(|n| n["aria"]["label"].as_str().map(str::to_owned))
        .collect()
}

/// Screen readers find the counts in a status line: the row's, and with the row turned off one of
/// no size in its place.
#[gpui::test]
fn screen_readers_find_the_counts(cx: &mut TestAppContext) {
    let (_ws, view, cx) = open(cx, 1200.);
    select(cx, &view, &["a.txt"]);
    cx.simulate_a11y_activation();
    let selected = t!("sel.count", count = "1");
    let heard = |lines: &[String]| {
        lines
            .iter()
            .any(|l| l.contains("3 items") && l.contains(&*selected))
    };
    let shown = spoken_status(cx);
    assert!(heard(&shown), "{shown:?}");
    set_row(cx, false);
    assert!(cx.debug_bounds("status-row").is_none());
    let hidden = spoken_status(cx);
    assert!(heard(&hidden), "{hidden:?}");
}
