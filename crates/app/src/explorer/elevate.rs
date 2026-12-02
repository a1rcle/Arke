//! "Continue as administrator" (#586): an operation refused for lack of permission (in Program
//! Files, at the root of the system drive) runs again with the system's permission prompt.
//!
//! - [`elevation_of`] picks out what can go through as administrator: items refused with "access
//!   denied", and nothing that was in use, missing or too long, which permission doesn't fix.
//! - Run as administrator, the copy engine shows no window of its own, and would settle a name
//!   conflict by replacing what is there. A copy or move settles its names with the user first,
//!   in the same dialog as any other (`conflicts.rs`, `conflict_dialog.rs`), on the job's thread
//!   before anything runs; the platform layer stops the engine if a name is taken after that.
//! - The operation itself runs like any other job (`ops.rs`, `Explorer::run_elevated`), in the
//!   operation center, with nothing to undo.

use std::path::{Path, PathBuf};

use arke_core::failure::FailReason;
use gpui::Context;

use super::Explorer;
use crate::shell::{FileOp, ShellError};

/// What can run again as administrator after `op` failed with `error`: the items refused with
/// "access denied" (a folder when something inside it was), or the whole operation when it was
/// refused before it started. `None` when nothing was refused for lack of permission: an item in
/// use, gone or with a path too long fails the same way as administrator. Whether the places are
/// ones elevation can help with is `Shell::can_elevate`'s to say.
pub(crate) fn elevation_of(op: &FileOp, error: &ShellError) -> Option<FileOp> {
    use arke_core::failure::{from_hresult, from_io};
    let denied: Vec<&Path> = match error {
        ShellError::Items { failed } => failed
            .iter()
            .filter(|f| f.reason == FailReason::AccessDenied)
            .map(|f| f.path.as_path())
            .collect(),
        ShellError::Os(e) | ShellError::Path { source: e, .. } => {
            return (from_hresult(e.code()) == FailReason::AccessDenied).then(|| op.clone());
        }
        ShellError::Io(e) => return (from_io(e) == FailReason::AccessDenied).then(|| op.clone()),
        _ => return None,
    };
    if denied.is_empty() {
        return None;
    }
    // A failure reported by name alone (the engine gave no path) still finds its item.
    let hit = |path: &Path| {
        denied.iter().any(|d| {
            arke_core::path::is_same_or_inside(d, path)
                || (d.parent().is_none_or(|p| p.as_os_str().is_empty())
                    && path
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case(d.as_os_str())))
        })
    };
    let again = match op {
        FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => {
            // Reported by the item, or by where it was going.
            let sources: Vec<PathBuf> = sources
                .iter()
                .filter(|s| hit(s) || s.file_name().is_some_and(|n| hit(&dest.join(n))))
                .cloned()
                .collect();
            if sources.is_empty() {
                return None;
            }
            let dest = dest.clone();
            if matches!(op, FileOp::Copy { .. }) {
                FileOp::Copy { sources, dest }
            } else {
                FileOp::Move { sources, dest }
            }
        }
        FileOp::Delete { paths, recycle } => {
            let paths: Vec<PathBuf> = paths.iter().filter(|p| hit(p)).cloned().collect();
            if paths.is_empty() {
                return None;
            }
            FileOp::Delete {
                paths,
                recycle: *recycle,
            }
        }
        FileOp::RenameMany { items } => {
            let items: Vec<(PathBuf, String)> = items
                .iter()
                .filter(|(path, name)| hit(path) || hit(&path.with_file_name(name)))
                .cloned()
                .collect();
            if items.is_empty() {
                return None;
            }
            FileOp::RenameMany { items }
        }
        // One item: what failed is it.
        FileOp::Rename { .. } | FileOp::NewFolder { .. } | FileOp::NewFile { .. } => op.clone(),
    };
    Some(again)
}

impl Explorer {
    /// "Continue as administrator", on the error toast or in the operation center: runs `op`
    /// again as administrator. A copy or move asks about the names taken in its destination
    /// first, on the job's thread, so nothing lands on a taken name without a decision.
    pub(crate) fn continue_elevated(&mut self, op: FileOp, cx: &mut Context<Self>) {
        self.error = None;
        self.error_action = None;
        self.run_elevated(op, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::ItemFailure;

    fn failure(path: &str, reason: FailReason) -> ItemFailure {
        ItemFailure::new(PathBuf::from(path), reason, String::new())
    }

    fn copy(sources: &[&str], dest: &str) -> FileOp {
        FileOp::Copy {
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    /// Only items refused for lack of permission run again as administrator: a copy keeps the
    /// sources that were refused (by themselves, inside them, or where they were going), a delete
    /// the selected items holding a refused path. Items in use, gone or with a path too long
    /// aren't offered: permission doesn't fix them.
    #[test]
    fn only_access_denied_is_offered_to_run_as_administrator() {
        let op = copy(
            &[r"C:\s\a.txt", r"C:\s\b", r"C:\s\c.txt"],
            r"C:\Program Files\X",
        );
        let error = ShellError::Items {
            failed: vec![
                failure(r"C:\s\a.txt", FailReason::AccessDenied),
                failure(r"C:\Program Files\X\b\inner.dll", FailReason::AccessDenied),
                failure(r"C:\s\c.txt", FailReason::InUse),
            ],
        };
        assert_eq!(
            elevation_of(&op, &error),
            Some(copy(&[r"C:\s\a.txt", r"C:\s\b"], r"C:\Program Files\X"))
        );
        let delete = FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\.cache"), PathBuf::from(r"C:\other")],
            recycle: true,
        };
        let denied = ShellError::Items {
            failed: vec![failure(r"C:\.cache\x\y.bin", FailReason::AccessDenied)],
        };
        assert_eq!(
            elevation_of(&delete, &denied),
            Some(FileOp::Delete {
                paths: vec![PathBuf::from(r"C:\.cache")],
                recycle: true,
            })
        );
        for reason in [
            FailReason::InUse,
            FailReason::Gone,
            FailReason::PathTooLong,
            FailReason::ReadOnly,
            FailReason::BadName,
            FailReason::DiskFull,
            FailReason::Other,
        ] {
            let error = ShellError::Items {
                failed: vec![failure(r"C:\.cache", reason)],
            };
            assert_eq!(elevation_of(&delete, &error), None, "{reason:?}");
        }
        // Refused as a whole, before any item: the whole operation.
        let new_folder = FileOp::NewFolder {
            parent: PathBuf::from(r"C:\"),
            name: "New folder".into(),
        };
        let refused = ShellError::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(
            elevation_of(&new_folder, &refused),
            Some(new_folder.clone())
        );
        let missing = ShellError::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(elevation_of(&new_folder, &missing), None);
        assert_eq!(elevation_of(&new_folder, &ShellError::Unsupported), None);
        // Reported by name alone.
        let by_name = ShellError::Items {
            failed: vec![failure("C.TXT", FailReason::AccessDenied)],
        };
        assert_eq!(
            elevation_of(&op, &by_name),
            Some(copy(&[r"C:\s\c.txt"], r"C:\Program Files\X"))
        );
    }
}
