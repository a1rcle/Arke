//! GPUI tests: renaming: the inline box, its checks and click to rename.

use super::*;

#[gpui::test]
fn inline_rename_validates_names(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    fs.insert_dir(dir_path, vec![file("report.docx", 1), file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("end f2");
    let renaming = |v: &Explorer| v.renaming.as_ref().map(|r| r.name.to_string());
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("report.docx")
    );

    // A bad character is flagged under the box as soon as it's typed, not in a toast.
    let problem = |v: &Explorer| v.renaming.as_ref().and_then(|r| r.problem);
    cx.simulate_input("a|b");
    view.update(cx, |v, _| {
        assert_eq!(problem(v), Some(NameError::BadChars));
        assert!(v.error.is_none(), "no toast");
    });
    // Enter is blocked: still editing, message still there, nothing sent.
    cx.simulate_keystrokes("enter");
    view.update(cx, |v, _| {
        assert!(v.renaming.is_some());
        assert_eq!(problem(v), Some(NameError::BadChars));
        assert!(v.error.is_none(), "no toast");
    });
    assert!(shell.ops().is_empty());
    // Fixing it clears the message.
    cx.simulate_keystrokes("backspace backspace");
    view.update(cx, |v, _| assert_eq!(problem(v), None));
    // A trailing period is normal halfway through typing, so it only counts on Enter.
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("draft.");
    view.update(cx, |v, _| assert_eq!(problem(v), None));
    cx.simulate_keystrokes("enter");
    view.update(cx, |v, _| {
        assert!(v.renaming.is_some());
        assert_eq!(problem(v), Some(NameError::Trailing));
    });
    assert!(shell.ops().is_empty());

    // Only the stem is selected by default, so typing replaces the stem and keeps the extension.
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    cx.simulate_keystrokes("f2");
    cx.simulate_input("summary");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "rename done", |v| {
        names(v).contains(&"summary.docx".to_string())
            && selected_name(v).as_deref() == Some("summary.docx")
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\r\report.docx"),
            new_name: "summary.docx".into(),
        }]
    );
}

/// Tab in the rename box commits and renames the next item, Shift+Tab the previous one, in the
/// order shown (#310).
#[gpui::test]
fn tab_in_the_rename_box_moves_to_the_next_item(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\r");
    fs.insert_dir(
        dir_path,
        vec![file("a.txt", 1), file("b.txt", 1), file("c.txt", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    wait_watcher(&fs, dir_path);
    let renaming = |v: &Explorer| v.renaming.as_ref().map(|r| r.name.to_string());

    // Tab commits "a2" and goes on to b.txt, which is the one selected.
    cx.simulate_keystrokes("home f2");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("a.txt")
    );
    cx.simulate_input("a2");
    cx.simulate_keystrokes("tab");
    view.update(cx, |v, _| {
        assert_eq!(renaming(v).as_deref(), Some("b.txt"));
        assert_eq!(selected_name(v).as_deref(), Some("b.txt"));
    });
    wait_until(cx, &view, "a renamed", |v| {
        names(v).contains(&"a2.txt".to_string())
    });
    // The renamed row doesn't take the selection back when the rename is done.
    view.update(cx, |v, _| {
        assert_eq!(renaming(v).as_deref(), Some("b.txt"));
        assert_eq!(selected_name(v).as_deref(), Some("b.txt"));
    });

    // A name the box refuses keeps it on this item, with the reason under it.
    cx.simulate_input("x|y");
    cx.simulate_keystrokes("tab");
    view.update(cx, |v, _| {
        assert_eq!(renaming(v).as_deref(), Some("b.txt"));
        assert!(v.renaming.as_ref().is_some_and(|r| r.problem.is_some()));
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("b2.txt");
    cx.simulate_keystrokes("tab");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("c.txt")
    );
    wait_until(cx, &view, "b renamed", |v| {
        names(v).contains(&"b2.txt".to_string())
    });

    // At the last item Tab only commits.
    cx.simulate_input("c2");
    cx.simulate_keystrokes("tab");
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    wait_until(cx, &view, "c renamed", |v| {
        names(v).contains(&"c2.txt".to_string())
    });
    assert_eq!(
        shell.ops(),
        [
            FileOp::Rename {
                path: PathBuf::from(r"C:\r\a.txt"),
                new_name: "a2.txt".into(),
            },
            FileOp::Rename {
                path: PathBuf::from(r"C:\r\b.txt"),
                new_name: "b2.txt".into(),
            },
            FileOp::Rename {
                path: PathBuf::from(r"C:\r\c.txt"),
                new_name: "c2.txt".into(),
            },
        ]
    );

    // Shift+Tab goes back through the list as shown now (a2, b2, c2), and at the first
    // item it only commits. Nothing is typed, so no more renames.
    cx.simulate_keystrokes("end f2");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("c2.txt")
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        view.update(cx, |v, _| renaming(v)).as_deref(),
        Some("b2.txt")
    );
    cx.simulate_keystrokes("shift-tab shift-tab");
    assert!(view.update(cx, |v, _| v.renaming.is_none()));
    assert_eq!(shell.ops().len(), 3);
}

/// What the rename box says while typing versus on Enter.
#[test]
fn rename_problems_while_typing_and_on_enter() {
    use crate::explorer::{commit_problem, typing_problem};
    // Typing: only what more typing can't fix.
    assert_eq!(typing_problem("a:b"), Some(NameError::BadChars));
    assert_eq!(typing_problem("what?"), Some(NameError::BadChars));
    assert_eq!(typing_problem(&"x".repeat(256)), Some(NameError::TooLong));
    assert_eq!(typing_problem("report."), None, "the extension comes next");
    assert_eq!(typing_problem("my "), None, "the next word comes next");
    assert_eq!(typing_problem("con"), None, "could become \"console\"");
    assert_eq!(typing_problem(""), None);
    // Enter: everything, except what commit drops (outer spaces) or treats as cancel (empty).
    assert_eq!(commit_problem("report."), Some(NameError::Trailing));
    assert_eq!(commit_problem("con"), Some(NameError::Reserved));
    assert_eq!(commit_problem("a:b"), Some(NameError::BadChars));
    assert_eq!(commit_problem("  notes.txt  "), None);
    assert_eq!(commit_problem("   "), None);
    // Shown as the localized message.
    assert_eq!(
        NameError::BadChars.to_string(),
        arke_core::path::validate_file_name("a?")
            .unwrap_err()
            .to_string()
    );
}

#[gpui::test]
fn new_folder_gets_unique_name_and_starts_rename(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\n");
    let new_folder = t!("ops.new_folder_name").into_owned();
    let second = format!("{new_folder} (2)");
    fs.insert_dir(dir_path, vec![dir(&new_folder), file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\n");
    wait_until(cx, &view, "load", loaded(r"C:\n"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-shift-n");
    wait_until(cx, &view, "new folder appears in rename mode", |v| {
        v.renaming
            .as_ref()
            .is_some_and(|r| &*r.name == second.as_str())
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFolder {
            parent: PathBuf::from(r"C:\n"),
            name: second.clone(),
        }]
    );
}

/// Multi-item rename: items renamed in display order to "name (1)", "name (2)", ... keeping
/// extensions, sent as one operation.
#[gpui::test]
fn renaming_several_items_numbers_them(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:b");
    fs.insert_dir(
        dir_path,
        vec![
            dir("album"),
            file("a.jpg", 1),
            file("b.png", 1),
            file("z.txt", 1),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:b");
    wait_until(cx, &view, "load", loaded(r"C:b"));
    wait_watcher(&fs, dir_path);
    // Album, a.jpg, b.png: select the first three with the cursor on b.png.
    cx.simulate_keystrokes("down shift-down shift-down f2 ctrl-a");
    cx.simulate_input("trip.jpg");
    cx.simulate_keystrokes("enter");
    wait_shell("batch rename", || !shell.ops().is_empty());
    let b = PathBuf::from(r"C:b");
    assert_eq!(
        shell.ops(),
        [FileOp::RenameMany {
            items: vec![
                (b.join("album"), "trip (1)".into()),
                (b.join("a.jpg"), "trip (2).jpg".into()),
                (b.join("b.png"), "trip (3).png".into()),
            ],
        }]
    );
}

/// #89: a slow second click on the name of the only selected item renames it once the
/// double-click time has passed, like Explorer. Not a double-click, a click beside the name, a
/// key in between, or the click that selects.
#[gpui::test]
fn slow_second_click_on_the_name_renames(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, px};
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = click_rename_setup(cx, Arc::clone(&shell));
    let renaming = |cx: &mut VisualTestContext| renaming(&view, cx);
    let wait = past_double_click_time;
    let a = name_at(cx, "name:a.txt");

    cx.simulate_click(a, Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx), None, "the click that selects doesn't rename");
    cx.simulate_click(a, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(renaming(cx), None, "not right away");
    // The wait is the system's double-click time, not a guess of ours.
    let time = crate::platform::sys::double_click_time();
    cx.executor()
        .advance_clock(time.saturating_sub(Duration::from_millis(50)));
    cx.run_until_parked();
    assert_eq!(renaming(cx), None, "not before the double-click time");
    wait(cx);
    assert_eq!(renaming(cx).as_deref(), Some("a.txt"));
    cx.simulate_keystrokes("escape");
    assert_eq!(renaming(cx), None);

    // A double-click opens instead.
    cx.simulate_click(a, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        position: a,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: a,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    wait(cx);
    assert_eq!(renaming(cx), None, "double-click");
    let deadline = Instant::now() + Duration::from_secs(20);
    while shell.opened.lock().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the double-click didn't open the file"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        shell.opened.lock().as_slice(),
        [PathBuf::from(r"C:\r\a.txt")]
    );

    // A key between the click and the wait.
    cx.simulate_click(a, Modifiers::none());
    cx.simulate_keystrokes("a");
    wait(cx);
    assert_eq!(renaming(cx), None, "a key in between");

    // Beside the name, in the same (selected) row.
    cx.simulate_click(gpui::point(a.x + px(420.), a.y), Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx), None, "beside the name");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt"],
        "still selected"
    );

    // Another item: the first click on it only selects it.
    let report = name_at(cx, "name:report.docx");
    cx.simulate_click(report, Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx), None, "selecting another item");
    cx.simulate_click(report, Modifiers::none());
    wait(cx);
    assert_eq!(renaming(cx).as_deref(), Some("report.docx"));
}

/// #89: a click on the selected item's name with Ctrl, Shift or Alt, a drag that starts there, or
/// a click on another item before the wait ends doesn't rename.
#[gpui::test]
fn click_to_rename_skips_modifiers_drags_and_other_items(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let (view, cx) = click_rename_setup(cx, Arc::default());
    let renaming = |cx: &mut VisualTestContext| renaming(&view, cx);
    let selected = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_names(v));
    let a = name_at(cx, "name:a.txt");
    let report = name_at(cx, "name:report.docx");
    // Through the other item: a click on `a` while it's selected would be the slow second click.
    let select_a = |cx: &mut VisualTestContext| {
        cx.simulate_click(report, Modifiers::none());
        cx.simulate_click(a, Modifiers::none());
        past_double_click_time(cx);
        assert_eq!(selected(cx), ["a.txt"]);
        assert_eq!(renaming(cx), None);
    };

    for (modifiers, what) in [
        (Modifiers::control(), "ctrl"),
        (Modifiers::shift(), "shift"),
        (Modifiers::alt(), "alt"),
    ] {
        select_a(cx);
        cx.simulate_click(a, modifiers);
        past_double_click_time(cx);
        assert_eq!(renaming(cx), None, "{what}");
    }

    // Dragged a little along its own name and dropped there.
    select_a(cx);
    cx.simulate_mouse_down(a, MouseButton::Left, Modifiers::none());
    let along = point(a.x + px(12.), a.y);
    cx.simulate_mouse_move(along, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(along, MouseButton::Left, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(renaming(cx), None, "drag");
    assert_eq!(selected(cx), ["a.txt"]);
    assert_eq!(
        view.update(cx, |v, _| view_names(v)).len(),
        2,
        "the drag moved nothing"
    );

    // The slow second click, then another item before the wait ends.
    select_a(cx);
    cx.simulate_click(a, Modifiers::none());
    cx.simulate_click(report, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(renaming(cx), None, "another item clicked meanwhile");
    assert_eq!(selected(cx), ["report.docx"]);
}

/// #89: works on the name in the Icons and column views too; on a tile, only the name (not the
/// icon above it) does.
#[gpui::test]
fn click_to_rename_in_icons_and_column_views(cx: &mut TestAppContext) {
    use gpui::{Modifiers, point, px};
    let (view, cx) = click_rename_setup(cx, Arc::default());
    for what in ["icons", "columns"] {
        if what == "icons" {
            cx.dispatch_action(crate::explorer::ViewIcons);
        } else {
            cx.dispatch_action(crate::explorer::ViewColumns);
        }
        cx.run_until_parked();
        let a = name_at(cx, "name:a.txt");
        // `a` may still be selected from the last view: select the other item first.
        let other = name_at(cx, "name:report.docx");
        cx.simulate_click(other, Modifiers::none());
        cx.simulate_click(a, Modifiers::none());
        past_double_click_time(cx);
        assert_eq!(renaming(&view, cx), None, "{what}: the click that selects");
        if what == "icons" {
            let icon = point(a.x, a.y - px(24.));
            cx.simulate_click(icon, Modifiers::none());
            past_double_click_time(cx);
            assert_eq!(renaming(&view, cx), None, "the tile's icon");
            assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
        }
        cx.simulate_click(a, Modifiers::none());
        past_double_click_time(cx);
        assert_eq!(renaming(&view, cx).as_deref(), Some("a.txt"), "{what}");
        cx.simulate_keystrokes("escape");
        assert_eq!(renaming(&view, cx), None);
    }
}

/// #89: search results can't be renamed, so clicking a result's name again doesn't either.
#[gpui::test]
fn click_to_rename_not_in_search_results(cx: &mut TestAppContext) {
    use gpui::Modifiers;
    let (view, cx) = click_rename_setup(cx, Arc::default());
    let report = name_at(cx, "name:report.docx");
    cx.simulate_click(report, Modifiers::none());
    past_double_click_time(cx);
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["report.docx"]);

    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 1);
    let hit = name_at(cx, "name:report.docx");
    for _ in 0..2 {
        cx.simulate_click(hit, Modifiers::none());
        past_double_click_time(cx);
    }
    assert_eq!(renaming(&view, cx), None);
    assert!(view.update(cx, |v, _| v.search.mode));
}

/// A name longer than any folder can hold (256 characters pasted into the box, #645) is cut to
/// the 255 that fit as it goes in, as in File Explorer's rename box, so the rename goes ahead.
/// In a folder whose path is past `MAX_PATH`, the rename and an open are handed the whole path,
/// nothing of it cut: the file opens with its extension.
#[gpui::test]
fn a_name_past_the_limit_is_cut_to_fit_and_long_paths_stay_whole(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let deep = format!(r"C:\deep\{}\{}", "x".repeat(200), "y".repeat(100));
    assert!(arke_core::path::over_max_path(Path::new(&deep)));
    fs.insert_dir(
        Path::new(&deep),
        vec![dir("New folder"), file("abcdefg.docx", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), &deep);
    wait_until(cx, &view, "load", loaded(&deep));

    cx.simulate_keystrokes("home f2");
    cx.simulate_input(&"a".repeat(arke_core::path::NAME_MAX + 1));
    let longest = "a".repeat(arke_core::path::NAME_MAX);
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref().expect("renaming");
        assert_eq!(renaming.input.read(cx).text(), longest);
        assert_eq!(renaming.problem, None, "nothing left to fix");
    });
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "committed", |v| v.renaming.is_none());
    wait_shell_in(cx, "the rename ran", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(&deep).join("New folder"),
            new_name: longest,
        }]
    );

    let doc = PathBuf::from(&deep).join("abcdefg.docx");
    cx.simulate_keystrokes("end enter");
    wait_shell_in(cx, "opened by its whole path", || {
        shell.opened.lock().contains(&doc)
    });
}
