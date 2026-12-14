//! GPUI tests for the welcome page (`workspace/welcome.rs`, `onboarding.rs`): the first run's
//! first tab with the recommended values picked, Get started writing them at once and turning
//! the tab into Home, leaving it changing nothing, each preset setting exactly its settings, the
//! look applying as it is picked, folder handling and Quick access pins held until Get started,
//! the keyboard, opening it again from the command palette and Settings, and the What's new
//! entry after an update.

use std::time::{Duration, Instant};

use gpui::Modifiers;

use super::*;
use crate::build_info::Channel;
use crate::onboarding::Source;
use crate::settings::{Density, Settings, SettingsStore, TabLayout, ThemeMode};

fn start(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    start_with(cx, Arc::new(FakeShell::default()))
}

fn start_with(
    cx: &mut TestAppContext,
    shell: Arc<FakeShell>,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\o");
    // Room for the whole page with its sections unfolded, so nothing in it scrolls.
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(3000.)));
    cx.run_until_parked();
    (ws, cx)
}

/// The settings file was missing at startup: a first run.
fn first_run(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.set_first_run_for_test(true);
            cx.notify();
        });
    });
    cx.run_until_parked();
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings)) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Presses and releases `key`: GPUI presses a focused control on the release of Enter.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    super::dialog_keys::release(cx, key);
}

/// The settings without what the window itself records as it goes (its tabs, place and
/// recent folders), which nothing on the page sets.
fn chosen(cx: &mut VisualTestContext) -> Settings {
    let mut s = settings(cx);
    s.session = crate::settings::Session::default();
    s.session_windows.clear();
    s.window = None;
    s.recent.clear();
    s
}

/// `before` as Get started leaves it when nothing else was picked: the page is done, and the
/// Start menu shortcut counts as offered.
fn done(mut before: Settings) -> Settings {
    before.onboarding_done = true;
    before.start_menu_offered = true;
    before
}

/// The welcome page is drawn.
fn shown(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("welcome-page").is_some()
}

/// A tab of the window is the welcome page.
fn welcome_tab(cx: &mut VisualTestContext) -> bool {
    let title = t!("onboarding.welcome");
    tab_names(cx).iter().any(|name| *name == title)
}

/// What a screen reader reads as focused: its role and name.
fn focused(cx: &mut VisualTestContext) -> Option<(String, String)> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    screen
        .focused()
        .map(|n| (n.role().to_owned(), n.label().to_owned()))
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "compared with what the screen reports, which may be nothing"
)]
fn button(label: &str) -> Option<(String, String)> {
    Some(("Button".to_owned(), label.to_owned()))
}

fn wait_for(cx: &mut VisualTestContext, what: &str, done: impl Fn(&mut VisualTestContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// On a first run (and only then) the window's first and only tab is the welcome page, the
/// keyboard on Get started; Enter writes the recommended values and turns that same tab into
/// Home, with a note on where the page is found again.
#[gpui::test]
fn a_first_run_starts_on_the_welcome_page_and_enter_gets_started(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    assert!(!shown(cx), "not a first run");
    let before = chosen(cx);
    first_run(cx);
    assert!(shown(cx));
    assert_eq!(
        tab_names(cx),
        vec![t!("onboarding.welcome").into_owned()],
        "one tab"
    );
    let get_started = t!("welcome.start");
    assert_eq!(
        focused(cx),
        button(&get_started),
        "the keyboard starts on Get started"
    );
    assert_eq!(chosen(cx), before, "nothing changes by opening it");

    press(cx, "enter");
    assert!(!shown(cx));
    assert_eq!(
        tab_names(cx),
        vec![t!("home.title").into_owned()],
        "the same tab is Home now"
    );
    // No preset is picked: Arke's settings stay as they are.
    assert_eq!(chosen(cx), done(before), "nothing but the page being done");
    assert!(
        cx.debug_bounds("welcome-tip").is_some(),
        "where to find it again"
    );
    click(cx, "welcome-tip-close");
    assert!(cx.debug_bounds("welcome-tip").is_none());
}

/// A first run opened on a folder (`arke <folder>`, another program's request) keeps that
/// folder: the welcome page opens in a tab of its own beside it, and Get started closes that tab
/// instead of turning the folder's into Home.
#[gpui::test]
fn a_first_run_on_a_folder_keeps_the_folder(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    // What `open_explorer_window` does for a window opened on a folder asked for.
    cx.update(|_, cx| ws.update(cx, |ws, _| ws.mark_opened_on_folder()));
    let folder_tab = tab_names(cx);
    assert_eq!(folder_tab.len(), 1);
    first_run(cx);
    assert!(shown(cx), "the welcome page still opens");
    assert_eq!(
        tab_names(cx),
        [
            folder_tab.clone(),
            vec![t!("onboarding.welcome").into_owned()]
        ]
        .concat(),
        "in a tab beside the folder"
    );
    press(cx, "enter");
    assert!(!shown(cx));
    assert_eq!(tab_names(cx), folder_tab, "the folder is still there");
}

/// The recommended values change nothing outside Arke: folders stay with File Explorer, no
/// Start menu shortcut and no start at sign-in unless ticked; Quick access pins are all ticked.
#[gpui::test]
fn the_recommended_values_leave_windows_alone(cx: &mut TestAppContext) {
    let a = PathBuf::from(r"C:\w\a");
    let b = PathBuf::from(r"C:\w\b");
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = Some(vec![a.clone(), b.clone()]);
    let (_ws, cx) = start_with(cx, shell);
    // Arranged favorites that already know these pins, so the background sync adds nothing.
    change(cx, |s| {
        s.favorites = Some(Vec::new());
        s.quick_access_seen = Some(vec![a.clone(), b.clone()]);
    });
    first_run(cx);
    click(cx, "welcome-customize");
    wait_for(cx, "the pins", |cx| {
        cx.debug_bounds("welcome-pin-1").is_some()
    });
    // Every choice is read with its section's name.
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let cells = screen.labels("Group");
    for title in [
        t!("welcome.sum_source"),
        t!("welcome.sum_look"),
        t!("welcome.sum_connect"),
        t!(crate::onboarding::SUM_PINS),
    ] {
        assert!(
            cells.iter().any(|c| c.starts_with(&format!("{title}: "))),
            "{title} in {cells:?}"
        );
    }
    let takeover = screen
        .with_role("RadioButton")
        .find(|n| n.label() == t!(crate::onboarding::KEEP_TITLE))
        .expect("the folder handling choices are read");
    assert_eq!(
        takeover.toggled(),
        Some("True"),
        "File Explorer keeps folders"
    );
    click(cx, "welcome-start");
    let s = settings(cx);
    assert!(!s.open_folders_in_arke && !s.win_e_opens_arke);
    assert!(!s.start_menu && !s.autostart);
    assert_eq!(
        s.favorites,
        Some(vec![a, b]),
        "every pin, ticked from the start"
    );
}

/// Esc leaves the page changing nothing: the tab shows its folder, and the page isn't offered
/// again.
#[gpui::test]
fn leaving_it_changes_nothing(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    let before = chosen(cx);
    first_run(cx);
    assert!(shown(cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!shown(cx));
    assert_eq!(shown_page(cx), None, "the folder under it");
    assert_eq!(tab_names(cx).len(), 1);
    assert_eq!(chosen(cx), done(before), "nothing else changes");
}

/// Tab goes down the page from Get started: Customize, then the sections it unfolds; Shift+Tab
/// comes back up.
#[gpui::test]
fn tab_goes_down_the_page(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    let get_started = t!("welcome.start");
    let customize = t!("welcome.customize");
    assert_eq!(focused(cx), button(&get_started));
    cx.simulate_keystrokes("tab");
    assert_eq!(focused(cx), button(&customize));
    assert!(cx.debug_bounds("welcome-source-0").is_none(), "folded");
    press(cx, "enter");
    assert!(cx.debug_bounds("welcome-source-0").is_some(), "unfolded");
    cx.simulate_keystrokes("tab");
    let (_, at) = focused(cx).expect("something has the keyboard");
    // The tiles are one stop, on the picked one: "Arke as it is" (no preset) on a first run.
    assert!(
        at == t!("onboarding.source_title")
            || at == Source::Explorer.label()
            || at == t!("welcome.source_arke"),
        "the first section's choices come next: {at:?}"
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(focused(cx), button(&customize));
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(focused(cx), button(&get_started));
}

/// A summary cell unfolds the sections.
#[gpui::test]
fn a_summary_cell_unfolds_its_section(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    assert!(cx.debug_bounds("welcome-density-0").is_none());
    click(cx, "welcome-summary-1");
    assert!(cx.debug_bounds("welcome-density-0").is_some());
}

/// Opened again, no program is picked: Get started changes nothing. Picking one changes
/// nothing either until Get started, which sets exactly that preset's settings.
#[gpui::test]
fn each_preset_applies_exactly_its_settings_on_get_started(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    let tiles = [
        ("welcome-source-0", Some(Source::Explorer)),
        ("welcome-source-1", Some(Source::Commander)),
        ("welcome-source-2", Some(Source::Opus)),
        ("welcome-source-3", Some(Source::Finder)),
        ("welcome-source-4", None),
    ];
    for (tile, source) in tiles {
        // Back to the defaults for each program.
        change(cx, |s| *s = Settings::default());
        cx.dispatch_action(crate::workspace::OpenSetupGuide);
        cx.run_until_parked();
        assert!(shown(cx), "{source:?}");
        let before = chosen(cx);
        click(cx, "welcome-customize");
        click(cx, tile);
        assert_eq!(chosen(cx), before, "{source:?}: nothing until Get started");
        if let Some(source) = source {
            assert!(
                source.changes(&before).is_empty() || cx.debug_bounds("welcome-changes").is_some(),
                "{source:?}: what it changes is listed"
            );
        }
        click(cx, "welcome-start");
        assert!(!welcome_tab(cx), "{source:?}: its tab closed");
        let mut expected = done(before);
        if let Some(source) = source {
            source.apply(&mut expected);
        }
        assert_eq!(chosen(cx), expected, "{source:?}");
    }
}

/// The look applies as it is picked, as in Settings; a tab position picked here wins over the
/// preset's (File Explorer's tabs on top).
#[gpui::test]
fn the_look_applies_as_it_is_picked(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-customize");
    click(cx, "welcome-source-0");
    click(cx, "welcome-density-0");
    assert_eq!(settings(cx).density, Density::Compact);
    click(cx, "theme-1");
    assert_eq!(settings(cx).theme, ThemeMode::Dark);
    assert_eq!(settings(cx).tab_layout, TabLayout::Vertical);
    click(cx, "welcome-tabs-0");
    click(cx, "welcome-start");
    let s = settings(cx);
    assert_eq!(s.tab_layout, TabLayout::Vertical, "picked here");
    assert!(s.full_dates, "the rest of File Explorer's preset");
    assert_eq!(s.density, Density::Compact);
}

/// Folder handling, the Start menu shortcut and starting with Windows are only written by Get
/// started, by the same rules as Settings › Integration.
#[gpui::test]
fn folder_handling_waits_for_get_started(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-customize");
    let before = chosen(cx);
    // The most it offers: with Win+E on Windows, folders alone elsewhere.
    if cfg!(windows) {
        click(cx, "welcome-takeover-2");
    } else {
        assert!(cx.debug_bounds("welcome-takeover-2").is_none(), "no Win+E");
        click(cx, "welcome-takeover-1");
    }
    click(cx, "welcome-autostart");
    click(cx, "welcome-start-menu");
    assert_eq!(chosen(cx), before, "nothing until Get started");
    assert!(!before.open_folders_in_arke && !before.win_e_opens_arke);
    assert!(
        cx.debug_bounds("welcome-will").is_some(),
        "what it will change is listed"
    );

    click(cx, "welcome-start-bottom");
    let s = settings(cx);
    assert!(s.open_folders_in_arke && s.keep_running);
    assert_eq!(s.win_e_opens_arke, cfg!(windows));
    assert!(s.autostart && s.start_menu && s.start_menu_offered);
}

/// Keep File Explorer: nothing is registered, and keeping Arke in the background can be turned
/// off; it can't while Arke opens folders.
#[gpui::test]
fn keep_running_can_only_go_off_without_taking_over(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    first_run(cx);
    click(cx, "welcome-customize");
    click(cx, "welcome-takeover-1");
    click(cx, "welcome-keep-running");
    click(cx, "welcome-takeover-0");
    click(cx, "welcome-keep-running");
    click(cx, "welcome-start");
    let s = settings(cx);
    assert!(!s.open_folders_in_arke && !s.win_e_opens_arke && !s.keep_running);
    assert!(!s.start_menu && s.start_menu_offered);
}

/// A pin unticked isn't added.
#[gpui::test]
fn an_unticked_pin_is_left_out(cx: &mut TestAppContext) {
    let a = PathBuf::from(r"C:\w\a");
    let b = PathBuf::from(r"C:\w\b");
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = Some(vec![a.clone(), b.clone()]);
    let (_ws, cx) = start_with(cx, shell);
    change(cx, |s| {
        s.favorites = Some(Vec::new());
        s.quick_access_seen = Some(vec![a.clone(), b.clone()]);
    });
    first_run(cx);
    click(cx, "welcome-customize");
    wait_for(cx, "the pins", |cx| {
        cx.debug_bounds("welcome-pin-1").is_some()
    });
    assert!(settings(cx).favorites == Some(Vec::new()), "nothing yet");
    click(cx, "welcome-pin-1");
    click(cx, "welcome-start");
    let s = settings(cx);
    assert_eq!(s.favorites, Some(vec![a]));
    assert!(!s.pinned.contains(&b));
    assert!(s.onboarding_done);
}

/// Pins already in the favorites aren't offered again.
#[gpui::test]
fn favorites_already_pinned_are_not_offered(cx: &mut TestAppContext) {
    let a = PathBuf::from(r"C:\w\a");
    let shell = Arc::new(FakeShell::default());
    *shell.quick_access.lock() = Some(vec![a.clone()]);
    let (_ws, cx) = start_with(cx, shell);
    change(cx, |s| {
        s.favorites = Some(vec![a.clone()]);
        s.quick_access_seen = Some(vec![a.clone()]);
    });
    first_run(cx);
    click(cx, "welcome-customize");
    wait_for(cx, "the read", |cx| {
        cx.debug_bounds("welcome-pins-none").is_some()
    });
    assert!(cx.debug_bounds("welcome-pin-0").is_none());
    click(cx, "welcome-start");
    assert_eq!(settings(cx).favorites, Some(vec![a]), "unchanged");
}

/// Ctrl+Shift+P › Welcome page opens it again, in a tab of its own; Esc closes that tab.
#[gpui::test]
fn opens_again_from_the_palette(cx: &mut TestAppContext) {
    let (ws, cx) = start(cx);
    change(cx, |s| s.onboarding_done = true);
    assert!(!shown(cx));
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("welcome");
    cx.run_until_parked();
    let first = ws.update(cx, |ws, cx| {
        ws.palette
            .open
            .as_ref()
            .map(|(p, _)| p.read(cx).row_labels())
            .and_then(|rows| rows.first().cloned())
    });
    assert_eq!(first, Some(t!("cmd.open_setup_guide").into_owned()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shown(cx));
    assert_eq!(tab_names(cx).len(), 2, "a tab of its own");
    assert_eq!(focused(cx), button(&t!("welcome.start")));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!shown(cx));
    assert_eq!(tab_names(cx).len(), 1, "its tab closed");
}

/// Settings › About › Welcome page opens it again with nothing picked; Get started then
/// changes nothing, and the Settings tab comes back.
#[gpui::test]
fn opens_again_from_settings_about(cx: &mut TestAppContext) {
    let (_ws, cx) = start(cx);
    change(cx, |s| {
        s.onboarding_done = true;
        s.start_menu_offered = true;
    });
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.about"));
    cx.run_until_parked();
    assert!(!shown(cx));
    click(cx, "setup-guide-open");
    assert!(shown(cx));
    assert!(welcome_tab(cx));
    let before = chosen(cx);
    click(cx, "welcome-start");
    assert!(!welcome_tab(cx));
    assert_eq!(chosen(cx), before, "nothing was picked");
    assert_eq!(shown_page(cx), Some(t!("settings.title").into_owned()));
}

/// Someone who updates gets an entry in What's new, not the page itself; the entry opens it,
/// and is gone once the page was left.
#[gpui::test]
fn an_update_offers_the_page_in_whats_new(cx: &mut TestAppContext) {
    // Versions with highlights: their pages open by themselves.
    super::whats_new::use_highlights();
    let (ws, cx) = start(cx);
    change(cx, |s| s.whats_new_seen = Some("0.2.0".into()));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, _| s.set_first_run_for_test(false));
        Workspace::pretend_build_for_test("0.3.0", Some(Channel::Stable), cx);
    });
    ws.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(whats_new_tab(cx));
    assert!(!welcome_tab(cx), "not the page itself");
    click(cx, "whats-new-guide-open");
    assert!(shown(cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!welcome_tab(cx));
    assert!(cx.debug_bounds("whats-new-guide").is_none(), "done");
}

/// Whether a tab of the window shows What's new.
fn whats_new_tab(cx: &mut VisualTestContext) -> bool {
    let title = t!("whats_new.title");
    tab_names(cx).iter().any(|name| *name == title)
}

/// The entry shows after the first update that has the page only, even if it wasn't used.
#[gpui::test]
fn the_whats_new_entry_shows_once(cx: &mut TestAppContext) {
    super::whats_new::use_highlights();
    let (ws, cx) = start(cx);
    change(cx, |s| s.whats_new_seen = Some("0.2.0".into()));
    for (version, entry) in [("0.3.0", true), ("0.4.0", false)] {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, _| s.set_first_run_for_test(false));
            Workspace::pretend_build_for_test(version, Some(Channel::Stable), cx);
        });
        ws.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(whats_new_tab(cx), "{version}: What's new opens");
        assert_eq!(
            cx.debug_bounds("whats-new-guide").is_some(),
            entry,
            "{version}"
        );
    }
    let s = settings(cx);
    assert!(s.onboarding_offered && !s.onboarding_done);
    assert!(!welcome_tab(cx), "an update never opens the page");
}
