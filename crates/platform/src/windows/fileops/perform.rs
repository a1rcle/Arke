//! The file operations the app runs: copies and moves Arke has settled, with its own fast paths
//! for what they can take and the copy engine for the rest, recycling and permanent deletes,
//! and operations run as administrator; and how their parts' results and undo steps merge.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::engine::{EngineUndo, perform_recorded};
use super::{HIDE_PROGRESS, run_on_sta};
use crate::error::PlatformError;
use crate::types::WindowRef;
use crate::types::{FileOp, ItemFailure, Landing, OpOutcome, Placed, PutBack, SettledOp, Undo};
use crate::windows::{fast_copy, fast_move, fast_recycle, purge};

/// Runs a file operation. `silent` suppresses all dialogs, including the permanent
/// delete confirmation; tests only.
pub fn perform(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
) -> Result<OpOutcome, PlatformError> {
    perform_undoable(op, owner, silent).0
}

/// Runs a file operation and records how to undo it. A copy or move goes under the items' own
/// names: one whose name is taken is refused ([`SettledOp::unchecked`]), never replaced, and
/// Windows asks nothing about it.
pub fn perform_undoable(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    let (result, undo) = perform_recorded(op, owner, silent, None, None, false);
    (result, undo.recorded())
}

/// Runs a file operation with progress reported to `progress` instead of Windows'
/// progress window. A copy or move Arke hasn't settled goes under the items' own names, and one
/// whose name is taken is refused ([`SettledOp::unchecked`]); Windows shows no conflict dialog.
pub fn perform_tracked(
    op: &FileOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) {
        return perform_settled(&SettledOp::unchecked(op.clone()), owner, progress);
    }
    // Permanent deletes are done by Arke (no Windows error UI, links removed without touching
    // their targets; see windows/purge.rs). Nothing to undo.
    if let FileOp::Delete {
        paths,
        recycle: false,
    } = op
    {
        return (purge::purge(paths, progress), None);
    }
    // Fast Recycle Bin: what it can take goes there directly, the rest through
    // the engine below (windows/fast_recycle.rs). Items too big for their drive's bin stay where they
    // are and are reported, so Arke asks about deleting them permanently instead of Windows.
    let mut fast = Vec::new();
    let mut too_big = Vec::new();
    let rest;
    let op = match op {
        FileOp::Delete {
            paths,
            recycle: true,
        } => {
            use fast_recycle::Outcome;
            let mut left = Vec::new();
            let mut batch = fast_recycle::enabled().then(fast_recycle::Batch::default);
            let mut limits = fast_recycle::Limits::default();
            let mut cancelled = false;
            for path in paths {
                // Like the engine: stop before the next item; what is in the bin stays there,
                // and undo puts it back.
                if progress.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                let measured = match batch.as_mut().map(|b| b.recycle(path)) {
                    Some(Outcome::Recycled(now)) => {
                        progress
                            .done
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        fast.extend(put_back(path, &now));
                        continue;
                    }
                    Some(Outcome::TooBig) => {
                        too_big.push(path.clone());
                        continue;
                    }
                    Some(Outcome::Engine { measured }) => measured,
                    None => false,
                };
                if !measured && limits.exceeds_bin(path) {
                    too_big.push(path.clone());
                } else {
                    left.push(path.clone());
                }
            }
            if let Some(batch) = batch {
                batch.finish();
            }
            if cancelled || left.is_empty() {
                let outcome = if cancelled {
                    Ok(OpOutcome::Cancelled)
                } else {
                    with_too_big(Ok(OpOutcome::Done), too_big)
                };
                return (outcome, (!fast.is_empty()).then_some(Undo::PutBack(fast)));
            }
            rest = FileOp::Delete {
                paths: left,
                recycle: true,
            };
            &rest
        }
        other => other,
    };
    HIDE_PROGRESS.set(true);
    let (result, undo) =
        perform_recorded(op, owner, false, Some(Arc::clone(progress)), None, false);
    HIDE_PROGRESS.set(false);
    (with_too_big(result, too_big), with_fast(undo, fast))
}

/// Runs a copy or move whose name conflicts Arke has settled with the user ([`SettledOp`]), with
/// Arke's progress: every item lands where it says, the engine asks nothing, and a target taken by
/// anything the user didn't choose to replace is refused ([`guard`](super::guard)). Same-volume
/// renames and fast copies take what they can of the items going under their own names, as before.
/// A move removes the folders it emptied by moving their items one by one into folders of the same
/// names. Any other operation runs as [`perform_tracked`] runs it.
pub fn perform_settled(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    match &op.op {
        // With fast copy off too when items come from WSL, which the engine can't copy (#594).
        FileOp::Copy { sources, dest } if fast_copy::takes(sources, fast_copy::enabled()) => {
            copy_tracked(op, dest, owner, progress)
        }
        FileOp::Copy { .. } => {
            let (result, undo) = engine_settled(op, owner, progress, false);
            (result, undo.recorded())
        }
        FileOp::Move { .. } => move_tracked(op, owner, progress),
        other => perform_tracked(other, owner, progress),
    }
}

/// What undoes an operation that Arke did in part itself (`fast`) and in part through the
/// engine. Nothing when the engine's part went unrecorded: an undo of only some of the items
/// would look like it undid the whole operation.
fn with_fast(engine: EngineUndo, fast: Vec<PutBack>) -> Option<Undo> {
    match engine {
        EngineUndo::Unrecorded => None,
        EngineUndo::Recorded(undo) if fast.is_empty() => undo,
        EngineUndo::Recorded(Some(Undo::PutBack(mut items))) => {
            items.extend(fast);
            Some(Undo::PutBack(items))
        }
        EngineUndo::Recorded(_) => Some(Undo::PutBack(fast)),
    }
}

/// The result of two parts of one operation run one after the other: failures of both, or the
/// first that stopped it.
fn and_then(
    first: Result<OpOutcome, PlatformError>,
    then: Result<OpOutcome, PlatformError>,
) -> Result<OpOutcome, PlatformError> {
    match first {
        Ok(OpOutcome::Done) => then,
        Err(PlatformError::Items { failed }) => with_failures(then, failed),
        stopped => stopped,
    }
}

/// Whether the second part of an operation should still run after `first`.
fn goes_on(first: &Result<OpOutcome, PlatformError>) -> bool {
    matches!(
        first,
        Ok(OpOutcome::Done) | Err(PlatformError::Items { .. })
    )
}

/// Runs the items of a settled copy or move through the engine, with Arke's progress (and as
/// administrator when `elevate`). The files to replace need the engine to write over them without
/// asking (`FOF_NOCONFIRMATION`), everything else to get a new name rather than a question if its
/// name is taken after all (see [`settled_flags`](super::engine::settled_flags)): when both kinds
/// are there, they run one after the other.
fn engine_settled(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
    elevate: bool,
) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
    if op.items.is_empty() {
        return (Ok(OpOutcome::Done), EngineUndo::Recorded(None));
    }
    let replacing = |item: &Placed| item.landing == Landing::Replaces;
    if op.items.iter().any(replacing) && !op.items.iter().all(replacing) {
        let (replace, rest): (Vec<Placed>, Vec<Placed>) =
            op.items.iter().cloned().partition(replacing);
        let (first, first_undo) = engine_settled(&op.with_items(rest), owner, progress, elevate);
        if !goes_on(&first) {
            return (first, first_undo);
        }
        let (then, then_undo) = engine_settled(&op.with_items(replace), owner, progress, elevate);
        return (and_then(first, then), first_undo.and(then_undo));
    }
    HIDE_PROGRESS.set(true);
    let done = perform_recorded(
        &op.op,
        owner,
        false,
        Some(Arc::clone(progress)),
        Some(op),
        elevate,
    );
    HIDE_PROGRESS.set(false);
    done
}

/// Whether `placed` goes under its own name straight into the folder `dest`: what the fast paths
/// may take.
fn free_in(placed: &Placed, dest: &Path) -> bool {
    placed.landing == Landing::Free
        && arke_core::path::compare_key(&placed.folder) == arke_core::path::compare_key(dest)
}

/// A settled copy with fast copy on, or with items from WSL (windows/fast_copy.rs): Arke copies
/// what it can take of the items going under their own names into the destination, then the
/// engine copies the rest, so whatever it renames sees Arke's copies. Failures and undo are
/// merged.
fn copy_tracked(
    op: &SettledOp,
    dest: &Path,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    use std::sync::atomic::Ordering;
    let (free, others): (Vec<&Placed>, Vec<&Placed>) =
        op.items.iter().partition(|item| free_in(item, dest));
    let sources: Vec<PathBuf> = free.iter().map(|item| item.source.clone()).collect();
    let fast = fast_copy::copy(&sources, dest, progress);
    if fast.cancelled {
        // Like the engine: what is copied stays, and undo removes it.
        let undo = fast_copy::merged_undo(&fast, dest, None);
        return (Ok(OpOutcome::Cancelled), undo);
    }
    let left: Vec<Placed> = fast
        .rest
        .iter()
        .filter_map(|(ix, _)| free.get(*ix).copied().cloned())
        .chain(others.into_iter().cloned())
        .collect();
    let (result, engine_undo) = if left.is_empty() {
        (Ok(OpOutcome::Done), EngineUndo::Recorded(None))
    } else {
        // The engine reports its own work, starting from nothing.
        progress.work_done.store(0, Ordering::Relaxed);
        progress.work_total.store(0, Ordering::Relaxed);
        progress.work_in_bytes.store(false, Ordering::Relaxed);
        engine_settled(&op.with_items(left), owner, progress, false)
    };
    let undo = match engine_undo {
        EngineUndo::Recorded(engine) => fast_copy::merged_undo(&fast, dest, engine),
        // See EngineUndo::Unrecorded.
        EngineUndo::Unrecorded => None,
    };
    (with_failures(result, fast.failed), undo)
}

/// A settled move: what is only a rename on one volume is renamed here (windows/fast_move.rs),
/// folder by folder, the rest goes through the engine. Then the folders whose items were moved
/// one by one into folders of the same names are removed when nothing is left in them.
fn move_tracked(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
    let mut fast = Vec::new();
    let mut left: Vec<Placed> = Vec::new();
    // The items going under their own names, by the folder they go into, in order.
    let mut groups: Vec<(PathBuf, Vec<&Placed>)> = Vec::new();
    for item in &op.items {
        if item.landing != Landing::Free {
            left.push(item.clone());
            continue;
        }
        match groups.iter_mut().find(|(folder, _)| free_in(item, folder)) {
            Some((_, group)) => group.push(item),
            None => groups.push((item.folder.clone(), vec![item])),
        }
    }
    for (folder, group) in groups {
        let sources: Vec<PathBuf> = group.iter().map(|item| item.source.clone()).collect();
        let renamed = fast_move::rename(&sources, &folder, progress);
        fast.extend(renamed.put_back);
        if renamed.cancelled {
            let undo = (!fast.is_empty()).then_some(Undo::PutBack(fast));
            remove_emptied(&op.emptied);
            return (Ok(OpOutcome::Cancelled), undo);
        }
        let rest: std::collections::HashSet<String> = renamed
            .rest
            .iter()
            .map(|p| arke_core::path::compare_key(p))
            .collect();
        left.extend(
            group
                .into_iter()
                .filter(|item| rest.contains(&arke_core::path::compare_key(&item.source)))
                .cloned(),
        );
    }
    let (result, undo) = if left.is_empty() {
        (Ok(OpOutcome::Done), EngineUndo::Recorded(None))
    } else {
        engine_settled(&op.with_items(left), owner, progress, false)
    };
    remove_emptied(&op.emptied);
    (result, with_fast(undo, fast))
}

/// Removes each of `folders` (deepest first) that a move left empty. One that still holds
/// anything (an item skipped or refused) stays as it is: only an empty folder can be removed.
fn remove_emptied(folders: &[PathBuf]) {
    for folder in folders {
        if let Err(error) = std::fs::remove_dir(arke_core::path::verbatim(folder)) {
            log::debug!("{} stays: {error}", folder.display());
        }
    }
}

/// `result` with the items kept back as too big for the Recycle Bin added to its failures. A
/// cancel, or a failure of the whole operation, stays what is reported; those items are still
/// where they were.
fn with_too_big(
    result: Result<OpOutcome, PlatformError>,
    too_big: Vec<PathBuf>,
) -> Result<OpOutcome, PlatformError> {
    use arke_core::failure::FailReason;
    let big = too_big
        .into_iter()
        .map(|path| ItemFailure::new(path, FailReason::TooBigForBin, String::new()))
        .collect();
    with_failures(result, big)
}

/// `result` with `failed` added to its failures. A cancel, or a failure of the whole operation,
/// stays what is reported.
pub(super) fn with_failures(
    result: Result<OpOutcome, PlatformError>,
    failed: Vec<ItemFailure>,
) -> Result<OpOutcome, PlatformError> {
    if failed.is_empty() {
        return result;
    }
    match result {
        Ok(OpOutcome::Done) => Err(PlatformError::Items { failed }),
        Err(PlatformError::Items { failed: mut all }) => {
            all.extend(failed);
            Err(PlatformError::Items { failed: all })
        }
        other => other,
    }
}

/// Runs `op` as administrator (#586), after it failed for lack of permission. The system asks for
/// that permission (UAC) and the engine shows no window of its own (`FOF_NO_UI`): progress goes to
/// `progress`, and setting `progress.cancel` stops it before the next item, as for any operation
/// Arke tracks. Arke has settled every name conflict ([`SettledOp`]); a name taken after that stops
/// the operation instead of being replaced ([`guard`](super::guard)). Items too big for the Recycle
/// Bin stay where they are and are reported, as in [`perform_tracked`]. Nothing is recorded to
/// undo: putting the items back would need the same permission.
///
/// The engine runs on a thread of its own, a single-threaded apartment ([`run_on_sta`]); this
/// waits for it. Background thread.
pub fn perform_elevated(
    op: &SettledOp,
    owner: Option<WindowRef>,
    progress: &Arc<crate::types::OpProgress>,
) -> Result<OpOutcome, PlatformError> {
    let mut too_big = Vec::new();
    let kept;
    let op = match &op.op {
        FileOp::Delete {
            paths,
            recycle: true,
        } => {
            let mut limits = fast_recycle::Limits::default();
            let (big, rest): (Vec<PathBuf>, Vec<PathBuf>) =
                paths.iter().cloned().partition(|p| limits.exceeds_bin(p));
            too_big = big;
            if rest.is_empty() {
                return with_too_big(Ok(OpOutcome::Done), too_big);
            }
            kept = SettledOp::plain(FileOp::Delete {
                paths: rest,
                recycle: true,
            });
            &kept
        }
        _ => op,
    };
    let progress = Arc::clone(progress);
    let result = run_on_sta(move || {
        if matches!(op.op, FileOp::Copy { .. } | FileOp::Move { .. }) {
            let (result, _) = engine_settled(op, owner, &progress, true);
            remove_emptied(&op.emptied);
            result
        } else {
            perform_recorded(&op.op, owner, false, Some(progress), Some(op), true).0
        }
    })
    .unwrap_or_else(|e| Err(e.into()));
    with_too_big(result, too_big)
}

/// How to undo moving `from` to `now`.
fn put_back(from: &Path, now: &Path) -> Option<PutBack> {
    Some(PutBack {
        now: now.to_string_lossy().into_owned(),
        parent: from.parent()?.to_path_buf(),
        name: from.file_name()?.to_string_lossy().into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// When the engine didn't take the progress sink, an operation it shared with Arke's own
    /// fast path is not offered for undo, not even the fast part; recorded parts still merge.
    #[test]
    fn unrecorded_engine_part_makes_the_operation_not_undoable() {
        let item = |name: &str| PutBack {
            now: format!(r"C:\dst\{name}"),
            parent: PathBuf::from(r"C:\src"),
            name: name.to_owned(),
        };
        assert_eq!(with_fast(EngineUndo::Unrecorded, vec![item("fast")]), None);
        assert_eq!(with_fast(EngineUndo::Unrecorded, Vec::new()), None);
        assert_eq!(EngineUndo::Unrecorded.recorded(), None);
        assert_eq!(
            with_fast(EngineUndo::Recorded(None), vec![item("fast")]),
            Some(Undo::PutBack(vec![item("fast")]))
        );
        assert_eq!(
            with_fast(
                EngineUndo::Recorded(Some(Undo::PutBack(vec![item("engine")]))),
                vec![item("fast")]
            ),
            Some(Undo::PutBack(vec![item("engine"), item("fast")]))
        );
    }
}
