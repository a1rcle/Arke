//! Tests of following the change journal, across restarts and gaps.

use super::*;
use crate::index_service::journal::gap_wait;

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn journal_catches_up_on_changes_made_while_closed() {
    let (_, cache, _tmp) = temp_cache("catchup");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(7);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc));
        wait("journal caught up", || svc.status().live);
        assert_eq!(fs.watcher_count(Path::new(r"C:\")), 0, "journal, no watch");
    }
    // While Arke is closed: add one, delete one, move a folder in.
    fs.add_file(me, "new-report.md", 1);
    journal.push(me.join("new-report.md"), false);
    fs.remove(me, "report.docx");
    journal.push(me.join("report.docx"), false);
    fs.insert_dir(
        me.join("moved"),
        vec![Entry::new("inner-report.txt", EntryKind::File, 1, None, 0)],
    );
    journal.push(me.join("moved"), true);

    let calls = fs.read_dir_calls();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("offline changes replayed", || {
        let f = found(&svc, "report");
        f.iter().any(|p| p.ends_with("new-report.md"))
            && f.iter().any(|p| p.ends_with("inner-report.txt"))
            && !f.iter().any(|p| p.ends_with("report.docx"))
    });
    assert!(svc.status().live);
    assert_eq!(
        fs.read_dir_calls() - calls,
        1,
        "only the moved-in folder was listed, no rewalk"
    );

    // While running: the journal delivers live.
    fs.add_file(me, "live-report.txt", 1);
    journal.push(me.join("live-report.txt"), false);
    wait("live change", || found(&svc, "live-report").len() == 1);
    drop(svc);
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn journal_gaps_trigger_a_rebuild() {
    let (_, cache, _tmp) = temp_cache("gap");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(1);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc));
    }
    // Journal recreated while closed (new ID): saved position doesn't connect, so rebuild.
    journal.recreate(2);
    fs.add_file(Path::new(r"C:\a"), "unlogged-report.txt", 1);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("found after rebuild", || found(&svc, "unlogged").len() == 1);
    wait("following new journal", || svc.status().live);

    // Journal cleared while running: rebuild too.
    let calls = journal.follow_calls();
    fs.add_file(Path::new(r"C:\a"), "second-report.txt", 1);
    journal.recreate(3);
    wait("second rebuild", || found(&svc, "second-report").len() == 1);
    wait("journal refollowed", || journal.follow_calls() > calls);
    drop(svc);
}

/// #343: the index service going away (stopped, updated) isn't a journal gap. Following
/// starts again from the last position, which still gets the changes made meanwhile, and
/// nothing is walked again.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_service_going_away_is_followed_again_not_rebuilt() {
    let (_, cache, _tmp) = temp_cache("refollow");
    let fs = FakeFs::new();
    let a = Path::new(r"C:\a");
    fs.insert_dir(
        a,
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(1);
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("first build", || ready(&svc) && svc.status().live);
    let walked = fs.read_dir_calls();
    let calls = journal.follow_calls();
    let rebuilds = svc.rebuilds();

    journal.disconnect();
    // Changed while the service is away: still in the journal.
    fs.add_file(a, "meanwhile-report.txt", 1);
    journal.push(a.join("meanwhile-report.txt"), false);
    wait("followed again", || journal.follow_calls() > calls);
    wait("the change made meanwhile", || {
        found(&svc, "meanwhile-report").len() == 1
    });
    wait("live again", || svc.status().live);
    assert_eq!(fs.read_dir_calls(), walked, "nothing walked again");
    assert_eq!(svc.rebuilds(), rebuilds, "no rebuild");
    drop(svc);
}

/// Journal gaps that keep coming back wait longer each time, up to a limit.
#[test]
fn repeated_journal_gaps_wait_longer() {
    assert_eq!(gap_wait(0), GAP_FIRST_DELAY);
    assert_eq!(gap_wait(1), GAP_BACKOFF);
    assert_eq!(gap_wait(2), GAP_BACKOFF * 2);
    assert_eq!(gap_wait(3), GAP_BACKOFF * 4);
    assert_eq!(gap_wait(50), GAP_BACKOFF_MAX);
}
