//! Tests of checkpoints: resuming from them, and how often they are written.

use super::*;

/// Checkpoints are saved periodically while running. If the journal overwrites the build-time
/// position while closed, the next start resumes from the checkpoint instead of rebuilding,
/// and earlier recorded changes are kept.
#[test]
fn checkpoints_avoid_rebuilding_after_the_journal_wraps() {
    let (dir, cache, _tmp) = temp_cache("checkpoint");
    let fs = FakeFs::new();
    let a = Path::new(r"C:\a");
    fs.insert_dir(
        a,
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(1);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc) && svc.status().live);
        fs.add_file(a, "new-report.txt", 1);
        journal.push(a.join("new-report.txt"), false);
        wait("followed new file", || found(&svc, "new-report").len() == 1);
        wait("checkpoint saved", || dir.join("index.checkpoint").exists());
        // Wait for it to write the latest position (checkpoints are spaced out by
        // CHECKPOINT_MAX_AGE).
        wait("checkpoint with the change", || svc.checkpoint_is_current());
    }
    // While closed: the journal wraps and the build-time position is gone.
    journal.forget_all();
    let walked = fs.read_dir_calls();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("cache loaded, journal resumed", || {
        ready(&svc) && svc.status().live
    });
    assert_eq!(fs.read_dir_calls(), walked, "no rewalk");
    assert_eq!(
        found(&svc, "new-report"),
        [r"C:\a\new-report.txt"],
        "checkpoint changes survive"
    );
    // Later changes are followed as usual.
    fs.add_file(a, "later-report.txt", 1);
    journal.push(a.join("later-report.txt"), false);
    wait("later changes", || found(&svc, "later-report").len() == 1);
    drop(svc);
}

/// With the journal: a merge saves an index that already holds the changes, a checkpoint for
/// it follows, and a restart after the journal wrapped picks both up without a rewalk.
#[test]
fn merged_changes_survive_a_restart() {
    let (_, cache, _tmp) = temp_cache("merge");
    let a = Path::new(r"C:\a");
    let fs = FakeFs::new();
    fs.insert_dir(
        a,
        vec![Entry::new("gone-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(9);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc) && svc.status().live);
        fs.remove(a, "gone-report.txt");
        journal.push(a.join("gone-report.txt"), false);
        for i in 0..=OVERLAY_MAX {
            let name = format!("new-report-{i}.txt");
            fs.add_file(a, &name, 1);
            journal.push(a.join(&name), false);
            wait("applied", || {
                svc.merges() > 0 || found(&svc, &name).len() == 1
            });
        }
        wait("merged", || svc.merges() == 1 && ready(&svc));
        wait("checkpoint for the merged index", || {
            svc.checkpoint_is_current()
        });
    }
    journal.forget_all();
    let walked = fs.read_dir_calls();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("resumed", || ready(&svc) && svc.status().live);
    assert_eq!(fs.read_dir_calls(), walked, "no rewalk");
    assert_eq!(svc.last_rebuild(), None);
    assert!(found(&svc, "gone-report").is_empty());
    assert_eq!(
        svc.search("new-report", Clock::default(), 100, false).len(),
        OVERLAY_MAX + 1
    );
    drop(svc);
}

/// Steady churn (a change every few ms, like a build running) no longer rewrites the
/// checkpoint at every tick: it is written once enough changed or the last one is old
/// enough, and the final state still makes it to disk.
#[test]
fn checkpoints_are_spaced_out_under_steady_churn() {
    let (_, cache, _tmp) = temp_cache("churn");
    let a = Path::new(r"C:\a");
    let fs = FakeFs::new();
    fs.insert_dir(
        a,
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    let journal = FakeJournal::new(4);
    let started;
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc) && svc.status().live);
        started = Instant::now();
        let mut i = 0;
        while started.elapsed() < Duration::from_millis(1600) {
            let name = format!("tmp-{}.obj", i % 15);
            fs.add_file(a, &name, i);
            journal.push(a.join(&name), false);
            i += 1;
            // Long enough for each change to be applied (checkpoints wait for that).
            std::thread::sleep(Duration::from_millis(30));
        }
        let ticks = started.elapsed().as_millis() / CHECKPOINT_EVERY.as_millis();
        let (writes, _) = svc.checkpoint_writes();
        // Before: one per tick that found the queue empty (over 10 here). Now: the first,
        // then one per `max_age` (about 4).
        assert!(
            writes <= 7,
            "{writes} checkpoints in {ticks} ticks under steady churn"
        );
        // The last changes still reach the disk soon after things calm down.
        fs.add_file(a, "last-report.txt", 1);
        journal.push(a.join("last-report.txt"), false);
        wait("final checkpoint", || svc.checkpoint_is_current());
    }
    // A restart after the journal wrapped resumes from that checkpoint: nothing rewalked,
    // nothing lost.
    journal.forget_all();
    let walked = fs.read_dir_calls();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("resumed", || ready(&svc) && svc.status().live);
    assert_eq!(fs.read_dir_calls(), walked, "no rewalk");
    assert_eq!(found(&svc, "last-report"), [r"C:\a\last-report.txt"]);
    assert_eq!(svc.last_rebuild(), None);
    drop(svc);
}

/// Write volume of checkpoints over a day on a busy developer disk, old rule against new.
/// Model from the field log: about 37 changes/s, rebuilt at 100k changes (every ~45 min), a
/// checkpoint costing ~100 bytes per recorded change.
#[test]
fn checkpoint_policy_cuts_daily_writes() {
    let tick = Duration::from_mins(2);
    let per_tick = 37 * 120;
    let simulate = |due: &dyn Fn(u64, Option<Duration>) -> bool| {
        let (mut overlay, mut bytes, mut since, mut changed) = (0u64, 0u64, None, 0u64);
        for _ in 0..(24 * 30) {
            overlay += per_tick;
            changed += per_tick;
            since = since.map(|s: Duration| s + tick);
            if overlay > 100_000 {
                // Rebuild: the overlay starts over.
                overlay = 0;
                changed = 0;
                continue;
            }
            if due(changed, since) {
                bytes += overlay * 100;
                changed = 0;
                since = Some(Duration::ZERO);
            }
        }
        bytes
    };
    let policy = CheckpointPolicy::DEFAULT;
    let before = simulate(&|_, _| true);
    let after = simulate(&|changes, age| policy.due(changes, true, age));
    // About 3.6 GB a day before, 0.8 GB after.
    assert!(
        after * 4 <= before,
        "before {} MB/day, after {} MB/day",
        before >> 20,
        after >> 20
    );
    assert!(policy.due(1, false, None), "first one in a run right away");
    assert!(!policy.due(0, false, Some(Duration::from_hours(5))));
    assert!(policy.due(policy.records, true, Some(Duration::ZERO)));
    assert!(!policy.due(1, true, Some(Duration::ZERO)));
    assert!(policy.due(1, true, Some(policy.max_age)));
    assert!(!policy.due(0, true, Some(policy.max_age)));
    assert!(policy.due(0, true, Some(policy.position_age)));
}
