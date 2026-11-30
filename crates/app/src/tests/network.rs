//! GPUI tests: network drives, servers and remote locations.

use super::*;

/// Map network drive: Arke's dialog collects folder, letter and credentials and connects in the
/// background. Failures show in the dialog for editing; it closes only on success. The password
/// never appears in debug output.
#[gpui::test]
fn network_drive_dialog_connects_in_the_background(cx: &mut TestAppContext) {
    use crate::net_dialog::NetDialogKind;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(
                NetDialogKind::Map {
                    letters: vec!['Y', 'Z'],
                },
                None,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let dialog = ws
        .update(cx, |ws, _| ws.net_dialog_for_test())
        .expect("dialog should be open");
    let wait_for =
        |cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&mut VisualTestContext) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{what}: error {:?}, requests {:?}",
                    dialog.update(cx, |d, _| d.error_for_test()),
                    shell.net_connects.lock()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };

    // Invalid folder: not submitted, error shown directly.
    dialog.update(cx, |d, cx| d.fill_for_test("nas", "bob", "secret", cx));
    cx.run_until_parked();
    assert!(dialog.update(cx, |d, _| d.error_for_test()).is_some());
    assert!(shell.net_connects.lock().is_empty());

    // Wrong password: reason shown in the dialog, which stays open.
    dialog.update(cx, |d, cx| {
        d.fill_for_test(r"\\nas\media", "bob", "wrong", cx);
    });
    wait_for(cx, "failure not reported", &|cx| {
        dialog.update(cx, |d, _| d.error_for_test()).as_deref() == Some(&*t!("net.bad_login"))
    });
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some());

    // Correct: connects and the dialog closes.
    dialog.update(cx, |d, cx| {
        d.fill_for_test(r"\\nas\media", "bob", "secret", cx);
    });
    wait_for(cx, "dialog did not close", &|cx| {
        ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_none()
    });
    let requests = shell.net_connects.lock().clone();
    let last = requests.last().unwrap();
    assert_eq!(last.share, PathBuf::from(r"\\nas\media"));
    assert_eq!(
        last.drive,
        Some('Z'),
        "should default to the last drive letter"
    );
    assert_eq!(
        last.credentials,
        Some(("bob".to_owned(), "secret".to_owned()))
    );
    assert!(!last.remember);
    let shown = format!("{last:?}");
    assert!(
        shown.contains("bob") && !shown.contains("secret"),
        "{shown}"
    );
}

/// Remote folders compare exactly (a server may tell `Docs` from `docs`), local ones ignoring
/// case and a trailing separator, and a local path is never the same as a remote one.
#[test]
fn same_folder_tells_remote_and_local_paths_apart() {
    use crate::explorer::same_folder;
    let same = |a: &str, b: &str| same_folder(Path::new(a), Path::new(b));
    assert!(same(r"C:\Docs", r"c:\docs\"));
    assert!(same("sftp://u@nas/docs", "sftp://u@nas/docs/"));
    assert!(!same("sftp://u@nas/Docs", "sftp://u@nas/docs"));
    assert!(!same(r"C:\docs", "sftp://u@nas/docs"));
    assert!(!same("sftp://u@nas/docs", r"\\nas\docs"));
}

/// The remote wrapper must pass every local call through to the Windows shell: trait methods with
/// a default (PDF pages, cloud states, drive keys) are easy to miss there and would quietly turn
/// the feature off.
#[test]
fn remote_shell_passes_local_calls_through_and_keeps_servers_out() {
    let inner = Arc::new(FakeShell::default());
    let shell = crate::remote_shell::RemoteShell::new(
        Arc::clone(&inner) as Arc<dyn crate::shell::Shell>,
        crate::remote_shell::test_remotes(),
    );
    let local = Path::new(r"C:\docs\a.pdf");
    let server = Path::new("sftp://u@h/docs/a.pdf");
    assert!(shell.render_pdf(local, 0, (10, 10)).is_ok());
    assert!(matches!(
        shell.render_pdf(server, 0, (10, 10)),
        Err(ShellError::NotOnRemote)
    ));
    assert_eq!(inner.pdf_renders.lock().len(), 1);
    let _ = shell.cloud_scan(Path::new(r"C:\docs"), &[]);
    let _ = shell.cloud_scan(Path::new("sftp://u@h/docs"), &[]);
    assert_eq!(inner.cloud_scans.lock().len(), 1);
    assert_eq!(shell.drive_key(local), "C:");
    assert_eq!(shell.drive_key(server), "sftp://u@h");
}

/// `\\server` lists its disk shares (no `$` shares while hidden items are off); Up from a share
/// goes back to the server with the share selected.
#[gpui::test]
fn server_lists_its_shares_and_up_returns_to_it(cx: &mut TestAppContext) {
    use arke_core::net::{STYPE_DISKTREE, Share};
    let fs = FakeFs::new();
    fs.insert_many(r"\\nas\team", 2);
    let shell = Arc::new(FakeShell::default());
    *shell.net_probe.lock() = Some(Arc::new(SharesProbe(vec![
        Share {
            name: "public".into(),
            kind: STYPE_DISKTREE,
        },
        Share {
            name: "team".into(),
            kind: STYPE_DISKTREE,
        },
        Share {
            name: "C$".into(),
            kind: STYPE_DISKTREE | 0x8000_0000,
        },
        Share {
            name: "IPC$".into(),
            kind: 3 | 0x8000_0000,
        },
    ])));
    let (view, cx) = setup(cx, fs, shell, r"\\nas");
    wait_until(cx, &view, "the server's shares", loaded(r"\\nas"));
    view.update(cx, |v, _| {
        let mut shown = names(v);
        shown.sort();
        assert_eq!(shown, ["public", "team"]);
        assert_eq!(v.tab_title().as_ref(), "nas");
    });
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\nas\team"), NavKind::New, cx);
    });
    wait_until(cx, &view, "into a share", loaded(r"\\nas\team"));
    assert_eq!(view.update(cx, |v, _| names(v).len()), 2);
    cx.dispatch_action(crate::explorer::GoUp);
    wait_until(cx, &view, "up to the server", loaded(r"\\nas"));
    wait_until(cx, &view, "the share selected", |v| {
        selected_name(v).as_deref() == Some("team")
    });
}

/// A server's shares are only listed: nothing deletes, renames or moves a share root, or creates
/// items straight in a server. Copying a share elsewhere and working inside a share still run.
#[test]
fn share_roots_are_never_changed() {
    use crate::explorer::changes_share_list;
    let p = PathBuf::from;
    let share = PathBuf::from(r"\\nas").join("team");
    assert!(changes_share_list(&FileOp::Delete {
        paths: vec![share.clone()],
        recycle: true,
    }));
    assert!(changes_share_list(&FileOp::Rename {
        path: p(r"\\nas\team\"),
        new_name: "x".into(),
    }));
    assert!(changes_share_list(&FileOp::RenameMany {
        items: vec![(share.clone(), "x".into())],
    }));
    assert!(changes_share_list(&FileOp::Move {
        sources: vec![share.clone()],
        dest: p(r"C:\backup"),
    }));
    assert!(changes_share_list(&FileOp::Copy {
        sources: vec![p(r"C:\a.txt")],
        dest: p(r"\\nas"),
    }));
    assert!(changes_share_list(&FileOp::NewFolder {
        parent: p(r"\\nas"),
        name: "New folder".into(),
    }));
    assert!(!changes_share_list(&FileOp::Copy {
        sources: vec![share.clone()],
        dest: p(r"C:\backup"),
    }));
    assert!(!changes_share_list(&FileOp::Delete {
        paths: vec![share.join("old.txt")],
        recycle: true,
    }));
    assert!(!changes_share_list(&FileOp::NewFolder {
        parent: share,
        name: "New folder".into(),
    }));
}
