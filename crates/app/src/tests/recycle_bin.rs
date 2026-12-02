//! GPUI tests: the Recycle Bin page: restoring, purging and emptying.

use super::*;

/// #285: the Recycle Bin the early path opened is where a File Explorer window on it that comes
/// anyway shows, while that page is open; a folder window doesn't go there, and once the page
/// closed nothing is marked.
#[gpui::test]
fn a_late_recycle_bin_window_shows_in_the_page_opened_early(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\home");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\home"));
    let merge = |cx: &mut VisualTestContext, target: &Target| {
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.merge_early(target, Vec::new(), window, cx))
        })
    };
    assert!(!merge(cx, &Target::RecycleBin), "nothing marked yet");
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_external(Target::RecycleBin, Vec::new(), window, cx);
            ws.mark_early(&Target::RecycleBin, cx);
        });
    });
    cx.run_until_parked();
    let tabs = ws.update(cx, |ws, _| ws.tab_views().count());
    assert_eq!(tabs, 2, "the page has a tab of its own");
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
    assert!(merge(cx, &Target::RecycleBin));
    ws.update(cx, |ws, _| {
        assert_eq!(ws.tab_views().count(), tabs, "no other tab");
        assert_eq!(ws.active, 1, "the page's tab comes forward");
    });
    assert!(!merge(cx, &Target::RecycleBin), "used once");
    assert!(!merge(cx, &Target::Folder(PathBuf::from(r"C:\home"))));
    // Marked again (another launch), then the page closes: the mark goes with it.
    cx.update(|_, cx| ws.update(cx, |ws, cx| ws.mark_early(&Target::RecycleBin, cx)));
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_recycle_for_test(window, cx)));
    cx.run_until_parked();
    assert!(
        !merge(cx, &Target::RecycleBin),
        "the mark went with the page"
    );
}

/// #285: two tabs of one window marked for the same folder (two quick launches): a late File
/// Explorer window goes to the newest mark, the next to the other, then none is left.
#[gpui::test]
fn the_newest_early_mark_takes_the_late_window(cx: &mut TestAppContext) {
    use arke_core::takeover::Target;
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    fs.insert_many(r"C:\work", 2);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\home");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\home"));
    let work = Target::Folder(PathBuf::from(r"C:\work"));
    let mut views = Vec::new();
    for at in [1, 2] {
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.open_tab(PathBuf::from(r"C:\work"), at, true, window, cx);
                ws.mark_early(&work, cx);
            });
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "work", loaded(r"C:\work"));
        views.push(view);
    }
    cx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
    let merge = |cx: &mut VisualTestContext| {
        let select = vec![Arc::from("file_000001.txt")];
        cx.update(|window, cx| ws.update(cx, |ws, cx| ws.merge_early(&work, select, window, cx)))
    };
    assert!(merge(cx));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 2, "the newer tab");
    assert_eq!(
        views[1].update(cx, |v, _| selected_names(v)),
        ["file_000001.txt"]
    );
    assert!(views[0].update(cx, |v, _| selected_names(v)).is_empty());
    assert!(merge(cx));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1, "then the older one");
    assert!(!merge(cx), "both used");
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 3);
}

/// Recycle bin page lists items newest first. Restore doesn't ask; permanent delete and empty
/// confirm first and cancel does nothing. The list refreshes afterwards, and neither listing nor
/// operations run on the UI thread.
#[gpui::test]
fn recycle_bin_page_restores_and_purges(cx: &mut TestAppContext) {
    use crate::recycle_bin::Job;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let item = |name: &str, secs: u64, size: u64| crate::shell::RecycledItem {
        now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
        name: name.to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size,
        is_dir: false,
    };
    *shell.recycled.lock() = vec![
        item("old.txt", 100, 1),
        item("new.txt", 300, 2),
        item("mid.txt", 200, 3),
    ];
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_recycle_for_test(window, cx));
    });
    let page = ws
        .update(cx, |ws, _| ws.recycle_for_test())
        .expect("page should be open");
    let names = |cx: &mut VisualTestContext| page.update(cx, |p, _| p.items_for_test());
    let wait_for = |cx: &mut VisualTestContext, what: &str, want: &[&str]| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            let now = names(cx);
            if now == want {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {now:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for(cx, "items not listed", &["new.txt", "mid.txt", "old.txt"]);

    // Permanent delete asks first; cancel does nothing.
    page.update(cx, |p, _| p.select_for_test(&["mid.txt"]));
    assert!(page.update(cx, |p, cx| p.press_for_test(Job::Purge, false, cx)));
    page.update(cx, |p, cx| p.answer_for_test(false, cx));
    cx.run_until_parked();
    assert!(shell.purged.lock().is_empty());
    assert_eq!(names(cx).len(), 3);

    // Confirm: only the selected item is deleted.
    assert!(page.update(cx, |p, cx| p.press_for_test(Job::Purge, false, cx)));
    page.update(cx, |p, cx| p.answer_for_test(true, cx));
    wait_for(cx, "item not deleted", &["new.txt", "old.txt"]);
    assert_eq!(*shell.purged.lock(), ["mid.txt"]);

    // Restore doesn't ask: back to the original folder.
    page.update(cx, |p, _| p.select_for_test(&["old.txt"]));
    assert!(!page.update(cx, |p, cx| p.press_for_test(Job::Restore, false, cx)));
    wait_for(cx, "item not restored", &["new.txt"]);
    assert_eq!(
        *shell.undone.lock(),
        [crate::shell::Undo::PutBack(vec![crate::shell::PutBack {
            now: r"C:\$Recycle.Bin\S-1\$Rold.txt".to_owned(),
            parent: PathBuf::from(r"C:\o"),
            name: "old.txt".to_owned(),
        }])]
    );

    // Nothing selected: restore and permanent delete do nothing.
    assert!(!page.update(cx, |p, cx| p.press_for_test(Job::Purge, false, cx)));
    assert!(!page.update(cx, |p, cx| p.press_for_test(Job::Restore, false, cx)));
    cx.run_until_parked();
    assert_eq!(shell.purged.lock().len(), 1);

    // Empty: asks first, then deletes everything.
    assert!(page.update(cx, |p, cx| p.press_for_test(Job::Purge, true, cx)));
    page.update(cx, |p, cx| p.answer_for_test(true, cx));
    wait_for(cx, "bin not emptied", &[]);
    assert_eq!(*shell.purged.lock(), ["mid.txt", "new.txt"]);
}

/// Emptying the bin is Arke's own operation: after Arke's confirmation it runs in the background
/// with a progress toast and an operation center entry, and Cancel in the toast stops it before
/// the next item. What was already deleted is gone; the rest stays listed.
#[gpui::test]
fn emptying_the_bin_shows_progress_and_can_be_cancelled(cx: &mut TestAppContext) {
    use crate::op_center::JobState;
    use crate::recycle_bin::{Job, RecycleBin};
    let shell = Arc::new(FakeShell::default());
    let (gate_tx, gate) = flume::unbounded();
    *shell.purge_gate.lock() = Some(gate);
    let (_, page, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt", "c.txt"]);

    assert!(page.update(cx, |p, cx| p.press_for_test(Job::Purge, true, cx)));
    page.update(cx, |p, cx| p.answer_for_test(true, cx));
    cx.run_until_parked();
    assert!(page.update(cx, |_, cx| RecycleBin::purging_for_test(cx)));
    assert_eq!(
        purge_job(cx).map(|(state, ..)| state),
        Some(JobState::Running)
    );
    // The progress toast waits a couple of seconds; a short delete is only in the operation center.
    assert!(cx.debug_bounds("toast-ops-action-0").is_none(), "not yet");
    cx.executor().advance_clock(crate::op_center::TOAST_DELAY);
    cx.run_until_parked();
    assert!(cx.debug_bounds("toast-ops-action-0").is_some(), "Cancel");

    // One item goes; the bar moves (1 of 3).
    gate_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while purge_job(cx).map(|(_, _, done, total)| (done, total)) != Some((1, 3)) {
        assert!(Instant::now() < deadline, "first item: {:?}", purge_job(cx));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*shell.purged.lock(), ["a.txt"]);

    // Cancel: stops before the next item.
    click_drawn(cx, "toast-ops-action-0");
    for _ in 0..3 {
        gate_tx.send(()).unwrap();
    }
    wait_page(cx, &page, "stopped", |p, cx| {
        !RecycleBin::purging_for_test(cx) && p.items_for_test() == ["b.txt", "c.txt"]
    });
    assert_eq!(*shell.purged.lock(), ["a.txt"]);
    assert_eq!(
        purge_job(cx).map(|(state, ..)| state),
        Some(JobState::Cancelled)
    );
    let cancelled = t!("ops.cancelled", op = t!("op.delete_permanently")).into_owned();
    assert_eq!(page.update(cx, |p, cx| p.status_for_test(cx)), cancelled);
    assert!(page.update(cx, |p, _| p.failure_for_test()).is_none());
    assert!(
        cx.debug_bounds("toast-ops-action-0").is_none(),
        "toast gone"
    );
}

/// Items that can't be deleted (a file in use) don't stop the others. The error toast names them
/// and the program holding them, the operation center records the failure, the failed item stays
/// in the bin, and Close dismisses the toast.
#[gpui::test]
fn deleting_from_the_bin_reports_items_that_failed(cx: &mut TestAppContext) {
    use crate::op_center::JobState;
    use crate::recycle_bin::{Job, RecycleBin};
    let shell = Arc::new(FakeShell::default());
    shell.fail_delete.lock().push((
        PathBuf::from(r"C:\o\held.docx"),
        FailReason::InUse,
        vec![crate::shell::Holder {
            app: "Microsoft Word".into(),
            pid: 4242,
        }],
    ));
    let (_, page, cx) = open_recycle_page(cx, &shell, &["a.txt", "held.docx", "c.txt"]);

    page.update(cx, |p, _| {
        p.select_for_test(&["a.txt", "held.docx", "c.txt"]);
    });
    assert!(page.update(cx, |p, cx| p.press_for_test(Job::Purge, false, cx)));
    page.update(cx, |p, cx| p.answer_for_test(true, cx));
    wait_page(cx, &page, "deleted the rest", |p, cx| {
        !RecycleBin::purging_for_test(cx) && p.items_for_test() == ["held.docx"]
    });
    assert_eq!(*shell.purged.lock(), ["a.txt", "c.txt"]);
    let failure = page
        .update(cx, |p, _| p.failure_for_test())
        .expect("an error toast");
    assert!(
        failure.contains("held.docx") && failure.contains("Microsoft Word"),
        "{failure}"
    );
    assert!(
        matches!(purge_job(cx), Some((JobState::Failed(why), ..)) if why.contains("held.docx")),
        "{:?}",
        purge_job(cx)
    );

    click_drawn(cx, "recycle-error-action-0");
    assert!(page.update(cx, |p, _| p.failure_for_test()).is_none());
    assert!(cx.debug_bounds("recycle-error-action-0").is_none());
}

/// Closing and reopening the page while the bin empties doesn't forget that it is emptying: the
/// new page shows it running and can't start emptying the same items again, and it shows what is
/// left once it ends.
#[gpui::test]
fn reopening_the_bin_while_it_empties_keeps_it_busy(cx: &mut TestAppContext) {
    use crate::recycle_bin::{Job, RecycleBin};
    let shell = Arc::new(FakeShell::default());
    let (gate_tx, gate) = flume::unbounded();
    *shell.purge_gate.lock() = Some(gate);
    let (ws, page, cx) = open_recycle_page(cx, &shell, &["a.txt", "b.txt"]);
    assert!(page.update(cx, |p, cx| p.press_for_test(Job::Purge, true, cx)));
    page.update(cx, |p, cx| p.answer_for_test(true, cx));
    cx.run_until_parked();

    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.close_recycle_for_test(window, cx));
    });
    cx.run_until_parked();
    drop(page);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_recycle_for_test(window, cx));
    });
    let page = ws
        .update(cx, |ws, _| ws.recycle_for_test())
        .expect("page should be open again");
    wait_page(cx, &page, "listed again", |p, _| {
        p.items_for_test() == ["a.txt", "b.txt"]
    });
    assert!(page.update(cx, |_, cx| RecycleBin::purging_for_test(cx)));
    assert!(
        !page.update(cx, |p, cx| p.press_for_test(Job::Purge, true, cx)),
        "Empty is not offered while emptying"
    );
    let purging = t!("recycle.purging").into_owned();
    assert_eq!(page.update(cx, |p, cx| p.status_for_test(cx)), purging);
    cx.executor().advance_clock(crate::op_center::TOAST_DELAY);
    cx.run_until_parked();
    assert!(cx.debug_bounds("toast-ops-action-0").is_some(), "Cancel");

    for _ in 0..2 {
        gate_tx.send(()).unwrap();
    }
    wait_page(cx, &page, "emptied", |p, cx| {
        !RecycleBin::purging_for_test(cx) && p.items_for_test().is_empty()
    });
    assert_eq!(*shell.purged.lock(), ["a.txt", "b.txt"], "each item once");
}

/// A drive pulled out under a tab showing the Recycle Bin: the tab's folder moves off the drive,
/// but the Recycle Bin stays open (it used to close, as if the user had navigated away).
#[gpui::test]
fn the_recycle_bin_stays_open_when_its_tabs_drive_is_removed(cx: &mut TestAppContext) {
    let home = std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from);
    let fs = FakeFs::new();
    fs.insert_dir(r"E:\photos", vec![file("a.jpg", 1)]);
    fs.insert_dir(home.clone(), vec![file("b.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"E:\photos");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"E:\photos"));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_recycle_for_test(window, cx));
    });
    cx.run_until_parked();
    let shown = |cx: &mut VisualTestContext| ws.update(cx, |ws, _| ws.shown_page_for_test());
    let bin = shown(cx);
    assert!(bin.is_some(), "the Recycle Bin shows");

    cx.cx
        .update(|cx| crate::workspace::leave_drive_everywhere(Path::new(r"E:\"), cx));
    let home_str = home.to_string_lossy().into_owned();
    wait_until(cx, &view, "moved off the drive", loaded(&home_str));
    assert_eq!(shown(cx), bin, "the Recycle Bin is still open");
}

/// The folder the Recycle Bin returns to after its tab's drive is removed is the user folder
/// with a clean history: nothing of the drive comes along (Back would open a folder that is gone).
#[gpui::test]
fn the_recycle_bin_tab_keeps_nothing_of_a_removed_drive(cx: &mut TestAppContext) {
    let home = std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from);
    let fs = FakeFs::new();
    fs.insert_dir(r"E:\photos", vec![dir("trip")]);
    fs.insert_dir(r"E:\photos\trip", vec![file("a.jpg", 1)]);
    fs.insert_dir(home.clone(), vec![file("b.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"E:\photos");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"E:\photos"));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"E:\photos\trip"), NavKind::New, cx);
    });
    wait_until(cx, &view, "trip", loaded(r"E:\photos\trip"));
    assert!(
        view.update(cx, |v, _| v.history.can_go_back()),
        "it has a way back"
    );
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_recycle_for_test(window, cx));
    });
    cx.run_until_parked();

    cx.cx
        .update(|cx| crate::workspace::leave_drive_everywhere(Path::new(r"E:\"), cx));
    let home_str = home.to_string_lossy().into_owned();
    wait_until(cx, &view, "moved off the drive", loaded(&home_str));
    assert!(
        ws.update(cx, |ws, _| ws.shown_page_for_test()).is_some(),
        "the Recycle Bin is still open"
    );
    view.update(cx, |v, _| {
        assert!(!v.history.can_go_back(), "no way back to the drive");
        assert!(!v.history.can_go_forward());
    });
}

/// Opens the Recycle Bin page over `C:\o` with `shell`'s fake bin, without waiting for a listing.
fn open_bin_page<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
) -> (
    Entity<crate::recycle_bin::RecycleBin>,
    &'a mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_recycle_for_test(window, cx));
    });
    let page = ws
        .update(cx, |ws, _| ws.recycle_for_test())
        .expect("page should be open");
    (page, cx)
}

/// #660: a bin of 20,000 items, big folders among them, read slowly. The first items show as
/// soon as they are read, without waiting for the rest; Restore all and Empty wait for the whole
/// bin; window activation meanwhile doesn't start the listing over (it used to, so a slow bin
/// never showed); and the listing ends with every item, newest first, and no "Loading" left.
#[gpui::test]
fn a_big_bin_shows_its_first_items_while_the_rest_is_read(cx: &mut TestAppContext) {
    const TOTAL: usize = 20_000;
    const CHUNK: usize = 500;
    const FOLDER: u64 = 5 << 30;
    let shell = Arc::new(FakeShell::default());
    let (gate_tx, gate) = flume::unbounded();
    *shell.recycle_gate.lock() = Some(gate);
    shell.recycle_chunk.store(CHUNK, Ordering::Relaxed);
    *shell.recycled.lock() = (0..TOTAL)
        .map(|ix| {
            let folder = ix % 10 == 0;
            crate::shell::RecycledItem {
                now: format!(r"C:\$Recycle.Bin\S-1\$R{ix:06}"),
                name: if folder {
                    format!("folder {ix}")
                } else {
                    format!("file {ix}.txt")
                },
                from: PathBuf::from(r"C:\o"),
                deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(ix as u64)),
                size: if folder { FOLDER } else { 1 },
                is_dir: folder,
            }
        })
        .collect();
    let (page, cx) = open_bin_page(cx, &shell);

    // The first batch shows while the rest waits on the slow bin.
    wait_page(cx, &page, "the first batch", |p, _| {
        p.items_for_test().len() == CHUNK
    });
    page.update(cx, |p, cx| {
        assert!(!p.loading_for_test(), "the items show, not Loading");
        assert!(p.listing_for_test(), "the rest is still read");
        assert!(!p.whole_bin_for_test(cx), "Restore all and Empty wait");
        assert_eq!(
            p.status_for_test(cx),
            tn!("recycle.listing", CHUNK).into_owned()
        );
    });

    // Window activation goes on with the listing running, rather than starting over.
    for _ in 0..3 {
        page.update(cx, crate::recycle_bin::RecycleBin::refresh);
        cx.run_until_parked();
    }
    assert_eq!(shell.recycle_listings.load(Ordering::Relaxed), 1);

    for _ in 1..TOTAL / CHUNK {
        gate_tx.send(()).unwrap();
    }
    wait_page(cx, &page, "the whole bin", |p, _| !p.listing_for_test());
    page.update(cx, |p, cx| {
        let names = p.items_for_test();
        assert_eq!(names.len(), TOTAL);
        assert_eq!(names[0], "file 19999.txt", "newest first");
        assert_eq!(names[TOTAL - 1], "folder 0");
        assert!(!p.loading_for_test());
        assert!(p.whole_bin_for_test(cx));
        let folders = (TOTAL / 10) as u64;
        let size = folders * FOLDER + (TOTAL as u64 - folders);
        assert_eq!(
            p.status_for_test(cx),
            tn!(
                "recycle.summary",
                TOTAL,
                size = arke_core::format::format_size(size)
            )
            .into_owned()
        );
    });
    assert_eq!(shell.recycle_listings.load(Ordering::Relaxed), 1);
}

/// #660: a bin that can't be listed says why instead of staying on "Loading": with nothing read,
/// the reason shows in place of the list; with a part read, those items show and the reason is in
/// a toast, and Restore all and Empty wait for a whole listing.
#[gpui::test]
fn a_bin_that_cant_be_listed_says_why_instead_of_loading(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    *shell.recycle_error.lock() = Some("The bin can't be read".to_owned());
    let (page, cx) = open_bin_page(cx, &shell);
    wait_page(cx, &page, "the listing ends", |p, _| !p.listing_for_test());
    page.update(cx, |p, _| {
        assert!(!p.loading_for_test(), "no Loading left");
        assert_eq!(p.error_for_test().as_deref(), Some("The bin can't be read"));
    });

    // Part of it read.
    let item = |name: &str, secs: u64| crate::shell::RecycledItem {
        now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
        name: name.to_owned(),
        from: PathBuf::from(r"C:\o"),
        deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        size: 1,
        is_dir: false,
    };
    *shell.recycled.lock() = vec![item("a.txt", 100), item("b.txt", 200)];
    page.update(cx, crate::recycle_bin::RecycleBin::reload);
    wait_page(cx, &page, "partly listed", |p, _| !p.listing_for_test());
    page.update(cx, |p, cx| {
        assert_eq!(p.items_for_test(), ["b.txt", "a.txt"]);
        assert!(!p.loading_for_test());
        assert_eq!(p.error_for_test(), None, "the items show");
        assert_eq!(
            p.failure_for_test().as_deref(),
            Some("The bin can't be read")
        );
        assert!(!p.whole_bin_for_test(cx), "only part of the bin is listed");
    });

    // Readable again: the whole bin.
    *shell.recycle_error.lock() = None;
    page.update(cx, crate::recycle_bin::RecycleBin::reload);
    wait_page(
        cx,
        &page,
        "listed whole",
        crate::recycle_bin::RecycleBin::whole_bin_for_test,
    );
    assert_eq!(
        page.update(cx, |p, _| p.items_for_test()),
        ["b.txt", "a.txt"]
    );
}
