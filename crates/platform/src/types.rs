//! The plain data the platform layer and the rest of Arke hand each other: file operations and
//! their progress, undo records, Recycle Bin items, the system's context menu, failures and
//! system errors. No behavior of its own beyond small helpers; the user-facing text for these
//! (failure reports, error messages) is the app's (`shell.rs`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::failure::FailReason;

/// The window a dialog or an operation belongs to, so the system can parent its dialogs to it and
/// keep them in front: on Windows, its HWND. Shared code only gets one (`shell::window_ref` in the app) and
/// hands it on; the platform layer reads it ([`WindowRef::raw`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct WindowRef(isize);

impl WindowRef {
    /// A window the platform layer got from the system itself.
    pub const fn from_raw(raw: isize) -> Self {
        Self(raw)
    }

    /// The system's handle, for the platform layer.
    pub const fn raw(self) -> isize {
        self.0
    }
}

/// An error the operating system reported: its code (on Windows, the HRESULT) and its text in
/// the user's language. Keeps the app's `ShellError` free of any one platform's error type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsError {
    code: i32,
    message: String,
}

impl OsError {
    /// The system's text for it, as given (it may be empty).
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// The system's text, or the code in hex when there is none.
impl std::fmt::Display for OsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = self.message.trim();
        if message.is_empty() {
            write!(f, "{:#010x}", self.code)
        } else {
            f.write_str(message)
        }
    }
}

impl std::error::Error for OsError {}

#[cfg(windows)]
impl From<windows::core::Error> for OsError {
    fn from(e: windows::core::Error) -> Self {
        Self {
            code: e.code().0,
            message: e.message(),
        }
    }
}

/// The access key of a menu label (`&O` in Windows' text): the letter that picks the item while
/// the menu is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Access {
    /// The key as written; compared without regard to case.
    pub key: char,
    /// Where it sits in the clean label (byte offset). `None` for the CJK form, `Open(&O)`,
    /// where the label is kept without the key and it is shown after the text, as `(O)`.
    pub at: Option<usize>,
}

impl Access {
    /// Whether typing `typed` picks this key.
    pub fn matches(self, typed: char) -> bool {
        self.key.to_lowercase().eq(typed.to_lowercase())
    }
}

/// A program that has an item open, from the Restart Manager (`windows/inuse.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// Friendly name ("Microsoft Word"), or the program's file name when Windows has none.
    pub app: String,
    /// Its process id.
    pub pid: u32,
}

/// One item a file operation could not process, and why.
#[derive(Debug)]
pub struct ItemFailure {
    /// The item's full path (just its name when the copy engine gave no path).
    pub path: PathBuf,
    /// Why, from the user's point of view.
    pub reason: FailReason,
    /// Windows' own text for the error, shown when the reason has no message of its own.
    pub detail: String,
    /// Programs that have it open; looked up after the operation for in-use failures.
    pub holders: Vec<Holder>,
}

impl ItemFailure {
    /// A failure of `path` for `reason`, with the system's text for it (`detail`).
    pub const fn new(path: PathBuf, reason: FailReason, detail: String) -> Self {
        Self {
            path,
            reason,
            detail,
            holders: Vec::new(),
        }
    }

    /// From an I/O error (permanent delete).
    pub(crate) fn io(path: PathBuf, error: &std::io::Error) -> Self {
        let text = error.to_string();
        // Without the trailing "(os error N)".
        let detail = text
            .rfind(" (os error")
            .map_or(text.as_str(), |at| text[..at].trim_end())
            .to_owned();
        Self::new(path, arke_core::failure::from_io(error), detail)
    }

    /// File name shown in messages (the whole path when it has none, e.g. a drive).
    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }
}

/// The "More options" menu read from the Windows context menu. Read in a separate process and sent back serialized.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ShellMenu {
    /// Which reading of the menu this is; items are invoked by it, and it is released when done.
    pub session: u64,
    /// The items, in order.
    pub entries: Vec<ShellMenuEntry>,
    /// Not everything was read: a submenu still filling when the wait ran out, one left to fill
    /// when it opens, or the item limit. A command missing from it may still be there, so it
    /// doesn't count as gone (#278).
    #[serde(default)]
    pub partial: bool,
    /// Submenus left still filling (their `lazy` number, label): not waited for while the menu
    /// was read, filled right after it (#278).
    #[serde(default)]
    pub filling: Vec<(u32, String)>,
}

/// An item of [`ShellMenu`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum ShellMenuEntry {
    /// A command.
    Item {
        /// Its number in the session, which invokes it.
        id: u32,
        /// Canonical verb ("open", "copy", ...). Most extension entries have none.
        #[serde(default)]
        verb: Option<String>,
        /// Its text, without the access key marker.
        label: String,
        /// Its access key (`&O` in Windows' text), kept apart from `label`.
        #[serde(default)]
        access: Option<Access>,
        /// Whether it can be chosen.
        enabled: bool,
        /// Whether it has a check mark.
        checked: bool,
        /// Default command (Windows draws it bold).
        default: bool,
        /// Its icon, if it has one.
        #[serde(with = "icon_wire")]
        icon: Option<arke_core::thumbs::Thumbnail>,
    },
    /// A submenu.
    Submenu {
        /// Its text, without the access key marker.
        label: String,
        /// Its access key, kept apart from `label`.
        #[serde(default)]
        access: Option<Access>,
        /// Whether it can be opened.
        enabled: bool,
        /// Its icon, if it has one.
        #[serde(with = "icon_wire")]
        icon: Option<arke_core::thumbs::Thumbnail>,
        /// Its items.
        children: Vec<Self>,
        /// Set when it was still empty: its extension may fill it only when it is opened, and
        /// the app's `Shell::fill_shell_submenu` reads it by this number then.
        #[serde(default)]
        lazy: Option<u32>,
    },
    /// A line between groups of items.
    Separator,
}

/// Collapses consecutive separators and drops leading and trailing ones.
pub fn tidy_separators(entries: Vec<ShellMenuEntry>) -> Vec<ShellMenuEntry> {
    let mut out: Vec<ShellMenuEntry> = Vec::with_capacity(entries.len());
    for e in entries {
        let sep = matches!(e, ShellMenuEntry::Separator);
        if sep
            && out
                .last()
                .is_none_or(|l| matches!(l, ShellMenuEntry::Separator))
        {
            continue;
        }
        out.push(e);
    }
    if matches!(out.last(), Some(ShellMenuEntry::Separator)) {
        out.pop();
    }
    out
}

/// Cross-process wire format for menu icons: (width, height, RGBA as hex).
mod icon_wire {
    use arke_core::thumbs::Thumbnail;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    #[expect(
        clippy::ref_option,
        reason = "serde's `with` requires the first parameter to be &FieldType"
    )]
    pub(super) fn serialize<S: Serializer>(
        icon: &Option<Thumbnail>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        icon.as_ref()
            .map(|t| (t.width, t.height, arke_core::format::hex(&t.rgba)))
            .serialize(s)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Thumbnail>, D::Error> {
        let Some((width, height, hex)) = Option::<(u32, u32, String)>::deserialize(d)? else {
            return Ok(None);
        };
        let rgba = arke_core::format::from_hex(&hex)
            .filter(|v| v.len() as u64 == u64::from(width) * u64::from(height) * 4)
            .ok_or_else(|| D::Error::custom("bad icon"))?;
        Ok(Some(Thumbnail {
            width,
            height,
            rgba,
        }))
    }
}

/// File operations. On Windows these all go through `IFileOperation`, the same copy engine,
/// progress and conflict dialogs as Explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOp {
    /// Copies `sources` into `dest`.
    Copy {
        /// The items copied.
        sources: Vec<PathBuf>,
        /// The folder they are copied into.
        dest: PathBuf,
    },
    /// Moves `sources` into `dest`.
    Move {
        /// The items moved.
        sources: Vec<PathBuf>,
        /// The folder they are moved into.
        dest: PathBuf,
    },
    /// `recycle` moves to the Recycle Bin; false deletes permanently. Permanent deletes do not prompt
    /// again, so the caller must confirm first (Arke's own dialog).
    Delete {
        /// The items deleted.
        paths: Vec<PathBuf>,
        /// To the Recycle Bin (`true`) or for good.
        recycle: bool,
    },
    /// Renames `path` to `new_name`.
    Rename {
        /// The item renamed.
        path: PathBuf,
        /// Its new name (no folder).
        new_name: String,
    },
    /// Renames several items at once (multi-select rename); done and undone as one operation.
    RenameMany {
        /// Each item and its new name (no folder).
        items: Vec<(PathBuf, String)>,
    },
    /// Makes a folder `name` in `parent`.
    NewFolder {
        /// Where it is made.
        parent: PathBuf,
        /// Its name.
        name: String,
    },
    /// Empty file ("New text document").
    NewFile {
        /// Where it is made.
        parent: PathBuf,
        /// Its name.
        name: String,
    },
}

impl FileOp {
    /// First item name and item count. Only for copy, move and delete.
    pub fn subject(&self) -> Option<(String, usize)> {
        let paths = match self {
            Self::Copy { sources, .. } | Self::Move { sources, .. } => sources,
            Self::Delete { paths, .. } => paths,
            _ => return None,
        };
        let first = paths.first()?.file_name()?.to_string_lossy().into_owned();
        Some((first, paths.len()))
    }

    /// Whether to list it in the progress center. Only potentially long operations; quick renames and creates would just add noise.
    pub const fn listed(&self) -> bool {
        matches!(
            self,
            Self::Copy { .. } | Self::Move { .. } | Self::Delete { .. }
        )
    }

    /// Verb locale key for notifications (`op.*` in `locales/app.yml`).
    pub const fn verb(&self) -> &'static str {
        match self {
            Self::Copy { .. } => "op.copy",
            Self::Move { .. } => "op.move",
            Self::Delete { recycle: true, .. } => "op.recycle",
            Self::Delete { recycle: false, .. } => "op.delete_permanently",
            Self::Rename { .. } | Self::RenameMany { .. } => "op.rename",
            Self::NewFolder { .. } => "op.new_folder",
            Self::NewFile { .. } => "op.new_file",
        }
    }
}

/// How to undo a file operation (Ctrl+Z). Built from the per-item results reported by the copy engine,
/// so auto-renamed copies and Recycle Bin locations are what actually happened, not guesses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Undo {
    /// Put back: current location (file path, or the Recycle Bin item's parsing name), original folder and name.
    /// Used for move, rename and recycle.
    PutBack(Vec<PutBack>),
    /// Items the operation created (copies, new folders and files): recycled, so still recoverable.
    Remove(Vec<PathBuf>),
}

/// One item to put back (see [`Undo::PutBack`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PutBack {
    /// Where it is now: its path, or the Recycle Bin item's parsing name.
    pub now: String,
    /// The folder it goes back to.
    pub parent: PathBuf,
    /// The name it gets back.
    pub name: String,
}

impl Undo {
    /// Whether the undo touches no item.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of items the undo touches.
    pub const fn len(&self) -> usize {
        match self {
            Self::PutBack(items) => items.len(),
            Self::Remove(paths) => paths.len(),
        }
    }

    /// Folder to show after undo (for selection): where items were put back.
    pub fn target_dir(&self) -> Option<&Path> {
        match self {
            Self::PutBack(items) => items.first().map(|i| i.parent.as_path()),
            Self::Remove(paths) => paths.first().and_then(|p| p.parent()),
        }
    }
}

/// How a file operation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpOutcome {
    /// It ran to the end (items may still have failed; those are the error).
    Done,
    /// User cancelled in the progress or confirmation dialog; part of the work may be done.
    Cancelled,
}

/// File list on the clipboard, interoperable with Explorer (CF_HDROP + Preferred DropEffect).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardFiles {
    /// The files, in order.
    pub paths: Vec<PathBuf>,
    /// Cut (move on paste); false means copy.
    pub cut: bool,
}

/// An item in the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecycledItem {
    /// Physical location inside the Recycle Bin; restore and purge identify the item by it.
    pub now: String,
    /// Original name.
    pub name: String,
    /// Original folder.
    pub from: PathBuf,
    /// When it was deleted.
    pub deleted: Option<SystemTime>,
    /// Size; for folders the total of their contents.
    pub size: u64,
    /// Whether it is a folder.
    pub is_dir: bool,
}

/// File operation progress. Arke draws its own progress instead of the Windows progress window.
/// Written by the background thread, read by the UI thread.
#[derive(Default)]
pub struct OpProgress {
    /// Cancel requested; stops before the next item starts.
    pub cancel: std::sync::atomic::AtomicBool,
    /// Items completed.
    pub done: std::sync::atomic::AtomicU64,
    /// Work reported by Windows (done/total); total is 0 while still counting.
    pub work_done: std::sync::atomic::AtomicU64,
    /// Work to do in all, in the same unit as `work_done`; 0 while still counting.
    pub work_total: std::sync::atomic::AtomicU64,
    /// `work_done` and `work_total` count bytes (or work weighted by bytes), not items: until
    /// some is done, the total is no count of items to show.
    pub work_in_bytes: std::sync::atomic::AtomicBool,
    /// Bytes of files finished copying or moving across volumes, for speed. Same-volume moves are renames and do not count.
    pub bytes: std::sync::atomic::AtomicU64,
    /// Total size to copy, computed in the background at start (0 if unknown or too many to count).
    /// Multiplied by progress it gives bytes done, so speed works mid-way through a single large file.
    pub bytes_total: std::sync::atomic::AtomicU64,
    /// Waiting in the operation queue for another job on the same drive (or a paused queue).
    pub queued: std::sync::atomic::AtomicBool,
    /// Copied; now reading the copies back to compare ("Verify after copy").
    pub verifying: std::sync::atomic::AtomicBool,
}

/// Parameters for connecting to a share, collected by Arke's dialog.
#[derive(Clone, PartialEq, Eq)]
pub struct NetConnect {
    /// `\\server\share`
    pub share: PathBuf,
    /// Drive letter to map; `None` only logs in without taking a letter.
    pub drive: Option<char>,
    /// User name and password; `None` uses the current Windows identity.
    pub credentials: Option<(String, String)>,
    /// Save the credentials in Windows Credential Manager.
    pub remember: bool,
}

// Passwords must never appear in logs or test failure messages.
impl std::fmt::Debug for NetConnect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetConnect")
            .field("share", &self.share)
            .field("drive", &self.drive)
            .field("user", &self.credentials.as_ref().map(|(user, _)| user))
            .field("remember", &self.remember)
            .finish()
    }
}

/// Image under the cursor when dragging into other programs: BGRA, premultiplied alpha, top-down (Windows bitmap layout).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragImage {
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// The pixels, row by row from the top: blue, green, red, alpha.
    pub bgra: Vec<u8>,
}

/// What to build the drag image from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragImageRequest {
    /// Item under the cursor.
    pub path: PathBuf,
    /// Whether it is a folder.
    pub is_dir: bool,
    /// `.exe`/`.lnk`/`.ico` use the file's own icon (reads the file, local disks only).
    pub own_icon: bool,
    /// Number of dragged items; above 1 a count badge is added.
    pub count: usize,
    /// Count badge color (RGB).
    pub badge: [u8; 3],
}

/// What a Properties window shows that a folder listing does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileDetails {
    /// Last access time.
    pub accessed: Option<SystemTime>,
    /// Space the file takes on disk (compressed or sparse files take less than their size, cloud
    /// files that are not on this device none). `None` when unknown.
    pub size_on_disk: Option<u64>,
}

/// A drive's label, file system and allocation unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeInfo {
    /// Volume label; empty when it has none.
    pub label: String,
    /// "NTFS", "exFAT", ...
    pub file_system: String,
    /// Bytes per cluster; 0 when unknown.
    pub cluster: u64,
}

/// A folder a pane shows, for the app's `Shell::folder_visit`. The callbacks run on another thread.
pub struct FolderVisit {
    /// The pane's window; `None` when it has none (tests).
    pub window: Option<WindowRef>,
    /// The folder.
    pub dir: PathBuf,
    /// Something hints that the folder's items changed (a sync client may have added
    /// placeholders without a watcher event): list it again.
    pub changed: Box<dyn Fn() + Send>,
    /// A "Show in folder" caller that found the announcement selected these items of the folder
    /// (all of them so far, in order).
    pub select: Box<dyn Fn(Vec<Arc<str>>) + Send>,
}

/// A rendered PDF page.
#[derive(Clone, Debug)]
pub struct PdfRender {
    /// Pages in the document.
    pub pages: u32,
    /// The page.
    pub image: arke_core::thumbs::Thumbnail,
}

/// What the app's `Shell::cloud_scan` found for a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudScan {
    /// The folder is inside a Cloud Files sync root (any provider, listed in the sidebar or not).
    pub sync_root: bool,
    /// Items the sync client reports as not in sync.
    pub syncing: Vec<Arc<str>>,
    /// Plain files the sync client hasn't taken over (filled in by the explorer from the
    /// attributes it already has).
    pub not_synced: Vec<Arc<str>>,
}

/// What a file dialog asks for (Settings' Browse buttons).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PickRequest {
    /// Dialog title.
    pub title: String,
    /// Name of the file type filter ("Images").
    pub filter_name: String,
    /// Its patterns, `;`-separated (`*.png;*.jpg`).
    pub patterns: String,
    /// Folder to open in (that of the current choice), or the dialog's own default.
    pub folder: Option<PathBuf>,
}
