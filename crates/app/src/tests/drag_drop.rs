//! GPUI tests: dragging and dropping, inside Arke and out to Windows.

use super::*;

#[gpui::test]
fn dragging_files_out_of_the_window_hands_them_to_windows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // Press on row 2 (b.txt), move a little inside the window to start the drag, then out past the
    // left edge.
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(
        shell.dragged_out.lock().is_empty(),
        "still inside the window: Arke's own drag"
    );
    // The drag image is built in the background.
    wait_for_drag_image(cx);
    cx.simulate_mouse_move(
        point(px(-20.), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\o\b.txt")]]
    );
    assert_eq!(
        *shell.dragged_images.lock(),
        [Some((PathBuf::from(r"C:\o\b.txt"), 1))],
        "image should show the item under the cursor"
    );
    cx.update(|_, cx| assert!(!cx.has_active_drag(), "Arke's own drag should have ended"));
}

/// A drag over another program's window on top of Arke (a launcher toolbar, an always-on-top
/// window) goes to Windows drag and drop even inside Arke's bounds, so the drop lands there
/// instead of moving the files into the pane underneath (#128).
#[gpui::test]
fn dragging_over_a_window_on_top_of_arke_hands_off_to_windows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    wait_for_drag_image(cx);
    assert!(shell.dragged_out.lock().is_empty());
    // Still inside the window, but now over another program's window.
    shell.covered.store(true, Ordering::Relaxed);
    cx.simulate_mouse_move(
        start + point(px(80.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\o\b.txt")]]
    );
    cx.update(|_, cx| assert!(!cx.has_active_drag(), "Arke's own drag should have ended"));
    assert!(shell.ops().is_empty(), "nothing moved inside Arke");
}

/// #326: Alt+Tab in the middle of a drag. Another program takes the mouse, and the window is told
/// the press is over (our GPUI patch sends a release far outside): the files go to Windows drag
/// and drop, which goes on across the switch. It is marked as handed over after a lost press, so
/// it drops only once Windows has seen the button down (Arke can't tell from the background).
/// A press lost before any drag started hands nothing over.
#[gpui::test]
fn alt_tab_mid_drag_hands_the_files_to_windows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseUpEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    let lost = MouseUpEvent {
        button: MouseButton::Left,
        position: point(px(-100_000.), px(-100_000.)),
        modifiers: Modifiers::none(),
        click_count: 0,
    };

    // A press lost before it became a drag: nothing to hand over.
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_event(lost.clone());
    cx.run_until_parked();
    assert!(shell.dragged_out.lock().is_empty(), "no drag yet");
    cx.update(|_, cx| assert!(!cx.has_active_drag()));

    // Alt+Tab mid-drag.
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    wait_for_drag_image(cx);
    cx.simulate_event(lost);
    cx.run_until_parked();
    assert_eq!(
        *shell.dragged_out.lock(),
        [vec![PathBuf::from(r"C:\o\b.txt")]]
    );
    assert_eq!(*shell.dragged_out_after_lost_press.lock(), [true]);
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::explorer::DraggingOutside>());
    });
    assert!(shell.ops().is_empty(), "nothing moved inside Arke");
}

/// Dragging out and back in: Windows drag is cancelled and Arke's own drag resumes. Dropping on a
/// folder still moves (not the copy GPUI always reports), and dragging out again hands off to
/// Windows again.
#[gpui::test]
fn dragging_back_into_the_window_resumes_arkes_own_drag(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\r", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\r\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    shell
        .drag_returns
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\r");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // Press on a.txt and drag out of the window.
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(
        point(px(-20.), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(shell.dragged_out.lock().len(), 1);
    cx.update(|_, cx| {
        assert!(
            cx.has_active_drag(),
            "dragged back in: Arke's own drag should continue"
        );
        assert!(
            cx.has_global::<crate::explorer::PendingDragOut>(),
            "dragging out again should hand off to Windows"
        );
        assert!(!cx.has_global::<crate::explorer::DraggingOutside>());
    });
    // Drop on sub: move (same volume).
    let sub = point(bounds.left() + px(200.), bounds.top() + row * 0.5);
    cx.simulate_mouse_move(sub, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(sub, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    // File operations run on a background thread.
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\r\a.txt")],
            dest: PathBuf::from(r"C:\r\sub"),
        }]
    );
}

#[gpui::test]
fn dragging_a_selection_out_carries_a_count(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\o",
        vec![file("a.txt", 1), file("b.txt", 1), file("c.txt", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // Select all, then drag from row 2 (b.txt).
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    wait_for_drag_image(cx);
    cx.simulate_mouse_move(
        point(px(-20.), start.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(shell.dragged_out.lock()[0].len(), 3);
    assert_eq!(
        *shell.dragged_images.lock(),
        [Some((PathBuf::from(r"C:\o\b.txt"), 3))],
        "image of the item under the cursor, count of the whole selection"
    );
    let requests = shell.drag_image_requests.lock().clone();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].0.is_dir);
    assert!(
        !requests[0].1,
        "text files have no thumbnail, so the system icon is used"
    );
}

#[gpui::test]
fn drag_selected_files_into_a_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\d",
        vec![
            dir("target"),
            file("a.txt", 1),
            file("b.txt", 1),
            file("c.txt", 1),
        ],
    );
    fs.insert_many(r"C:\d\target", 1);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    // Order: target, a.txt, b.txt, c.txt. Select a and b (the first Down lands on target).
    cx.simulate_keystrokes("down down shift-down");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt"]
    );
    // Pressing inside a multi-selection keeps it (ready to drag it all).
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let down = gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position: gpui::point(gpui::px(10.), gpui::px(10.)),
                modifiers: gpui::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            };
            v.on_row_mouse_down_for_test(2, &down, window, cx);
        });
    });
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt"]
    );

    // Dropping on the target folder: same volume, so move.
    let dragged = crate::explorer::DraggedFiles::from_list(view.downgrade(), 2);
    cx.update(|window, cx| {
        crate::explorer::drop_into(&dragged, PathBuf::from(r"C:\d\target"), window, cx);
    });
    wait_shell("move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Move {
            sources: vec![PathBuf::from(r"C:\d\a.txt"), PathBuf::from(r"C:\d\b.txt")],
            dest: PathBuf::from(r"C:\d\target"),
        }
    );

    // Dropping into the source folder or into itself does nothing.
    let folder = crate::explorer::DraggedFiles::from_list(view.downgrade(), 0);
    cx.update(|window, cx| {
        crate::explorer::drop_into(&dragged, PathBuf::from(r"C:\d"), window, cx);
        crate::explorer::drop_into(&folder, PathBuf::from(r"C:\d\target\sub"), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shell.ops().len(), 1);
    // No message: the drop target simply doesn't accept (not highlighted).
    assert!(view.update(cx, |v, _| v.notice.text.clone()).is_none());
    cx.update(|_, cx| {
        use crate::explorer::accepts_drop;
        assert!(!accepts_drop(&folder, Path::new(r"C:\d\target\sub"), cx));
        assert!(!accepts_drop(&dragged, Path::new(r"C:\d"), cx));
        assert!(accepts_drop(&dragged, Path::new(r"C:\d\target"), cx));
    });
}

/// Hovering dragged files over another tab switches to it after a pause; leaving early cancels.
#[gpui::test]
fn dragging_files_onto_a_tab_switches_to_it_after_a_pause(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![dir("one"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\s\one", vec![]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), r"C:\s");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\s"));
    first.update(cx, |_, cx| {
        cx.emit(ExplorerEvent::OpenInNewTab {
            path: PathBuf::from(r"C:\s\one"),
            activate: false,
        });
    });
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 0);
    // Start dragging a.txt.
    let (bounds, row) = first.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let start = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(30.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag()));

    // Hovering the second tab: no switch before the delay.
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.spring_hover_for_test(1, true, window, cx)));
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 0);
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        1,
        "should switch after a pause"
    );

    // Passing over the first tab and leaving right away: no switch.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.spring_hover_for_test(0, true, window, cx);
            ws.spring_hover_for_test(0, false, window, cx);
        });
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);
}

/// Dragging a favorite tile over another moves it there right away (like tabs) and saves the order;
/// releasing keeps it.
#[gpui::test]
fn dragging_a_tile_reorders_the_tiles_live(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:", vec![dir("a"), dir("b"), dir("c"), dir("d")]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:"));
    let tiles: Vec<PathBuf> = ["a", "b", "c", "d"]
        .iter()
        .map(|n| PathBuf::from(r"C:").join(n))
        .collect();
    let order = |names: &[usize]| -> Option<Vec<PathBuf>> {
        Some(names.iter().map(|&i| tiles[i].clone()).collect())
    };
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.favorites = order(&[0, 1, 2, 3]), cx);
        });
    });
    cx.run_until_parked();
    let slot = |cx: &mut VisualTestContext, selector| {
        cx.debug_bounds(selector).expect("the tile should be drawn")
    };
    let (first, third) = (slot(cx, "tile-slot-0"), slot(cx, "tile-slot-2"));

    // Pick up the first tile and move within it: nothing moves yet.
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        first.center() + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag()));
    assert_eq!(settings(cx).favorites, order(&[0, 1, 2, 3]));

    // Entering the third tile moves it there while the drag is still going.
    cx.simulate_mouse_move(third.center(), Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(cx.has_active_drag(), "still dragging"));
    assert_eq!(
        settings(cx).favorites,
        order(&[1, 2, 0, 3]),
        "the dragged tile should take the slot under the cursor"
    );
    // Back over the first slot (now b): moves back.
    cx.simulate_mouse_move(first.center(), Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(settings(cx).favorites, order(&[0, 1, 2, 3]));
    // And forward again, then drop: the order stays.
    cx.simulate_mouse_move(third.center(), Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(third.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    assert_eq!(settings(cx).favorites, order(&[1, 2, 0, 3]));
    assert_eq!(
        view.read_with(cx, |v, _| v.display_path().map(Path::to_path_buf)),
        Some(PathBuf::from(r"C:")),
        "dropping a tile does not open it"
    );
}

/// Alt-drop menu: the default action comes first; "Copy" and "Create shortcut" do that, "Cancel"
/// does nothing.
#[gpui::test]
fn alt_drop_asks_what_to_do(cx: &mut TestAppContext) {
    use crate::explorer::MenuCommand as C;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![dir("target"), file("a.txt", 1)]);
    fs.insert_many(r"C:\d\target", 1);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    let sources = vec![PathBuf::from(r"C:\d\a.txt")];
    let dest = PathBuf::from(r"C:\d\target");
    let open = |cx: &mut gpui::VisualTestContext| {
        let (sources, dest) = (sources.clone(), dest.clone());
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_drop_menu(
                    sources,
                    dest,
                    gpui::point(gpui::px(100.), gpui::px(100.)),
                    window,
                    cx,
                );
            });
        });
    };
    let labels = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .map_or_default(crate::explorer::ContextMenuForTest::labels)
        })
    };
    open(cx);
    let shown = labels(cx);
    // Move, copy, create shortcut, separator, cancel. Locale depends on other tests, so only the
    // structure is checked.
    assert_eq!(shown.len(), 5, "{shown:?}");
    assert!(
        shown[0].contains("target") && shown[1].contains("target"),
        "{shown:?}"
    );
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_menu_command(C::DropCancel, window, cx)));
    cx.run_until_parked();
    assert!(shell.ops().is_empty() && view.update(cx, |v, _| v.pending_drop.is_none()));

    open(cx);
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_menu_command(C::DropCopy, window, cx)));
    wait_shell("copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops()[0],
        FileOp::Copy {
            sources: sources.clone(),
            dest: dest.clone(),
        }
    );

    open(cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.run_menu_command(C::DropShortcut, window, cx));
    });
    wait_shell("create shortcut", || {
        !shell.shortcuts_made.lock().is_empty()
    });
    assert_eq!(
        shell.shortcuts_made.lock()[0],
        (sources.clone(), dest.clone())
    );

    // Dropping into the source folder shows no menu.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_drop_menu(
                sources.clone(),
                PathBuf::from(r"C:\d"),
                gpui::point(gpui::px(1.), gpui::px(1.)),
                window,
                cx,
            );
        });
    });
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
}

/// Dragging with the right button and dropping on a folder asks (move, copy, shortcut, cancel)
/// instead of moving; a right click without moving still opens the item's menu on release.
#[gpui::test]
fn right_button_drag_asks_what_to_do_on_drop(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\rd", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\rd\sub", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\rd");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\rd"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let on_a = point(bounds.left() + px(60.), bounds.top() + row * 1.5);
    let on_sub = point(bounds.left() + px(200.), bounds.top() + row * 0.5);

    // A plain right click: the menu opens on release, no drag.
    cx.simulate_mouse_down(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.context_menu.open.is_none()),
        "not before release"
    );
    cx.simulate_mouse_up(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.context_menu.open.is_some()));
    cx.update(|_, cx| assert!(!cx.has_active_drag()));
    view.update(cx, |v, cx| {
        v.context_menu.open = None;
        cx.notify();
    });
    cx.run_until_parked();

    // Right drag a.txt onto sub.
    cx.simulate_mouse_down(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(
        on_a + point(px(30.), px(4.)),
        Some(MouseButton::Right),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(cx.has_active_drag(), "the right button started Arke's drag");
        assert!(cx.has_global::<crate::explorer::RightDrag>());
    });
    cx.simulate_mouse_move(on_sub, Some(MouseButton::Right), Modifiers::none());
    cx.simulate_mouse_up(on_sub, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let (menu, pending) = view.update(cx, |v, _| {
        (
            v.context_menu
                .open
                .as_ref()
                .map_or_default(crate::explorer::ContextMenuForTest::labels),
            v.pending_drop.clone(),
        )
    });
    // Same volume, so Move comes first; then copy, shortcut, separator, cancel.
    assert_eq!(menu.len(), 5, "{menu:?}");
    assert!(menu[0].contains("sub"), "{menu:?}");
    assert_eq!(
        pending,
        Some((
            vec![PathBuf::from(r"C:\rd\a.txt")],
            PathBuf::from(r"C:\rd\sub")
        ))
    );
    assert!(shell.ops().is_empty(), "nothing happens before choosing");
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::explorer::RightDrag>());
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::DropCopy, window, cx);
        });
    });
    wait_shell("copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\rd\a.txt")],
            dest: PathBuf::from(r"C:\rd\sub"),
        }]
    );

    // Released on empty space in the same folder (nowhere to move to): the drag just ends.
    cx.simulate_mouse_down(on_a, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(
        on_a + point(px(30.), px(4.)),
        Some(MouseButton::Right),
        Modifiers::none(),
    );
    cx.run_until_parked();
    let nowhere = point(bounds.left() + px(60.), bounds.top() + row * 4.5);
    cx.simulate_mouse_move(nowhere, Some(MouseButton::Right), Modifiers::none());
    cx.simulate_mouse_up(nowhere, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(!cx.has_active_drag());
        assert!(!cx.has_global::<crate::explorer::RightDrag>());
    });
    assert_eq!(shell.ops().len(), 1);
}
