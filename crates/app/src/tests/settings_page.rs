//! GPUI tests: settings, the report card and the first-run card.

use super::*;

/// Accent hex field: shows the current color, applies only complete codes, and follows changes
/// made elsewhere. The actual color is process-wide and other tests run concurrently, so only the
/// setting is checked here; conversion is tested in theme.
#[gpui::test]
fn accent_hex_field_applies_complete_codes(cx: &mut TestAppContext) {
    use crate::settings::{Accent, SettingsStore};
    use gpui::Focusable;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    let set = |cx: &mut VisualTestContext, accent: Accent| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.accent = accent, cx));
        });
        cx.run_until_parked();
    };
    let chosen = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.accent)
    };

    set(cx, Accent::Color(0x8e_4ec6));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    let input = read_settings(&ws, cx, |p, _| p.accent_input_for_test())
        .expect("settings page should have a hex field");
    assert_eq!(input.update(cx, |i, _| i.text().to_string()), "#8E4EC6");
    cx.update(|window, cx| {
        let handle = input.focus_handle(cx);
        window.focus(&handle, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("#0078d");
    cx.run_until_parked();
    assert_eq!(
        chosen(cx),
        Accent::Color(0x8e_4ec6),
        "incomplete hex code should not apply"
    );
    cx.simulate_input("4");
    cx.run_until_parked();
    assert_eq!(chosen(cx), Accent::Color(0x0078d4));

    // Changed elsewhere (swatch) while not typing: the hex field follows.
    cx.simulate_keystrokes("enter");
    set(cx, Accent::Color(0x2e_8b3a));
    assert_eq!(input.update(cx, |i, _| i.text().to_string()), "#2E8B3A");
    set(cx, Accent::Arke);
    assert_eq!(input.update(cx, |i, _| i.text().to_string()), "#C2410C");
}

/// "Show in folder" of other programs only reaches Arke through the folder handler setting, so its
/// description says so in every language (#215).
#[test]
fn takeover_setting_mentions_show_in_folder() {
    for (locale, phrase) in [
        ("en", "Show in folder"),
        (
            "zh-TW",
            "\u{5728}\u{8CC7}\u{6599}\u{593E}\u{4E2D}\u{986F}\u{793A}",
        ),
        (
            "zh-CN",
            "\u{5728}\u{6587}\u{4EF6}\u{5939}\u{4E2D}\u{663E}\u{793A}",
        ),
    ] {
        let text = rust_i18n::t!("settings.takeover_desc", locale = locale).into_owned();
        assert!(text.contains(phrase), "{locale}: {text}");
    }
}

/// Settings backup: export to Downloads (a temp folder here); importing after changes restores
/// the exported state and can be undone. JSON that isn't Arke settings isn't applied.
#[gpui::test]
fn settings_export_import_and_undo(cx: &mut TestAppContext) {
    use crate::settings::{Density, SettingsStore};
    let tmp_dir = tempfile::tempdir().unwrap();
    let sandbox = tmp_dir.path().to_path_buf();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\b", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Downloads".into(),
        path: sandbox.clone(),
        kind: PlaceKind::Folder(KnownFolder::Downloads),
    });
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\b");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\b")(v) && v.places.len() > 1
    });
    let density = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.density)
    };
    let set_density = |cx: &mut VisualTestContext, d: Density| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.density = d, cx));
        });
    };
    let note = |ws: &Entity<Workspace>, cx: &mut VisualTestContext| {
        read_settings(ws, cx, |p, _| p.backup_note_for_test()).flatten()
    };
    let wait_note = |ws: &Entity<Workspace>,
                     cx: &mut VisualTestContext,
                     what: &str,
                     pred: &dyn Fn(&str) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            if note(ws, cx).as_deref().is_some_and(pred) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for: {what} {:?}",
                note(ws, cx)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let exported_prefix = before_mark(&t!("backup.exported", path = MARK));
    let imported_prefix = before_mark(&t!("backup.imported", name = MARK));
    set_density(cx, Density::Compact);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, Workspace::export_settings_for_test);
    wait_note(&ws, cx, "export", &|n| {
        n.starts_with(exported_prefix.as_str())
    });
    let exported: Vec<PathBuf> = std::fs::read_dir(&sandbox)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(exported.len(), 1, "{exported:?}");
    let file_name = exported[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        file_name.starts_with(&*t!("backup.file_stem"))
            && Path::new(&file_name)
                .extension()
                .is_some_and(|e| e == "json"),
        "{file_name}"
    );

    // Change, then import: back to the exported state.
    set_density(cx, Density::Comfortable);
    update_settings(&ws, cx, |p, _, cx| {
        p.import_settings_for_test(exported[0].clone(), cx);
    });
    wait_note(&ws, cx, "import", &|n| {
        n.starts_with(imported_prefix.as_str())
    });
    assert_eq!(density(cx), Density::Compact);

    // Undo restores the pre-import state.
    update_settings(&ws, cx, |p, _, cx| p.undo_import_for_test(cx));
    cx.run_until_parked();
    assert_eq!(density(cx), Density::Comfortable);

    // Other JSON isn't applied.
    let other = sandbox.join("package.json");
    std::fs::write(&other, br#"{"name": "x"}"#).unwrap();
    update_settings(&ws, cx, |p, _, cx| p.import_settings_for_test(other, cx));
    wait_note(&ws, cx, "rejected", &|n| {
        n.contains(&*t!("backup.not_arke"))
    });
    assert_eq!(density(cx), Density::Comfortable);
}

/// Settings › Search: while "Search this PC" is off, the settings that depend on it are covered
/// and clicks don't reach them; once it is on they work.
#[gpui::test]
fn search_settings_need_search_this_pc(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    let skip_build = |cx: &mut VisualTestContext| settings(cx).search_skip_build_dirs;
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.search"), cx);
    });
    cx.run_until_parked();
    assert!(!settings(cx).global_search, "off by default");
    let click_switch = |cx: &mut VisualTestContext| {
        let bounds = cx
            .debug_bounds("search-skip-build")
            .expect("the skip build folders switch should be drawn");
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    };
    click_switch(cx);
    assert!(!skip_build(cx), "covered while whole-PC search is off");

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.global_search = true, cx));
    });
    cx.run_until_parked();
    click_switch(cx);
    assert!(skip_build(cx), "works once whole-PC search is on");
}

/// Settings › Search with whole-PC search off: the dimmed sections ignore clicks, but the wheel
/// over them still scrolls the page.
#[gpui::test]
fn the_wheel_over_dimmed_settings_scrolls_the_page(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.simulate_resize(gpui::size(px(1200.), px(500.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.search"), cx);
    });
    cx.run_until_parked();
    assert!(!settings(cx).global_search, "off by default");
    let page = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.scroll_for_test())
            .expect("settings should be open")
            .0
    };
    assert_eq!(page(cx), px(0.));
    let over = cx
        .debug_bounds("search-skip-build")
        .expect("the skip build folders switch should be drawn")
        .center();
    cx.simulate_event(ScrollEvent {
        position: over,
        delta: ScrollDelta::Pixels(point(px(0.), px(-200.))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    assert!(
        page(cx) < px(0.),
        "the page should scroll, got {:?}",
        page(cx)
    );
}

/// Settings › Search: a service installed by another version of Arke offers Update next to
/// Remove, and says why; an up-to-date one shows only Remove.
#[gpui::test]
fn an_outdated_search_service_offers_an_update(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\o");
    cx.update(|_, cx| {
        crate::global_search::GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            crate::global_search::Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        );
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.global_search = true, cx));
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.search"), cx);
    });
    let set = |cx: &mut VisualTestContext, outdated: Option<&str>| {
        cx.update(|_, cx| {
            let global = crate::global_search::GlobalSearch::global(cx).expect("global search");
            global.update(cx, |g, cx| {
                g.service_installed = Some(true);
                g.service_outdated = outdated.map(str::to_owned);
                cx.notify();
            });
            cx.refresh_windows();
        });
        cx.run_until_parked();
    };
    set(cx, None);
    assert!(cx.debug_bounds("search-service").is_some(), "Remove");
    assert!(cx.debug_bounds("search-service-update").is_none());
    set(cx, Some("0.5.2"));
    assert!(cx.debug_bounds("search-service-update").is_some(), "Update");
    assert!(cx.debug_bounds("search-service").is_some(), "Remove stays");
}

/// Settings › About › Show settings file shows the file in Arke, selected, and leaves
/// File Explorer alone (someone who opens folders in Arke expects Arke there too).
#[gpui::test]
fn the_settings_file_is_shown_in_arke(cx: &mut TestAppContext) {
    let path = crate::settings::default_path().expect("APPDATA is set");
    let dir = path.parent().expect("settings folder").to_path_buf();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    fs.insert_dir(
        dir.to_str().expect("UTF-8 path"),
        vec![file("folder_views.json", 1), file("settings.json", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.about"), cx);
    });
    cx.run_until_parked();
    let button = cx
        .debug_bounds("reveal-settings")
        .expect("the settings file card should be drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let folder = dir.to_str().expect("UTF-8 path").to_owned();
    wait_until(cx, &view, "the settings folder", loaded(&folder));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["settings.json"]);
    assert!(
        cx.debug_bounds("reveal-settings").is_none(),
        "Settings closes"
    );
    assert!(
        shell.revealed.lock().is_empty(),
        "File Explorer isn't opened"
    );
}

/// Settings › About › Report a problem: Copy next to the e-mail address puts the address on the
/// clipboard, off the UI thread.
#[gpui::test]
fn the_report_card_copies_the_support_address(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    // Tall enough that the whole card is in view.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2400.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.about"), cx);
    });
    update_settings(&ws, cx, |p, _, cx| p.expand_card_for_test("report", cx));
    cx.run_until_parked();
    let copy = cx
        .debug_bounds("report-email-copy")
        .expect("the address has a Copy button");
    cx.simulate_click(copy.center(), gpui::Modifiers::none());
    wait_shell_in(cx, "the copy", || shell.clipboard_text.lock().is_some());
    assert_eq!(
        shell.clipboard_text.lock().as_deref(),
        Some("service@koimsurai.com")
    );
}

/// Settings › About › Report a problem: the wheel over the report text scrolls the text, not the
/// page, until the text reaches its end; then the page takes over.
#[gpui::test]
fn the_wheel_over_the_report_scrolls_the_report_first(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    // Short enough that the page itself scrolls.
    cx.simulate_resize(gpui::size(px(1200.), px(600.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.about"), cx);
    });
    update_settings(&ws, cx, |p, _, cx| p.expand_card_for_test("report", cx));
    cx.run_until_parked();
    let report: Vec<String> = (0..200).map(|i| format!("- line {i}")).collect();
    cx.update(|_, cx| Workspace::set_report_text_for_test(report.join("\n"), cx));
    cx.run_until_parked();
    let offsets = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.scroll_for_test()).expect("settings should be open")
    };
    let preview = |cx: &mut VisualTestContext| {
        cx.debug_bounds("report-preview")
            .expect("the report text should be drawn")
    };
    let wheel = |cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, dy: f32| {
        cx.simulate_event(ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
    };
    assert_eq!(offsets(cx), (px(0.), px(0.)));

    // Above the report (still below the window's edge), the wheel scrolls the page, which brings
    // the report into view.
    let above = point(preview(cx).origin.x, px(300.));
    wheel(cx, above, -400.);
    let (page, text) = offsets(cx);
    assert!(page < px(0.), "the page scrolls: {page:?}");
    assert_eq!(text, px(0.));

    // Over the report, the report scrolls and the page stays.
    let over = preview(cx).center();
    wheel(cx, over, -60.);
    let (still, text) = offsets(cx);
    assert!(text < px(0.), "the report text scrolls: {text:?}");
    assert_eq!(still, page, "the page stays put");
    // Back up too.
    wheel(cx, over, 30.);
    assert_eq!(offsets(cx), (page, text + px(30.)));
    let text = text + px(30.);

    // At the end of the text, the page scrolls instead.
    for _ in 0..100 {
        let over = preview(cx).center();
        wheel(cx, over, -60.);
    }
    let (after, end) = offsets(cx);
    assert!(end < text, "{end:?}");
    assert!(after < page, "then the page scrolls: {after:?}");
}

/// Browse buttons: the file dialog runs off the UI thread with a filter for the card, and the
/// chosen file is applied; Cancel changes nothing.
#[gpui::test]
fn browse_buttons_apply_the_chosen_file(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    let browse = |cx: &mut VisualTestContext, image: bool, pick: Option<&str>| {
        shell.picks.lock().push(pick.map(PathBuf::from));
        ws.update_in(cx, |ws, window, cx| ws.browse_for_test(image, window, cx));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !shell.picks.lock().is_empty() {
            assert!(Instant::now() < deadline, "file dialog never ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Let the result come back to the UI thread.
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    browse(cx, true, None);
    assert_eq!(
        settings(cx).background_image,
        None,
        "cancel changes nothing"
    );
    browse(cx, true, Some(r"C:\pics\sky.png"));
    assert_eq!(
        settings(cx).background_image,
        Some(PathBuf::from(r"C:\pics\sky.png"))
    );
    let request = shell.pick_requests.lock().last().cloned().unwrap();
    assert!(request.patterns.contains("*.png"), "{request:?}");

    browse(cx, false, Some(r"C:\tools\editor.exe"));
    assert_eq!(
        settings(cx).open_with_extra,
        vec![PathBuf::from(r"C:\tools\editor.exe")]
    );
    let request = shell.pick_requests.lock().last().cloned().unwrap();
    assert_eq!(request.patterns, "*.exe");
}

/// Settings › About › Remove Arke: the confirmation opens over the page, "Keep my settings"
/// toggles, and Esc closes it without removing anything.
#[cfg(windows)]
#[gpui::test]
fn uninstall_asks_before_removing(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.about"), cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("uninstall-open").is_some(),
        "the About page shows the remove button"
    );
    assert!(
        cx.debug_bounds("about-source").is_some() && cx.debug_bounds("about-licenses").is_some(),
        "the license line links to the source code and the license texts"
    );
    update_settings(&ws, cx, |p, window, cx| {
        p.open_uninstall_for_test(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        read_settings(&ws, cx, |p, _| p.uninstall_ask_for_test()).flatten(),
        Some(false)
    );
    assert!(cx.debug_bounds("uninstall-confirm").is_some());
    let keep = cx
        .debug_bounds("uninstall-keep")
        .expect("the keep settings box is drawn");
    cx.simulate_click(keep.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        read_settings(&ws, cx, |p, _| p.uninstall_ask_for_test()).flatten(),
        Some(true)
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        read_settings(&ws, cx, |p, _| p.uninstall_ask_for_test()).flatten(),
        None
    );
    assert!(
        cx.debug_bounds("uninstall-open").is_some(),
        "Esc closes the dialog, not the settings page"
    );
}

/// The first-run card stays in the bottom right while it slides in: the slide sets `left` and
/// `top`, which on the placed box itself pinned it to the top left, as tall as the window (tests run
/// with motion off, which hid it).
#[gpui::test]
fn first_run_card_stays_in_the_corner_with_motion_on(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    crate::motion::force_for_test(true);
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.set_first_run_for_test(true);
            cx.notify();
        });
    });
    for wait in [0, 50, 400] {
        cx.executor().advance_clock(Duration::from_millis(wait));
        cx.run_until_parked();
        let b = cx.debug_bounds("welcome").expect("the card is drawn");
        assert!(
            b.origin.x > gpui::px(1000.)
                && b.origin.y > gpui::px(100.)
                && b.size.height < gpui::px(900.),
            "after {wait} ms: {b:?}"
        );
    }
    crate::motion::force_for_test(false);
}

/// "Skip setup" closes the guide for good without adding anything.
#[gpui::test]
fn first_run_card_can_be_dismissed(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.set_first_run_for_test(true);
            cx.notify();
        });
    });
    cx.run_until_parked();
    let bounds = cx.debug_bounds("welcome-skip").expect("the card is shown");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let s = settings(cx);
    assert!(!s.start_menu && !s.autostart && s.start_menu_offered);
    assert!(s.onboarding_done, "not shown again on this first run");
    assert!(cx.debug_bounds("welcome").is_none());
}

/// Settings › Files › Copy and move: the dropdown for a drag with no key held opens on the current
/// choice, and picking the other one changes the setting (the store writes it to disk).
#[gpui::test]
fn the_drag_default_dropdown_shows_and_changes_the_setting(cx: &mut TestAppContext) {
    use crate::explorer::drop_policy::DragDefault;
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\o");
    // Tall enough that the whole Files page is in view.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(4000.)));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.drag_default = DragDefault::Copy, cx);
        });
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.files"), cx);
    });
    cx.run_until_parked();
    let cursor = |cx: &mut VisualTestContext| {
        read_settings(&ws, cx, |p, _| p.dropdown_cursor_for_test())
            .flatten()
            .expect("the list is open")
    };

    let button = cx
        .debug_bounds("drag-default")
        .expect("the drag dropdown is drawn on the Files page");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cursor(cx), (1, false), "the list opens on \"Always copy\"");

    cx.simulate_keystrokes("up");
    assert_eq!(cursor(cx), (0, true));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(settings(cx).drag_default, DragDefault::Explorer);
    assert_eq!(
        read_settings(&ws, cx, |p, _| p.dropdown_cursor_for_test()).flatten(),
        None,
        "Enter closes the list"
    );
}
