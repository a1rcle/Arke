//! GPUI tests: "Continue as administrator" after an operation was refused for lack of permission
//! (#586). The fake shell stands in for the system's permission prompt and the copy engine run
//! as administrator; the platform layer's own part is tested in `windows/fileops.rs`.

use super::*;
use crate::explorer::Choice;
use crate::explorer::ErrorAction;
use crate::op_center::{JobState, OpCenter};
use crate::shell::{Landing, Placed, SettledOp};

fn elevated(shell: &FakeShell) -> Vec<SettledOp> {
    shell.elevated.lock().clone()
}

/// A recycle in a folder only administrators may change: the item refused is offered to run
/// again as administrator, on the toast and in the operation center, with the failure saying
/// that administrator permission is needed. Running it shows its progress in the operation
/// center as the engine reports it, Cancel there stops it, and nothing is offered to undo.
#[gpui::test]
fn access_denied_offers_to_continue_as_administrator(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\pf");
    fs.insert_dir(dir_path, vec![file("free.txt", 1), file("locked.dll", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.elevation.store(true, Ordering::Relaxed);
    let locked = PathBuf::from(r"C:\pf\locked.dll");
    shell
        .fail_delete
        .lock()
        .push((locked.clone(), FailReason::AccessDenied, Vec::new()));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pf");
    wait_until(cx, &view, "load", loaded(r"C:\pf"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "refused", |v| {
        v.running.count() == 0 && v.error.is_some()
    });
    let again = FileOp::Delete {
        paths: vec![locked],
        recycle: true,
    };
    view.update(cx, |v, _| {
        let error = v.error.clone().unwrap();
        assert!(error.contains(&*t!("elevate.needed")), "{error}");
        assert_eq!(
            v.error_action,
            Some(ErrorAction::Elevate(Box::new(again.clone())))
        );
    });
    let failed = cx.update(|_, cx| {
        let job = OpCenter::jobs(cx).last().unwrap();
        let JobState::Failed(why) = &job.state else {
            panic!("{:?}", job.state);
        };
        (why.contains(&*t!("elevate.needed")), job.elevate.clone())
    });
    assert_eq!(failed, (true, Some(again.clone())));

    // Continue: it runs as administrator (no conflicts to settle for a delete), listed in the
    // operation center while it runs.
    let (release, gate) = flume::unbounded();
    *shell.elevate_gate.lock() = Some(gate);
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_error_action(window, cx)));
    wait_until(cx, &view, "running as administrator", |_| {
        !elevated(&shell).is_empty()
    });
    assert_eq!(elevated(&shell), [SettledOp::plain(again.clone())]);
    let progress = cx.update(|_, cx| {
        let job = OpCenter::jobs(cx).last().unwrap();
        assert!(job.running(), "{:?}", job.state);
        assert_eq!(job.verb, "op.recycle");
        (job.fraction(), job.done_items(), Arc::clone(&job.progress))
    });
    assert_eq!((progress.0, progress.1), (Some(0.25), 1));
    view.update(cx, |v, _| assert_eq!(v.running.count(), 1));

    // Cancel in the operation center: the engine stops before its next item.
    progress.2.cancel.store(true, Ordering::Relaxed);
    wait_until(cx, &view, "cancelled", |v| v.running.count() == 0);
    let finished = cx.update(|_, cx| {
        let job = OpCenter::jobs(cx).last().unwrap();
        (job.state.clone(), job.undo, job.elevate.is_some())
    });
    assert_eq!(
        finished,
        (JobState::Cancelled, None, false),
        "cancelled, nothing to undo"
    );
    view.update(cx, |v, _| {
        assert_eq!(
            v.notice.text.as_deref(),
            Some(&*t!("ops.cancelled", op = t!("op.recycle")))
        );
        assert_eq!(v.error, None);
    });

    // Run to the end, it is done, and there is still nothing to undo.
    *shell.elevate_gate.lock() = None;
    drop(release);
    view.update(cx, |v, cx| v.continue_elevated(again.clone(), cx));
    wait_until(cx, &view, "done", |v| {
        v.running.count() == 0 && elevated(&shell).len() == 2
    });
    let done = cx.update(|_, cx| {
        let job = OpCenter::jobs(cx).last().unwrap();
        (matches!(job.state, JobState::Done { .. }), job.undo)
    });
    assert_eq!(done, (true, None));
}

/// Failures permission doesn't fix (an item in use, gone, a path too long) offer only what they
/// offered before, and so does "access denied" where asking for permission can't help (Arke runs
/// as administrator already, or the place is on the network).
#[gpui::test]
fn other_failures_offer_no_administrator(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\pf");
    fs.insert_dir(dir_path, vec![file("busy.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    shell.elevation.store(true, Ordering::Relaxed);
    let busy = PathBuf::from(r"C:\pf\busy.txt");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pf");
    wait_until(cx, &view, "load", loaded(r"C:\pf"));
    let retry = FileOp::Delete {
        paths: vec![busy.clone()],
        recycle: true,
    };
    // Why it failed, whether asking for permission could help, and whether Retry is offered.
    let cases = [
        (FailReason::InUse, true, true),
        (FailReason::Gone, true, false),
        (FailReason::PathTooLong, true, false),
        // Asking for permission can't help here (already administrator, or on the network).
        (FailReason::AccessDenied, false, true),
    ];
    for (reason, can_elevate, retried) in cases {
        shell.elevation.store(can_elevate, Ordering::Relaxed);
        *shell.fail_delete.lock() = vec![(busy.clone(), reason, Vec::new())];
        view.update(cx, |v, _| {
            v.error = None;
            v.error_action = None;
        });
        cx.simulate_keystrokes("ctrl-a delete");
        wait_until(cx, &view, "failed", |v| {
            v.running.count() == 0 && v.error.is_some()
        });
        view.update(cx, |v, _| {
            let error = v.error.clone().unwrap();
            assert!(
                !error.contains(&*t!("elevate.needed")),
                "{reason:?}: {error}"
            );
            let expected = retried.then(|| ErrorAction::RetryOp(Box::new(retry.clone())));
            assert_eq!(v.error_action, expected, "{reason:?}");
        });
        let elevate = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().elevate.clone());
        assert_eq!(elevate, None, "{reason:?}");
    }
    assert!(elevated(&shell).is_empty());
}

/// Before a copy runs as administrator, where the engine would replace anything with an item's
/// name without asking, the names taken in the destination are asked about in the same dialog as
/// any copy: nothing runs until the user answers, Cancel runs nothing, and each answer reaches the
/// engine for the item in conflict (Keep both under a free name, Replace, Skip), while the free
/// item goes as it is.
#[gpui::test]
fn name_conflicts_are_settled_before_running_as_administrator(cx: &mut TestAppContext) {
    let at = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\src", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(
        r"C:\pf",
        vec![Entry::new("A.txt", EntryKind::File, 7, at, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    shell.elevation.store(true, Ordering::Relaxed);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    let (a, b) = (
        PathBuf::from(r"C:\src\a.txt"),
        PathBuf::from(r"C:\src\b.txt"),
    );
    let pf = PathBuf::from(r"C:\pf");
    let op = FileOp::Copy {
        sources: vec![a.clone(), b.clone()],
        dest: pf.clone(),
    };
    let ask = |cx: &mut VisualTestContext| {
        // Earlier runs stay recorded; what counts is that this one adds none before the answer.
        let before = elevated(&shell).len();
        view.update(cx, |v, cx| v.continue_elevated(op.clone(), cx));
        wait_until(cx, &view, "asks about the names", |v| {
            v.conflict_rows().is_some()
        });
        view.update(cx, |v, _| {
            assert_eq!(
                v.conflict_rows(),
                Some(vec![("a.txt".to_owned(), true, Choice::KeepBoth)])
            );
            let (title, body, _) = v.conflict_text().unwrap();
            assert_eq!(title, t!("conflict.title"));
            assert_eq!(body, t!("conflict.one", name = "a.txt", dest = "pf"));
        });
        assert_eq!(
            elevated(&shell).len(),
            before,
            "nothing runs before the answer"
        );
    };
    let placed = |source: &PathBuf, landing: Landing| Placed {
        source: source.clone(),
        folder: pf.clone(),
        landing,
    };

    ask(cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "cancelled", |v| v.running.count() == 0);
    assert!(elevated(&shell).is_empty(), "Cancel runs nothing");

    let settled = |cx: &mut VisualTestContext, count: usize| {
        wait_until(cx, &view, "runs as administrator", |v| {
            v.running.count() == 0 && elevated(&shell).len() == count
        });
        elevated(&shell).pop().unwrap()
    };
    // Enter: Keep both, the choice each item starts with.
    ask(cx);
    cx.simulate_keystrokes("enter");
    let both = settled(cx, 1);
    assert_eq!(both.op, op);
    assert_eq!(
        both.items,
        [
            placed(&a, Landing::Renamed("a (2).txt".into())),
            placed(&b, Landing::Free),
        ]
    );
    // Replace, by its key: on the file as the dialog listed it.
    ask(cx);
    cx.simulate_keystrokes("2 enter");
    let replace = settled(cx, 2);
    assert_eq!(
        replace.items,
        [placed(&a, Landing::Replaces), placed(&b, Landing::Free)]
    );
    assert_eq!(
        replace.replaced,
        [crate::shell::Seen {
            path: pf.join("a.txt"),
            size: 7,
            modified: at,
        }]
    );
    // Skip, by its button: only the free item goes.
    ask(cx);
    let skip = cx.debug_bounds("conflict-0-2").expect("Skip is drawn");
    cx.simulate_click(skip.center(), gpui::Modifiers::none());
    cx.simulate_keystrokes("enter");
    let skipped = settled(cx, 3);
    assert_eq!(
        skipped.op,
        FileOp::Copy {
            sources: vec![b.clone()],
            dest: pf.clone(),
        }
    );
    assert_eq!(skipped.items, [placed(&b, Landing::Free)]);
    assert!(shell.unsettled.lock().is_empty());
}

/// #575: a failure on several items shows a summary, and the toast and the operation center offer
/// the full list of every failed item behind it.
#[gpui::test]
fn a_failure_summary_offers_the_full_list(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\many");
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    fs.insert_dir(dir_path, names.iter().map(|n| file(n, 1)).collect());
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    for name in names {
        shell.fail_delete.lock().push((
            PathBuf::from(format!(r"C:\many\{name}")),
            FailReason::InUse,
            Vec::new(),
        ));
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\many");
    wait_until(cx, &view, "load", loaded(r"C:\many"));
    wait_watcher(&fs, dir_path);

    cx.simulate_keystrokes("ctrl-a delete");
    wait_until(cx, &view, "refused", |v| {
        v.running.count() == 0 && v.error.is_some()
    });
    cx.run_until_parked();
    // The toast names three of them; the list behind it has all five.
    let lines = view.update(cx, |v, _| {
        let (text, list) = v.error_failures.clone().expect("a list behind the summary");
        assert_eq!(Some(text), v.error);
        assert!(!list.open);
        list.lines
    });
    assert_eq!(lines.len(), names.len());
    for name in names {
        assert!(
            lines.iter().any(|l| l.contains(name)),
            "{name} in {lines:?}"
        );
    }
    assert!(
        cx.debug_bounds("toast-failures").is_none(),
        "closed at first"
    );
    let shown = cx.update(|_, cx| {
        OpCenter::jobs(cx)
            .last()
            .and_then(|job| job.failures.as_ref().map(|l| l.lines.len()))
    });
    assert_eq!(shown, Some(names.len()), "the operation center has it too");

    // Its button opens the list under the summary.
    let button = cx
        .debug_bounds("toast-error-action-0")
        .expect("the list's button comes first");
    cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("toast-failures").is_some(),
        "the list is open"
    );
}
