//! GPUI tests: the search box as one interface pages plug into (`page_filter.rs`): the Recycle
//! Bin's filter and Home's search (#559), a page of the tests' own, and what the tab and the path
//! bar say while search results show (#562).

use super::*;
use crate::explorer::scope::Scope;
use crate::page_filter::{FilterItems, FilterPage, FilterTarget, ItemFilter, SearchBox};

fn recycled(name: &str, from: &str, secs: u64) -> crate::shell::RecycledItem {
    crate::shell::RecycledItem {
        now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
        name: name.to_owned(),
        from: PathBuf::from(from),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size: 1,
        is_dir: false,
    }
}

/// The page's search box has the keyboard.
fn in_page_box(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    let search = ws
        .update(cx, |ws, cx| ws.page_search_for_test(cx))
        .expect("the page has a search box");
    cx.update(|window, cx| search.read(cx).is_focused(window, cx))
}

/// #559: Ctrl+F on the Recycle Bin goes to its own search box (not to the folder under it), which
/// filters the bin by name and by original location. Down picks the first match, Esc unwinds the
/// selection and then the filter, and clearing brings every item back.
#[gpui::test]
fn ctrl_f_on_the_recycle_bin_filters_it_by_name_and_location(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.recycled.lock() = vec![
        recycled("report.docx", r"C:\Users\me\Documents", 300),
        recycled("photo.jpg", r"C:\Users\me\Pictures", 200),
        recycled("notes.txt", r"D:\work", 100),
    ];
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    ws.update_in(cx, crate::workspace::Workspace::open_recycle_for_test);
    let page = ws
        .update(cx, |ws, _| ws.recycle_for_test())
        .expect("page should be open");
    let all = ["report.docx", "photo.jpg", "notes.txt"];
    wait_page(cx, &page, "items not listed", |p, _| {
        p.items_for_test() == all
    });
    let shown = |cx: &mut VisualTestContext| page.update(cx, |p, _| p.shown_for_test());
    let bin = Some(t!("recycle.title").into_owned());

    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.shown_page_for_test()),
        bin,
        "the bin stays"
    );
    assert!(in_page_box(&ws, cx), "Ctrl+F is in the bin's own box");
    assert!(!cx.update(|window, cx| view.read(cx).filter_focused_for_test(window, cx)));
    let search = ws.update(cx, |ws, cx| ws.page_search_for_test(cx)).unwrap();
    assert_eq!(
        search.update(cx, |b, cx| b.placeholder_for_test(cx)),
        t!("recycle.search_placeholder")
    );

    // By name, fuzzily as in a folder.
    cx.simulate_input("rpt");
    assert_eq!(shown(cx), ["report.docx"]);
    // By original location: the words typed, so "res" isn't found in C:\Users\me\Documents
    // (r…e…s).
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("res");
    assert_eq!(shown(cx), ["photo.jpg"]);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("work");
    assert_eq!(shown(cx), ["notes.txt"]);

    // Down: the list, with the first match picked; Ctrl+A there picks only what shows.
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| page.read(cx).list_focused_for_test(window)));
    assert_eq!(page.update(cx, |p, _| p.selected_for_test()), ["notes.txt"]);
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(page.update(cx, |p, _| p.selected_for_test()), ["notes.txt"]);

    // Esc on the list: the selection first, then the filter, then (once more) the page.
    cx.simulate_keystrokes("escape");
    assert!(page.update(cx, |p, _| p.selected_for_test()).is_empty());
    assert_eq!(shown(cx), ["notes.txt"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(shown(cx), all, "clearing the filter restores the list");
    assert_eq!(ws.update(cx, |ws, _| ws.shown_page_for_test()), bin);

    // Nothing matches: no rows; Esc in the box clears it and goes back to the list.
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("zzz");
    assert!(shown(cx).is_empty());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(shown(cx), all);
    assert!(cx.update(|window, cx| page.read(cx).list_focused_for_test(window)));

    // A selection the filter hides is dropped, so Delete can't reach an item that isn't shown.
    page.update(cx, |p, _| p.select_for_test(&["report.docx", "photo.jpg"]));
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("photo");
    assert_eq!(page.update(cx, |p, _| p.selected_for_test()), ["photo.jpg"]);
}

/// A bin longer than a folder filters at once matches in the background, as a folder does, and
/// gets the same rows.
#[gpui::test]
fn a_long_recycle_bin_filters_in_the_background(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let count = crate::explorer::INLINE_FILTER_MAX + 1_000;
    *shell.recycled.lock() = (0..count)
        .map(|ix| recycled(&format!("item_{ix:05}"), r"C:\o", ix as u64))
        .collect();
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    ws.update_in(cx, crate::workspace::Workspace::open_recycle_for_test);
    let page = ws.update(cx, |ws, _| ws.recycle_for_test()).unwrap();
    wait_page(cx, &page, "items not listed", |p, _| {
        p.items_for_test().len() == count
    });
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("item_03999");
    wait_page(cx, &page, "background filter", |p, _| {
        p.shown_for_test() == ["item_03999"]
    });
    cx.simulate_keystrokes("escape");
    wait_page(cx, &page, "filter cleared", |p, _| {
        p.shown_for_test().len() == count
    });
}

/// #559: Home's search box names this PC, as Home lists places from all over it. Ctrl+F there
/// stays on Home; what is typed goes on as a search of this PC in the same tab, even a tab opened
/// for Home, with the keyboard in the tab's box to go on typing.
#[gpui::test]
fn ctrl_f_on_home_searches_this_pc(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let home = Some(t!("home.title").into_owned());

    for new_tab in [false, true] {
        ws.update_in(cx, |ws, window, cx| {
            ws.open_home_for_test(new_tab, window, cx);
        });
        cx.run_until_parked();
        let tabs = ws.update(cx, |ws, _| ws.tab_views().count());
        let tab = ws.update(cx, |ws, _| ws.active_view().clone());
        cx.simulate_keystrokes("ctrl-f");
        cx.run_until_parked();
        assert_eq!(ws.update(cx, |ws, _| ws.shown_page_for_test()), home);
        assert!(in_page_box(&ws, cx), "Ctrl+F is in Home's box");
        let search = ws.update(cx, |ws, cx| ws.page_search_for_test(cx)).unwrap();
        assert_eq!(
            search.update(cx, |b, cx| b.placeholder_for_test(cx)),
            t!("filter.computer_placeholder")
        );

        cx.simulate_input("a");
        cx.run_until_parked();
        assert_eq!(ws.update(cx, |ws, _| ws.shown_page_for_test()), None);
        assert_eq!(
            ws.update(cx, |ws, _| ws.tab_views().count()),
            tabs,
            "same tab"
        );
        let active = ws.update(cx, |ws, _| ws.active_view().clone());
        assert_eq!(active.entity_id(), tab.entity_id());
        tab.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
        assert!(cx.update(|window, cx| tab.read(cx).filter_focused_for_test(window, cx)));
        cx.simulate_input("bc");
        let input = tab.update(cx, |v, _| v.filter_input_for_test());
        assert_eq!(input.update(cx, |i, _| i.committed_text()), "abc");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

/// Pages without a box of their own are as before: Settings keeps its own search, and the
/// folder's box is the folder's.
#[gpui::test]
fn ctrl_f_elsewhere_is_unchanged(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| view.read(cx).filter_focused_for_test(window, cx)));
    assert!(
        ws.update(cx, |ws, cx| ws.page_search_for_test(cx))
            .is_none()
    );
    cx.simulate_keystrokes("escape");

    ws.update_in(cx, crate::workspace::Workspace::open_settings_for_test);
    cx.run_until_parked();
    let settings = ws.update(cx, |ws, _| ws.shown_page_for_test());
    assert!(settings.is_some());
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.shown_page_for_test()), settings);
    let input = ws
        .update(cx, |ws, _| ws.settings_search_for_test())
        .unwrap();
    assert!(cx.update(|window, cx| gpui::Focusable::focus_handle(&input, cx).is_focused(window)));
}

/// #562: while search results show in a tab, the tab, the window title and the path bar say so
/// ("Search results in …", as File Explorer does), and the folder's name comes back once the
/// search ends. A filter of the folder itself is still the folder.
#[gpui::test]
fn search_results_name_the_search_in_the_tab_and_path_bar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\t",
        vec![dir("sub"), file("alpha.txt", 1), file("beta.txt", 1)],
    );
    fs.insert_dir(r"C:\t\sub", vec![file("alpha2.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let titles = |cx: &mut VisualTestContext| ws.update(cx, |ws, cx| ws.tab_titles_for_test(cx));
    let tagged = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.debug_bounds("path-search-tag").is_some()
    };

    // Filtering the folder: still the folder.
    cx.simulate_keystrokes("ctrl-f");
    cx.simulate_input("alp");
    assert_eq!(titles(cx), ["t"]);
    assert!(!tagged(cx));
    cx.simulate_keystrokes("escape");

    // Subfolders: results in place of the folder.
    let in_t = t!("search.results_in", place = "t").into_owned();
    cx.simulate_keystrokes("ctrl-shift-f");
    cx.simulate_input("alpha");
    cx.run_until_parked();
    assert_eq!(titles(cx), std::slice::from_ref(&in_t));
    assert_eq!(
        ws.update(cx, |ws, cx| ws.window_title(cx)),
        format!("{in_t} - Arke")
    );
    assert!(tagged(cx), "the path bar ends in the search's tag");

    // This PC.
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    let pc = Scope::Computer.label().into_owned();
    assert_eq!(
        titles(cx),
        [t!("search.results_in", place = pc.as_str()).into_owned()]
    );
    // The folder list answers the box's interface too.
    view.update(cx, |v, _| {
        let page: &dyn FilterPage = v;
        assert_eq!(page.filter_target(), Some(FilterTarget::Items));
        assert_eq!(page.search_scope().1.to_string(), pc);
        assert!(page.search_box().is_none());
    });

    // The search ends: the folder again.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(titles(cx), ["t"]);
    assert!(!tagged(cx));
}

/// A page of the tests' own plugs into the shared box: it only answers the interface, and gets
/// the box, its keys and the matching (fields by name and by place, short and long lists).
struct FakePage {
    items: Vec<(String, String)>,
    shown: Option<Arc<[usize]>>,
    filter: ItemFilter,
    search: Entity<SearchBox>,
    focus: gpui::FocusHandle,
    confirmed: usize,
    to_list: Vec<bool>,
    _search: gpui::Subscription,
}

impl FakePage {
    fn new(
        items: Vec<(String, String)>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        use gpui::AppContext as _;
        let page = cx.weak_entity();
        let search = cx.new(|cx| SearchBox::new(page, window, cx));
        let subscription = cx.subscribe_in(&search, window, ItemFilter::on_box_event::<Self>);
        Self {
            items,
            shown: None,
            filter: ItemFilter::default(),
            search,
            focus: cx.focus_handle(),
            confirmed: 0,
            to_list: Vec::new(),
            _search: subscription,
        }
    }

    fn shown_names(&self) -> Vec<String> {
        match &self.shown {
            Some(rows) => rows.iter().map(|&ix| self.items[ix].0.clone()).collect(),
            None => self.items.iter().map(|(name, _)| name.clone()).collect(),
        }
    }
}

impl FilterPage for FakePage {
    fn filter_target(&self) -> Option<FilterTarget> {
        Some(FilterTarget::Items)
    }

    fn search_scope(&self) -> (crate::assets::Icon, gpui::SharedString) {
        (crate::assets::Icon::Folder, "Fakes".into())
    }

    fn search_placeholder(&self) -> gpui::SharedString {
        "Search the fakes".into()
    }

    fn search_box(&self) -> Option<Entity<SearchBox>> {
        Some(self.search.clone())
    }
}

impl FilterItems for FakePage {
    const FIELDS: &'static [arke_core::filter::FieldMatch] = &[
        arke_core::filter::FieldMatch::Fuzzy,
        arke_core::filter::FieldMatch::Words,
    ];

    fn item_filter(&mut self) -> &mut ItemFilter {
        &mut self.filter
    }

    fn filter_revision(&self) -> u64 {
        0
    }

    fn filter_rows(&self) -> Vec<Box<[String]>> {
        self.items
            .iter()
            .map(|(name, place)| vec![name.clone(), place.clone()].into_boxed_slice())
            .collect()
    }

    fn show_filtered(
        &mut self,
        shown: Option<Arc<[usize]>>,
        _: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        self.shown = shown;
        cx.notify();
    }

    fn filter_confirm(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) {
        self.confirmed += 1;
    }

    fn filter_to_list(
        &mut self,
        select_first: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        self.to_list.push(select_first);
        window.focus(&self.focus, cx);
    }
}

impl gpui::Render for FakePage {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{InteractiveElement as _, ParentElement as _, Styled as _};
        gpui::div()
            .track_focus(&self.focus)
            .size_full()
            .child(self.search.clone())
    }
}

fn fake_page_window(
    cx: &mut TestAppContext,
    items: Vec<(String, String)>,
) -> (Entity<FakePage>, &mut VisualTestContext) {
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::page_filter::bind_keys(cx);
    });
    crate::text_input::set_edit_labels(crate::edit_label);
    cx.add_window_view(move |window, cx| FakePage::new(items, window, cx))
}

#[gpui::test]
fn a_page_of_its_own_plugs_into_the_search_box(cx: &mut TestAppContext) {
    let items = [
        ("alpha", "north"),
        ("beta", "sunny side"),
        ("gamma", "north"),
    ]
    .map(|(name, place)| (name.to_owned(), place.to_owned()))
    .to_vec();
    let (page, cx) = fake_page_window(cx, items);
    let names = |cx: &mut VisualTestContext| page.update(cx, |p, _| p.shown_names());
    let search = page.update(cx, |p, _| p.search_box()).unwrap();
    page.update_in(cx, |p, window, cx| {
        p.search.update(cx, |b, cx| b.focus(window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        search.update(cx, |b, cx| b.placeholder_for_test(cx)),
        "Search the fakes",
        "the box says what the page answers"
    );

    cx.simulate_input("bt");
    assert_eq!(names(cx), ["beta"]);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("north");
    assert_eq!(names(cx), ["alpha", "gamma"]);
    cx.simulate_keystrokes("enter");
    assert_eq!(page.update(cx, |p, _| p.confirmed), 1);
    cx.simulate_keystrokes("down");
    assert_eq!(page.update(cx, |p, _| p.to_list.clone()), [true]);

    // Esc in the box: emptied, every item back, the keyboard on the page.
    page.update_in(cx, |p, window, cx| {
        p.search.update(cx, |b, cx| b.focus(window, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(names(cx), ["alpha", "beta", "gamma"]);
    assert_eq!(page.update(cx, |p, _| p.to_list.clone()), [true, false]);
    assert_eq!(search.update(cx, |b, cx| b.query(cx)), "");
}

/// A long list of the test page matches in the background.
#[gpui::test]
fn a_page_of_its_own_filters_long_lists_in_the_background(cx: &mut TestAppContext) {
    let count = crate::explorer::INLINE_FILTER_MAX + 1_000;
    let items = (0..count)
        .map(|ix| (format!("x_{ix:05}"), "place".to_owned()))
        .collect();
    let (page, cx) = fake_page_window(cx, items);
    page.update_in(cx, |p, window, cx| {
        p.search.update(cx, |b, cx| b.focus(window, cx));
    });
    cx.run_until_parked();
    cx.simulate_input("x_03999");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if page.update(cx, |p, _| p.shown_names()) == ["x_03999"] {
            break;
        }
        assert!(Instant::now() < deadline, "background filter never landed");
        std::thread::sleep(Duration::from_millis(5));
    }
}
