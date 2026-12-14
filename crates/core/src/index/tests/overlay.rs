//! Tests of the overlay and of merging it into the index.

use super::*;
use crate::fake::FakeFs;
use crate::fs::Fs;

/// Records folded into the index are dropped with the room they took.
#[test]
fn a_pruned_overlay_gives_its_room_back() {
    let mut overlay = Overlay::default();
    let seen = Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 1,
        modified: 0,
    };
    for i in 0..20_000 {
        overlay.record(PathBuf::from(format!(r"C:\build\out{i}.o")), Some(seen));
        overlay.record(PathBuf::from(format!(r"C:\old\gone{i}.o")), None);
    }
    let seq = overlay.seq();
    overlay.record(PathBuf::from(r"C:\later.txt"), Some(seen));
    overlay.prune_merged(seq, &[]);
    assert_eq!(overlay.len(), 1);
    assert!(
        overlay.added.capacity() < 100 && overlay.removed.capacity() < 100,
        "{} / {}",
        overlay.added.capacity(),
        overlay.removed.capacity()
    );
}

/// Files added after the build that score the same come back in the same order every time,
/// and the same ones survive the limit: shorter names first, then by path, like the index.
#[test]
fn overlay_ties_keep_a_fixed_order() {
    let file = Some(Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 5,
        modified: 0,
    });
    let names: Vec<String> = (0..40)
        .map(|i| format!(r"C:\new\report-{i:02}.md"))
        .chain([r"C:\new\z\report.md".to_owned()])
        .collect();
    let build = |order: &mut dyn Iterator<Item = &String>| {
        let mut overlay = Overlay::default();
        for name in order {
            overlay.record(PathBuf::from(name), file);
        }
        paths(&overlay.apply(Vec::new(), &q("report"), 10, false))
    };
    let forward = build(&mut names.iter());
    let backward = build(&mut names.iter().rev());
    assert_eq!(forward, backward);
    // The shortest name wins the tie; the rest follow by path.
    assert_eq!(forward[0], r"C:\new\z\report.md");
    let mut expected = names[..9].to_vec();
    expected.sort();
    assert_eq!(forward[1..], expected[..]);
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn overlay_adds_and_removes_after_the_build() {
    let index = sample();
    let file = Some(Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 5,
        modified: 0,
    });
    let mut overlay = Overlay::default();
    overlay.record(PathBuf::from(r"C:\Users\me\new-report.md"), file);
    overlay.record(PathBuf::from(r"C:\Users\me\Documents\report.docx"), None);
    let found = paths(&overlay.apply(find(&index, "report", 50, false), &q("report"), 50, false));
    assert!(found.contains(&r"C:\Users\me\new-report.md".to_string()));
    assert!(!found.contains(&r"C:\Users\me\Documents\report.docx".to_string()));
    // Back again: no longer removed, and not duplicated.
    overlay.record(PathBuf::from(r"C:\Users\me\Documents\report.docx"), file);
    let found = paths(&overlay.apply(find(&index, "report", 50, false), &q("report"), 50, false));
    assert_eq!(
        found
            .iter()
            .filter(|p| p.ends_with(r"Documents\report.docx"))
            .count(),
        1
    );
    // Folder gone: everything under it is gone.
    overlay.record(PathBuf::from(r"C:\Users\me\Pictures"), None);
    let found = paths(&overlay.apply(find(&index, "cover", 50, false), &q("cover"), 50, false));
    assert!(found.is_empty(), "{found:?}");
    // The folder condition applies to added items too.
    let found = paths(&overlay.apply(Vec::new(), &q(r"me\new"), 50, false));
    assert_eq!(found, [r"C:\Users\me\new-report.md"]);
    assert!(
        overlay
            .apply(Vec::new(), &q(r"docs\new"), 50, false)
            .is_empty()
    );
    // Rebuild finished: records from before it started are dropped.
    let at = overlay.seq();
    overlay.record(PathBuf::from(r"C:\later.txt"), file);
    overlay.prune_before(at);
    assert_eq!(overlay.len(), 1);
}

/// Folding the overlay into the index gives what a fresh walk would: new files and moved-in
/// folders appear, deleted files and folders (and everything below) go, changed files get
/// their new size, a case-only rename takes the new name. Records whose folder isn't indexed
/// stay in the overlay.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn merging_the_overlay_matches_a_fresh_walk() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\docs",
        vec![file("a.txt"), file("b.txt"), file("Case.md")],
    );
    fs.insert_dir(r"C:\old\deep", vec![file("y.txt")]);
    fs.add_file(Path::new(r"C:\old"), "x.txt", 1);
    fs.insert_dir(r"C:\proj\node_modules", vec![file("lib.js")]);
    let walk = |fs: &FakeFs| {
        Index::build(
            fs,
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        )
    };
    let base = walk(&fs);
    let mut overlay = Overlay::default();
    // As the index service records a change: an item found under another spelling (the
    // case changed) leaves the old one and goes in under its own.
    let mut record = |path: &str, fs: &FakeFs| {
        let mut path = PathBuf::from(path);
        if let Some(listed) = fs.listed_name(&path) {
            overlay.record(path.clone(), None);
            path.set_file_name(listed);
        }
        let seen = fs.stat(&path).ok().map(|e| Seen::of(&e));
        overlay.record(path, seen);
    };
    // A file inside a folder recorded before the folder was deleted: gone with it.
    record(r"C:\old\deep\y.txt", &fs);
    fs.remove(Path::new(r"C:\"), "old");
    record(r"C:\old", &fs);
    fs.add_file(Path::new(r"C:\docs"), "c.txt", 7);
    record(r"C:\docs\c.txt", &fs);
    fs.remove(Path::new(r"C:\docs"), "a.txt");
    record(r"C:\docs\a.txt", &fs);
    fs.add_file(Path::new(r"C:\docs"), "b.txt", 99);
    record(r"C:\docs\b.txt", &fs);
    fs.remove(Path::new(r"C:\docs"), "Case.md");
    fs.add_file(Path::new(r"C:\docs"), "case.md", 1);
    record(r"C:\docs\Case.md", &fs);
    record(r"C:\docs\case.md", &fs);
    // Moved in: the folder and its contents (as record_tree does), deepest last.
    fs.insert_dir(r"C:\moved\sub", vec![file("deep-report.txt")]);
    fs.add_file(Path::new(r"C:\moved"), "report.txt", 3);
    for p in [
        r"C:\moved",
        r"C:\moved\report.txt",
        r"C:\moved\sub",
        r"C:\moved\sub\deep-report.txt",
    ] {
        record(p, &fs);
    }
    // Inside a folder the index skips: can't be placed.
    fs.add_file(Path::new(r"C:\proj\node_modules"), "new.js", 1);
    record(r"C:\proj\node_modules\new.js", &fs);

    let merged = base
        .merged(
            &overlay,
            &BuildRules {
                skip_build_dirs: true,
                ..BuildRules::default()
            },
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(
        merged.unplaced,
        [PathBuf::from(r"C:\proj\node_modules\new.js")]
    );
    let fresh = walk(&fs);
    assert_eq!(all_paths(&merged.index), all_paths(&fresh));
    let sizes = |index: &Index| {
        let mut v: Vec<(String, u64)> = (0..index.len())
            .map(|i| (index.path_of(i as u32).display().to_string(), index.size(i)))
            .collect();
        v.sort();
        v
    };
    assert_eq!(sizes(&merged.index), sizes(&fresh));
    assert!(merged.index.built_at > base.built_at, "sorts as newer");
    // Still searchable, and parents still come before children (folder sizes rely on it).
    assert_eq!(
        paths(&find(&merged.index, "deep-report", 5, false)),
        [r"C:\moved\sub\deep-report.txt"]
    );
    for (i, node) in merged.index.nodes.iter().enumerate() {
        assert!(node.parent() == NO_PARENT || (node.parent() as usize) < i);
    }
    // Round trip through the saved format.
    let mut bytes = Vec::new();
    merged.index.write_to(&mut bytes).unwrap();
    let back = Index::read_from(&mut bytes.as_slice()).unwrap();
    assert_eq!(all_paths(&back), all_paths(&fresh));
    // Records it couldn't place stay; the rest go.
    overlay.prune_merged(overlay.seq(), &merged.unplaced);
    assert_eq!(overlay.len(), 1);
}
