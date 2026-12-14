//! Tests of queries: cancelling and narrowing.

use super::*;
use crate::index_query::NameMatch;
use crate::index_service::search::{can_narrow, can_store, refines};

/// A cancelled query returns nothing instead of partial results.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cancelled_searches_return_nothing() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(fs, opts(None), || {});
    wait("built", || ready(&svc));
    let run = |cancel: bool| {
        svc.search_until(
            "report",
            Clock::default(),
            NameMatch::Any,
            10,
            false,
            &AtomicBool::new(cancel),
        )
        .map(|hits| hits.len())
    };
    assert_eq!(run(false), Some(1));
    assert_eq!(run(true), None);
}

/// Narrowing while typing (#396): a similar search never searches within an exact one's
/// matches (that would miss names with the letters spread out), while an exact search can
/// search within a similar one's (it keeps every fuzzy match, exact names included).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn similar_searches_dont_narrow_from_exact_ones() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![
            Entry::new("report.txt", EntryKind::File, 1, None, 0),
            Entry::new("r_e_p_o_r_t.txt", EntryKind::File, 1, None, 0),
        ],
    );
    let svc = IndexService::start(fs, opts(None), || {});
    wait("built", || ready(&svc));
    let run = |input: &str, names: NameMatch| {
        let cancel = AtomicBool::new(false);
        let hits = svc.search_until(input, Clock::default(), names, 10, false, &cancel);
        let mut found: Vec<String> = hits
            .unwrap_or_default()
            .iter()
            .filter_map(|h| Some(h.path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        found.sort();
        found
    };
    assert_eq!(run("repo", NameMatch::Exact), ["report.txt"]);
    assert_eq!(run("report", NameMatch::Similar), ["r_e_p_o_r_t.txt"]);
    assert_eq!(run("report.", NameMatch::Exact), ["report.txt"]);
    assert_eq!(run("report.t", NameMatch::Similar), ["r_e_p_o_r_t.txt"]);
}

#[test]
fn narrowing_only_follows_plain_extensions() {
    assert!(refines("car", "carg"));
    assert!(refines("car ", "car go"));
    assert!(!refines("carg", "car"));
    assert!(!refines("", "a"));
    assert!(!can_store("ca"), "too short");
    assert!(!can_store("cargo t"), "last term too short");
    assert!(can_store("cargo toml"));
    assert!(can_narrow("cargo t"), "can search within cargo results");
    assert!(!can_narrow("ext:rs"));
    assert!(!can_narrow(r"src\main"));
    assert!(!can_narrow("!test"));
}
