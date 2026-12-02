//! GPUI tests: the path bar: typed paths, suggestions, its menu and commands.

use super::*;

#[gpui::test]
fn path_bar_expands_environment_variables(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    fs.insert_many(r"C:\home\Desktop", 4);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\");
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(r"%HOME%\Desktop");
    cx.simulate_keystrokes("enter");
    wait_until(
        cx,
        &view,
        "path with environment variable",
        loaded(r"C:\home\Desktop"),
    );
}

/// Path bar autocomplete lists matching folders (not files); Down selects, Tab completes, Enter
/// goes.
#[gpui::test]
fn path_bar_suggests_folders(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![
            dir("Docs"),
            dir("Downloads"),
            dir("music"),
            file("do.txt", 1),
        ],
    );
    fs.insert_many(r"C:\p\Docs", 1);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("ctrl-l");
    assert!(view.update(cx, |v, _| v.editing_path_for_test()));
    cx.simulate_input(r"C:\p\do");
    wait_until(cx, &view, "suggestions", |v| {
        v.suggestion_names() == ["Docs", "Downloads"]
    });
    cx.simulate_keystrokes("down tab");
    assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), r"C:\p\Docs\");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "go", loaded(r"C:\p\Docs"));
    assert!(view.update(cx, |v, _| !v.editing_path_for_test()));
}

/// Ctrl+Shift+C copies selected paths quoted, one per line, or the current folder if nothing is
/// selected (network locations start with \). The path bar menu has copy address (unquoted), copy
/// as path, edit address and clear history.
#[gpui::test]
fn copy_as_path_and_the_path_bar_menu(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"\\nas\share", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"\\nas\share");
    wait_until(cx, &view, "load", loaded(r"\\nas\share"));
    let copied = |shell: &FakeShell| shell.clipboard_text.lock().clone();

    // Nothing selected: the current folder.
    cx.simulate_keystrokes("ctrl-shift-c");
    wait_shell("copy", || copied(&shell).is_some());
    assert_eq!(copied(&shell).as_deref(), Some(r#""\\nas\share""#));

    // Two selected: one per line.
    *shell.clipboard_text.lock() = None;
    cx.simulate_keystrokes("down shift-down ctrl-shift-c");
    wait_shell("copy selection", || copied(&shell).is_some());
    assert_eq!(
        copied(&shell).as_deref(),
        Some(concat!(
            r#""\\nas\share\a.txt""#,
            "\r\n",
            r#""\\nas\share\b.txt""#
        ))
    );

    // Path bar context menu.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_path_menu(gpui::point(gpui::px(300.), gpui::px(20.)), window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        menu_labels(&view, cx).unwrap(),
        [
            t!("menu.copy_address"),
            t!("menu.copy_as_path"),
            t!("menu.edit_address"),
            "—".into(),
            t!("menu.clear_history"),
        ]
    );
    *shell.clipboard_text.lock() = None;
    run_command(&view, cx, MenuCommand::CopyAddress);
    wait_shell("copy address", || copied(&shell).is_some());
    assert_eq!(
        copied(&shell).as_deref(),
        Some(r"\\nas\share"),
        "address should not be quoted"
    );

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.recent = vec![PathBuf::from(r"C:\x")], cx);
        });
    });
    let open_menu = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_path_menu(gpui::point(gpui::px(300.), gpui::px(20.)), window, cx);
            });
        });
    };
    open_menu(cx);
    run_command(&view, cx, MenuCommand::ClearHistory);
    cx.update(|_, cx| {
        assert!(
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .recent
                .is_empty()
        );
    });
    open_menu(cx);
    run_command(&view, cx, MenuCommand::EditAddress);
    assert!(view.update(cx, |v, _| v.editing_path_for_test()));
}

/// Commands like cmd, powershell or `code .` typed in the path bar run in the current folder (like
/// Explorer). A name matching a subfolder navigates into it instead.
#[gpui::test]
fn typing_a_command_in_the_path_bar_runs_it_here(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("docs"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\p\docs", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    let ran = |shell: &FakeShell| shell.ran.lock().clone();

    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("cmd");
    cx.simulate_keystrokes("enter");
    wait_shell("run cmd", || !ran(&shell).is_empty());
    assert_eq!(ran(&shell), [("cmd".to_string(), PathBuf::from(r"C:\p"))]);
    assert!(!view.update(cx, |v, _| v.editing_path_for_test()));

    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("code .");
    cx.simulate_keystrokes("enter");
    wait_shell("run code", || ran(&shell).len() == 2);
    assert_eq!(ran(&shell)[1].0, "code .");

    // A folder name navigates in instead of running.
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("docs");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "enter docs", loaded(r"C:\p\docs"));
    assert_eq!(ran(&shell).len(), 2);
}

/// #479: Home has the path bar too, reading "Home". Ctrl+L there edits it with an empty box and
/// Home stays; Esc gives the keyboard back to Home with nothing changed; a click on the bar's
/// blank end edits it as on a folder; a path typed there and Enter opens it in this tab, Home
/// giving way, and Back comes back to Home.
#[gpui::test]
fn home_has_the_path_bar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    fs.insert_many(r"C:\Work\Reports", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let refresh = |cx: &mut VisualTestContext| {
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    let page = |cx: &mut VisualTestContext| ws.update(cx, |ws, _| ws.shown_page_for_test());
    let stop =
        |cx: &mut VisualTestContext| cx.update(|window, cx| ws.read(cx).stop_for_test(window, cx));
    let editing = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.editing_path_for_test());
    let home = Some(t!("home.title").into_owned());

    ws.update_in(cx, |ws, window, cx| {
        ws.open_home_for_test(false, window, cx);
    });
    refresh(cx);
    assert_eq!(page(cx), home);
    assert!(
        cx.debug_bounds("home-path-row").is_some(),
        "Home has the row"
    );
    assert!(
        cx.debug_bounds("crumb-home").is_some(),
        "the bar reads Home"
    );
    assert_eq!(stop(cx), "list0", "the page has the keyboard");

    // Ctrl+L: an empty box with the keyboard in it, Home still shown.
    cx.simulate_keystrokes("ctrl-l");
    refresh(cx);
    assert!(editing(cx));
    assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), "");
    assert_eq!(stop(cx), "path");
    assert_eq!(page(cx), home, "Home stays");

    // Esc: back to Home with the keyboard, nothing opened.
    cx.simulate_input(r"C:\Wo");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(!editing(cx));
    assert_eq!(page(cx), home);
    assert_eq!(stop(cx), "list0", "the keyboard is back on Home");
    assert_eq!(
        view.update(cx, |v, _| v.current_path().map(Path::to_path_buf)),
        Some(PathBuf::from(r"C:\t")),
        "the folder under Home is as it was"
    );

    // A click on the blank end edits it, as on a folder page.
    let blank = cx
        .debug_bounds("path-blank")
        .expect("the blank end is drawn");
    cx.simulate_click(blank.center(), gpui::Modifiers::none());
    refresh(cx);
    assert!(editing(cx), "a click edits the path");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(!editing(cx));
    assert_eq!(page(cx), home);

    // A path typed and Enter: the folder opens in this tab and Home gives way.
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input(r"C:\Work\Reports");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "the typed folder", loaded(r"C:\Work\Reports"));
    refresh(cx);
    assert_eq!(page(cx), None, "Home gave way");
    assert_eq!(
        ws.update(cx, |ws, _| ws.tab_views().count()),
        1,
        "the same tab"
    );
    assert!(!editing(cx));
    assert!(cx.debug_bounds("home-path-row").is_none());

    // Back: Home again, as from a folder picked on it.
    cx.simulate_keystrokes("alt-left");
    refresh(cx);
    assert_eq!(page(cx), home, "back from the typed folder shows Home");
}

/// A full path to a file typed or pasted in the path bar (with the quotes "Copy as path" adds)
/// opens the file with its default app and shows its folder with it selected, like Explorer.
#[gpui::test]
fn path_bar_file_path_opens_file_and_selects_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let name = "Quarterly Review — 11月專案.docx";
    fs.insert_dir(
        r"C:\team\報告\Monthly\202611",
        vec![file("other.txt", 1), file(name, 10)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\home");
    wait_until(cx, &view, "start folder", loaded(r"C:\home"));
    let target = PathBuf::from(r"C:\team\報告\Monthly\202611").join(name);
    cx.dispatch_action(FocusPathBar);
    cx.run_until_parked();
    cx.simulate_input(&format!("\"{}\"", target.display()));
    cx.simulate_keystrokes("enter");
    wait_until(
        cx,
        &view,
        "the file's folder",
        loaded(r"C:\team\報告\Monthly\202611"),
    );
    wait_until(cx, &view, "the file selected", |v| {
        selected_name(v).as_deref() == Some(name)
    });
    wait_shell("file opened", || !shell.opened.lock().is_empty());
    assert_eq!(*shell.opened.lock(), [target]);
    view.update(cx, |v, _| {
        assert!(v.error.is_none() && v.failed.is_none(), "not an error");
        assert!(
            shell.ran.lock().is_empty(),
            "a quoted path is not a command"
        );
        assert_eq!(
            v.history
                .back_target()
                .and_then(arke_core::Location::as_folder),
            Some(Path::new(r"C:\home"))
        );
    });
}
