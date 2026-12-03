//! Tests of the index: shared helpers here, the tests by topic in the modules below.

use super::search::FORCE_FIRST_PASS;
use super::storage::MASK_BYTES;
use super::*;
use crate::fake::FakeFs;
use crate::index_query::{Clock, Query};
use crate::journal::Listed;

mod build;
mod overlay;
mod persist;
mod search;
mod sizes;
mod speed;
mod storage;
mod tree;

fn q(text: &str) -> Query {
    Query::parse(text, Clock::default())
}

/// Bytes `name` takes in the pool: char mask, length prefix, name, its pinyin spellings (count,
/// char mask, each with a length prefix) when it has Han characters, padding to 4.
fn entry_bytes(name: &str) -> usize {
    let prefixed = |s: &str| (if s.len() < 127 { 1 } else { 3 }) + s.len();
    let spellings = crate::pinyin::spellings(name);
    let spelled = if spellings.is_empty() {
        0
    } else {
        1 + MASK_BYTES + spellings.iter().map(|s| prefixed(s)).sum::<usize>()
    };
    (MASK_BYTES + prefixed(name) + spelled).div_ceil(4) * 4
}

/// Test helper: parse the query, then search.
fn find(index: &Index, text: &str, limit: usize, show_hidden: bool) -> Vec<IndexHit> {
    index.find(&q(text), limit, show_hidden, 3)
}

fn dir(name: &str) -> Entry {
    Entry::new(name, EntryKind::Dir, 0, None, 0)
}

fn file(name: &str) -> Entry {
    Entry::new(name, EntryKind::File, 1, None, 0)
}

fn sample() -> Index {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\",
        vec![dir("Users"), dir("$Recycle.Bin"), file("pagefile.sys")],
    );
    fs.insert_dir(r"C:\Users", vec![dir("me")]);
    fs.insert_dir(
        r"C:\Users\me",
        vec![
            dir("Documents"),
            dir("Pictures"),
            file("notes.txt"),
            Entry::new("secret.txt", EntryKind::File, 1, None, 0x2),
            Entry::new("link", EntryKind::Link { is_dir: true }, 0, None, 0),
        ],
    );
    fs.insert_dir(
        r"C:\Users\me\Documents",
        vec![file("季報告.pdf"), file("report.docx")],
    );
    fs.insert_dir(r"C:\Users\me\Pictures", vec![file("report-cover.png")]);
    fs.insert_dir(r"C:\$Recycle.Bin", vec![file("deleted-report.txt")]);
    fs.insert_dir(r"C:\Users\me\link", vec![file("inside-link.txt")]);
    let progress = BuildProgress::default();
    Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        4,
        &AtomicBool::new(false),
        &progress,
        &|| {},
        false,
    )
}

fn paths(hits: &[IndexHit]) -> Vec<String> {
    hits.iter().map(|h| h.path.display().to_string()).collect()
}

fn all_paths(index: &Index) -> Vec<String> {
    let mut out: Vec<String> = (0..index.len())
        .map(|i| index.path_of(i as u32).display().to_string())
        .collect();
    out.sort();
    out
}

/// One listing item (`parent` is a position in the listing).
fn listed(parent: u32, name: &str, attributes: u32, size: u64) -> Listed {
    Listed {
        parent,
        name: name.into(),
        attributes,
        size,
        mtime: 1_700_000_000,
        link: false,
    }
}

/// What a subfolder holds per the index: its items by relative path, and the folders the
/// index doesn't enter.
type Under<T> = (Vec<(String, T)>, Vec<String>);

/// [`Index::items_under`] collected: each item's relative path and entry, and the folders it
/// doesn't have.
fn collect_under(
    index: &Index,
    dir: &Path,
    overlay: &Overlay,
    show_hidden: bool,
    cancel: &AtomicBool,
) -> Option<Under<Entry>> {
    let mut items = Vec::new();
    let tree = index.items_under(dir, overlay, show_hidden, cancel, &mut |rel, entry| {
        items.push((rel.to_owned(), entry));
        std::ops::ControlFlow::Continue(())
    })?;
    Some((items, tree.unindexed))
}

/// Runs `f` with the first pass forced on or off ([`Index::first_pass_pays`] not asked).
fn forced_first_pass<T>(on: bool, f: impl FnOnce() -> T) -> T {
    FORCE_FIRST_PASS.set(Some(on));
    let out = f();
    FORCE_FIRST_PASS.set(None);
    out
}

/// Searches `index` twice: with the first pass over the distinct names, and item by item (the
/// narrowing path, given every id), and checks both give the same hits and matched ids.
fn same_both_ways(index: &Index, query: &Query, show_hidden: bool) -> Vec<IndexHit> {
    let all: Vec<u32> = (0..u32::try_from(index.len()).unwrap()).collect();
    let search = |within: Option<&[u32]>| {
        index.search(&Search {
            query,
            limit: 10_000,
            show_hidden,
            threads: 3,
            within,
            collect_matched: true,
            cancel: None,
        })
    };
    // The first pass even where it doesn't pay (a broad query), so it is checked everywhere.
    let two_pass = forced_first_pass(true, || search(None));
    let per_item = search(Some(&all));
    assert_eq!(two_pass.hits, per_item.hits, "{:?}", query.text);
    assert_eq!(two_pass.matched, per_item.matched, "{:?}", query.text);
    // A small limit keeps the best ones, in the same order (with a folder part a small limit
    // keeps fewer candidates, so it may differ: that's not about the passes).
    if !query.text.contains('\\') {
        let top = index.find(query, 5, show_hidden, 3);
        assert_eq!(top[..], two_pass.hits[..two_pass.hits.len().min(5)]);
    }
    two_pass.hits
}

/// An index of `n` files under one folder.
fn flat(n: u32) -> Index {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    for i in 0..n {
        index.push(root, &format!("report_{i:07}.txt"), 0, 1, 0);
    }
    index
}
