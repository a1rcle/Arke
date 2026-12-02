//! Name conflicts of a copy or move, settled in Arke before anything runs, the way File Explorer
//! settles them, so Windows' "Replace or Skip Files" dialog never appears.
//!
//! - [`scan`] reads, on the job's background thread, what is in the destination: an item that
//!   meets a folder of its name and is a folder too merges into it without a question, and the
//!   names inside are checked the same way, at any depth. Every other item whose name is taken is
//!   a [`Conflict`]: a file against a file can be kept as both, replaced or skipped; a file
//!   against a folder (or anything with a link) only kept as both or skipped. A copy into the
//!   item's own folder keeps both without asking; a move into it has nothing to do.
//! - The user answers in one dialog for the whole operation (`conflict_dialog.rs`), one
//!   [`Choice`] per conflict, and [`settle`] turns the answers into a [`SettledOp`]: where every
//!   item lands. A folder that merges is never handed to the copy engine itself, only its items,
//!   each into the folder of the same name, so each one lands as it was decided.
//! - The platform layer refuses any target taken by something other than the files the user
//!   chose to replace, as they were listed ([`crate::shell::Seen`]): what appears or changes after
//!   the scan is reported, never written over.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use arke_core::fs::Fs;
use arke_core::path::compare_key;
use arke_core::{Entry, EntryKind};

use super::AppEvent;
use crate::shell::{FileOp, Landing, OpOutcome, OpProgress, Placed, Seen, SettledOp};

/// What the user chose for one conflicting item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// It lands under a free name ("a (2).txt"), beside what is there.
    KeepBoth,
    /// It replaces the file of its name.
    Replace,
    /// It stays where it is.
    Skip,
}

impl Choice {
    /// The choices in the order the dialog shows them.
    pub(crate) const ALL: [Self; 3] = [Self::KeepBoth, Self::Replace, Self::Skip];
}

/// One side of a conflict, as listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Side {
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
}

impl Side {
    fn of(entry: &Entry) -> Self {
        Self {
            is_dir: entry.is_dir_like(),
            size: entry.size,
            modified: entry.modified,
        }
    }

    /// An item that couldn't be read: shown as a file with nothing known about it.
    const UNKNOWN: Self = Self {
        is_dir: false,
        size: 0,
        modified: None,
    };
}

/// An item whose name is taken where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conflict {
    /// The item being copied or moved.
    pub(crate) source: PathBuf,
    /// Its place from the destination: its name, or `Docs\a.txt` inside a folder that merges.
    pub(crate) rel: Arc<str>,
    /// The item being copied or moved, and what has its name there.
    pub(crate) incoming: Side,
    pub(crate) existing: Side,
    /// Both are files, so the item may replace what is there. A file against a folder, a link,
    /// or another item of the same operation can only be kept as both or skipped.
    pub(crate) replaceable: bool,
}

impl Conflict {
    /// Whether `choice` can be made for it.
    pub(crate) fn allows(&self, choice: Choice) -> bool {
        choice != Choice::Replace || self.replaceable
    }

    /// Which side is newer: `Some(true)` the item being copied or moved, `Some(false)` what is
    /// there, `None` when they are as old or either time is unknown.
    pub(crate) fn incoming_newer(&self) -> Option<bool> {
        let (incoming, existing) = (self.incoming.modified?, self.existing.modified?);
        (incoming != existing).then_some(incoming > existing)
    }
}

/// Where one item of the operation goes, as the scan found it.
#[derive(Clone, Debug)]
enum Node {
    /// Into `folder` under its own name, which nothing there has.
    Free { source: PathBuf, folder: PathBuf },
    /// A copy into its own folder, beside itself.
    Duplicate { source: PathBuf, folder: PathBuf },
    /// Its name is taken in `folder`: conflict `ix`, settled by the user's choice.
    Asked { ix: usize, folder: PathBuf },
    /// A folder that meets a folder of its name: its items go into that folder.
    Merge {
        source: PathBuf,
        children: Vec<Self>,
    },
}

/// What a copy or move meets in its destination ([`scan`]).
#[derive(Debug)]
pub(crate) struct Scan {
    /// The operation as asked.
    pub(crate) op: FileOp,
    nodes: Vec<Node>,
    /// The items whose names are taken, in the order found.
    pub(crate) conflicts: Vec<Conflict>,
    /// Some folder merges into a folder of the same name.
    pub(crate) merges: bool,
    /// The names in each folder items land in (by [`compare_key`]), lowercased: what is there
    /// and what the operation puts there under the items' own names.
    taken: HashMap<String, HashSet<String>>,
}

/// The names in `folder`, lowercased, with their entries; `None` when it can't be read.
fn listing(fs: &dyn Fs, folder: &Path) -> Option<HashMap<String, Entry>> {
    let entries = fs.read_dir(folder).ok()?;
    let mut out = HashMap::new();
    for entry in entries {
        let entry = entry.ok()?;
        out.insert(entry.name.to_lowercase(), entry);
    }
    Some(out)
}

/// The items of `folder`, in name order; `None` when it can't be read.
fn items(fs: &dyn Fs, folder: &Path) -> Option<Vec<Entry>> {
    let mut entries: Vec<Entry> = fs
        .read_dir(folder)
        .ok()?
        .collect::<std::io::Result<_>>()
        .ok()?;
    entries.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    Some(entries)
}

/// Whether two items of the same name merge: both are plain folders (a link is never merged into
/// or followed).
fn merges(incoming: &Entry, existing: &Entry) -> bool {
    incoming.kind == EntryKind::Dir && existing.kind == EntryKind::Dir
}

/// The scan in progress.
struct Scanner<'a> {
    fs: &'a dyn Fs,
    cancel: &'a AtomicBool,
    conflicts: Vec<Conflict>,
    merges: bool,
    taken: HashMap<String, HashSet<String>>,
}

impl Scanner<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Notes a conflict and returns its node.
    fn ask(&mut self, conflict: Conflict, folder: &Path) -> Node {
        self.conflicts.push(conflict);
        Node::Asked {
            ix: self.conflicts.len() - 1,
            folder: folder.to_path_buf(),
        }
    }

    /// `name` is put into `folder` under its own name.
    fn take(&mut self, folder: &Path, name: &str) {
        self.taken
            .entry(compare_key(folder))
            .or_default()
            .insert(name.to_lowercase());
    }

    /// Where `incoming`, the item `source` with its path `rel` from the destination, goes in
    /// `folder`, which holds `existing` of the same name. `None` when cancelled.
    fn meet(
        &mut self,
        source: &Path,
        rel: &str,
        incoming: &Entry,
        existing: &Entry,
        folder: &Path,
    ) -> Option<Node> {
        if merges(incoming, existing) {
            let target = folder.join(&*existing.name);
            // Both folders must be read to know what meets what inside; one that can't be read
            // is asked about as a whole instead (kept as both or skipped).
            if let (Some(there), Some(inside)) = (listing(self.fs, &target), items(self.fs, source))
            {
                self.merges = true;
                let children = self.merge(source, &target, rel, &there, &inside)?;
                return Some(Node::Merge {
                    source: source.to_path_buf(),
                    children,
                });
            }
        }
        let (incoming, existing) = (Side::of(incoming), Side::of(existing));
        let conflict = Conflict {
            source: source.to_path_buf(),
            rel: Arc::from(rel),
            incoming,
            existing,
            // Replacing is allowed only while the file there is the one listed, which takes
            // knowing when it was last written.
            replaceable: !incoming.is_dir && !existing.is_dir && existing.modified.is_some(),
        };
        Some(self.ask(conflict, folder))
    }

    /// The items of the folder `source` (listed as `inside`) going into the folder `target` of
    /// the same name (holding `there`). `None` when cancelled.
    fn merge(
        &mut self,
        source: &Path,
        target: &Path,
        rel: &str,
        there: &HashMap<String, Entry>,
        inside: &[Entry],
    ) -> Option<Vec<Node>> {
        self.taken
            .entry(compare_key(target))
            .or_default()
            .extend(there.keys().cloned());
        let mut nodes = Vec::with_capacity(inside.len());
        for entry in inside {
            if self.cancelled() {
                return None;
            }
            let child = source.join(&*entry.name);
            let child_rel = Path::new(rel).join(&*entry.name);
            let child_rel = child_rel.to_string_lossy();
            match there.get(&entry.name.to_lowercase()) {
                None => {
                    self.take(target, &entry.name);
                    nodes.push(Node::Free {
                        source: child,
                        folder: target.to_path_buf(),
                    });
                }
                Some(existing) => {
                    nodes.push(self.meet(&child, &child_rel, entry, existing, target)?);
                }
            }
        }
        Some(nodes)
    }
}

/// Reads what `op` (a copy or move) meets in its destination, at every depth where folders
/// merge. Background thread: it lists folders. `None` when `cancel` was set meanwhile. A
/// destination that can't be read counts as empty: whatever turns out to be taken there is
/// refused when the operation runs, never replaced.
pub(crate) fn scan(fs: &dyn Fs, op: &FileOp, cancel: &AtomicBool) -> Option<Scan> {
    let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = op else {
        return Some(Scan {
            op: op.clone(),
            nodes: Vec::new(),
            conflicts: Vec::new(),
            merges: false,
            taken: HashMap::new(),
        });
    };
    let is_copy = matches!(op, FileOp::Copy { .. });
    let home = compare_key(dest);
    let there = listing(fs, dest).unwrap_or_default();
    let mut scanner = Scanner {
        fs,
        cancel,
        conflicts: Vec::new(),
        merges: false,
        taken: HashMap::from([(home.clone(), there.keys().cloned().collect())]),
    };
    // What earlier items of this operation put into the destination, by name.
    let mut given: HashMap<String, Side> = HashMap::new();
    let mut nodes = Vec::new();
    for source in sources {
        if scanner.cancelled() {
            return None;
        }
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let own = source.parent().is_some_and(|p| compare_key(p) == home);
        if own {
            // Into its own folder: a copy keeps both, a move has nothing to do.
            if is_copy {
                nodes.push(Node::Duplicate {
                    source: source.clone(),
                    folder: dest.clone(),
                });
            }
            continue;
        }
        let entry = fs.stat(source).ok();
        let side = entry.as_ref().map_or(Side::UNKNOWN, Side::of);
        let lower = name.to_lowercase();
        if let Some(earlier) = given.get(&lower).copied() {
            // Another item of this operation takes the name first.
            let conflict = Conflict {
                source: source.clone(),
                rel: Arc::from(name.as_str()),
                incoming: side,
                existing: earlier,
                replaceable: false,
            };
            nodes.push(scanner.ask(conflict, dest));
            continue;
        }
        given.insert(lower.clone(), side);
        match (there.get(&lower), &entry) {
            (None, _) => {
                scanner.take(dest, &name);
                nodes.push(Node::Free {
                    source: source.clone(),
                    folder: dest.clone(),
                });
            }
            (Some(existing), Some(entry)) => {
                nodes.push(scanner.meet(source, &name, entry, existing, dest)?);
            }
            // The item can't be read: asked about as a whole, kept as both or skipped.
            (Some(existing), None) => {
                let conflict = Conflict {
                    source: source.clone(),
                    rel: Arc::from(name.as_str()),
                    incoming: side,
                    existing: Side::of(existing),
                    replaceable: false,
                };
                nodes.push(scanner.ask(conflict, dest));
            }
        }
    }
    Some(Scan {
        op: op.clone(),
        nodes,
        conflicts: scanner.conflicts,
        merges: scanner.merges,
        taken: scanner.taken,
    })
}

/// Where every item of the scanned operation lands with `choices` (one per conflict, in order;
/// a missing one, or one a conflict doesn't allow, is Keep both). Keep both names are free in
/// their folder and unique across the operation. `None` when nothing is left to do (everything
/// skipped, or a move into its own folder).
pub(crate) fn settle(scan: &Scan, choices: &[Choice]) -> Option<SettledOp> {
    let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = &scan.op else {
        return Some(SettledOp::plain(scan.op.clone()));
    };
    let mut settling = Settling {
        scan,
        choices,
        is_move: matches!(scan.op, FileOp::Move { .. }),
        taken: scan.taken.clone(),
        items: Vec::new(),
        replaced: Vec::new(),
        emptied: Vec::new(),
    };
    // The top-level items that go anywhere, for the operation's own list of sources.
    let mut kept: HashSet<String> = HashSet::new();
    for node in &scan.nodes {
        if let Some(source) = settling.place(node) {
            kept.insert(compare_key(source));
        }
    }
    if settling.items.is_empty() {
        return None;
    }
    let sources: Vec<PathBuf> = sources
        .iter()
        .filter(|s| kept.contains(&compare_key(s)))
        .cloned()
        .collect();
    let dest = dest.clone();
    let op = if settling.is_move {
        FileOp::Move { sources, dest }
    } else {
        FileOp::Copy { sources, dest }
    };
    Some(SettledOp {
        op,
        items: settling.items,
        replaced: settling.replaced,
        emptied: settling.emptied,
        drop_properties: false,
    })
}

/// [`settle`] in progress.
struct Settling<'a> {
    scan: &'a Scan,
    choices: &'a [Choice],
    is_move: bool,
    taken: HashMap<String, HashSet<String>>,
    items: Vec<Placed>,
    replaced: Vec<Seen>,
    emptied: Vec<PathBuf>,
}

impl<'a> Settling<'a> {
    /// Places `node` and what is inside it; returns its source unless it was skipped.
    fn place(&mut self, node: &'a Node) -> Option<&'a Path> {
        let scan: &'a Scan = self.scan;
        let placed = |source: &Path, folder: &Path, landing: Landing| Placed {
            source: source.to_path_buf(),
            folder: folder.to_path_buf(),
            landing,
        };
        match node {
            Node::Free { source, folder } => {
                self.items.push(placed(source, folder, Landing::Free));
                Some(source.as_path())
            }
            Node::Duplicate { source, folder } => {
                self.items.push(placed(source, folder, Landing::Duplicate));
                Some(source.as_path())
            }
            Node::Asked { ix, folder } => {
                let conflict = scan.conflicts.get(*ix)?;
                let choice = self
                    .choices
                    .get(*ix)
                    .copied()
                    .filter(|c| conflict.allows(*c))
                    .unwrap_or(Choice::KeepBoth);
                let source = conflict.source.as_path();
                let name = source.file_name()?.to_string_lossy().into_owned();
                match choice {
                    Choice::Skip => return None,
                    Choice::KeepBoth => {
                        let names = self.taken.entry(compare_key(folder)).or_default();
                        let free =
                            crate::remote_shell::free_name(&name, conflict.incoming.is_dir, names);
                        names.insert(free.to_lowercase());
                        self.items
                            .push(placed(source, folder, Landing::Renamed(free)));
                    }
                    Choice::Replace => {
                        self.items.push(placed(source, folder, Landing::Replaces));
                        self.replaced.push(Seen {
                            path: folder.join(&name),
                            size: conflict.existing.size,
                            modified: conflict.existing.modified,
                        });
                    }
                }
                Some(source)
            }
            Node::Merge { source, children } => {
                for child in children {
                    self.place(child);
                }
                if self.is_move {
                    // After its items: the deepest folders come first.
                    self.emptied.push(source.clone());
                }
                Some(source.as_path())
            }
        }
    }
}

/// What a job asks the user about the names taken in its destination (`AppEvent::ConflictAsk`),
/// and where the answer goes: the choices, or `None` for Cancel.
pub(crate) struct Ask {
    pub(crate) scan: Arc<Scan>,
    /// The job's progress: its Cancel in the operation center closes the dialog too.
    pub(crate) progress: Arc<OpProgress>,
    pub(crate) reply: flume::Sender<Option<Vec<Choice>>>,
}

/// How often a job waiting for the user's answer looks at its Cancel.
const ANSWER_POLL: Duration = Duration::from_millis(50);

/// Settles the name conflicts of `op` (a copy or move) before it runs, on the job's own thread:
/// reads the destination (the job's progress says it is checking), and when names are taken,
/// asks the user through `ask` and waits for the answer. `Err` when the user or the job's Cancel
/// stopped it; `Ok(None)` when nothing is left to do. Background thread.
pub(crate) fn settle_with_user(
    op: &FileOp,
    fs: &dyn Fs,
    progress: &Arc<OpProgress>,
    ask: &flume::Sender<AppEvent>,
) -> Result<Option<SettledOp>, OpOutcome> {
    progress.checking.store(true, Ordering::Relaxed);
    let started = std::time::Instant::now();
    let scanned = scan(fs, op, &progress.cancel);
    progress.checking.store(false, Ordering::Relaxed);
    let scan = Arc::new(scanned.ok_or(OpOutcome::Cancelled)?);
    log::info!(
        "{} name conflicts found in {:?}",
        scan.conflicts.len(),
        started.elapsed()
    );
    if scan.conflicts.is_empty() {
        return Ok(settle(&scan, &[]));
    }
    let (reply, answer) = flume::bounded(1);
    progress.asking.store(true, Ordering::Relaxed);
    let sent = ask.send(AppEvent::ConflictAsk(Box::new(Ask {
        scan: Arc::clone(&scan),
        progress: Arc::clone(progress),
        reply,
    })));
    let choices = if sent.is_err() {
        // The tab is gone: nobody can answer.
        None
    } else {
        loop {
            match answer.recv_timeout(ANSWER_POLL) {
                Ok(choices) => break choices,
                Err(flume::RecvTimeoutError::Timeout)
                    if !progress.cancel.load(Ordering::Relaxed) => {}
                // Cancelled in the operation center, or the dialog went away unanswered.
                Err(_) => break None,
            }
        }
    };
    progress.asking.store(false, Ordering::Relaxed);
    let choices = choices.ok_or(OpOutcome::Cancelled)?;
    Ok(settle(&scan, &choices))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::fake::FakeFs;

    fn file(name: &str, size: u64, at: u64) -> Entry {
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
        Entry::new(name, EntryKind::File, size, Some(modified), 0)
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, None, 0)
    }

    fn copy(sources: &[&str], dest: &str) -> FileOp {
        FileOp::Copy {
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    fn moving(sources: &[&str], dest: &str) -> FileOp {
        FileOp::Move {
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    fn scanned(fs: &FakeFs, op: &FileOp) -> Scan {
        scan(fs, op, &AtomicBool::new(false)).unwrap()
    }

    fn placed(source: &str, folder: &str, landing: Landing) -> Placed {
        Placed {
            source: PathBuf::from(source),
            folder: PathBuf::from(folder),
            landing,
        }
    }

    fn rels(scan: &Scan) -> Vec<&str> {
        scan.conflicts.iter().map(|c| &*c.rel).collect()
    }

    /// Two folders: `src` with a file, a file in conflict, a folder that merges (with a file in
    /// conflict two levels down, one free, and a file against a folder) and a file against a
    /// folder; `dst` with what they meet.
    fn tree() -> Arc<FakeFs> {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\src",
            vec![
                file("free.txt", 1, 10),
                file("a.txt", 5, 20),
                dir("Docs"),
                file("Report", 3, 10),
            ],
        );
        fs.insert_dir(
            r"C:\src\Docs",
            vec![dir("sub"), file("new.txt", 1, 10), file("pics", 1, 10)],
        );
        fs.insert_dir(r"C:\src\Docs\sub", vec![file("deep.txt", 9, 30)]);
        fs.insert_dir(
            r"C:\dst",
            vec![
                file("A.TXT", 4, 10),
                dir("docs"),
                dir("Report"),
                file("a (2).txt", 1, 1),
            ],
        );
        fs.insert_dir(r"C:\dst\docs", vec![dir("Sub"), dir("pics")]);
        fs.insert_dir(r"C:\dst\docs\Sub", vec![file("deep.txt", 9, 10)]);
        fs
    }

    /// A folder meeting a folder of its name merges without a question, and what meets inside it
    /// is asked about at any depth with its path; a file against a folder can't be replaced;
    /// free items aren't asked about.
    #[test]
    fn folders_merge_and_conflicts_inside_them_are_asked() {
        let fs = tree();
        let op = copy(
            &[
                r"C:\src\free.txt",
                r"C:\src\a.txt",
                r"C:\src\Docs",
                r"C:\src\Report",
            ],
            r"C:\dst",
        );
        let scan = scanned(&fs, &op);
        assert!(scan.merges);
        assert_eq!(
            rels(&scan),
            ["a.txt", r"Docs\pics", r"Docs\sub\deep.txt", "Report"]
        );
        let replaceable: Vec<bool> = scan.conflicts.iter().map(|c| c.replaceable).collect();
        assert_eq!(replaceable, [true, false, true, false]);
        let a = &scan.conflicts[0];
        assert_eq!(a.incoming_newer(), Some(true));
        assert!(a.allows(Choice::Replace));
        assert_eq!(scan.conflicts[2].incoming_newer(), Some(true));
        assert!(!scan.conflicts[1].allows(Choice::Replace));
        assert!(scan.conflicts[1].allows(Choice::KeepBoth));
    }

    /// Each answer lands as chosen: Keep both under a name free in its folder and unique in the
    /// whole operation, Replace on the file the user saw, Skip left out. Inside a merging folder
    /// the items are placed one by one into the folder they merge with.
    #[test]
    fn each_choice_reaches_the_engine_as_its_landing() {
        let fs = tree();
        let op = copy(
            &[
                r"C:\src\free.txt",
                r"C:\src\a.txt",
                r"C:\src\Docs",
                r"C:\src\Report",
            ],
            r"C:\dst",
        );
        let scan = scanned(&fs, &op);
        let settled = settle(
            &scan,
            &[
                Choice::KeepBoth,
                Choice::KeepBoth,
                Choice::Replace,
                Choice::Skip,
            ],
        )
        .unwrap();
        assert_eq!(
            settled.items,
            [
                placed(r"C:\src\free.txt", r"C:\dst", Landing::Free),
                // "a (2).txt" is taken there already.
                placed(
                    r"C:\src\a.txt",
                    r"C:\dst",
                    Landing::Renamed("a (3).txt".into())
                ),
                placed(r"C:\src\Docs\new.txt", r"C:\dst\docs", Landing::Free),
                placed(
                    r"C:\src\Docs\pics",
                    r"C:\dst\docs",
                    Landing::Renamed("pics (2)".into())
                ),
                placed(
                    r"C:\src\Docs\sub\deep.txt",
                    r"C:\dst\docs\Sub",
                    Landing::Replaces
                ),
            ]
        );
        assert_eq!(
            settled.replaced,
            [Seen {
                path: PathBuf::from(r"C:\dst\docs\Sub\deep.txt"),
                size: 9,
                modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10)),
            }]
        );
        assert_eq!(
            settled.op,
            copy(
                &[r"C:\src\free.txt", r"C:\src\a.txt", r"C:\src\Docs"],
                r"C:\dst"
            ),
            "the skipped item is left out"
        );
        assert!(settled.emptied.is_empty(), "a copy empties nothing");
    }

    /// Replace for a file against a folder isn't allowed: it is kept as both instead. A missing
    /// answer is Keep both too, so nothing is ever replaced without a choice.
    #[test]
    fn replace_is_never_made_where_it_isnt_offered() {
        let fs = tree();
        let op = copy(&[r"C:\src\Report"], r"C:\dst");
        let scan = scanned(&fs, &op);
        let settled = settle(&scan, &[Choice::Replace]).unwrap();
        assert_eq!(
            settled.items,
            [placed(
                r"C:\src\Report",
                r"C:\dst",
                Landing::Renamed("Report (2)".into())
            )]
        );
        assert!(settled.replaced.is_empty());
        let op = copy(&[r"C:\src\a.txt"], r"C:\dst");
        let unanswered = settle(&scanned(&fs, &op), &[]).unwrap();
        assert_eq!(
            unanswered.items[0].landing,
            Landing::Renamed("a (3).txt".into())
        );
    }

    /// A move that merges removes the folders it emptied afterwards, deepest first; Skip on
    /// everything leaves nothing to run.
    #[test]
    fn a_merging_move_lists_the_folders_it_empties() {
        let fs = tree();
        let op = moving(&[r"C:\src\Docs"], r"C:\dst");
        let scan = scanned(&fs, &op);
        assert_eq!(rels(&scan), [r"Docs\pics", r"Docs\sub\deep.txt"]);
        let settled = settle(&scan, &[Choice::Skip, Choice::Replace]).unwrap();
        assert_eq!(
            settled.emptied,
            [
                PathBuf::from(r"C:\src\Docs\sub"),
                PathBuf::from(r"C:\src\Docs")
            ]
        );
        assert!(settled.is_move());
        let op = moving(&[r"C:\src\a.txt"], r"C:\dst");
        assert_eq!(settle(&scanned(&fs, &op), &[Choice::Skip]), None);
    }

    /// A copy into the item's own folder keeps both without asking; a move into it has nothing to
    /// do. Two items of the same name in one operation: the second is asked about.
    #[test]
    fn own_folder_and_same_names_within_the_operation() {
        let fs = tree();
        let own = copy(&[r"C:\DST\A.TXT"], r"C:\dst");
        let scan = scanned(&fs, &own);
        assert!(scan.conflicts.is_empty());
        assert_eq!(
            settle(&scan, &[]).unwrap().items,
            [placed(r"C:\DST\A.TXT", r"C:\dst", Landing::Duplicate)]
        );
        let back = moving(&[r"C:\dst\A.TXT"], r"C:\DST");
        let scan = scanned(&fs, &back);
        assert!(scan.conflicts.is_empty());
        assert_eq!(settle(&scan, &[]), None);

        fs.insert_dir(r"C:\other", vec![file("free.txt", 2, 10)]);
        let twice = copy(&[r"C:\src\free.txt", r"C:\other\free.txt"], r"C:\dst");
        let scan = scanned(&fs, &twice);
        assert_eq!(rels(&scan), ["free.txt"]);
        assert!(!scan.conflicts[0].replaceable);
        let settled = settle(&scan, &[Choice::KeepBoth]).unwrap();
        assert_eq!(
            settled.items[1].landing,
            Landing::Renamed("free (2).txt".into())
        );
    }

    /// Thousands of conflicts are found and settled, each to a name of its own.
    #[test]
    fn thousands_of_conflicts_get_names_of_their_own() {
        let fs = FakeFs::new();
        let names: Vec<String> = (0..3000).map(|i| format!("f{i}.txt")).collect();
        fs.insert_dir(
            r"C:\big",
            names.iter().map(|n| file(n, 1, 10)).collect::<Vec<_>>(),
        );
        fs.insert_dir(
            r"C:\to",
            names.iter().map(|n| file(n, 1, 10)).collect::<Vec<_>>(),
        );
        let sources: Vec<String> = names.iter().map(|n| format!(r"C:\big\{n}")).collect();
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        let scan = scanned(&fs, &copy(&sources, r"C:\to"));
        assert_eq!(scan.conflicts.len(), 3000);
        let settled = settle(&scan, &[Choice::KeepBoth; 3000]).unwrap();
        let unique: HashSet<String> = settled
            .items
            .iter()
            .filter_map(|p| p.new_name().map(str::to_lowercase))
            .collect();
        assert_eq!(unique.len(), 3000);
    }

    /// The scan stops when its job is cancelled.
    #[test]
    fn a_cancelled_scan_stops() {
        let fs = tree();
        let op = copy(&[r"C:\src\Docs"], r"C:\dst");
        assert!(scan(&*fs, &op, &AtomicBool::new(true)).is_none());
    }
}
