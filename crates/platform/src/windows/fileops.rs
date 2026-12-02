//! Windows file operations and the file clipboard.
//!
//! - File operations go through `IFileOperation`, Explorer's copy engine, which handles
//!   progress, confirmations and the Recycle Bin. Each operation initializes an STA on the
//!   caller's background thread. Name conflicts of copies and moves are Arke's: it settles them
//!   with the user first ([`SettledOp`]), the engine asks about none, and the progress sink
//!   refuses any target taken by something nobody chose to replace ([`guard`]).
//! - The clipboard uses CF_HDROP + "Preferred DropEffect", the format Explorer reads and
//!   writes, so copy/paste works between Arke and Explorer in both directions.
//!
//! Everything here can block (dialogs, clipboard held by another app, network paths), so
//! call only from background threads.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use arke_core::wide;
use windows::Win32::Foundation::{
    ERROR_CANCELLED, GlobalFree, HANDLE, HGLOBAL, HWND, POINT, RPC_E_CHANGED_MODE,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{
    DROPFILES, DragQueryFileW, FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_UI, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE,
    FOFX_REQUIREELEVATION, FileOperation, HDROP, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{HRESULT, PCWSTR, w};

use crate::error::PlatformError;
use crate::types::WindowRef;
use crate::types::{
    ClipboardFiles, FileOp, Found, ItemFailure, Landing, OpOutcome, Placed, PutBack, Seen,
    SettledOp, Undo,
};
use crate::windows::{fast_copy, fast_move, fast_recycle, long_path, purge};

pub mod lazy_clipboard;

/// Cancel pressed in a copy engine dialog.
const COPYENGINE_E_USER_CANCELLED: HRESULT = HRESULT(0x8027_0000_u32.cast_signed());
/// `HRESULT_FROM_WIN32(ERROR_FILE_EXISTS)`: what an item of a copy or move (or of an operation
/// run as administrator) is stopped with when its name is taken by something nobody decided to
/// replace ([`guard`]).
const NAME_TAKEN: HRESULT = HRESULT(0x8007_0050_u32.cast_signed());
/// `DROPEFFECT_COPY`, as the drop effect format holds it.
pub const DROPEFFECT_COPY: u32 = 1;
/// `DROPEFFECT_MOVE`, as the drop effect format holds it.
pub const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

pub(crate) fn message(err: &windows::core::Error) -> String {
    let msg = err.message();
    let msg = msg.trim();
    if msg.is_empty() {
        format!("{:#010x}", err.code().0)
    } else {
        msg.to_owned()
    }
}

/// COM (STA) on the current thread, uninitialized on drop.
pub struct Com {
    /// Whether this guard owns an initialization: false when the thread already had COM in
    /// another mode (`RPC_E_CHANGED_MODE`), which stays as it is.
    owned: bool,
}

impl Com {
    /// Initializes COM as a single-threaded apartment on this thread, until the guard drops.
    pub fn init() -> Result<Self, PlatformError> {
        // SAFETY: initializes an STA on the caller's thread; on success (including S_FALSE)
        // Drop pairs it with CoUninitialize.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if hr == RPC_E_CHANGED_MODE {
            // A thread that is already multithreaded (#461): COM is usable, so go on, and
            // leave it initialized.
            return Ok(Self { owned: false });
        }
        hr.ok()?;
        Ok(Self { owned: true })
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: pairs with the successful CoInitializeEx in init.
            unsafe { CoUninitialize() };
        }
    }
}

/// Runs `f` on a thread of its own, which COM sets up as a single-threaded apartment on first
/// use ([`Com::init`]), and waits for it. For work that needs an STA (the copy engine) called
/// from a worker that is multithreaded for other reasons, which can't change its mode (#461).
/// Fails only when the thread can't be started.
pub fn run_on_sta<T: Send>(f: impl FnOnce() -> T + Send) -> std::io::Result<T> {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("file op".into())
            .spawn_scoped(scope, f)?;
        match handle.join() {
            Ok(value) => Ok(value),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// The shell item for `path`. One past `MAX_PATH` is parsed in its short enough form
/// ([`long_path::shell_form`]): on a share the shell can't parse it otherwise (#645).
fn shell_item(path: &Path) -> Result<IShellItem, PlatformError> {
    let w = wide(long_path::shell_form(path).as_os_str());
    // SAFETY: w is a NUL-terminated wide string that outlives the call.
    unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) }.map_err(|source| {
        PlatformError::Path {
            path: path.to_path_buf(),
            source: source.into(),
        }
    })
}

// ───────────────────────── Undo recording ─────────────────────────

/// Progress sink for the copy engine. Records the actual result of each item so the
/// operation can be undone. Code generated by `#[implement]` trips two pedantic lints,
/// so they are allowed for this module.
#[expect(
    clippy::ref_as_ptr,
    clippy::inline_always,
    reason = "code generated by #[implement]"
)]
mod recorder {
    use super::{
        HRESULT, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, PCWSTR,
        PathBuf, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
    };

    #[windows::core::implement(IFileOperationProgressSink)]
    pub(super) struct Recorder {
        pub(super) done: std::cell::RefCell<Vec<Done>>,
        /// Set when Arke draws its own progress: progress goes here, cancel is read here.
        pub(super) progress: Option<std::sync::Arc<crate::types::OpProgress>>,
        /// Failed items (path when known, display name, reason), reported together when Windows
        /// shows no error UI.
        pub(super) failed: std::cell::RefCell<Vec<(Option<PathBuf>, String, HRESULT)>>,
        /// For a delete: only these items count as done (see [`super::TopItems`]).
        pub(super) top: Option<super::TopItems>,
        /// For a copy or move, an undo that puts items back, or an operation run as
        /// administrator, where the engine asks nothing and would replace whatever has the name
        /// an item gets: what may be written over. Before each item, the engine stops if its
        /// name is taken by anything else (see [`super::guard`]).
        pub(super) guard: Option<super::Guard>,
    }

    /// One completed item.
    pub(super) enum Done {
        /// Moved, renamed or recycled from `from` to `now`.
        Relocated { from: PathBuf, now: String },
        /// Newly created (copied or new item).
        Created(PathBuf),
    }

    /// Display name of the item (`SIGDN_*`).
    fn item_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
        // SAFETY: item is a valid interface; the returned string is freed below.
        let p = unsafe { item.GetDisplayName(kind) }.ok()?;
        // SAFETY: GetDisplayName returned a NUL-terminated string; it is copied here.
        let name = unsafe { p.to_string() }.ok();
        // SAFETY: the shell allocated p with the COM allocator; it is not used after this.
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _)) };
        name
    }

    fn item_path(item: &IShellItem) -> Option<PathBuf> {
        item_name(item, SIGDN_FILESYSPATH).map(PathBuf::from)
    }

    impl Recorder {
        /// Called before each item. Returning an error after cancel makes Windows stop this
        /// item and all remaining ones.
        fn gate(&self) -> windows::core::Result<()> {
            use std::sync::atomic::Ordering;
            match &self.progress {
                Some(p) if p.cancel.load(Ordering::Relaxed) => Err(windows::core::Error::from(
                    windows::Win32::Foundation::ERROR_CANCELLED.to_hresult(),
                )),
                _ => Ok(()),
            }
        }

        /// [`Self::gate`], then, where the engine asks nothing, whether the item may be
        /// written at `folder` (the destination, or for a rename the item's own folder) under
        /// `name` (its own name when null). See [`super::guard`].
        fn gate_target(
            &self,
            item: Option<&IShellItem>,
            folder: Option<&IShellItem>,
            name: &PCWSTR,
        ) -> windows::core::Result<()> {
            self.gate()?;
            let Some(guard) = &self.guard else {
                return Ok(());
            };
            let source = item.and_then(item_path);
            let folder = folder.and_then(item_path);
            // The engine passes null or an empty string when the item keeps its own name.
            let name = if name.is_null() {
                None
            } else {
                // SAFETY: the engine passes a NUL-terminated string that lives for this call.
                unsafe { name.to_string() }.ok()
            }
            .filter(|n| !n.is_empty());
            if guard.inside_made(source.as_deref(), folder.as_deref(), name.as_deref()) {
                return Ok(());
            }
            // Only the file the user chose to replace at this target, if any, matters.
            let seen = folder
                .as_deref()
                .and_then(|folder| super::Guard::target(source.as_deref(), folder, name.as_deref()))
                .and_then(|target| {
                    // Taken as this target: found by its long name, it is the file here (#645).
                    guard.replaced_at(&target).map(|seen| super::Seen {
                        path: target,
                        ..*seen
                    })
                });
            super::guard(
                seen.as_slice(),
                source.as_deref(),
                folder.as_deref(),
                name.as_deref(),
            )
            .map(|free| guard.note_free(free))
            .map_err(|target| {
                let hr = super::NAME_TAKEN;
                let shown = target
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                self.failed.borrow_mut().push((Some(target), shown, hr));
                windows::core::Error::from(hr)
            })
        }

        /// Records a failed item. Missing items and cancellations don't count.
        fn check(&self, hr: HRESULT, item: Option<&IShellItem>) {
            if hr.is_ok() || super::is_gone(hr) || super::is_cancel(hr) {
                return;
            }
            let name = item
                .and_then(|i| item_name(i, windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY))
                .unwrap_or_default();
            self.failed
                .borrow_mut()
                .push((item.and_then(item_path), name, hr));
        }

        fn tick(&self) {
            if let Some(p) = &self.progress {
                p.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }

        /// Counts the item as done only when the engine finished it. A conflict the engine has
        /// deferred to its dialog (pending), or one the user skipped, is not done.
        pub(super) fn tick_for(&self, hr: HRESULT) {
            if super::finished(hr) {
                self.tick();
            }
        }

        fn relocated(&self, hr: HRESULT, item: Option<&IShellItem>, now: Option<&IShellItem>) {
            let (Some(item), Some(now)) = (item, now) else {
                return;
            };
            if hr.is_err() {
                return;
            }
            // File system path when there is one; for Recycle Bin items, the parsing name
            // used later to restore them.
            let now_name = item_path(now).map_or_else(
                || item_name(now, SIGDN_DESKTOPABSOLUTEPARSING),
                |p| Some(p.to_string_lossy().into_owned()),
            );
            if let (Some(from), Some(now)) = (item_path(item), now_name) {
                self.done.borrow_mut().push(Done::Relocated { from, now });
            }
        }

        /// Adds the file size after a copy or cross-volume move, for the speed readout.
        /// Same-volume moves are renames and don't count.
        fn add_bytes(
            &self,
            hr: HRESULT,
            item: Option<&IShellItem>,
            now: Option<&IShellItem>,
            is_move: bool,
        ) {
            if hr.is_err() {
                return;
            }
            let (Some(p), Some(path)) = (&self.progress, now.and_then(item_path)) else {
                return;
            };
            if is_move {
                let drive = |p: &std::path::Path| {
                    p.components()
                        .next()
                        .map(|c| c.as_os_str().to_ascii_lowercase())
                };
                if item
                    .and_then(item_path)
                    .is_some_and(|from| drive(&from) == drive(&path))
                {
                    return;
                }
            }
            if let Ok(meta) = std::fs::metadata(&path)
                && meta.is_file()
            {
                p.bytes
                    .fetch_add(meta.len(), std::sync::atomic::Ordering::Relaxed);
            }
        }

        fn created(&self, hr: HRESULT, now: Option<&IShellItem>) {
            if hr.is_err() {
                return;
            }
            if let Some(path) = now.and_then(item_path) {
                self.done.borrow_mut().push(Done::Created(path));
            }
        }
    }

    impl IFileOperationProgressSink_Impl for Recorder_Impl {
        fn StartOperations(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
            Ok(())
        }
        fn PreRenameItem(
            &self,
            _: u32,
            item: windows::core::Ref<IShellItem>,
            name: &PCWSTR,
        ) -> windows::core::Result<()> {
            if self.guard.is_none() {
                return self.gate();
            }
            // The item's own folder, where the new name goes.
            let folder = item.as_ref().and_then(|item| {
                // SAFETY: item is a valid interface the engine passed for this call.
                unsafe { item.GetParent() }.ok()
            });
            self.gate_target(item.as_ref(), folder.as_ref(), name)
        }
        fn PostRenameItem(
            &self,
            _: u32,
            item: windows::core::Ref<IShellItem>,
            _: &PCWSTR,
            hr: HRESULT,
            now: windows::core::Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            self.tick_for(hr);
            self.check(hr, item.as_ref());
            self.relocated(hr, item.as_ref(), now.as_ref());
            Ok(())
        }
        fn PreMoveItem(
            &self,
            _: u32,
            item: windows::core::Ref<IShellItem>,
            folder: windows::core::Ref<IShellItem>,
            name: &PCWSTR,
        ) -> windows::core::Result<()> {
            self.gate_target(item.as_ref(), folder.as_ref(), name)
        }
        fn PostMoveItem(
            &self,
            _: u32,
            item: windows::core::Ref<IShellItem>,
            _: windows::core::Ref<IShellItem>,
            _: &PCWSTR,
            hr: HRESULT,
            now: windows::core::Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            self.tick_for(hr);
            self.check(hr, item.as_ref());
            self.add_bytes(hr, item.as_ref(), now.as_ref(), true);
            self.relocated(hr, item.as_ref(), now.as_ref());
            Ok(())
        }
        fn PreCopyItem(
            &self,
            _: u32,
            item: windows::core::Ref<IShellItem>,
            folder: windows::core::Ref<IShellItem>,
            name: &PCWSTR,
        ) -> windows::core::Result<()> {
            self.gate_target(item.as_ref(), folder.as_ref(), name)
        }
        fn PostCopyItem(
            &self,
            _: u32,
            item: windows::core::Ref<IShellItem>,
            _: windows::core::Ref<IShellItem>,
            _: &PCWSTR,
            hr: HRESULT,
            now: windows::core::Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            self.tick_for(hr);
            self.check(hr, item.as_ref());
            self.add_bytes(hr, item.as_ref(), now.as_ref(), false);
            self.created(hr, now.as_ref());
            Ok(())
        }
        fn PreDeleteItem(
            &self,
            _: u32,
            _: windows::core::Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            self.gate()
        }
        fn PostDeleteItem(
            &self,
            _: u32,
            item: windows::core::Ref<IShellItem>,
            hr: HRESULT,
            now: windows::core::Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            match &self.top {
                Some(top) => {
                    if super::finished(hr)
                        && item
                            .as_ref()
                            .and_then(item_path)
                            .is_some_and(|p| top.first_finish(&p))
                    {
                        self.tick();
                    }
                }
                None => self.tick(),
            }
            self.check(hr, item.as_ref());
            // When recycling, `now` is the item in the Recycle Bin; for permanent deletes it
            // is null and nothing is recorded.
            self.relocated(hr, item.as_ref(), now.as_ref());
            Ok(())
        }
        fn PreNewItem(
            &self,
            _: u32,
            folder: windows::core::Ref<IShellItem>,
            name: &PCWSTR,
        ) -> windows::core::Result<()> {
            self.gate_target(None, folder.as_ref(), name)
        }
        fn PostNewItem(
            &self,
            _: u32,
            folder: windows::core::Ref<IShellItem>,
            name: &PCWSTR,
            _: &PCWSTR,
            _: u32,
            hr: HRESULT,
            now: windows::core::Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            self.tick_for(hr);
            self.created(hr, now.as_ref());
            if hr.is_err() && !super::is_cancel(hr) {
                // A folder or file that couldn't be made (no permission there, #586) is reported
                // like any failed item, by the path it was to have.
                // SAFETY: the engine passes a NUL-terminated string that lives for this call.
                let name = unsafe { name.to_string() }.unwrap_or_default();
                let path = folder.as_ref().and_then(item_path).map(|f| f.join(&name));
                self.failed.borrow_mut().push((path, name, hr));
            }
            Ok(())
        }
        fn UpdateProgress(&self, total: u32, so_far: u32) -> windows::core::Result<()> {
            if let Some(p) = &self.progress {
                use std::sync::atomic::Ordering;
                // Windows' own units, shown as a count while nothing is done.
                p.work_in_bytes.store(false, Ordering::Relaxed);
                p.work_total.store(u64::from(total), Ordering::Relaxed);
                p.work_done.store(u64::from(so_far), Ordering::Relaxed);
            }
            Ok(())
        }
        fn ResetTimer(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn PauseTimer(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn ResumeTimer(&self) -> windows::core::Result<()> {
            Ok(())
        }
    }
}

use recorder::{Done, Recorder};

/// The items a delete was given. The engine also reports items inside them and reports failed
/// items, and after "Delete permanently?" the same item again, so counting every report showed more
/// items done than were selected. Only these count, each once.
struct TopItems {
    /// [`recycled_key`] of each item, plus its short (8.3) form, which the engine may report.
    keys: std::collections::HashSet<(String, String)>,
    counted: std::cell::RefCell<std::collections::HashSet<(String, String)>>,
}

impl TopItems {
    fn new(paths: &[PathBuf], shorts: &[((String, String), PathBuf)]) -> Self {
        let keys = paths
            .iter()
            .filter_map(|path| {
                let plain = arke_core::path::unverbatim(path);
                Some(recycled_key(plain.parent()?, plain.file_name()?))
            })
            .chain(shorts.iter().map(|(short, _)| short.clone()))
            .collect();
        Self {
            keys,
            counted: std::cell::RefCell::default(),
        }
    }

    /// Whether `path` is one of the items, seen finished for the first time.
    fn first_finish(&self, path: &Path) -> bool {
        let plain = arke_core::path::unverbatim(path);
        let (Some(folder), Some(name)) = (plain.parent(), plain.file_name()) else {
            return false;
        };
        let name = name.to_string_lossy().to_lowercase();
        // Cheap name check first: inside a folder deleted for good there can be many thousands.
        if !self.keys.iter().any(|(_, n)| *n == name) {
            return false;
        }
        let key = recycled_key(folder, std::ffi::OsStr::new(&name));
        self.keys.contains(&key) && self.counted.borrow_mut().insert(key)
    }
}

/// The engine finished the item. Success codes include a recycled folder's "don't process
/// children"; skipped and retried items are not done.
fn finished(hr: HRESULT) -> bool {
    use windows::Win32::UI::Shell::{
        COPYENGINE_S_NOT_HANDLED, COPYENGINE_S_PENDING, COPYENGINE_S_USER_IGNORED,
        COPYENGINE_S_USER_RETRY,
    };
    (hr.is_ok()
        && ![
            COPYENGINE_S_USER_IGNORED,
            COPYENGINE_S_USER_RETRY,
            COPYENGINE_S_NOT_HANDLED,
            COPYENGINE_S_PENDING,
        ]
        .contains(&hr))
        || is_gone(hr)
}

/// Item already gone (e.g. a link target deleted earlier in the batch); treated as done.
fn is_gone(hr: HRESULT) -> bool {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    hr == ERROR_FILE_NOT_FOUND.to_hresult() || hr == ERROR_PATH_NOT_FOUND.to_hresult()
}

fn is_cancel(hr: HRESULT) -> bool {
    hr == ERROR_CANCELLED.to_hresult() || hr == COPYENGINE_E_USER_CANCELLED
}

/// Turns the copy engine's per-item failures into reports, by path when it gave one.
fn failures(failed: Vec<(Option<PathBuf>, String, HRESULT)>) -> Vec<ItemFailure> {
    failed
        .into_iter()
        .map(|(path, name, hr)| {
            ItemFailure::new(
                path.unwrap_or_else(|| PathBuf::from(name)),
                arke_core::failure::from_hresult(hr.0),
                message(&windows::core::Error::from(hr)),
            )
        })
        .collect()
}

/// Items looked up at most for programs holding them, so a big failed batch reports quickly.
const EXPLAIN_MAX: usize = 3;

#[cfg(test)]
thread_local! {
    /// Times [`explain`] ran on this thread.
    static EXPLAINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn explain_calls() -> usize {
    EXPLAINED.with(std::cell::Cell::get)
}

/// Adds which programs hold the first few items that failed because they were in use, so the
/// report can say "in use by Word (PID 1234)". An "access denied" item that turns out to be held
/// by a program (a running .exe, a file mapped into memory) is reported as in use: closing that
/// program is what fixes it. Background thread.
pub(crate) fn explain(failed: &mut [ItemFailure]) {
    use arke_core::failure::FailReason;
    #[cfg(test)]
    EXPLAINED.with(|calls| calls.set(calls.get() + 1));
    for failure in failed
        .iter_mut()
        .filter(|f| matches!(f.reason, FailReason::InUse | FailReason::AccessDenied))
        .take(EXPLAIN_MAX)
    {
        failure.holders = crate::windows::inuse::holders(&failure.path);
        if !failure.holders.is_empty() {
            failure.reason = FailReason::InUse;
        }
    }
}

/// Turns completed items into undo steps.
fn undo_from(done: Vec<Done>) -> Option<Undo> {
    if done.is_empty() {
        return None;
    }
    if done.iter().all(|d| matches!(d, Done::Created(_))) {
        return Some(Undo::Remove(
            done.into_iter()
                .filter_map(|d| match d {
                    Done::Created(p) => Some(p),
                    Done::Relocated { .. } => None,
                })
                .collect(),
        ));
    }
    let items: Vec<PutBack> = done
        .into_iter()
        .filter_map(|d| match d {
            Done::Relocated { from, now } => Some(PutBack {
                now,
                parent: from.parent()?.to_path_buf(),
                name: from.file_name()?.to_string_lossy().into_owned(),
            }),
            Done::Created(_) => None,
        })
        .collect();
    (!items.is_empty()).then_some(Undo::PutBack(items))
}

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

thread_local! {
    /// Hide Windows' progress window for the operation on this thread; Arke draws its own.
    static HIDE_PROGRESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
/// Arke's progress: every item lands where it says, the engine asks nothing, and a target taken
/// by anything the user didn't choose to replace is refused ([`guard`]). Same-volume renames
/// and fast copies take what they can of the items going under their own names, as before. A
/// move removes the folders it emptied by moving their items one by one into folders of the same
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

/// What the copy engine's part of an operation leaves to undo.
enum EngineUndo {
    /// Recorded item by item by the progress sink (`None`: nothing to undo).
    Recorded(Option<Undo>),
    /// The engine didn't take the progress sink, so what it did is unknown: the operation can't
    /// be undone, not even the part Arke did itself.
    Unrecorded,
}

impl EngineUndo {
    fn recorded(self) -> Option<Undo> {
        match self {
            Self::Recorded(undo) => undo,
            Self::Unrecorded => None,
        }
    }

    /// The undo of two parts of one operation run one after the other.
    fn and(self, then: Self) -> Self {
        match (self, then) {
            (Self::Unrecorded, _) | (_, Self::Unrecorded) => Self::Unrecorded,
            (Self::Recorded(None), other) | (other, Self::Recorded(None)) => other,
            (Self::Recorded(Some(Undo::Remove(mut a))), Self::Recorded(Some(Undo::Remove(b)))) => {
                a.extend(b);
                Self::Recorded(Some(Undo::Remove(a)))
            }
            (
                Self::Recorded(Some(Undo::PutBack(mut a))),
                Self::Recorded(Some(Undo::PutBack(b))),
            ) => {
                a.extend(b);
                Self::Recorded(Some(Undo::PutBack(a)))
            }
            // One part created items and the other moved them: no single undo does both.
            (Self::Recorded(Some(_)), Self::Recorded(Some(_))) => Self::Unrecorded,
        }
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
/// administrator when `elevate`). The files to replace need the engine to write over them
/// without asking (`FOF_NOCONFIRMATION`), everything else to get a new name rather than a
/// question if its name is taken after all (see [`settled_flags`]): when both kinds are there,
/// they run one after the other.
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
fn with_failures(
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

/// Runs `op` as administrator (#586), after it failed for lack of permission. The system asks
/// for that permission (UAC) and the engine shows no window of its own (`FOF_NO_UI`): progress
/// goes to `progress`, and setting `progress.cancel` stops it before the next item, as for any
/// operation Arke tracks. Arke has settled every name conflict ([`SettledOp`]); a name taken
/// after that stops the operation instead of being replaced ([`guard`]). Items too big for the
/// Recycle Bin stay where they are and are reported, as in [`perform_tracked`]. Nothing is
/// recorded to undo: putting the items back would need the same permission.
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

/// What the progress sink checks before each item it is about to write ([`guard`]).
struct Guard {
    /// The files the user chose to replace, as they saw them, by
    /// [`arke_core::path::compare_key`]: looked up once per item, so thousands of them cost no
    /// more per item than one (#642).
    replaced: std::collections::HashMap<String, Seen>,
    /// Targets found free so far ([`arke_core::path::compare_key`]). The operation makes them,
    /// so nothing but what it puts there can be inside one yet: items going into one need no
    /// look (one per file in a folder tree copied whole, a network round trip on a share).
    made: std::cell::RefCell<std::collections::HashSet<String>>,
}

impl Guard {
    fn new(replaced: Vec<Seen>) -> Self {
        Self {
            replaced: replaced
                .into_iter()
                .map(|seen| (arke_core::path::compare_key(&seen.path), seen))
                .collect(),
            made: std::cell::RefCell::default(),
        }
    }

    /// The file the user chose to replace at `target`, if any. Past `MAX_PATH` the engine
    /// reports folders by their 8.3 names (#645), which are read back to the long ones.
    fn replaced_at(&self, target: &Path) -> Option<&Seen> {
        use arke_core::path::compare_key;
        if self.replaced.is_empty() {
            return None;
        }
        self.replaced.get(&compare_key(target)).or_else(|| {
            target
                .to_string_lossy()
                .contains('~')
                .then(|| long_form(target))
                .and_then(|long| self.replaced.get(&compare_key(&long)))
        })
    }

    /// The target `name` (or the source's own name) in `folder`.
    fn target(source: Option<&Path>, folder: &Path, name: Option<&str>) -> Option<PathBuf> {
        let name = name
            .map(std::ffi::OsStr::new)
            .or_else(|| source.and_then(Path::file_name))?;
        Some(folder.join(name))
    }

    /// Whether the item goes into a folder this operation made: then it is free too, and noted.
    fn inside_made(
        &self,
        source: Option<&Path>,
        folder: Option<&Path>,
        name: Option<&str>,
    ) -> bool {
        use arke_core::path::compare_key;
        let Some(folder) = folder else {
            return false;
        };
        if !self.made.borrow().contains(&compare_key(folder)) {
            return false;
        }
        if let Some(target) = Self::target(source, folder, name) {
            self.made.borrow_mut().insert(compare_key(&target));
        }
        true
    }

    /// Notes a target found free (`free` from [`guard`]).
    fn note_free(&self, free: Option<PathBuf>) {
        if let Some(target) = free {
            self.made
                .borrow_mut()
                .insert(arke_core::path::compare_key(&target));
        }
    }
}

/// Whether an item of a copy or move (or of an operation run as administrator) may be written as
/// `name` (its own when `None`) in `folder`: `Err` with where it would go when something the
/// user didn't choose to replace (`replaced`) has that name now, or when where it goes can't be
/// worked out. The engine asks nothing and would replace it, so the item is refused instead.
/// `Ok` with the target when nothing is there, `Ok(None)` when what is there may be written over.
/// Called by the [`Recorder`] before each item.
fn guard(
    replaced: &[Seen],
    source: Option<&Path>,
    folder: Option<&Path>,
    name: Option<&str>,
) -> Result<Option<PathBuf>, PathBuf> {
    let name = name
        .map(std::ffi::OsStr::new)
        .or_else(|| source.and_then(Path::file_name));
    let (Some(folder), Some(name)) = (folder, name) else {
        return Err(source.map_or_default(Path::to_path_buf));
    };
    let target = folder.join(name);
    // Arke itself may not be allowed to look (a folder only administrators can read): then it
    // can't be told free either.
    let found = match std::fs::symlink_metadata(arke_core::path::verbatim(&target)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(Found::UNKNOWN),
        Ok(meta) => Some(Found {
            is_dir: meta.is_dir(),
            size: meta.len(),
            modified: meta.modified().ok(),
        }),
    };
    if found.is_none() {
        Ok(Some(target))
    } else if SettledOp::may_write(replaced, source, &target, found.as_ref()) {
        Ok(None)
    } else {
        Err(target)
    }
}

/// How to undo moving `from` to `now`.
fn put_back(from: &Path, now: &Path) -> Option<PutBack> {
    Some(PutBack {
        now: now.to_string_lossy().into_owned(),
        parent: from.parent()?.to_path_buf(),
        name: from.file_name()?.to_string_lossy().into_owned(),
    })
}

/// Runs `op` through the copy engine with the [`Recorder`] as its progress sink. `settled`: where
/// the items of a copy or move land (a copy or move without it goes under the items' own names,
/// [`SettledOp::unchecked`]), or for another operation run as administrator, that operation.
/// `elevate`: run it as administrator ([`perform_elevated`]).
fn perform_recorded(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
    progress: Option<std::sync::Arc<crate::types::OpProgress>>,
    settled: Option<&SettledOp>,
    elevate: bool,
) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
    let unchecked;
    let settled = match settled {
        None if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) => {
            unchecked = SettledOp::unchecked(op.clone());
            Some(&unchecked)
        }
        other => other,
    };
    let recycled = match op {
        FileOp::Delete {
            paths,
            recycle: true,
        } => Some(paths.as_slice()),
        _ => None,
    };
    // The engine reports items past `MAX_PATH` by their 8.3 names: recycled ones, and moved ones
    // (#645), whose undo would otherwise put them back under those names.
    let shorts = match (recycled, settled) {
        (Some(paths), _) => short_forms(paths.iter().map(PathBuf::as_path)),
        (None, Some(settled)) if settled.is_move() => {
            short_forms(settled.items.iter().map(|item| item.source.as_path()))
        }
        _ => Vec::new(),
    };
    let top = match op {
        // A permanent delete run as administrator goes through the engine too (Arke's own walk
        // can't), which also reports what is inside each item.
        FileOp::Delete { paths, .. } if recycled.is_some() || elevate => {
            Some(TopItems::new(paths, &shorts))
        }
        _ => None,
    };
    // A copy or move always: the engine asks about nothing (`run`), so every target is checked.
    // Run as administrator, an operation whose names the engine doesn't settle by renaming.
    let guard = settled.and_then(|settled| match &settled.op {
        FileOp::Copy { .. } | FileOp::Move { .. } => Some(Guard::new(settled.replaced.clone())),
        _ if elevate && !settled.renames_on_collision() => Some(Guard::new(Vec::new())),
        _ => None,
    });
    let cancel = progress.clone();
    let recorder: IFileOperationProgressSink = Recorder {
        done: std::cell::RefCell::new(Vec::new()),
        progress,
        failed: std::cell::RefCell::new(Vec::new()),
        top,
        guard,
    }
    .into();
    let mut failed = Vec::new();
    let mut unrecorded = false;
    let mut direct = Vec::new();
    // Run as administrator, everything goes through the engine: only it can ask for that.
    let engine_part = if elevate {
        Some(std::borrow::Cow::Borrowed(op))
    } else {
        direct_part(op, cancel.as_deref(), &mut direct, &mut failed)
    };
    let result = match engine_part {
        Some(part) => run(
            &part,
            owner,
            silent,
            Some(&recorder),
            &mut failed,
            &mut unrecorded,
            settled,
            elevate,
        ),
        None => Ok(OpOutcome::Done),
    };
    // SAFETY: recorder wraps the Recorder created above on this thread; as_impl returns it.
    let sink = unsafe { windows::core::AsImpl::<Recorder>::as_impl(&recorder) };
    let mut done = direct;
    done.extend(sink.done.take());
    failed.extend(failures(sink.failed.take()));
    long_names_back(&shorts, &mut done);
    if let Some(paths) = recycled {
        let cancelled = cancel.is_some_and(|p| p.cancel.load(std::sync::atomic::Ordering::Relaxed));
        if matches!(result, Ok(OpOutcome::Cancelled)) && !cancelled {
            bad_names_inside(paths, &done, &mut failed);
        }
    }
    explain(&mut failed);
    // With Arke's own progress there is no error UI (FOF_NOERRORUI); report failures at the end.
    // An item refused because its name was taken stops the engine, which may then report the
    // whole operation as failed: what was refused is what to report.
    let refused = failed
        .iter()
        .any(|f| f.reason == arke_core::failure::FailReason::NameTaken);
    let result = match result {
        Ok(_) if !failed.is_empty() => Err(PlatformError::Items { failed }),
        Err(_) if refused => Err(PlatformError::Items { failed }),
        other => other,
    };
    if unrecorded {
        return (result, EngineUndo::Unrecorded);
    }
    (result, EngineUndo::Recorded(undo_from(done)))
}

/// A recycled item's key for [`long_names_back`]: its folder in long form plus its own name, both
/// lowercased. The folder still exists after the item is gone, so it can be expanded, and any mix of
/// short and long folder names (a temp folder like `RUNNER~1`) compares equal.
fn recycled_key(folder: &Path, name: &std::ffi::OsStr) -> (String, String) {
    (
        long_form(folder).to_string_lossy().to_lowercase(),
        name.to_string_lossy().to_lowercase(),
    )
}

/// `path` with every 8.3 component expanded, or as given when that fails.
fn long_form(path: &Path) -> PathBuf {
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    let wide = windows::core::HSTRING::from(arke_core::path::verbatim(path).as_os_str());
    let mut buf = vec![0u16; 32_768];
    // SAFETY: `wide` is NUL-terminated and buf is writable for its whole length.
    let len = unsafe { GetLongPathNameW(&wide, Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return path.to_path_buf();
    }
    arke_core::path::unverbatim(&PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Short (8.3) names of items whose paths are past `MAX_PATH`, which the copy engine reports
/// recycled and moved items by. Mapped back with [`long_names_back`] so undo restores the real
/// names. Costs nothing more than a length count for a path that fits.
fn short_forms<'a>(paths: impl Iterator<Item = &'a Path>) -> Vec<((String, String), PathBuf)> {
    paths
        .filter(|p| arke_core::path::over_max_path(p))
        .filter_map(|path| {
            let folder = path.parent()?;
            let short = long_path::short_form(path)?;
            let name = short.file_name()?.to_os_string();
            Some((recycled_key(folder, &name), path.to_path_buf()))
        })
        .collect()
}

/// Replaces short (8.3) origins of recycled or moved items with the paths that were asked for.
fn long_names_back(shorts: &[((String, String), PathBuf)], done: &mut [Done]) {
    if shorts.is_empty() {
        return;
    }
    for item in done {
        if let Done::Relocated { from, .. } = item {
            let from_plain = arke_core::path::unverbatim(from);
            let (Some(folder), Some(name)) = (from_plain.parent(), from_plain.file_name()) else {
                continue;
            };
            let key = recycled_key(folder, name);
            if let Some((_, long)) = shorts.iter().find(|(short, _)| *short == key) {
                from.clone_from(long);
            }
        }
    }
}

/// What of `op` is done here rather than by the engine: a rename, a new folder or a new file whose
/// path is past `MAX_PATH` (#645). The shell can't take such a path on a share at all, and on a
/// drive the engine works by 8.3 names and reports the item by them, so its undo would bring back
/// the 8.3 name. Done here by the file system with `\\?\` paths ([`long_path`]), each as the
/// engine would do it: nothing is replaced, and what fails is reported with the rest. Returns what
/// is left for the engine, `None` when nothing is; for an operation with no such path, all of it.
fn direct_part<'a>(
    op: &'a FileOp,
    progress: Option<&crate::types::OpProgress>,
    done: &mut Vec<Done>,
    failed: &mut Vec<ItemFailure>,
) -> Option<std::borrow::Cow<'a, FileOp>> {
    use arke_core::path::over_max_path;
    use std::borrow::Cow;
    let long = |path: &Path, name: &str| {
        over_max_path(path) || path.parent().is_some_and(|p| over_max_path(&p.join(name)))
    };
    match op {
        FileOp::Rename { path, new_name } if long(path, new_name) => {
            direct_rename(path, new_name, progress, done, failed);
            None
        }
        FileOp::RenameMany { items } if items.iter().any(|(p, n)| long(p, n)) => {
            let mut rest = Vec::new();
            for (path, new_name) in items {
                if long(path, new_name) {
                    direct_rename(path, new_name, progress, done, failed);
                } else {
                    rest.push((path.clone(), new_name.clone()));
                }
            }
            (!rest.is_empty()).then_some(Cow::Owned(FileOp::RenameMany { items: rest }))
        }
        FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name }
            if over_max_path(&parent.join(name)) =>
        {
            let path = parent.join(name);
            let folder = matches!(op, FileOp::NewFolder { .. });
            match long_path::create(&path, folder) {
                Ok(()) => {
                    done.push(Done::Created(path));
                    if let Some(p) = progress {
                        p.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Err(error) => failed.push(ItemFailure::new(
                    path,
                    arke_core::failure::from_io(&error),
                    error.to_string(),
                )),
            }
            None
        }
        _ => Some(Cow::Borrowed(op)),
    }
}

/// Renames `path` to `new_name` in its folder with `\\?\` paths ([`direct_part`]).
fn direct_rename(
    path: &Path,
    new_name: &str,
    progress: Option<&crate::types::OpProgress>,
    done: &mut Vec<Done>,
    failed: &mut Vec<ItemFailure>,
) {
    let Some(folder) = path.parent() else {
        return;
    };
    let target = folder.join(new_name);
    match long_path::rename(path, &target) {
        Ok(()) => {
            done.push(Done::Relocated {
                from: path.to_path_buf(),
                now: target.to_string_lossy().into_owned(),
            });
            if let Some(p) = progress {
                p.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        Err(error) => failed.push(ItemFailure::new(
            path.to_path_buf(),
            arke_core::failure::from_hresult(error.code().0),
            message(&error),
        )),
    }
}

/// Entries looked at, at most, when finding out why a folder couldn't be recycled.
const SCAN_MAX: usize = 20_000;

/// The copy engine gives up on a folder holding names it can't handle (`x.`, `con`) and reports
/// the whole operation as cancelled, with no error. When the user didn't cancel, finds such
/// folders among those not recycled so the report says why.
fn bad_names_inside(paths: &[PathBuf], done: &[Done], failed: &mut Vec<ItemFailure>) {
    for path in paths {
        let recycled = done
            .iter()
            .any(|d| matches!(d, Done::Relocated { from, .. } if from == path));
        if recycled || failed.iter().any(|f| f.path == *path) {
            continue;
        }
        if holds_bad_name(&arke_core::path::verbatim(path)) {
            failed.push(ItemFailure::new(
                path.clone(),
                arke_core::failure::FailReason::BadNameInside,
                String::new(),
            ));
        }
    }
}

/// Whether the folder at `root` (a `\\?\` path) holds an item the shell can't handle.
fn holds_bad_name(root: &Path) -> bool {
    let mut dirs = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > SCAN_MAX {
                return false;
            }
            if entry
                .file_name()
                .to_str()
                .is_some_and(arke_core::path::shell_unsafe_name)
            {
                return true;
            }
            if entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
            {
                dirs.push(entry.path());
            }
        }
    }
    false
}

/// Why a path to delete couldn't even be handed to the copy engine; `None` when it is already
/// gone (deleted meanwhile, which counts as done).
fn unqueued(path: &Path, error: &windows::core::Error) -> Option<ItemFailure> {
    use arke_core::failure::FailReason;
    if std::fs::symlink_metadata(arke_core::path::verbatim(path))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    let reason = arke_core::failure::from_hresult(error.code().0);
    // It exists, so "not found" or "bad device" means the shell can't parse its name.
    let bad_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(arke_core::path::shell_unsafe_name)
        || reason == FailReason::Gone
        || error.code() == windows::Win32::Foundation::ERROR_BAD_DEVICE.to_hresult()
        || error.code() == windows::Win32::Foundation::ERROR_INVALID_NAME.to_hresult();
    Some(ItemFailure::new(
        path.to_path_buf(),
        if bad_name {
            FailReason::BadName
        } else {
            reason
        },
        message(error),
    ))
}

/// Undoes an operation: moves items back, or recycles newly created ones.
pub fn undo(
    undo: &Undo,
    owner: Option<WindowRef>,
    silent: bool,
) -> Result<OpOutcome, PlatformError> {
    undo_with(undo, owner, silent, None)
}

/// Undo with progress shown in Arke instead of Windows' progress window.
pub fn undo_tracked(
    undo: &Undo,
    owner: Option<WindowRef>,
    progress: &std::sync::Arc<crate::types::OpProgress>,
) -> Result<OpOutcome, PlatformError> {
    let recorder: IFileOperationProgressSink = Recorder {
        done: std::cell::RefCell::new(Vec::new()),
        progress: Some(Arc::clone(progress)),
        failed: std::cell::RefCell::new(Vec::new()),
        // Undoing a copy recycles the copies: count those like any recycle.
        top: match undo {
            Undo::Remove(paths) => Some(TopItems::new(paths, &[])),
            Undo::PutBack(_) => None,
        },
        // Putting items back asks nothing (`undo_with`): one whose old name is taken now stays
        // where it is, reported, and nothing there is replaced.
        guard: match undo {
            Undo::PutBack(_) => Some(Guard::new(Vec::new())),
            Undo::Remove(_) => None,
        },
    }
    .into();
    HIDE_PROGRESS.set(true);
    let result = undo_with(undo, owner, false, Some(&recorder));
    HIDE_PROGRESS.set(false);
    // SAFETY: recorder wraps the Recorder created above on this thread; as_impl returns it.
    let sink = unsafe { windows::core::AsImpl::<Recorder>::as_impl(&recorder) };
    let refused: Vec<ItemFailure> = failures(sink.failed.take())
        .into_iter()
        .filter(|f| f.reason == arke_core::failure::FailReason::NameTaken)
        .collect();
    if refused.is_empty() {
        result
    } else {
        Err(PlatformError::Items { failed: refused })
    }
}

fn undo_with(
    undo: &Undo,
    owner: Option<WindowRef>,
    silent: bool,
    sink: Option<&IFileOperationProgressSink>,
) -> Result<OpOutcome, PlatformError> {
    match undo {
        // Created items already gone count as undone.
        Undo::Remove(paths) => run(
            &FileOp::Delete {
                paths: paths.clone(),
                recycle: true,
            },
            owner,
            silent,
            sink,
            &mut Vec::new(),
            // An undo isn't offered for undo itself: without the sink only its progress is lost.
            &mut false,
            None,
            false,
        ),
        Undo::PutBack(items) => {
            let _com = Com::init()?;
            // SAFETY: COM is initialized on this thread.
            let fo: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }?;
            let mut queued = 0usize;
            let mut refused = Vec::new();
            for item in items {
                if put_back_directly(item, &mut refused) {
                    continue;
                }
                queued += 1;
                let w = wide(long_path::shell_form(Path::new(&item.now)).as_os_str());
                // SAFETY: w is a NUL-terminated wide string that outlives the call.
                let now = unsafe {
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None)
                }
                .map_err(|e| {
                    log::warn!("undo: {} can't be found: {e}", item.now);
                    PlatformError::Missing {
                        name: item.name.clone(),
                    }
                })?;
                // A move that merged a folder into one of the same name moved its items one by
                // one and removed the folder they were in: it comes back for them.
                let parent = arke_core::path::verbatim(&item.parent);
                if std::fs::symlink_metadata(&parent)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    && let Err(error) = std::fs::create_dir_all(&parent)
                {
                    log::warn!("undo: {} can't be made: {error}", item.parent.display());
                }
                let name = wide(&item.name);
                // SAFETY: valid interfaces and a live wide string; no per-item sink.
                unsafe {
                    fo.MoveItem(
                        &now,
                        &shell_item(&item.parent)?,
                        PCWSTR(name.as_ptr()),
                        None,
                    )
                }?;
            }
            if queued == 0 {
                forget_recycled(items.iter().map(|item| item.now.as_str()));
                return with_failures(Ok(OpOutcome::Done), refused);
            }
            let cookie = sink.and_then(|sink| {
                // SAFETY: valid interfaces; the sink stays registered until Unadvise below.
                unsafe { fo.Advise(sink) }
                    .inspect_err(|e| log::warn!("copy engine didn't take the progress sink: {e}"))
                    .ok()
            });
            // With Arke's sink, which refuses any old name that is taken now, a name taken in the
            // moment after its look gets a new one instead of a question. Without it Windows asks
            // as it always did, but only where its window is shown: with Arke's progress
            // (`FOF_SILENT`) the engine would wait on a question nobody sees (#642), so the name
            // is renamed then too.
            let flags = if cookie.is_some() || HIDE_PROGRESS.get() {
                FOF_RENAMEONCOLLISION | FOF_NOCONFIRMMKDIR
            } else {
                FILEOPERATION_FLAGS(0)
            };
            // SAFETY: COM is initialized on this thread and fo was created on it.
            let result = unsafe { finish(&fo, flags, owner, silent, false) };
            if let Some(cookie) = cookie {
                // The operation is over and fo is released right after, sink and all: nothing to
                // do if this fails.
                // SAFETY: the cookie came from Advise on this operation.
                let _ = unsafe { fo.Unadvise(cookie) };
            }
            forget_recycled(items.iter().map(|item| item.now.as_str()));
            with_failures(result, refused)
        }
    }
}

/// Puts `item` back by renaming it with `\\?\` paths when where it is, or where it goes back
/// to, is past `MAX_PATH` (#645): the shell can't take such a path on a share, and on a drive the
/// engine would work by 8.3 names. Returns whether it was handled here; one that goes back to
/// another volume is left to the engine, which copies. A name taken now is refused, never
/// replaced, as the sink refuses it for the engine ([`guard`]); that and any other failure go to
/// `failed`.
fn put_back_directly(item: &PutBack, failed: &mut Vec<ItemFailure>) -> bool {
    use arke_core::failure::{FailReason, from_hresult};
    use arke_core::path::over_max_path;
    let now = Path::new(&item.now);
    let target = item.parent.join(&item.name);
    if !over_max_path(now) && !over_max_path(&target) {
        return false;
    }
    // A move that merged a folder into one of the same name removed the folder its items were
    // in: it comes back for them.
    let parent = arke_core::path::verbatim(&item.parent);
    if std::fs::symlink_metadata(&parent).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && let Err(error) = std::fs::create_dir_all(&parent)
    {
        log::warn!("undo: {} can't be made: {error}", item.parent.display());
    }
    match long_path::rename(now, &target) {
        Ok(()) => true,
        Err(error)
            if error.code() == windows::Win32::Foundation::ERROR_NOT_SAME_DEVICE.to_hresult() =>
        {
            false
        }
        Err(error) => {
            let reason = from_hresult(error.code().0);
            let at = if reason == FailReason::NameTaken {
                target
            } else {
                now.to_path_buf()
            };
            failed.push(ItemFailure::new(at, reason, message(&error)));
            true
        }
    }
}

/// Whether `path` is a top-level Recycle Bin item: `X:/$Recycle.Bin/<SID>/$R...` on NTFS, or
/// `X:/$Recycle.Bin/$R...` on exFAT and FAT drives, whose bin has no folder per user (#330).
/// Neither the bin folders themselves nor anything nested inside an item matches.
pub(crate) fn in_recycle_bin(path: &Path) -> bool {
    use std::path::Component;
    let mut parts = path.components();
    let in_bin = matches!(parts.next(), Some(Component::Prefix(_)))
        && matches!(parts.next(), Some(Component::RootDir))
        && parts
            .next()
            .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"));
    if !in_bin {
        return false;
    }
    let rest: Vec<&str> = parts.filter_map(|c| c.as_os_str().to_str()).collect();
    let item = |name: &str| name.starts_with("$R") && name.len() > 2;
    match rest.as_slice() {
        [name] => item(name),
        [sid, name] => sid.starts_with("S-1-") && item(name),
        _ => false,
    }
}

/// Permanently deletes Recycle Bin items (Arke has already asked) with Arke's own walk, not
/// the copy engine: no Windows dialogs, progress and cancel through `progress`, per-item
/// failures reported while the rest continues (see [`purge::purge_bin`]). If any
/// item is outside the Recycle Bin, the whole batch is rejected and nothing is deleted.
/// Afterwards Explorer and the desktop's bin icon are told the bins changed.
pub fn purge_recycled(
    items: &[crate::types::RecycledItem],
    progress: &crate::types::OpProgress,
) -> Result<OpOutcome, PlatformError> {
    if let Some(stray) = items
        .iter()
        .find(|item| !in_recycle_bin(Path::new(&item.now)))
    {
        return Err(PlatformError::Missing {
            name: stray.now.clone(),
        });
    }
    let entries: Vec<purge::BinItem> = items
        .iter()
        .map(|item| purge::BinItem {
            data: PathBuf::from(&item.now),
            shown: item.from.join(&item.name),
        })
        .collect();
    let result = purge::purge_bin(&entries, progress);
    let mut bins: Vec<&Path> = entries.iter().filter_map(|e| e.data.parent()).collect();
    bins.sort_unstable();
    bins.dedup();
    fast_recycle::notify_bins(&bins);
    result
}

/// After items leave the Recycle Bin, removes the matching `$I...` metadata files (paired
/// with `$R...`) so the bin doesn't keep empty entries. Touches only those `$I` files.
fn forget_recycled<'a>(places: impl Iterator<Item = &'a str>) {
    for now in places {
        let now = Path::new(now);
        if !in_recycle_bin(now) {
            continue;
        }
        // `\\?\`: a name with a trailing period or space only exists that way, and must not
        // look gone when it is still there.
        let now = arke_core::path::verbatim(now);
        // Keep the metadata for items still in the bin (move or delete failed).
        if std::fs::symlink_metadata(&now).is_ok() {
            continue;
        }
        let Some(name) = now.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let info = now.with_file_name(format!("$I{}", &name[2..]));
        if info.is_file() {
            let _ = std::fs::remove_file(info);
        }
    }
}

/// Runs `op` through the copy engine. Items to delete that the engine can't even take (their
/// names, say) go to `skipped` while the rest still run; items already gone are left out.
/// `unrecorded` is set when the engine ran without taking `sink`, so the sink saw none of it.
/// `settled`: for a copy or move, where its items land (without it, under their own names into
/// the destination); `elevate`: run as administrator.
#[expect(
    clippy::too_many_lines,
    reason = "each kind of operation queued in turn"
)]
fn run(
    op: &FileOp,
    owner: Option<WindowRef>,
    silent: bool,
    sink: Option<&IFileOperationProgressSink>,
    skipped: &mut Vec<ItemFailure>,
    unrecorded: &mut bool,
    settled: Option<&SettledOp>,
    elevate: bool,
) -> Result<OpOutcome, PlatformError> {
    let _com = Com::init()?;
    // SAFETY: COM is initialized on this thread.
    let fo: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }?;
    let mut flags = if silent {
        FOF_NO_UI
    } else {
        FILEOPERATION_FLAGS(0)
    };
    // IFileOperation arguments below are valid interfaces or wide strings that outlive the
    // calls; per-item sinks are always None.
    match op {
        FileOp::Copy { .. } | FileOp::Move { .. } => {
            let unchecked;
            let settled = if let Some(settled) = settled {
                settled
            } else {
                unchecked = SettledOp::unchecked(op.clone());
                &unchecked
            };
            let is_copy = matches!(op, FileOp::Copy { .. });
            flags |= settled_flags(settled);
            if settled.items.is_empty() {
                return Ok(OpOutcome::Done);
            }
            let mut folder: Option<(&Path, IShellItem)> = None;
            for placed in &settled.items {
                let item = shell_item(&placed.source)?;
                // Most items go into the same folder as the one before.
                let known = folder
                    .as_ref()
                    .filter(|(path, _)| *path == placed.folder.as_path())
                    .map(|(_, into)| into.clone());
                let into = if let Some(into) = known {
                    into
                } else {
                    let into = shell_item(&placed.folder)?;
                    folder = Some((placed.folder.as_path(), into.clone()));
                    into
                };
                // "Keep both": the free name Arke picked. An item past `MAX_PATH` may be handed
                // over by its 8.3 name (`shell_item`): it keeps its own (#645).
                let new_name = placed
                    .new_name()
                    .map(wide)
                    .or_else(|| own_name_if_shortened(&placed.source).map(wide));
                let name = new_name
                    .as_ref()
                    .map_or_else(PCWSTR::null, |n| PCWSTR(n.as_ptr()));
                if is_copy {
                    // SAFETY: valid interfaces, a null or live wide string; no per-item sink.
                    unsafe { fo.CopyItem(&item, &into, name, None) }
                } else {
                    // SAFETY: valid interfaces, a null or live wide string; no per-item sink.
                    unsafe { fo.MoveItem(&item, &into, name, None) }
                }?;
            }
        }
        FileOp::Delete { paths, recycle } => {
            if *recycle {
                flags |= FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE;
                if elevate {
                    // With no window of the engine's own (FOF_NO_UI), an item that can't go to
                    // the Recycle Bin after all would be deleted for good without a word; this
                    // makes the engine warn first instead (#586).
                    flags |= FOF_WANTNUKEWARNING;
                }
            } else {
                // Arke has already confirmed the permanent delete.
                flags |= FOF_NOCONFIRMATION;
            }
            let mut queued = 0usize;
            for path in paths {
                let w = wide(path.as_os_str());
                // SAFETY: w is a NUL-terminated wide string that outlives the call.
                let item = unsafe {
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None)
                };
                match item {
                    Ok(item) => {
                        // SAFETY: a valid interface; no per-item sink.
                        unsafe { fo.DeleteItem(&item, None) }?;
                        queued += 1;
                    }
                    Err(error) => skipped.extend(unqueued(path, &error)),
                }
            }
            if queued == 0 {
                return Ok(OpOutcome::Done);
            }
        }
        FileOp::Rename { path, new_name } => {
            let name = wide(new_name);
            // SAFETY: a valid interface and a live wide string; no per-item sink.
            unsafe { fo.RenameItem(&shell_item(path)?, PCWSTR(name.as_ptr()), None) }?;
        }
        FileOp::RenameMany { items } => {
            for (path, new_name) in items {
                let name = wide(new_name);
                // SAFETY: a valid interface and a live wide string; no per-item sink.
                unsafe { fo.RenameItem(&shell_item(path)?, PCWSTR(name.as_ptr()), None) }?;
            }
        }
        FileOp::NewFolder { parent, name } => {
            if elevate && settled.is_some_and(SettledOp::renames_on_collision) {
                flags |= FOF_RENAMEONCOLLISION;
            }
            let name = wide(name);
            // SAFETY: a valid interface and a live wide string; no template, no per-item sink.
            unsafe {
                fo.NewItem(
                    &shell_item(parent)?,
                    FILE_ATTRIBUTE_DIRECTORY.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    None,
                )
            }?;
        }
        FileOp::NewFile { parent, name } => {
            if elevate && settled.is_some_and(SettledOp::renames_on_collision) {
                flags |= FOF_RENAMEONCOLLISION;
            }
            let name = wide(name);
            // SAFETY: a valid interface and a live wide string; no template, no per-item sink.
            unsafe {
                fo.NewItem(
                    &shell_item(parent)?,
                    FILE_ATTRIBUTE_NORMAL.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR::null(),
                    None,
                )
            }?;
        }
    }
    let cookie = sink.and_then(|sink| {
        // SAFETY: valid interfaces; the sink stays registered until Unadvise below.
        unsafe { fo.Advise(sink) }
            .inspect_err(|e| {
                // The operation still runs, but nothing records what it does.
                log::warn!("copy engine didn't take the progress sink: {e}");
                *unrecorded = true;
            })
            .ok()
    });
    // SAFETY: COM is initialized on this thread and fo was created on it.
    let result = unsafe { finish(&fo, flags, owner, silent, elevate) };
    if let Some(cookie) = cookie {
        // The operation is over and fo is released right after, sink and all: nothing to do if
        // this fails.
        // SAFETY: the cookie came from Advise on this operation.
        let _ = unsafe { fo.Unadvise(cookie) };
    }
    result
}

/// The item's own name when [`shell_item`] hands it to the engine by its 8.3 name, which the
/// engine would otherwise give the copy; `None` for every path that fits `MAX_PATH`.
fn own_name_if_shortened(path: &Path) -> Option<&std::ffi::OsStr> {
    let name = path.file_name()?;
    (long_path::shell_form(path).file_name() != Some(name)).then_some(name)
}

/// What a copy or move adds to the engine's flags, so that its conflict dialog never comes up.
/// Arke has settled every name, and the sink refuses any target taken by anything else ([`guard`])
/// before the engine gets to it; a folder of the same name never reaches the engine either (Arke
/// hands over its items instead). Files the user chose to replace run on their own
/// ([`engine_settled`]) and are written over without asking (`FOF_NOCONFIRMATION`). Everything
/// else gets a new name should its name be taken after all, in the moment between the sink's look
/// and the write (`FOF_RENAMEONCOLLISION`), which is also how the engine names a copy beside
/// itself, as File Explorer does ("a - Copy.txt"). Other confirmations stay as Windows asks them;
/// with Arke's progress there is no window to ask in (`FOF_NOERRORUI`), so an item whose
/// properties the destination can't keep fails ([`FailReason::PropertiesLost`]) and Arke asks.
/// Run again once the user agrees ([`SettledOp::drop_properties`]), it goes without them
/// (`FOF_NOCONFIRMATION`).
///
/// [`FailReason::PropertiesLost`]: arke_core::failure::FailReason::PropertiesLost
fn settled_flags(settled: &SettledOp) -> FILEOPERATION_FLAGS {
    let flags = if settled.renames_on_collision() {
        FOF_RENAMEONCOLLISION | FOF_NOCONFIRMMKDIR
    } else {
        debug_assert!(
            settled
                .items
                .iter()
                .all(|item| item.landing == Landing::Replaces),
            "only files to replace run without a question"
        );
        FOF_NOCONFIRMATION | FOF_NOCONFIRMMKDIR
    };
    if settled.drop_properties {
        flags | FOF_NOCONFIRMATION
    } else {
        flags
    }
}

/// Sets flags and owner window, performs the operations and maps the result. `elevate`: run them
/// as administrator, with the system's permission prompt (UAC) as the only window; the owner
/// window keeps that prompt in front of Arke.
///
/// # Safety
/// COM must be initialized on this thread and `fo` created on it.
unsafe fn finish(
    fo: &IFileOperation,
    flags: FILEOPERATION_FLAGS,
    owner: Option<WindowRef>,
    silent: bool,
    elevate: bool,
) -> Result<OpOutcome, PlatformError> {
    let flags = if silent { flags | FOF_NO_UI } else { flags };
    let flags = if elevate {
        flags | FOFX_REQUIREELEVATION | FOF_NO_UI
    } else {
        flags
    };
    // With Arke's own progress: no progress window (FOF_SILENT) and no error UI
    // (FOF_NOERRORUI; failures are skipped and reported at the end). Confirmations remain, but
    // the engine asks some of them in its progress window: a name conflict it put off to the end
    // of a long copy (COPYENGINE_S_PENDING) is asked there, hidden, and the operation waits for
    // ever with neither progress nor a way to cancel (#642, in 0.10, when Windows still asked
    // about a paste's names). So nothing that can meet a taken name runs here without
    // FOF_NOCONFIRMATION or FOF_RENAMEONCOLLISION (`settled_flags`, `undo_with`).
    let flags = if HIDE_PROGRESS.get() {
        flags | windows::Win32::UI::Shell::FOF_SILENT | windows::Win32::UI::Shell::FOF_NOERRORUI
    } else {
        flags
    };
    // SAFETY: guaranteed by the caller, see `# Safety`.
    unsafe { fo.SetOperationFlags(flags) }?;
    if let (Some(hwnd), false) = (owner, silent) {
        // Parent dialogs to the Arke window; failure doesn't affect the operation.
        // SAFETY: guaranteed by the caller; the window handle is only a parent for dialogs.
        let _ = unsafe { fo.SetOwnerWindow(HWND(hwnd.raw() as *mut _)) };
    }
    // SAFETY: guaranteed by the caller, see `# Safety`.
    let result = unsafe { fo.PerformOperations() };
    // SAFETY: guaranteed by the caller, see `# Safety`.
    let aborted = unsafe { fo.GetAnyOperationsAborted() }.is_ok_and(windows::core::BOOL::as_bool);
    match result {
        Ok(()) if aborted => Ok(OpOutcome::Cancelled),
        Ok(()) => Ok(OpOutcome::Done),
        Err(e)
            if e.code() == ERROR_CANCELLED.to_hresult()
                || e.code() == COPYENGINE_E_USER_CANCELLED =>
        {
            Ok(OpOutcome::Cancelled)
        }
        Err(e) => Err(e.into()),
    }
}

// ───────────────────────── Clipboard ─────────────────────────

/// CF_HDROP payload: a DROPFILES header plus a double-NUL-terminated list of wide paths.
pub(crate) fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    // SAFETY: DROPFILES is a #[repr(C)] plain-data struct; reading its bytes is sound.
    let header_bytes = unsafe {
        std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<DROPFILES>())
    };
    let mut bytes = header_bytes.to_vec();
    for path in paths {
        for unit in wide(path.as_os_str()) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes
}

// ───────────────────────── Drag to other apps ─────────────────────────

/// Drags files out to other apps (browser uploads, mail attachments, Explorer, desktop).
///
/// The data object carries CF_HDROP, plus Shell IDList Array for files on local drives (see
/// [`drag_data_object`]). The drop target picks copy, move or link.
///
/// Call on the UI thread (GPUI has called OleInitialize) while the left button is down, with
/// GPUI told the modal drag loop runs (`gpui_windows::begin_modal_drag`).
/// Runs Windows' modal drag loop until drop or cancel; the window keeps repainting.
/// Returns what the target did, or `None` if nothing was dropped. `image` is the
/// precomputed drag image. `after_lost_press`: see the app's `Shell::drag_out`.
pub fn drag_out(
    paths: &[PathBuf],
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
) -> Result<Option<DragOutcome>, PlatformError> {
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};

    if paths.is_empty() {
        return Ok(None);
    }
    let data = drag_data_object(paths)?;
    add_hdrop(&data, paths)?;
    drag_object_out(
        &data,
        image,
        after_lost_press,
        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
    )
}

/// Runs Windows' drag loop for `data`, offering `effects` to the drop target (see
/// [`drag_out`]). UI thread, with GPUI told the modal drag loop runs.
pub fn drag_object_out(
    data: &windows::Win32::System::Com::IDataObject,
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
    effects: windows::Win32::System::Ole::DROPEFFECT,
) -> Result<Option<DragOutcome>, PlatformError> {
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
    use windows::Win32::UI::Shell::SHDoDragDrop;

    if let Some(image) = image {
        crate::windows::dragimage::attach(data, image);
    }
    // Custom drop source: cancel when the cursor returns to the Arke window so Arke's
    // internal drag can take over.
    let home = drag_home();
    let source = drag_source::ReturnAware::new(home, after_lost_press);
    let returned = Rc::clone(&source.returned);
    let source: windows::Win32::System::Ole::IDropSource = source.into();
    // SAFETY: SHDoDragDrop runs on the UI thread, which is OLE-initialized.
    let effect = unsafe { SHDoDragDrop(None, data, &source, effects) }?;
    if returned.get() {
        return Ok(Some(DragOutcome::Returned));
    }
    Ok(if effect.0 & DROPEFFECT_MOVE.0 != 0 {
        Some(DragOutcome::Moved)
    } else if effect.0 & (DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0) != 0 {
        Some(DragOutcome::Copied)
    } else {
        None
    })
}

/// The Arke window the drag started in: the one holding the mouse since the press. A press on a
/// window behind another program doesn't activate it (like Explorer, so the window doesn't cover
/// the drop target), so the active window can be none; it is the fallback.
fn drag_home() -> HWND {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetCapture};
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
    // SAFETY: a plain query about this thread's windows.
    let captured = unsafe { GetCapture() };
    if captured.is_invalid() {
        // SAFETY: a plain query about this thread's windows.
        unsafe { GetActiveWindow() }
    } else {
        // SAFETY: a plain query about a window of this thread.
        unsafe { GetAncestor(captured, GA_ROOT) }
    }
}

/// Puts the paths on `data` as CF_HDROP, the format most drop targets read.
fn add_hdrop(
    data: &windows::Win32::System::Com::IDataObject,
    paths: &[PathBuf],
) -> Result<(), PlatformError> {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Com::{
        DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
    };
    let mut mem = Global::new(&hdrop_bytes(paths))?;
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
    };
    let Some(handle) = mem.handle() else {
        return Err(PlatformError::GlobalMemory);
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        u: STGMEDIUM_0 {
            hGlobal: HGLOBAL(handle.0),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // SAFETY: the data object takes ownership of the HGLOBAL once SetData succeeds
    // (fRelease = true); format and medium are valid for the call.
    unsafe {
        data.SetData(
            std::ptr::from_ref(&format),
            std::ptr::from_ref(&medium),
            true,
        )
    }?;
    mem.release();
    Ok(())
}

/// The data object for a drag, before CF_HDROP is added. For files on local drives it also
/// carries Shell IDList Array, as Explorer's drags do: some targets take only that, such as
/// shortcuts on launcher toolbars (#109). `SHCreateDataObject` builds the shell's own object from
/// the PIDLs without binding any handler for the items (Explorer's `GetUIObjectOf` can load a
/// file type's data handler), so no third-party code loads. Network paths keep the plain object:
/// parsing them could wait on the network, and this runs on the UI thread.
///
/// Items of one folder are given as that folder plus one-level child IDs, so the object has the
/// shape of the one Explorer's folder hands out for the same files: a target may expect every ID
/// to be a direct child of the folder in the array, as it always is in Explorer's drags.
/// Items from different folders (search results) use the desktop as the folder and full IDs.
fn drag_data_object(
    paths: &[PathBuf],
) -> windows::core::Result<windows::Win32::System::Com::IDataObject> {
    use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        ILFindLastID, IPersistFolder2, SHBindToParent, SHCreateDataObject, SHParseDisplayName,
    };
    struct Pidls(Vec<*mut ITEMIDLIST>);
    impl Drop for Pidls {
        fn drop(&mut self) {
            for pidl in &self.0 {
                // SAFETY: allocated with CoTaskMemAlloc (SHParseDisplayName, GetCurFolder);
                // freed once each.
                unsafe { CoTaskMemFree(Some(pidl.cast_const().cast())) };
            }
        }
    }
    let plain = || {
        // SAFETY: an empty shell data object, no items, nothing loaded.
        unsafe { SHCreateDataObject::<_, IDataObject>(None, None, None::<&IDataObject>) }
    };
    if paths.iter().any(|p| crate::windows::is_network_path(p)) {
        return plain();
    }
    let parse = |path: &Path| {
        // Past `MAX_PATH`, by a form the shell can parse (#645).
        let name = wide(long_path::shell_form(path).as_os_str());
        let mut pidl = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; pidl is an out variable, owned by the caller on success.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }
            .ok()
            .map(|()| pidl)
    };
    let mut pidls = Pidls(Vec::with_capacity(paths.len() + 1));
    for path in paths {
        let Some(pidl) = parse(path) else {
            return plain();
        };
        pidls.0.push(pidl);
    }
    // The folder's ID as the folder itself gives it (what Explorer's drags carry), which can be
    // shorter than the parsed path's.
    let folder = common_parent(paths).and_then(|_| {
        // SAFETY: the first item's PIDL is valid (Pidls owns it).
        let parent = unsafe { SHBindToParent::<IPersistFolder2>(pidls.0[0].cast_const(), None) };
        let pidl = parent
            // SAFETY: plain call on a valid folder; the folder's copy of its own ID is
            // CoTaskMemAlloc'ed and freed with the others (Pidls).
            .and_then(|folder| unsafe { folder.GetCurFolder() })
            .ok()?;
        pidls.0.push(pidl);
        Some(pidl)
    });
    let last_id = |pidl: &*mut ITEMIDLIST| {
        // SAFETY: pidl is a valid, zero-terminated list from SHParseDisplayName; its last ID
        // points into it and stays valid while Pidls is alive.
        unsafe { ILFindLastID(pidl.cast_const()) }.cast_const()
    };
    let (folder, list): (*const ITEMIDLIST, Vec<*const ITEMIDLIST>) = match folder {
        Some(folder) => (
            folder.cast_const(),
            pidls.0[..paths.len()].iter().map(last_id).collect(),
        ),
        // The desktop (an empty PIDL) as the folder, so full PIDLs are its children and items
        // from different folders go in one object.
        None => (
            DESKTOP_PIDL.as_ptr().cast::<ITEMIDLIST>(),
            pidls.0.iter().map(|p| p.cast_const()).collect(),
        ),
    };
    // SAFETY: the folder and item IDs stay alive (Pidls, or the static empty list) for the call,
    // and the data object keeps its own copy.
    unsafe { SHCreateDataObject::<_, IDataObject>(Some(folder), Some(&list), None::<&IDataObject>) }
        .or_else(|_| plain())
}

/// An empty ITEMIDLIST (the desktop): just its zero terminator.
static DESKTOP_PIDL: [u16; 1] = [0];

/// The folder all `paths` are directly in, if there is one (a drive root has none).
fn common_parent(paths: &[PathBuf]) -> Option<&Path> {
    let (first, rest) = paths.split_first()?;
    let parent = first.parent().filter(|p| !p.as_os_str().is_empty())?;
    rest.iter()
        .all(|p| p.parent() == Some(parent))
        .then_some(parent)
}

/// Whether the top-level window under the cursor is another one than `home`: another program's
/// window on top of Arke (a launcher toolbar, an always-on-top window), or outside Arke
/// altogether. Windows that ignore the mouse (the drag image) aren't counted.
pub fn other_window_at_cursor(home: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint,
    };
    if home.is_invalid() {
        return false;
    }
    let mut cursor = POINT::default();
    // SAFETY: a plain query with a valid out pointer.
    if unsafe { GetCursorPos(&raw mut cursor) }.is_err() {
        return false;
    }
    // SAFETY: a plain window query.
    let hit = unsafe { WindowFromPoint(cursor) };
    if hit.is_invalid() {
        return false;
    }
    // SAFETY: a plain window query; hit is a valid window handle.
    unsafe { GetAncestor(hit, GA_ROOT) != home }
}

/// The top-level window under the cursor and the cursor in its client area (physical pixels).
pub fn window_at_cursor() -> Option<(isize, (i32, i32))> {
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint,
    };
    let mut cursor = POINT::default();
    // SAFETY: a plain query with a valid out pointer.
    unsafe { GetCursorPos(&raw mut cursor) }.ok()?;
    // SAFETY: a plain window query.
    let hit = unsafe { WindowFromPoint(cursor) };
    if hit.is_invalid() {
        return None;
    }
    // SAFETY: a plain window query; hit is a valid window handle.
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    if root.is_invalid() {
        return None;
    }
    // SAFETY: root is a valid window handle; cursor is a valid in/out pointer.
    if !unsafe { ScreenToClient(root, &raw mut cursor) }.as_bool() {
        return None;
    }
    Some((root.0 as isize, (cursor.x, cursor.y)))
}

/// What the drop target did with dragged-out files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOutcome {
    /// The target copied (or linked) them.
    Copied,
    /// The target moved them.
    Moved,
    /// Dragged back onto the Arke window; the Windows drag was cancelled.
    Returned,
}

/// Drop source for dragging out. Behaves like the system default (Esc cancels, releasing
/// the button drops, default cursors), but also cancels once the cursor is back inside the
/// Arke client area so Arke's own drag takes over. Otherwise GPUI reports every drop as a
/// copy and drop targets don't highlight. `#[implement]` output trips two pedantic lints,
/// allowed for this module.
#[expect(
    clippy::ref_as_ptr,
    clippy::inline_always,
    reason = "code generated by #[implement]"
)]
mod drag_source {
    use std::cell::Cell;
    use std::rc::Rc;

    use windows::Win32::Foundation::{
        DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, POINT, RECT,
    };
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Ole::{DROPEFFECT, IDropSource, IDropSource_Impl};
    use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};
    use windows::core::{BOOL, HRESULT};

    /// Distance inside the client edge that counts as "back", so a drag just leaving the
    /// window isn't caught again immediately.
    const INSET: i32 = 8;

    /// [`ReturnAware::answer`].
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Answer {
        Drop,
        Cancel,
        /// Back over Arke: cancel, and Arke's own drag goes on.
        Home,
        Go,
    }

    #[windows::core::implement(IDropSource)]
    pub(super) struct ReturnAware {
        home: HWND,
        pub(super) returned: Rc<Cell<bool>>,
        /// Handed over after another program took the mouse (Alt+Tab, #326): see
        /// the app's `Shell::drag_out`.
        after_lost_press: bool,
        /// Windows has reported the button down in this drag.
        seen_down: Cell<bool>,
    }

    impl ReturnAware {
        pub(super) fn new(home: HWND, after_lost_press: bool) -> Self {
            Self {
                home,
                returned: Rc::default(),
                after_lost_press,
                seen_down: Cell::new(false),
            }
        }

        /// What to do with the button state Windows reports. Released: drop, unless the drag
        /// was handed over after a lost press and the button was never seen down in it (then
        /// it may have been released before the hand-over, and nothing was aimed: cancel).
        /// Held over Arke: hand back to Arke's own drag, which a lost press has ended.
        pub(super) fn answer(&self, button_down: bool, over_home: impl FnOnce() -> bool) -> Answer {
            if !button_down {
                return if self.after_lost_press && !self.seen_down.get() {
                    Answer::Cancel
                } else {
                    Answer::Drop
                };
            }
            self.seen_down.set(true);
            if !self.after_lost_press && over_home() {
                Answer::Home
            } else {
                Answer::Go
            }
        }

        /// Whether the cursor is inside the Arke client area, on Arke itself rather than on
        /// another program's window on top of it (#128).
        fn cursor_home(&self) -> bool {
            if self.home.is_invalid() || super::other_window_at_cursor(self.home) {
                return false;
            }
            // Pointers are valid; home is this thread's window and can't close during the drag
            // loop.
            let mut cursor = POINT::default();
            let mut rect = RECT::default();
            // SAFETY: a valid out pointer.
            if unsafe { GetCursorPos(&raw mut cursor) }.is_err() {
                return false;
            }
            // SAFETY: home is a live window of this thread; a valid out pointer.
            if unsafe { GetClientRect(self.home, &raw mut rect) }.is_err() {
                return false;
            }
            let mut origin = POINT::default();
            // SAFETY: home is a live window of this thread; a valid in/out pointer.
            if !unsafe { ClientToScreen(self.home, &raw mut origin) }.as_bool() {
                return false;
            }
            let (x, y) = (cursor.x - origin.x, cursor.y - origin.y);
            x >= INSET && y >= INSET && x < rect.right - INSET && y < rect.bottom - INSET
        }
    }

    impl IDropSource_Impl for ReturnAware_Impl {
        fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if escape.as_bool() {
                return DRAGDROP_S_CANCEL;
            }
            let down = keys.0 & (MK_LBUTTON.0 | MK_RBUTTON.0) != 0;
            match self.answer(down, || self.cursor_home()) {
                Answer::Drop => DRAGDROP_S_DROP,
                Answer::Cancel => DRAGDROP_S_CANCEL,
                Answer::Home => {
                    self.returned.set(true);
                    DRAGDROP_S_CANCEL
                }
                Answer::Go => HRESULT(0),
            }
        }

        fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }
}

/// Owned HGLOBAL. Call `release` once ownership passes to the system; otherwise freed on drop.
pub struct Global(Option<HGLOBAL>);

impl Global {
    /// Movable global memory holding a copy of `bytes`.
    pub fn new(bytes: &[u8]) -> Result<Self, PlatformError> {
        // SAFETY: allocates movable global memory, owned by the guard below.
        let h = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }?;
        // Freed on drop until released, also when it can't be locked below.
        let global = Self(Some(h));
        // SAFETY: h was just allocated; unlocked below.
        let ptr = unsafe { GlobalLock(h) }.cast::<u8>();
        if ptr.is_null() {
            return Err(PlatformError::ClipboardLock);
        }
        // SAFETY: the locked block has room for bytes.len() bytes and doesn't overlap bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(h) };
        Ok(global)
    }

    /// The memory, as clipboard and data object calls take it; `None` once released.
    pub fn handle(&self) -> Option<HANDLE> {
        self.0.map(|h| HANDLE(h.0))
    }

    /// The system owns the memory now: it isn't freed on drop.
    pub const fn release(&mut self) {
        self.0 = None;
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            // A failure leaves the block allocated; there is nothing else to do in a drop.
            // SAFETY: h was allocated here and not handed to the system.
            let _ = unsafe { GlobalFree(Some(h)) };
        }
    }
}

/// Paths in an HDROP.
pub(crate) fn parse_hdrop(hdrop: HDROP) -> Vec<PathBuf> {
    // SAFETY: hdrop is valid CF_HDROP memory; u32::MAX queries the count.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    (0..count)
        .map(|i| {
            // SAFETY: hdrop is valid CF_HDROP memory and i a valid index; no buffer queries the
            // length.
            let len = unsafe { DragQueryFileW(hdrop, i, None) } as usize;
            let mut buf = vec![0u16; len + 1];
            // SAFETY: as above; the buffer is sized from the reported length.
            let n = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) } as usize;
            PathBuf::from(OsString::from_wide(&buf[..n.min(len)]))
        })
        .collect()
}

/// Open clipboard, closed on drop.
struct OpenedClipboard;

impl OpenedClipboard {
    /// Retries for about 0.5 s while another app holds the clipboard.
    fn open(owner: Option<HWND>) -> Result<Self, PlatformError> {
        for _ in 0..25 {
            // SAFETY: owner is None or a window created on this thread.
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(PlatformError::ClipboardBusy)
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: pairs with a successful OpenClipboard.
        if let Err(err) = unsafe { CloseClipboard() } {
            // Nothing to do in a drop, but a clipboard left open blocks every other program.
            log::warn!("clipboard: closing it failed: {err}");
        }
    }
}

/// Hidden window used only as clipboard owner; SetClipboardData fails after OpenClipboard(NULL).
struct MessageWindow(HWND);

impl MessageWindow {
    fn new() -> Result<Self, PlatformError> {
        // SAFETY: creates a message-only window (parent HWND_MESSAGE) with the built-in STATIC class.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("arke-clipboard"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }?;
        Ok(Self(hwnd))
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // A message-only window with no state; if it can't be destroyed it goes with the thread.
        // SAFETY: self.0 was created by this struct on the same thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn drop_effect_format() -> u32 {
    // SAFETY: the argument is a static wide string.
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

/// Shell data object, the same kind Explorer puts on the clipboard (CF_HDROP, Shell IDList
/// Array, file names, ...) plus Preferred DropEffect. Needed for Explorer's "Paste shortcut"
/// and apps like Outlook that only accept shell formats. Parsing network paths can block, so
/// call from a background thread with COM initialized.
pub(crate) fn shell_data_object(
    paths: &[PathBuf],
    cut: bool,
) -> Result<windows::Win32::System::Com::IDataObject, PlatformError> {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Com::{
        CoTaskMemFree, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0,
        TYMED_HGLOBAL,
    };
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        BHID_DataObject, IShellItemArray, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    };
    /// Parsed PIDLs, freed together.
    struct Pidls(Vec<*mut ITEMIDLIST>);
    impl Drop for Pidls {
        fn drop(&mut self) {
            for pidl in &self.0 {
                // SAFETY: allocated by SHParseDisplayName with CoTaskMemAlloc; freed once each.
                unsafe { CoTaskMemFree(Some(pidl.cast_const().cast())) };
            }
        }
    }
    if paths.is_empty() {
        return Err(PlatformError::ClipboardEmpty);
    }
    let mut pidls = Pidls(Vec::with_capacity(paths.len()));
    for path in paths {
        // Past `MAX_PATH`, by a form the shell can parse (#645).
        let name = wide(long_path::shell_form(path).as_os_str());
        let mut pidl = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; pidl is an out variable owned by Pidls on success.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }?;
        pidls.0.push(pidl);
    }
    let list: Vec<*const ITEMIDLIST> = pidls.0.iter().map(|p| p.cast_const()).collect();
    // SAFETY: the PIDLs in list stay alive (Pidls) for the call; the array keeps its own copies.
    let array: IShellItemArray = unsafe { SHCreateShellItemArrayFromIDLists(&list) }?;
    // SAFETY: plain call on a valid array; the data object keeps its own copies.
    let object: IDataObject = unsafe { array.BindToHandler(None, &BHID_DataObject) }?;
    // Explorer uses COPY|LINK for copy and MOVE for cut.
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    let mut mem = Global::new(&effect.to_le_bytes())?;
    let Some(handle) = mem.handle() else {
        return Err(PlatformError::GlobalMemory);
    };
    let format = FORMATETC {
        cfFormat: u16::try_from(drop_effect_format()).unwrap_or_default(),
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        u: STGMEDIUM_0 {
            hGlobal: HGLOBAL(handle.0),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // SAFETY: format and medium are valid for the call; with fRelease = true the data object
    // owns the memory on success.
    unsafe {
        object.SetData(
            std::ptr::from_ref(&format),
            std::ptr::from_ref(&medium),
            true,
        )
    }?;
    mem.release();
    Ok(object)
}

/// Puts a shell data object on the clipboard and flushes it (`OleFlushClipboard`) so the
/// data no longer depends on this thread or object staying alive.
fn set_clipboard_shell(files: &ClipboardFiles) -> Result<(), PlatformError> {
    use windows::Win32::System::Ole::{
        OleFlushClipboard, OleInitialize, OleSetClipboard, OleUninitialize,
    };
    // SAFETY: OLE init on this background thread, paired with OleUninitialize only on success.
    unsafe { OleInitialize(None) }?;
    let result = (|| {
        let object = shell_data_object(&files.paths, files.cut)?;
        // SAFETY: object is a valid data object; OLE is initialized on this thread.
        unsafe { OleSetClipboard(&object) }?;
        // SAFETY: OLE is initialized on this thread, which put the object on the clipboard.
        unsafe { OleFlushClipboard() }.map_err(PlatformError::from)
    })();
    // SAFETY: pairs with the successful OleInitialize above.
    unsafe { OleUninitialize() };
    result
}

/// Puts `files` on the clipboard, cut or copied, the way File Explorer does; returns the
/// clipboard's sequence number after it.
pub fn set_clipboard_files(files: &ClipboardFiles) -> Result<u32, PlatformError> {
    // Paths and drop effect at once, shell IDs only when a program asks for them: nothing is
    // parsed here, so thousands of files cost no more than a few.
    match lazy_clipboard::set(files) {
        Ok(seq) => return Ok(seq),
        Err(err) => log::info!("clipboard without delayed rendering: {err}"),
    }
    // Otherwise the shell data object (most formats); if e.g. a path can't be parsed, fall back
    // to a hand-built CF_HDROP.
    match set_clipboard_shell(files) {
        // SAFETY: only reads the sequence number.
        Ok(()) => return Ok(unsafe { GetClipboardSequenceNumber() }),
        Err(err) => log::info!("clipboard falling back to CF_HDROP: {err}"),
    }
    let mut hdrop = Global::new(&hdrop_bytes(&files.paths))?;
    // Explorer uses COPY|LINK for copy and MOVE for cut.
    let effect = if files.cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    let mut effect_mem = Global::new(&effect.to_le_bytes())?;
    let window = MessageWindow::new()?;
    {
        let _clipboard = OpenedClipboard::open(Some(window.0))?;
        // SAFETY: the clipboard is open on this thread.
        unsafe { EmptyClipboard() }?;
        // SAFETY: the clipboard is open on this thread; after SetClipboardData succeeds the
        // system owns the memory, hence release.
        unsafe { SetClipboardData(u32::from(CF_HDROP.0), hdrop.handle()) }?;
        hdrop.release();
        // SAFETY: as above.
        match unsafe { SetClipboardData(drop_effect_format(), effect_mem.handle()) } {
            Ok(_) => effect_mem.release(),
            // The files are on the clipboard; without the effect a paste copies them, even after
            // a cut.
            Err(err) => log::warn!("clipboard: no drop effect for the files: {err}"),
        }
    }
    // SAFETY: only reads the sequence number.
    Ok(unsafe { GetClipboardSequenceNumber() })
}

/// Before Arke exits: renders the clipboard formats no program has asked for yet, so the files
/// stay pasteable in full after Arke is gone. Does nothing if Arke put no files on the clipboard.
/// (Remote items, virtual files that can't be read without Arke, are the app's to take off.)
pub fn render_clipboard_on_quit() {
    lazy_clipboard::render_all_now();
}

/// Puts `text` on the clipboard.
pub fn set_clipboard_text(text: &str) -> Result<(), PlatformError> {
    let units = wide(text);
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
    let mut mem = Global::new(&bytes)?;
    let window = MessageWindow::new()?;
    let _clipboard = OpenedClipboard::open(Some(window.0))?;
    // SAFETY: the clipboard is open on this thread.
    unsafe { EmptyClipboard() }?;
    // SAFETY: the clipboard is open on this thread; the system owns the memory on success.
    unsafe { SetClipboardData(u32::from(CF_UNICODETEXT.0), mem.handle()) }?;
    mem.release();
    Ok(())
}

/// The files on the clipboard, and its sequence number; `None` when it holds none.
pub fn clipboard_files() -> Result<Option<(ClipboardFiles, u32)>, PlatformError> {
    // SAFETY: only queries the sequence number; the clipboard isn't opened.
    let seq = unsafe { GetClipboardSequenceNumber() };
    // SAFETY: only queries the format; the clipboard isn't opened.
    let available = unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_ok();
    if !available {
        return Ok(None);
    }
    let _clipboard = OpenedClipboard::open(None)?;
    // The handles belong to the clipboard and are only read before it closes, never freed.
    // SAFETY: the clipboard is open.
    let Ok(handle) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else {
        return Ok(None);
    };
    let paths = parse_hdrop(HDROP(handle.0));
    // SAFETY: the clipboard is open.
    let cut = unsafe { GetClipboardData(drop_effect_format()) }
        .ok()
        .and_then(|h| {
            // SAFETY: clipboard memory, read while the clipboard is open.
            unsafe { global_u32(HGLOBAL(h.0)) }
        })
        .is_some_and(|effect| effect & DROPEFFECT_MOVE != 0);
    Ok((!paths.is_empty()).then_some((ClipboardFiles { paths, cut }, seq)))
}

/// The `u32` at the start of a block of global memory, `None` when the block is shorter (any
/// program can put a block of any size under the drop-effect format) or can't be locked.
///
/// # Safety
/// `mem` must be a valid HGLOBAL that stays valid during the call.
unsafe fn global_u32(mem: HGLOBAL) -> Option<u32> {
    // SAFETY: a valid HGLOBAL, as the caller guarantees.
    if unsafe { GlobalSize(mem) } < 4 {
        return None;
    }
    // SAFETY: a valid HGLOBAL, as the caller guarantees; unlocked below.
    let ptr = unsafe { GlobalLock(mem) }.cast::<u32>();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the block is locked and at least 4 bytes long; read unaligned.
    let value = unsafe { ptr.read_unaligned() };
    // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
    // SAFETY: pairs with the GlobalLock above.
    let _ = unsafe { GlobalUnlock(mem) };
    Some(value)
}

/// Empties the clipboard if it still holds what it held at sequence number `seq` (cut files
/// that were moved).
pub fn clear_clipboard_if(seq: u32) {
    // SAFETY: only reads the sequence number. Clear only if unchanged, so content copied
    // later is kept.
    if unsafe { GetClipboardSequenceNumber() } != seq {
        return;
    }
    if let Ok(_clipboard) = OpenedClipboard::open(None) {
        // SAFETY: the clipboard is open.
        if let Err(err) = unsafe { EmptyClipboard() } {
            // The moved files stay on the clipboard; a paste of them finds nothing to move.
            log::debug!("clipboard: clearing it failed: {err}");
        }
    }
}

/// The clipboard's sequence number, which changes whenever its content does.
pub fn clipboard_seq() -> u32 {
    // SAFETY: only reads the sequence number; non-blocking.
    unsafe { GetClipboardSequenceNumber() }
}

/// Whether the clipboard offers files, on disk or virtual. Doesn't open it.
pub fn clipboard_has_files() -> bool {
    // SAFETY: only checks format availability; non-blocking.
    unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_ok()
        || crate::windows::virtual_drop::clipboard_has_virtual_files()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::failure::FailReason;
    use std::fs;
    use std::sync::atomic::Ordering;

    /// Temp folder under %TEMP%, deleted afterwards. Real file operations in tests happen only
    /// here, never on user files.
    struct Sandbox(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl Sandbox {
        fn new(tag: &str) -> Self {
            let guard = crate::windows::long_tempdir(&format!("arke-fileop-test-{tag}-"));
            Self(guard.path().to_path_buf(), guard)
        }

        fn file(&self, rel: &str, body: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        }

        fn names(&self, rel: &str) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.0.join(rel))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Sandbox {
        /// Permanently deletes the Recycle Bin entries this sandbox put there, found by
        /// their original location (a path component named like the sandbox). Runs on drop,
        /// so it also covers a test that failed halfway. Other bin items are never touched.
        fn purge_own_recycled(&self) {
            let Some(own) = self
                .0
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
            else {
                return;
            };
            let Ok(items) = crate::windows::recycle::list() else {
                return;
            };
            let mine: Vec<crate::types::RecycledItem> = items
                .into_iter()
                .filter(|item| {
                    item.from
                        .components()
                        .any(|c| c.as_os_str().to_string_lossy().to_lowercase() == own)
                })
                .collect();
            if !mine.is_empty() {
                let _ = purge_recycled(&mine, &crate::types::OpProgress::default());
            }
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            if self.0.starts_with(crate::windows::long_temp_dir()) {
                self.purge_own_recycled();
                // Verbatim: tests leave names and lengths only `\\?\` paths reach.
                let _ = fs::remove_dir_all(arke_core::path::verbatim(&self.0));
            }
        }
    }

    fn run(op: &FileOp) {
        assert_eq!(
            perform(op, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done),
            "{op:?}"
        );
    }

    #[test]
    fn copy_move_rename_new_folder_delete_in_temp_dir() {
        let sb = Sandbox::new("ops");
        let a = sb.file(r"src\a.txt", "aaa");
        let b = sb.file(r"src\report.docx", "bbb");
        fs::create_dir_all(sb.0.join("dst")).unwrap();

        run(&FileOp::Copy {
            sources: vec![a.clone(), b.clone()],
            dest: sb.0.join("dst"),
        });
        assert_eq!(sb.names("dst"), ["a.txt", "report.docx"]);
        assert_eq!(sb.names("src"), ["a.txt", "report.docx"]);

        // Copying into the same folder auto-renames instead of overwriting.
        run(&FileOp::Copy {
            sources: vec![a.clone()],
            dest: sb.0.join("src"),
        });
        assert_eq!(sb.names("src").len(), 3);
        assert_eq!(fs::read_to_string(&a).unwrap(), "aaa");

        fs::create_dir_all(sb.0.join("moved")).unwrap();
        run(&FileOp::Move {
            sources: vec![b.clone()],
            dest: sb.0.join("moved"),
        });
        assert!(!b.exists());
        assert_eq!(sb.names("moved"), ["report.docx"]);

        run(&FileOp::Rename {
            path: sb.0.join(r"dst\a.txt"),
            new_name: "renamed.txt".into(),
        });
        assert!(sb.0.join(r"dst\renamed.txt").exists());

        run(&FileOp::NewFolder {
            parent: sb.0.join("dst"),
            name: "New folder".into(),
        });
        assert!(sb.0.join(r"dst\New folder").is_dir());

        // Permanent delete, so the test doesn't fill the real Recycle Bin.
        run(&FileOp::Delete {
            paths: vec![sb.0.join(r"dst\renamed.txt"), sb.0.join(r"dst\New folder")],
            recycle: false,
        });
        assert_eq!(sb.names("dst"), ["report.docx"]);
    }

    /// Creates a junction (no admin rights needed).
    fn junction(link: &Path, target: &Path) {
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "failed to create junction");
    }

    /// Copying and deleting a folder that holds a junction never follows it: the copy engine puts an
    /// empty plain folder in its place (the target's files are neither copied nor touched), and
    /// deleting removes the link only.
    #[test]
    fn copy_and_delete_leave_junction_targets_alone() {
        let sb = Sandbox::new("junction");
        let kept = sb.file(r"outside\keep.txt", "keep");
        let outside = kept.parent().unwrap().to_path_buf();
        sb.file(r"tree\a.txt", "a");
        junction(&sb.0.join(r"tree\linked"), &outside);
        fs::create_dir_all(sb.0.join("dst")).unwrap();

        run(&FileOp::Copy {
            sources: vec![sb.0.join("tree")],
            dest: sb.0.join("dst"),
        });
        assert_eq!(sb.names("dst/tree"), ["a.txt", "linked"]);
        assert_eq!(
            sb.names("outside"),
            ["keep.txt"],
            "copy wrote into the target"
        );
        let copied = fs::symlink_metadata(sb.0.join(r"dst\tree\linked")).unwrap();
        assert!(copied.is_dir() && !copied.file_type().is_symlink());
        assert!(
            sb.names(r"dst\tree\linked").is_empty(),
            "the copy must not pull in the target's files"
        );

        run(&FileOp::Delete {
            paths: vec![sb.0.join("tree"), sb.0.join("dst")],
            recycle: false,
        });
        assert!(!sb.0.join("tree").exists() && !sb.0.join("dst").exists());
        assert_eq!(
            fs::read_to_string(&kept).unwrap(),
            "keep",
            "delete followed the link"
        );
    }

    fn run_undoable(op: &FileOp) -> Undo {
        let (result, undo) = perform_undoable(op, None, true);
        assert_eq!(
            result.map_err(|e| e.to_string()),
            Ok(OpOutcome::Done),
            "{op:?}"
        );
        undo.unwrap_or_else(|| panic!("{op:?} has no undo step"))
    }

    #[test]
    fn undo_puts_moved_renamed_and_recycled_items_back() {
        let sb = Sandbox::new("undo");
        let a = sb.file(r"src\a.txt", "aaa");
        let b = sb.file(r"src\report.docx", "bbb");
        fs::create_dir_all(sb.0.join("dst")).unwrap();

        // Move, then undo: back in place.
        let moved = run_undoable(&FileOp::Move {
            sources: vec![a.clone(), b.clone()],
            dest: sb.0.join("dst"),
        });
        assert_eq!(sb.names("src"), Vec::<String>::new());
        assert_eq!(
            undo(&moved, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(sb.names("src"), ["a.txt", "report.docx"]);
        assert_eq!(sb.names("dst"), Vec::<String>::new());

        // Rename, then undo.
        let renamed = run_undoable(&FileOp::Rename {
            path: a.clone(),
            new_name: "renamed.txt".into(),
        });
        assert_eq!(
            undo(&renamed, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(sb.names("src"), ["a.txt", "report.docx"]);

        // Copy and new item: undo removes what was created, by its actual (possibly
        // auto-renamed) name.
        let copied = run_undoable(&FileOp::Copy {
            sources: vec![a.clone()],
            dest: sb.0.join("src"),
        });
        let Undo::Remove(paths) = &copied else {
            panic!("{copied:?}");
        };
        assert_eq!(paths.len(), 1);
        assert!(paths[0].exists() && paths[0] != a, "{paths:?}");
        let created = run_undoable(&FileOp::NewFolder {
            parent: sb.0.join("dst"),
            name: "New folder".into(),
        });
        assert_eq!(created, Undo::Remove(vec![sb.0.join(r"dst\New folder")]));

        // Recycle, then undo: restored with no leftover bin entry. The temp test file sits in
        // the real Recycle Bin only briefly.
        let recycled = run_undoable(&FileOp::Delete {
            paths: vec![b.clone()],
            recycle: true,
        });
        assert!(!b.exists());
        let Undo::PutBack(items) = &recycled else {
            panic!("{recycled:?}");
        };
        let in_bin = PathBuf::from(&items[0].now);
        assert_eq!(
            undo(&recycled, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(fs::read_to_string(&b).unwrap(), "bbb");
        if let Some(name) = in_bin.file_name().and_then(|n| n.to_str())
            && let Some(rest) = name.strip_prefix("$R")
        {
            {
                assert!(
                    !in_bin.with_file_name(format!("$I{rest}")).exists(),
                    "the $I record is left in the bin"
                );
            }
        }

        // Permanent delete has no undo.
        let (result, none) = perform_undoable(
            &FileOp::Delete {
                paths: vec![paths[0].clone()],
                recycle: false,
            },
            None,
            true,
        );
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(none, None);
    }

    /// #326: a drag handed to Windows after Alt+Tab took the mouse drops only once Windows has
    /// seen the button down in it (Arke, in the background, can't read the button), and passing
    /// over Arke doesn't hand it back. An ordinary drag out drops on release and returns home.
    #[test]
    fn a_drag_after_a_lost_press_drops_only_once_the_button_was_seen() {
        use super::drag_source::{Answer, ReturnAware};
        use windows::Win32::Foundation::HWND;
        let lost = ReturnAware::new(HWND::default(), true);
        assert_eq!(
            lost.answer(false, || true),
            Answer::Cancel,
            "never seen down"
        );
        assert_eq!(lost.answer(true, || true), Answer::Go, "over Arke: goes on");
        assert_eq!(lost.answer(false, || false), Answer::Drop);

        let ordinary = ReturnAware::new(HWND::default(), false);
        assert_eq!(ordinary.answer(true, || false), Answer::Go);
        assert_eq!(ordinary.answer(true, || true), Answer::Home);
        assert_eq!(ordinary.answer(false, || false), Answer::Drop);
    }

    #[test]
    fn only_items_directly_in_the_bin_count() {
        assert!(in_recycle_bin(Path::new(
            "C:/$Recycle.Bin/S-1-5-21-1/$RABC12.txt"
        )));
        assert!(in_recycle_bin(Path::new("d:/$RECYCLE.BIN/S-1-5-21-1/$R1")));
        // Contents of a recycled folder are not items themselves.
        assert!(!in_recycle_bin(Path::new(
            "C:/$Recycle.Bin/S-1-5-21-1/$RABC12/inner.txt"
        )));
        assert!(!in_recycle_bin(Path::new("C:/$Recycle.Bin/S-1-5-21-1")));
        assert!(!in_recycle_bin(Path::new("C:/$Recycle.Bin")));
        // $I files, a bare prefix, or same-named files elsewhere don't match.
        assert!(!in_recycle_bin(Path::new(
            "C:/$Recycle.Bin/S-1-5-21-1/$IABC12.txt"
        )));
        assert!(!in_recycle_bin(Path::new("C:/$Recycle.Bin/S-1-5-21-1/$R")));
        assert!(!in_recycle_bin(Path::new("C:/Users/me/$RABC12.txt")));
        assert!(!in_recycle_bin(Path::new("$Recycle.Bin/S-1/$RABC12.txt")));
        // #330: exFAT and FAT drives keep items right in the bin, with no folder per user.
        assert!(in_recycle_bin(Path::new(r"E:\$RECYCLE.BIN\$RU1O20G.txt")));
        assert!(!in_recycle_bin(Path::new(r"E:\$RECYCLE.BIN\$IU1O20G.txt")));
        assert!(!in_recycle_bin(Path::new(r"E:\$RECYCLE.BIN\desktop.ini")));
        assert!(!in_recycle_bin(Path::new(
            r"E:\$RECYCLE.BIN\$RABC\$RDEF.txt"
        )));
        assert!(!in_recycle_bin(Path::new(
            r"E:\$RECYCLE.BIN\$RABC\inner.txt"
        )));
    }

    /// Recycle Bin: lists freshly recycled temp files with name, origin, size and deletion
    /// time; purge removes only the given item; restore puts the other back. Only this test's
    /// own temp files are touched; everything else in the bin is read only.
    #[test]
    fn recycle_bin_lists_purges_and_restores_temp_files() {
        // Clear leftovers from earlier failed runs (only this test's temp folders).
        let leftovers: Vec<crate::types::RecycledItem> = crate::windows::recycle::list()
            .unwrap()
            .into_iter()
            .filter(|item| {
                item.from.starts_with(crate::windows::long_temp_dir())
                    && item.from.components().any(|c| {
                        c.as_os_str()
                            .to_string_lossy()
                            .starts_with("arke-fileop-test-bin-")
                    })
            })
            .collect();
        let purge = |items: &[crate::types::RecycledItem]| {
            purge_recycled(items, &crate::types::OpProgress::default()).map_err(|e| e.to_string())
        };
        assert_eq!(purge(&leftovers), Ok(OpOutcome::Done));

        let sb = Sandbox::new("bin");
        let keep = sb.file(r"gone\keep.txt", "keep me");
        let drop = sb.file(r"gone\drop.txt", "drop");
        let dir = sb.0.join("gone").join("dir");
        sb.file(r"gone\dir\a.bin", "12345");
        run(&FileOp::Delete {
            paths: vec![keep.clone(), drop.clone(), dir.clone()],
            recycle: true,
        });
        assert!(!keep.exists() && !drop.exists() && !dir.exists());

        // The temp path may use 8.3 short names; compare canonical folders.
        let from = fs::canonicalize(sb.0.join("gone")).unwrap();
        let mine = || -> Vec<crate::types::RecycledItem> {
            let mut items: Vec<_> = crate::windows::recycle::list()
                .unwrap()
                .into_iter()
                .filter(|item| fs::canonicalize(&item.from).ok().as_ref() == Some(&from))
                .collect();
            items.sort_by(|a, b| a.name.cmp(&b.name));
            items
        };
        let listed = mine();
        let names: Vec<&str> = listed.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["dir", "drop.txt", "keep.txt"]);
        let (dir_item, drop_item, keep_item) = (&listed[0], &listed[1], &listed[2]);
        assert!(dir_item.is_dir && !drop_item.is_dir && !keep_item.is_dir);
        assert_eq!(keep_item.size, 7);
        assert_eq!(
            dir_item.size, 5,
            "a folder's size is the sum of its contents"
        );
        let age = std::time::SystemTime::now()
            .duration_since(keep_item.deleted.expect("has a deletion time"))
            .expect("deletion time is not in the future");
        assert!(age < Duration::from_secs(600), "deleted just now: {age:?}");
        for item in &listed {
            assert!(in_recycle_bin(Path::new(&item.now)), "{}", item.now);
        }

        // A place outside the bin rejects the whole batch.
        let bystander = sb.file(r"gone\bystander.txt", "stay");
        let stray = crate::types::RecycledItem {
            now: bystander.to_str().unwrap().to_owned(),
            ..drop_item.clone()
        };
        assert!(purge(&[drop_item.clone(), stray]).is_err());
        assert!(bystander.exists());
        assert_eq!(mine().len(), 3);

        // Purge one file and one folder, `$R` data and `$I` record; the other item stays.
        let progress = crate::types::OpProgress::default();
        assert_eq!(
            purge_recycled(&[drop_item.clone(), dir_item.clone()], &progress)
                .map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(progress.work_done.load(Ordering::Relaxed), 2);
        assert_eq!(progress.work_total.load(Ordering::Relaxed), 2);
        let left = mine();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, "keep.txt");
        for gone in [drop_item, dir_item] {
            let data = Path::new(&gone.now);
            let name = data.file_name().unwrap().to_str().unwrap();
            let info = data.with_file_name(format!("$I{}", &name[2..]));
            assert!(!data.exists() && !info.exists(), "{}", gone.now);
        }

        // Restore: back in the original folder, no leftover bin entry.
        let back = Undo::PutBack(vec![PutBack {
            now: keep_item.now.clone(),
            parent: keep_item.from.clone(),
            name: keep_item.name.clone(),
        }]);
        assert_eq!(
            undo(&back, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(fs::read_to_string(&keep).unwrap(), "keep me");
        assert!(mine().is_empty());
        assert!(!drop.exists() && !dir.exists());
    }

    /// Windows must not ask again for permanent deletes. Runs non-silent like real use; if
    /// Windows still shows a confirmation, the operation hangs and the test times out.
    #[test]
    fn permanent_delete_does_not_wait_for_a_windows_prompt() {
        let sb = Sandbox::new("noask");
        sb.file(r"gone\a.txt", "a");
        sb.file(r"gone\inner\b.txt", "b");
        let gone = sb.0.join("gone");
        let op = FileOp::Delete {
            paths: vec![gone.clone()],
            recycle: false,
        };
        let progress = std::sync::Arc::new(crate::types::OpProgress::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let seen = Arc::clone(&progress);
        std::thread::spawn(move || {
            let _ = tx.send(perform_tracked(&op, None, &seen).0);
        });
        let result = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("permanent delete did not finish: Windows may be prompting");
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert!(!gone.exists());
        assert!(progress.done.load(std::sync::atomic::Ordering::Relaxed) >= 1);
    }

    /// Runs an operation the way the app does (Arke's progress, no Windows error UI), failing the
    /// test instead of hanging if Windows shows a dialog.
    fn tracked(op: FileOp) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
        tracked_with(op, &Arc::new(crate::types::OpProgress::default()))
    }

    fn tracked_with(
        op: FileOp,
        progress: &Arc<crate::types::OpProgress>,
    ) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
        let progress = Arc::clone(progress);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(perform_tracked(&op, None, &progress));
        });
        rx.recv_timeout(Duration::from_secs(30))
            .expect("the operation did not finish: Windows may be showing a dialog")
    }

    /// No copy or move lets the engine ask about a name: a run of files to replace writes over
    /// them, and any other run renames what turns out to be taken (which also names a copy beside
    /// itself); a run never mixes the two.
    #[test]
    fn copies_and_moves_never_let_windows_ask() {
        let has =
            |flags: FILEOPERATION_FLAGS, flag: FILEOPERATION_FLAGS| (flags.0 & flag.0) == flag.0;
        let copy = FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\s\a.txt")],
            dest: PathBuf::from(r"C:\d"),
        };
        let moved = FileOp::Move {
            sources: vec![PathBuf::from(r"C:\s\a.txt")],
            dest: PathBuf::from(r"C:\d"),
        };
        let beside = FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\s\a.txt")],
            dest: PathBuf::from(r"C:\s"),
        };
        for op in [copy.clone(), moved, beside] {
            let flags = settled_flags(&SettledOp::unchecked(op.clone()));
            assert!(has(flags, FOF_RENAMEONCOLLISION), "{op:?}");
            assert!(has(flags, FOF_NOCONFIRMMKDIR), "{op:?}");
            assert!(!has(flags, FOF_NOCONFIRMATION), "{op:?}");
        }
        let mut replacing = SettledOp::unchecked(copy.clone());
        replacing.items[0].landing = Landing::Replaces;
        let flags = settled_flags(&replacing);
        assert!(has(flags, FOF_NOCONFIRMATION));
        assert!(
            !has(flags, FOF_RENAMEONCOLLISION),
            "it would skip the replace"
        );
        // Items run again without the properties the destination can't keep (#613): the engine
        // goes on without them instead of failing, and still renames rather than replaces.
        let dropping = SettledOp {
            drop_properties: true,
            ..SettledOp::unchecked(copy)
        };
        let flags = settled_flags(&dropping);
        assert!(has(flags, FOF_NOCONFIRMATION));
        assert!(has(flags, FOF_RENAMEONCOLLISION));
        assert!(has(flags, FOF_NOCONFIRMMKDIR));
    }

    /// Runs a settled operation the way the app does, failing the test instead of hanging if
    /// Windows shows a dialog.
    fn settled(op: SettledOp) -> (Result<OpOutcome, PlatformError>, Option<Undo>) {
        let progress = Arc::new(crate::types::OpProgress::default());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(perform_settled(&op, None, &progress));
        });
        rx.recv_timeout(Duration::from_secs(30))
            .expect("the operation did not finish: Windows may be showing a dialog")
    }

    fn placed(source: &Path, folder: &Path, landing: Landing) -> Placed {
        Placed {
            source: source.to_path_buf(),
            folder: folder.to_path_buf(),
            landing,
        }
    }

    /// What the conflict dialog settles reaches the engine as it was decided, and Windows asks
    /// nothing: a folder merges into the folder of its name, item by item; inside it, a file the
    /// user chose to replace is replaced, one kept as both lands under its new name, and a
    /// skipped one stays as it is. A name taken after Arke looked is refused, not written over.
    /// A merging move removes the folder it emptied, and its undo brings it back.
    #[test]
    fn settled_operations_merge_replace_keep_both_and_refuse_late_names() {
        let sb = Sandbox::new("settled");
        let a = sb.file(r"src\Docs\a.txt", "new a");
        let b = sb.file(r"src\Docs\b.txt", "new b");
        sb.file(r"src\Docs\skip.txt", "new skip");
        sb.file(r"src\Docs\sub\c.txt", "new c");
        let old_a = sb.file(r"dest\Docs\a.txt", "old a");
        sb.file(r"dest\Docs\b.txt", "old b");
        let old_skip = sb.file(r"dest\Docs\skip.txt", "old skip");
        let (docs, into) = (sb.0.join(r"src\Docs"), sb.0.join(r"dest\Docs"));
        let meta = fs::metadata(&old_a).unwrap();
        let copy = FileOp::Copy {
            sources: vec![docs.clone()],
            dest: sb.0.join("dest"),
        };
        let op = SettledOp {
            items: vec![
                placed(&a, &into, Landing::Replaces),
                placed(&b, &into, Landing::Renamed("b (2).txt".into())),
                placed(&docs.join("sub"), &into, Landing::Free),
            ],
            replaced: vec![Seen {
                path: old_a.clone(),
                size: meta.len(),
                modified: meta.modified().ok(),
            }],
            ..SettledOp::plain(copy)
        };
        let (result, undo_step) = settled(op);
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(
            sb.names(r"dest\Docs"),
            ["a.txt", "b (2).txt", "b.txt", "skip.txt", "sub"]
        );
        assert_eq!(fs::read_to_string(&old_a).unwrap(), "new a");
        assert_eq!(fs::read_to_string(into.join("b.txt")).unwrap(), "old b");
        assert_eq!(fs::read_to_string(into.join("b (2).txt")).unwrap(), "new b");
        assert_eq!(fs::read_to_string(&old_skip).unwrap(), "old skip");
        assert_eq!(
            fs::read_to_string(into.join(r"sub\c.txt")).unwrap(),
            "new c"
        );
        let Some(Undo::Remove(made)) = undo_step else {
            panic!("a copy's undo removes what it made");
        };
        assert!(
            !made
                .iter()
                .any(|p| arke_core::path::compare_key(p) == arke_core::path::compare_key(&into)),
            "the folder merged into is not the copy's to remove: {made:?}"
        );

        // Taken after Arke looked: refused and reported, and what is there stays.
        let late = sb.file(r"src\late.txt", "new late");
        let there = sb.file(r"dest\late.txt", "old late");
        let (result, _) = settled(SettledOp::unchecked(FileOp::Copy {
            sources: vec![late],
            dest: sb.0.join("dest"),
        }));
        let refused = failures_of(&result);
        assert!(
            !refused.is_empty()
                && refused
                    .iter()
                    .all(|(name, reason)| name == "late.txt" && *reason == FailReason::NameTaken),
            "{refused:?}"
        );
        assert_eq!(fs::read_to_string(&there).unwrap(), "old late");

        // A move that merges: the emptied folder goes, and undo brings it back with its item.
        let x = sb.file(r"moving\Docs\x.txt", "x");
        let moving = sb.0.join(r"moving\Docs");
        let (result, undo_step) = settled(SettledOp {
            items: vec![placed(&x, &into, Landing::Free)],
            emptied: vec![moving.clone()],
            ..SettledOp::plain(FileOp::Move {
                sources: vec![moving.clone()],
                dest: sb.0.join("dest"),
            })
        });
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert!(!moving.exists(), "the emptied folder is removed");
        assert!(into.join("x.txt").exists());
        let step = undo_step.expect("a move has an undo step");
        assert_eq!(
            undo_tracked(&step, None, &Arc::new(crate::types::OpProgress::default()))
                .map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(fs::read_to_string(&x).unwrap(), "x");
        assert!(!into.join("x.txt").exists());
    }

    /// A paste of a folder onto a copy of itself with hundreds of names taken (#642), settled as
    /// the dialog's "for all" buttons settle it, runs through the engine without a question and
    /// within the test's time: every file the user chose to replace is replaced, every one kept
    /// as both lands under its new name, every free one lands, and each counts as done.
    #[test]
    fn a_large_settled_paste_never_waits_on_a_question() {
        const FILES: usize = 400;
        const TAKEN: usize = 200;
        const KEPT: usize = 50;
        let sb = Sandbox::new("many-conflicts");
        let (pics, into) = (sb.0.join(r"src\Pics"), sb.0.join(r"dest\Pics"));
        let mut items = Vec::new();
        let mut replaced = Vec::new();
        for i in 0..FILES {
            let name = format!("pic{i:03}.txt");
            let source = sb.file(&format!(r"src\Pics\{name}"), "new");
            let landing = if i < TAKEN {
                let old = sb.file(&format!(r"dest\Pics\{name}"), "old");
                if i < TAKEN - KEPT {
                    let meta = fs::metadata(&old).unwrap();
                    replaced.push(Seen {
                        path: old,
                        size: meta.len(),
                        modified: meta.modified().ok(),
                    });
                    Landing::Replaces
                } else {
                    Landing::Renamed(format!("pic{i:03} (2).txt"))
                }
            } else {
                Landing::Free
            };
            items.push(placed(&source, &into, landing));
        }
        let op = SettledOp {
            items,
            replaced,
            ..SettledOp::plain(FileOp::Copy {
                sources: vec![pics],
                dest: sb.0.join("dest"),
            })
        };
        let progress = Arc::new(crate::types::OpProgress::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let running = Arc::clone(&progress);
        std::thread::spawn(move || {
            let _ = tx.send(perform_settled(&op, None, &running));
        });
        let (result, _) = rx
            .recv_timeout(Duration::from_secs(120))
            .expect("the paste did not finish: Windows may be waiting on a question");
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(sb.names(r"dest\Pics").len(), FILES + KEPT);
        for i in 0..FILES {
            let at = into.join(format!("pic{i:03}.txt"));
            let expected = if (TAKEN - KEPT..TAKEN).contains(&i) {
                "old"
            } else {
                "new"
            };
            assert_eq!(fs::read_to_string(&at).unwrap(), expected, "{i}");
        }
        assert_eq!(
            fs::read_to_string(into.join("pic199 (2).txt")).unwrap(),
            "new"
        );
        assert_eq!(progress.done.load(Ordering::Relaxed), FILES as u64);
    }

    /// A folder whose path is past `MAX_PATH` (#645): `deep` under the sandbox, made by `\\?\`
    /// path, with `abcdefg.zip` in it.
    fn deep_folder(sb: &Sandbox) -> (PathBuf, PathBuf) {
        let deep =
            sb.0.join("a".repeat(arke_core::path::NAME_MAX))
                .join("b".repeat(100));
        fs::create_dir_all(arke_core::path::verbatim(&deep)).unwrap();
        let file = deep.join("abcdefg.zip");
        fs::write(arke_core::path::verbatim(&file), "zip").unwrap();
        assert!(arke_core::path::over_max_path(&file));
        (deep, file)
    }

    /// The names in `folder`, read by its `\\?\` path.
    fn names_in(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(arke_core::path::verbatim(folder))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Past `MAX_PATH` (#645): a rename and its undo bring back the real name, not an 8.3 one; a
    /// folder of the longest name a folder can hold is made, and one a unit longer is refused
    /// with the reason and nothing made; a file is copied out and into such a folder.
    #[test]
    fn long_paths_rename_undo_create_and_copy() {
        let sb = Sandbox::new("long");
        let (deep, file) = deep_folder(&sb);
        let (result, undo_step) = tracked(FileOp::Rename {
            path: file.clone(),
            new_name: "a.zip".into(),
        });
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(names_in(&deep), ["a.zip"]);
        let Some(Undo::PutBack(back)) = &undo_step else {
            panic!("a rename is put back: {undo_step:?}");
        };
        assert_eq!(back[0].name, "abcdefg.zip");
        let progress = Arc::new(crate::types::OpProgress::default());
        assert_eq!(
            undo_tracked(undo_step.as_ref().unwrap(), None, &progress).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(
            names_in(&deep),
            ["abcdefg.zip"],
            "the real name, not an 8.3 one"
        );

        let longest = "c".repeat(arke_core::path::NAME_MAX);
        let (result, _) = tracked(FileOp::NewFolder {
            parent: deep.clone(),
            name: longest.clone(),
        });
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert!(names_in(&deep).contains(&longest));
        let (result, _) = tracked(FileOp::NewFolder {
            parent: deep.clone(),
            name: "d".repeat(arke_core::path::NAME_MAX + 1),
        });
        assert!(
            matches!(&result, Err(PlatformError::Items { failed }) if failed.len() == 1),
            "{result:?}"
        );
        assert_eq!(names_in(&deep).len(), 2, "nothing more was made");

        // The engine is handed the long folder by its 8.3 form, so only where the volume keeps
        // 8.3 names: copied out under its own name, and a file copied into the long folder.
        if long_path::short_form(&deep).is_none() {
            return;
        }
        fs::create_dir_all(sb.0.join("out")).unwrap();
        let (result, _) = settled(SettledOp::unchecked(FileOp::Copy {
            sources: vec![file],
            dest: sb.0.join("out"),
        }));
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(sb.names("out"), ["abcdefg.zip"]);
        let short = sb.file(r"in\note.txt", "note");
        let (result, _) = settled(SettledOp::unchecked(FileOp::Copy {
            sources: vec![short],
            dest: deep.clone(),
        }));
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert!(names_in(&deep).contains(&"note.txt".to_owned()));
    }

    /// The same folder reached through a share (`\\localhost\C$`, #645), where the shell can't
    /// parse a path past `MAX_PATH` at all: its items are still handed to the engine, and a
    /// rename and its undo work. Skipped where the administrative share can't be reached or the
    /// volume keeps no 8.3 names.
    #[test]
    fn long_paths_on_a_share_rename_and_reach_the_shell() {
        let sb = Sandbox::new("long-share");
        let (deep, file) = deep_folder(&sb);
        let local = sb.0.to_string_lossy().into_owned();
        let Some((drive, rest)) = local.split_once(":\\") else {
            return;
        };
        let share = |p: &Path| {
            let tail = p.strip_prefix(&sb.0).unwrap();
            PathBuf::from(format!(r"\\localhost\{drive}$\{rest}")).join(tail)
        };
        let (deep_unc, file_unc) = (share(&deep), share(&file));
        if fs::metadata(arke_core::path::verbatim(&file_unc)).is_err() {
            return;
        }
        let _com = Com::init().unwrap();
        if long_path::short_form(&deep_unc).is_some() {
            assert!(shell_item(&file_unc).is_ok(), "{}", file_unc.display());
        }
        let (result, undo_step) = tracked(FileOp::Rename {
            path: file_unc,
            new_name: "a.zip".into(),
        });
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(names_in(&deep_unc), ["a.zip"]);
        assert_eq!(
            undo(&undo_step.unwrap(), None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(names_in(&deep), ["abcdefg.zip"]);
    }

    /// The sink finds a file the user chose to replace among thousands by its path, and the
    /// engine's 8.3 form of its folder still finds it (#642, #645).
    #[test]
    fn the_guard_finds_files_to_replace_by_path() {
        let sb = Sandbox::new("guard-index");
        let seen = |path: PathBuf| Seen {
            path,
            size: 1,
            modified: None,
        };
        let guard = Guard::new(
            (0..5_000)
                .map(|i| seen(sb.0.join(format!("f{i}.txt"))))
                .collect(),
        );
        assert!(guard.replaced_at(&sb.0.join("F4999.TXT")).is_some());
        assert!(guard.replaced_at(&sb.0.join("other.txt")).is_none());
        let (deep, file) = deep_folder(&sb);
        let guard = Guard::new(vec![seen(file.clone())]);
        if let Some(short) = long_path::short_form(&deep) {
            assert_eq!(
                guard
                    .replaced_at(&short.join("abcdefg.zip"))
                    .map(|s| &s.path),
                Some(&file)
            );
        }
    }

    /// A same-volume move done by `perform_tracked` renames directly and records the same undo the
    /// engine does: put back, in the order of the sources, and the undo restores everything.
    #[test]
    fn tracked_move_renames_and_undoes() {
        use std::sync::atomic::Ordering;
        let sb = Sandbox::new("fast-move");
        let a = sb.file(r"src\a.txt", "aaa");
        let b = sb.file(r"src\folder\b.txt", "bbb");
        fs::create_dir_all(sb.0.join("dst")).unwrap();
        let progress = Arc::new(crate::types::OpProgress::default());
        let (result, undo_step) = tracked_with(
            FileOp::Move {
                sources: vec![a, b.parent().unwrap().to_path_buf()],
                dest: sb.0.join("dst"),
            },
            &progress,
        );
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(sb.names("src"), Vec::<String>::new());
        assert_eq!(sb.names("dst"), ["a.txt", "folder"]);
        assert_eq!(progress.done.load(Ordering::Relaxed), 2);
        assert_eq!(progress.bytes.load(Ordering::Relaxed), 0);
        let step = undo_step.expect("a move has an undo step");
        assert_eq!(step.len(), 2);
        assert_eq!(
            undo(&step, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(sb.names("src"), ["a.txt", "folder"]);
        assert_eq!(sb.names("dst"), Vec::<String>::new());
    }

    /// Items the fast path leaves alone (a junction) still go through the engine, and the undo of
    /// both kinds is one list.
    #[test]
    fn tracked_move_sends_what_it_cannot_rename_to_the_engine() {
        let sb = Sandbox::new("fast-move-mixed");
        let a = sb.file(r"src\a.txt", "aaa");
        let target = sb.file(r"target\t.txt", "t");
        let link = sb.0.join(r"src\link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(target.parent().unwrap())
            .output();
        if !made.is_ok_and(|o| o.status.success()) {
            return;
        }
        fs::create_dir_all(sb.0.join("dst")).unwrap();
        let (result, undo_step) = tracked(FileOp::Move {
            sources: vec![link.clone(), a],
            dest: sb.0.join("dst"),
        });
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(sb.names("dst"), ["a.txt", "link"]);
        assert!(target.exists(), "the junction moved, not what it points to");
        let step = undo_step.expect("a move has an undo step");
        assert_eq!(step.len(), 2);
        assert_eq!(
            undo(&step, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert_eq!(sb.names("src"), ["a.txt", "link"]);
        let _ = fs::remove_dir(&link);
    }

    /// Recycling two folders where one holds a file in use: the engine reports both, the failed one
    /// too, but only the folder that went to the bin counts as done.
    #[test]
    fn recycle_progress_counts_only_the_selected_items() {
        use std::sync::atomic::Ordering;
        let sb = Sandbox::new("recycle-count");
        sb.file(r"free\a.txt", "a");
        sb.file(r"free\deep\b.txt", "b");
        sb.file(r"busy\c.txt", "c");
        let locked = sb.file(r"busy\deep\locked.txt", "l");
        let (free, busy) = (sb.0.join("free"), sb.0.join("busy"));
        let holder = crate::windows::inuse::test_support::lock_in_other_process(&locked);
        let progress = Arc::new(crate::types::OpProgress::default());
        let (result, undo) = tracked_with(
            FileOp::Delete {
                paths: vec![free.clone(), busy.clone()],
                recycle: true,
            },
            &progress,
        );
        drop(holder);
        let error = result
            .as_ref()
            .map_or_else(ToString::to_string, |_| String::new());
        assert!(!free.exists(), "{error}");
        assert!(busy.exists(), "{error}");
        assert_eq!(progress.done.load(Ordering::Relaxed), 1, "{error}");
        if let Some(undo) = undo {
            let _ = super::undo(&undo, None, true);
        }
    }

    /// What the engine reports when a folder can't be recycled and goes for good after "Delete
    /// permanently?": items inside it, a failure, the folder again. Each given item counts once.
    #[test]
    fn delete_progress_counts_each_given_item_once() {
        use windows::Win32::UI::Shell::{
            COPYENGINE_S_DONT_PROCESS_CHILDREN, COPYENGINE_S_USER_IGNORED,
        };
        let sb = Sandbox::new("top-items");
        let (a, b) = (sb.0.join("a"), sb.0.join("b"));
        let top = TopItems::new(&[a.clone(), b.clone()], &[]);
        assert!(!top.first_finish(&a.join("node_modules")));
        assert!(top.first_finish(&arke_core::path::verbatim(&a)));
        assert!(!top.first_finish(&a));
        assert!(top.first_finish(&PathBuf::from(b.to_string_lossy().to_uppercase())));
        assert!(!top.first_finish(&sb.0.join("c")));

        assert!(finished(windows::Win32::Foundation::S_OK));
        assert!(finished(COPYENGINE_S_DONT_PROCESS_CHILDREN));
        assert!(finished(
            windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult()
        ));
        assert!(!finished(COPYENGINE_S_USER_IGNORED));
        assert!(!finished(
            windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult()
        ));
    }

    /// While the engine's conflict dialog is open its items are pending, and a skipped one is
    /// ignored: neither is "done" in the toast or the operation center.
    #[test]
    fn conflicting_items_count_only_once_settled() {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, S_OK};
        use windows::Win32::UI::Shell::{COPYENGINE_S_PENDING, COPYENGINE_S_USER_IGNORED};
        let progress = Arc::new(crate::types::OpProgress::default());
        let recorder = Recorder {
            done: std::cell::RefCell::new(Vec::new()),
            progress: Some(Arc::clone(&progress)),
            failed: std::cell::RefCell::new(Vec::new()),
            top: None,
            guard: None,
        };
        let done = || progress.done.load(Ordering::Relaxed);
        // Three items wait for the user's choice: nothing is done yet.
        for _ in 0..3 {
            recorder.tick_for(COPYENGINE_S_PENDING);
        }
        assert_eq!(done(), 0);
        // Replace one, skip one, the last one is cancelled or fails.
        recorder.tick_for(S_OK);
        recorder.tick_for(COPYENGINE_S_USER_IGNORED);
        recorder.tick_for(ERROR_ACCESS_DENIED.to_hresult());
        assert_eq!(done(), 1);
        // "Replace all": the three settle as done.
        let all = Recorder {
            done: std::cell::RefCell::new(Vec::new()),
            progress: Some(Arc::clone(&progress)),
            failed: std::cell::RefCell::new(Vec::new()),
            top: None,
            guard: None,
        };
        for _ in 0..3 {
            all.tick_for(S_OK);
        }
        assert_eq!(done(), 4);
    }

    /// The engine asks nothing about a copy or move (nor run as administrator) and replaces
    /// whatever has an item's name, so before each item the progress sink stops the operation when
    /// the name was taken after Arke settled the conflicts, and lets through only free names, the
    /// item itself and a file the user chose to replace while it is still the one they saw. A
    /// cancel stops it before the next item the same way. The sink is called as the engine calls
    /// it.
    #[test]
    fn the_sink_stops_before_overwriting_and_on_cancel() {
        let _com = Com::init().unwrap();
        let sb = Sandbox::new("guard");
        let a = sb.file(r"src\a.txt", "new");
        let b = sb.file(r"src\b.txt", "new");
        sb.file(r"dest\a.txt", "old");
        let dest = sb.0.join("dest");
        let progress = Arc::new(crate::types::OpProgress::default());
        let sink = |replaced: Vec<Seen>| -> IFileOperationProgressSink {
            Recorder {
                done: std::cell::RefCell::new(Vec::new()),
                progress: Some(Arc::clone(&progress)),
                failed: std::cell::RefCell::new(Vec::new()),
                top: None,
                guard: Some(Guard::new(replaced)),
            }
            .into()
        };
        let (a_item, b_item) = (shell_item(&a).unwrap(), shell_item(&b).unwrap());
        let dest_item = shell_item(&dest).unwrap();
        let code = |result: windows::core::Result<()>| result.map_err(|e| e.code());

        let nobody = sink(Vec::new());
        // SAFETY: valid interfaces; no new name.
        let taken = unsafe { nobody.PreCopyItem(0, &a_item, &dest_item, PCWSTR::null()) };
        assert_eq!(code(taken), Err(NAME_TAKEN), "a.txt is in dest already");
        // SAFETY: valid interfaces; no new name.
        let free = unsafe { nobody.PreCopyItem(0, &b_item, &dest_item, PCWSTR::null()) };
        assert_eq!(code(free), Ok(()), "b.txt is free there");
        let both = wide("a (2).txt");
        // SAFETY: valid interfaces and a live wide string.
        let kept = unsafe { nobody.PreMoveItem(0, &a_item, &dest_item, PCWSTR(both.as_ptr())) };
        assert_eq!(code(kept), Ok(()), "kept both, under a free name");
        let onto_a = wide("a.txt");
        // SAFETY: a valid interface and a live wide string.
        let renamed = unsafe { nobody.PreRenameItem(0, &b_item, PCWSTR(onto_a.as_ptr())) };
        assert_eq!(code(renamed), Err(NAME_TAKEN), "a rename onto src\\a.txt");
        let case = wide("B.txt");
        // SAFETY: a valid interface and a live wide string.
        let recased = unsafe { nobody.PreRenameItem(0, &b_item, PCWSTR(case.as_ptr())) };
        assert_eq!(code(recased), Ok(()), "only the case changes");
        // SAFETY: nobody wraps the Recorder made above on this thread; as_impl returns it.
        let recorded = unsafe { windows::core::AsImpl::<Recorder>::as_impl(&nobody) };
        let key = |p: &Path| arke_core::path::compare_key(p);
        let refused: Vec<String> = failures(recorded.failed.take())
            .iter()
            .map(|f| key(&f.path))
            .collect();
        assert_eq!(refused, [key(&dest.join("a.txt")), key(&a)]);

        let old = fs::metadata(dest.join("a.txt")).unwrap();
        let seen = |size: u64| Seen {
            path: dest.join("a.txt"),
            size,
            modified: old.modified().ok(),
        };
        let changed = sink(vec![seen(old.len() + 1)]);
        // SAFETY: valid interfaces; no new name.
        let other = unsafe { changed.PreCopyItem(0, &a_item, &dest_item, PCWSTR::null()) };
        assert_eq!(
            code(other),
            Err(NAME_TAKEN),
            "not the file the user chose to replace"
        );
        let replacing = sink(vec![seen(old.len())]);
        // SAFETY: valid interfaces; no new name.
        let chosen = unsafe { replacing.PreCopyItem(0, &a_item, &dest_item, PCWSTR::null()) };
        assert_eq!(code(chosen), Ok(()), "the user chose to replace it");
        progress.cancel.store(true, Ordering::Relaxed);
        // SAFETY: valid interfaces; no new name.
        let stopped = unsafe { replacing.PreCopyItem(0, &b_item, &dest_item, PCWSTR::null()) };
        assert_eq!(
            code(stopped),
            Err(ERROR_CANCELLED.to_hresult()),
            "cancelled"
        );
    }

    fn failures_of(result: &Result<OpOutcome, PlatformError>) -> Vec<(String, FailReason)> {
        match result {
            Err(PlatformError::Items { failed }) => {
                failed.iter().map(|f| (f.name(), f.reason)).collect()
            }
            other => panic!("expected item failures, got {other:?}"),
        }
    }

    /// Recycling a batch where one item is held open by another program, one has a name the
    /// shell can't parse and one is already gone: the rest are recycled, the failures are named
    /// with their reasons (and the program), and only what was recycled can be undone.
    #[test]
    fn recycle_keeps_going_and_names_what_failed() {
        let sb = Sandbox::new("recycle-mixed");
        let a = sb.file(r"m\a.txt", "a");
        let locked = sb.file(r"m\locked.txt", "l");
        let c = sb.file(r"m\c.txt", "c");
        let dotted = sb.0.join(r"m\dotted.");
        fs::write(arke_core::path::verbatim(&dotted), "d").unwrap();
        let gone = sb.0.join(r"m\gone.txt");
        let holder = crate::windows::inuse::test_support::lock_in_other_process(&locked);
        let pid = holder.0.id();

        let (result, undo) = tracked(FileOp::Delete {
            paths: vec![a.clone(), locked.clone(), dotted, gone, c.clone()],
            recycle: true,
        });
        let error = result
            .as_ref()
            .map_or_else(ToString::to_string, |_| String::new());
        let failures = failures_of(&result);
        drop(holder);
        assert_eq!(
            failures,
            [
                ("dotted.".to_owned(), FailReason::BadName),
                ("locked.txt".to_owned(), FailReason::InUse),
            ],
            "{error}"
        );
        if let Err(PlatformError::Items { failed }) = &result {
            let held = &failed[1].holders;
            assert!(held.iter().any(|h| h.pid == pid), "{held:?}");
        }
        assert!(error.contains(&format!("PID {pid}")), "{error}");
        assert!(!a.exists() && !c.exists());
        assert!(locked.exists());

        // Undo puts back exactly the two recycled files (and nothing stays in the bin).
        let undo = undo.expect("the recycled files can be undone");
        let Undo::PutBack(items) = &undo else {
            panic!("{undo:?}");
        };
        let mut names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["a.txt", "c.txt"]);
        assert_eq!(
            super::undo(&undo, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert!(a.exists() && c.exists());
    }

    /// The copy engine gives up silently on a folder holding names like `x.` or `con`. That is
    /// reported as a failure saying why, not as "cancelled".
    #[test]
    fn recycling_a_folder_with_unrecyclable_names_says_why() {
        let sb = Sandbox::new("recycle-names");
        let top = sb.0.join("weird");
        fs::create_dir_all(&top).unwrap();
        for name in ["con", "x."] {
            fs::write(arke_core::path::verbatim(&top.join(name)), "x").unwrap();
        }
        let (result, undo) = tracked(FileOp::Delete {
            paths: vec![top.clone()],
            recycle: true,
        });
        assert_eq!(
            failures_of(&result),
            [("weird".to_owned(), FailReason::BadNameInside)]
        );
        assert!(undo.is_none());
        assert!(top.exists());
        // Permanently deleting it works.
        assert_eq!(
            tracked(FileOp::Delete {
                paths: vec![top.clone()],
                recycle: false,
            })
            .0
            .map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert!(!top.exists());
    }

    /// A file deep enough that its path is over 260 characters is recycled and put back under its
    /// real name, not its 8.3 short name.
    #[test]
    fn long_paths_recycle_and_undo_by_their_real_names() {
        let sb = Sandbox::new("recycle-long");
        let mut deep = sb.0.join("long");
        while deep.as_os_str().len() < 280 {
            deep = deep.join("a_fairly_long_folder_name_0123456789");
        }
        fs::create_dir_all(arke_core::path::verbatim(&deep)).unwrap();
        let file = deep.join("deep_file_with_a_long_name.txt");
        fs::write(arke_core::path::verbatim(&file), "x").unwrap();
        let (result, undo) = tracked(FileOp::Delete {
            paths: vec![file.clone()],
            recycle: true,
        });
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        let undo = undo.expect("recycled");
        let Undo::PutBack(items) = &undo else {
            panic!("{undo:?}");
        };
        assert_eq!(items[0].name, "deep_file_with_a_long_name.txt");
        assert_eq!(
            super::undo(&undo, None, true).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        assert!(fs::metadata(arke_core::path::verbatim(&file)).is_ok());
    }

    #[test]
    fn missing_source_is_an_error_not_a_panic() {
        let sb = Sandbox::new("missing");
        let result = perform(
            &FileOp::Copy {
                sources: vec![sb.0.join("nope.txt")],
                dest: sb.0.clone(),
            },
            None,
            true,
        );
        assert!(result.is_err(), "{result:?}");
    }

    /// CF_HDROP round trip without touching the system clipboard.
    #[test]
    fn hdrop_round_trip() {
        // Non-ASCII and spaces on purpose: the UTF-16 encoding is what's under test.
        let paths = vec![
            PathBuf::from(r"C:\Users\測試\報告 2026.docx"),
            PathBuf::from(r"\\server\share\a b.txt"),
        ];
        let global = Global::new(&hdrop_bytes(&paths)).unwrap();
        let parsed = parse_hdrop(HDROP(global.0.unwrap().0));
        assert_eq!(parsed, paths);
    }

    /// A drop-effect block shorter than a `u32`, as another program may put on the clipboard,
    /// reads as no effect instead of past its end.
    #[test]
    fn short_drop_effect_is_ignored() {
        let short = Global::new(&[2, 0]).unwrap();
        // SAFETY: a valid HGLOBAL, alive until the end of the test.
        assert_eq!(unsafe { global_u32(short.0.unwrap()) }, None);
        let full = Global::new(&DROPEFFECT_MOVE.to_le_bytes()).unwrap();
        // SAFETY: a valid HGLOBAL, alive until the end of the test.
        let read = unsafe { global_u32(full.0.unwrap()) };
        assert_eq!(read, Some(DROPEFFECT_MOVE));
    }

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

    /// Timing for #9, not a check. Run with
    /// `cargo nextest run -p arke-app --run-ignored only bulk_delete_timing --no-capture`.
    /// Uses this test's own temp folders; what it puts in the Recycle Bin is purged at the end.
    #[test]
    #[ignore = "benchmark: writes 3 x 20,000 files to %TEMP% and uses the Recycle Bin"]
    #[expect(
        clippy::print_stderr,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn bulk_delete_timing() {
        use std::time::Instant;
        const N: usize = 20_000;
        let make = |sb: &Sandbox, name: &str| -> PathBuf {
            let dir = sb.0.join(name);
            fs::create_dir_all(&dir).unwrap();
            for i in 0..N {
                fs::write(dir.join(format!("f{i:05}.txt")), b"x").unwrap();
            }
            dir
        };
        let sb = Sandbox::new("bench");

        let dir = make(&sb, "engine");
        let progress = std::sync::Arc::new(crate::types::OpProgress::default());
        let started = Instant::now();
        let (result, _) = perform_tracked(
            &FileOp::Delete {
                paths: vec![dir],
                recycle: true,
            },
            None,
            &progress,
        );
        eprintln!(
            "recycle, IFileOperation as Arke runs it: {:?} ({:?})",
            started.elapsed(),
            result.map_err(|e| e.to_string())
        );

        let dir = make(&sb, "legacy");
        // A list of one path: the list ends with a second NUL.
        let mut from = wide(&dir);
        from.push(0);
        let mut op = windows::Win32::UI::Shell::SHFILEOPSTRUCTW {
            wFunc: windows::Win32::UI::Shell::FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            fFlags: (FOF_ALLOWUNDO.0 | FOF_NO_UI.0) as u16,
            ..Default::default()
        };
        let started = Instant::now();
        // SAFETY: `from` is double-NUL terminated and outlives the call.
        let code = unsafe { windows::Win32::UI::Shell::SHFileOperationW(&raw mut op) };
        eprintln!(
            "recycle, SHFileOperation: {:?} (code {code})",
            started.elapsed()
        );

        let dir = make(&sb, "purge");
        let started = Instant::now();
        let result = purge::purge(&[dir], &crate::types::OpProgress::default());
        eprintln!(
            "permanent delete, win_purge: {:?} ({:?})",
            started.elapsed(),
            result.map_err(|e| e.to_string())
        );

        // Only what this benchmark recycled, now or in an earlier interrupted run: items whose
        // origin is one of its sandboxes.
        let mine: Vec<crate::types::RecycledItem> = crate::windows::recycle::list()
            .unwrap()
            .into_iter()
            .filter(|item| {
                item.from.starts_with(crate::windows::long_temp_dir())
                    && item.from.components().any(|c| {
                        c.as_os_str()
                            .to_string_lossy()
                            .starts_with("arke-fileop-test-bench-")
                    })
            })
            .collect();
        eprintln!("purging {} recycled benchmark folders", mine.len());
        assert_eq!(
            purge_recycled(&mine, &crate::types::OpProgress::default()).map_err(|e| e.to_string()),
            Ok(OpOutcome::Done)
        );
        // Sandboxes of earlier interrupted runs.
        for leftover in fs::read_dir(crate::windows::long_temp_dir())
            .unwrap()
            .flatten()
        {
            if leftover
                .file_name()
                .to_string_lossy()
                .starts_with("arke-fileop-test-bench-")
            {
                let _ = fs::remove_dir_all(leftover.path());
            }
        }
    }
}

#[cfg(test)]
mod shell_clipboard_tests {
    use super::*;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};

    /// Shell data object, inspected without the clipboard: CF_HDROP with the same paths,
    /// Shell IDList Array, and the cut marker.
    #[test]
    fn shell_data_object_has_files_ids_and_the_cut_flag() {
        let tmp_dir = crate::windows::long_tempdir("arke-clip-");
        let dir = tmp_dir.path().to_path_buf();
        let a = dir.join("a.txt");
        // Non-ASCII on purpose: paths must survive the data object intact.
        let b = dir.join("b 報告.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let _com = Com::init().unwrap();
        let object = shell_data_object(&[a.clone(), b.clone()], true).unwrap();
        let format = |cf: u16| FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        };
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) };
        // SAFETY: format is valid for the call.
        let offered = unsafe { object.QueryGetData(&format(ids as u16)) };
        assert!(offered.is_ok(), "Shell IDList Array");
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(CF_HDROP.0)) }.unwrap();
        // SAFETY: a CF_HDROP medium holds an HGLOBAL.
        let hdrop = unsafe { medium.u.hGlobal };
        let paths = parse_hdrop(HDROP(hdrop.0));
        assert_eq!(paths, [a, b]);
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
        // SAFETY: format is valid for the call; the HGLOBAL is only read.
        let effect = unsafe { object.GetData(&format(drop_effect_format() as u16)) }.unwrap();
        // SAFETY: a drop effect medium holds an HGLOBAL.
        let effect = unsafe { effect.u.hGlobal };
        // SAFETY: a valid HGLOBAL; unlocked below.
        let ptr = unsafe { GlobalLock(effect) }.cast::<u32>();
        // SAFETY: the block is locked and holds the drop effect; read unaligned.
        let value = unsafe { ptr.read_unaligned() };
        assert_eq!(value & DROPEFFECT_MOVE, DROPEFFECT_MOVE, "cut");
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(effect) };
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};

    fn format(cf: u16) -> FORMATETC {
        FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        }
    }

    /// Drops `data` on `target` through the shell's own drop target for it, the way a launcher
    /// toolbar or Explorer does when files land on a shortcut.
    fn drop_on(target: &Path, data: &windows::Win32::System::Com::IDataObject) {
        use windows::Win32::Foundation::{HWND, POINTL};
        use windows::Win32::System::Ole::{DROPEFFECT, IDropTarget};
        use windows::Win32::System::SystemServices::MK_LBUTTON;
        use windows::Win32::UI::Shell::Common::ITEMIDLIST;
        use windows::Win32::UI::Shell::{
            ILFindLastID, IShellFolder, SHBindToParent, SHParseDisplayName,
        };
        let name = wide(target.as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; the PIDL is freed at the end.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }.unwrap();
        // SAFETY: pidl is a valid absolute PIDL.
        let folder: IShellFolder = unsafe { SHBindToParent(pidl, None) }.unwrap();
        // SAFETY: pidl is valid; the child points into it, which lives until the end.
        let child = [unsafe { ILFindLastID(pidl) }.cast_const()];
        // SAFETY: a valid folder and child ID for the call.
        let drop: IDropTarget =
            unsafe { folder.GetUIObjectOf(HWND::default(), &child, None) }.unwrap();
        let keys = windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS(MK_LBUTTON.0);
        let mut effect = DROPEFFECT(7);
        // SAFETY: a valid data object and a valid in/out effect.
        unsafe { drop.DragEnter(data, keys, POINTL::default(), &raw mut effect) }.unwrap();
        let mut effect = DROPEFFECT(7);
        // SAFETY: a valid data object and a valid in/out effect.
        unsafe { drop.Drop(data, keys, POINTL::default(), &raw mut effect) }.unwrap();
        // SAFETY: allocated by SHParseDisplayName with the COM allocator; not used after this.
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(pidl.cast_const().cast())) };
    }

    /// #109 for real: files dropped on a shortcut reach the program it starts. A shortcut to a
    /// script that writes its arguments stands in for Notepad on a launcher toolbar.
    #[test]
    #[ignore = "starts cmd.exe through the shell; run by hand"]
    fn files_dropped_on_a_shortcut_reach_its_program() {
        let tmp_dir = crate::windows::long_tempdir("arke-drop-");
        let dir = tmp_dir.path().to_path_buf();
        let file = dir.join("dropped.txt");
        std::fs::write(&file, "x").unwrap();
        let script = dir.join("args.cmd");
        std::fs::write(&script, "@echo %*> \"%~dp0args.txt\"\r\n").unwrap();
        let _com = Com::init().unwrap();
        let shortcut = dir.join("args.lnk");
        // A ShellLink object saved through IPersistFile; strings are NUL-terminated.
        {
            use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, IPersistFile};
            use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
            use windows::core::Interface as _;
            // SAFETY: COM is initialized on this thread.
            let link: IShellLinkW =
                unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
            let target = wide(script.as_os_str());
            // SAFETY: target is NUL-terminated and outlives the call.
            unsafe { link.SetPath(PCWSTR(target.as_ptr())) }.unwrap();
            let save = wide(shortcut.as_os_str());
            let file = link.cast::<IPersistFile>().unwrap();
            // SAFETY: save is NUL-terminated and outlives the call.
            unsafe { file.Save(PCWSTR(save.as_ptr()), true) }.unwrap();
        }
        let wait = |what: &str| {
            let out = dir.join("args.txt");
            for _ in 0..50 {
                if let Ok(text) = std::fs::read_to_string(&out) {
                    let _ = std::fs::remove_file(&out);
                    return text;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            panic!("{what}: the script never ran");
        };

        let data = drag_data_object(std::slice::from_ref(&file)).unwrap();
        add_hdrop(&data, std::slice::from_ref(&file)).unwrap();
        drop_on(&shortcut, &data);
        let got = wait("Arke's drag");
        assert!(got.contains("dropped.txt"), "{got:?}");
    }

    /// Items in the object's Shell IDList Array (a CIDA: item count, then offsets); `None` when
    /// it can't be read.
    fn id_count(object: &windows::Win32::System::Com::IDataObject, ids: u16) -> Option<u32> {
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(ids)) }.ok()?;
        // SAFETY: a Shell IDList Array medium holds an HGLOBAL.
        let global = unsafe { medium.u.hGlobal };
        // SAFETY: a valid HGLOBAL; unlocked below.
        let ptr = unsafe { GlobalLock(global) }.cast::<u32>();
        // SAFETY: the block is locked and starts with the item count; read unaligned.
        let count = unsafe { ptr.read_unaligned() };
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(global) };
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
        Some(count)
    }

    /// #109: dragged local files carry their Shell IDList Array, like Explorer's drags. The empty
    /// shell object used before offered that format too, with no items in it, so targets that
    /// take only it (launcher toolbar shortcuts) got nothing. Network paths aren't parsed (it
    /// could wait on the network) and keep the plain object.
    #[test]
    fn drags_of_local_files_carry_shell_ids() {
        let tmp_dir = crate::windows::long_tempdir("arke-drag-");
        let dir = tmp_dir.path().to_path_buf();
        let a = dir.join("a.txt");
        let b = dir.join("b 報告.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let _com = Com::init().unwrap();
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) } as u16;
        assert_eq!(id_count(&drag_data_object(&[a, b]).unwrap(), ids), Some(2));
        let network = drag_data_object(&[PathBuf::from(r"\\no-such-server\share\a.txt")]);
        let network = network.unwrap();
        // Offered, but there is nothing in it: what every drag used to give.
        // SAFETY: format is valid for the call.
        assert!(unsafe { network.QueryGetData(&format(ids)) }.is_ok());
        assert_eq!(
            id_count(&network, ids).unwrap_or(0),
            0,
            "network paths stay plain"
        );
    }

    /// The formats an object offers, in its own order, as (format, storage media).
    fn formats(object: &windows::Win32::System::Com::IDataObject) -> Vec<(u16, u32)> {
        use windows::Win32::System::Com::DATADIR_GET;
        let mut found = Vec::new();
        // SAFETY: a plain call on a valid data object.
        let list = unsafe { object.EnumFormatEtc(DATADIR_GET.0.cast_unsigned()) }.unwrap();
        loop {
            let mut one = [FORMATETC::default()];
            let mut got = 0u32;
            // SAFETY: the enumerator fills one FORMATETC at a time into a valid buffer.
            if unsafe { list.Next(&mut one, Some(&raw mut got)) }.is_err() || got == 0 {
                break;
            }
            found.push((one[0].cfFormat, one[0].tymed));
        }
        found
    }

    /// The bytes of one format, `None` when it can't be read.
    fn bytes(object: &windows::Win32::System::Com::IDataObject, cf: u16) -> Option<Vec<u8>> {
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(cf)) }.ok()?;
        // SAFETY: an HGLOBAL medium was asked for.
        let global = unsafe { medium.u.hGlobal };
        // SAFETY: a valid HGLOBAL.
        let size = unsafe { windows::Win32::System::Memory::GlobalSize(global) };
        // SAFETY: a valid HGLOBAL; unlocked below.
        let ptr = unsafe { GlobalLock(global) }.cast::<u8>();
        let read = (!ptr.is_null()).then(|| {
            // SAFETY: the block is locked and `size` bytes long.
            unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec()
        });
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(global) };
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
        read
    }

    /// The data object Explorer drags for `paths` (all in one folder): the folder's own, from
    /// `IShellFolder::GetUIObjectOf`.
    fn explorer_object(paths: &[PathBuf]) -> windows::Win32::System::Com::IDataObject {
        use windows::Win32::UI::Shell::Common::ITEMIDLIST;
        use windows::Win32::UI::Shell::{
            ILFindLastID, IShellFolder, SHBindToParent, SHParseDisplayName,
        };
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        // The PIDLs are freed at the end, after the call that reads the children pointing into
        // them.
        for path in paths {
            let name = wide(path.as_os_str());
            let mut pidl = std::ptr::null_mut();
            // SAFETY: name is NUL-terminated; pidl is an out variable, freed at the end.
            unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }
                .unwrap();
            pidls.push(pidl);
        }
        // SAFETY: the first PIDL is a valid absolute one.
        let folder: IShellFolder = unsafe { SHBindToParent(pidls[0], None) }.unwrap();
        let children: Vec<*const ITEMIDLIST> = pidls
            .iter()
            // SAFETY: each PIDL is valid; its last ID points into it, which lives until the end.
            .map(|p| unsafe { ILFindLastID(p.cast_const()) }.cast_const())
            .collect();
        // SAFETY: a valid folder and child IDs for the call.
        let object = unsafe { folder.GetUIObjectOf(HWND::default(), &children, None) }.unwrap();
        for pidl in pidls {
            // SAFETY: allocated by SHParseDisplayName with the COM allocator; freed once each.
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(pidl.cast_const().cast())) };
        }
        object
    }

    /// A Shell IDList Array (CIDA) taken apart: the folder's ID list and each item's, as bytes
    /// with their terminators.
    fn cida(bytes: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let list = |mut at: usize| {
            let start = at;
            loop {
                let size = usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
                at += size.max(2);
                if size == 0 {
                    return bytes[start..at].to_vec();
                }
            }
        };
        let count = word(0);
        let items = (1..=count).map(|i| list(word(4 + 4 * i))).collect();
        (list(word(4)), items)
    }

    /// The file system path of an ID list, empty when it has none (the desktop).
    fn path_of(ids: &[u8]) -> String {
        let mut path = [0u16; 260];
        // A list without a file system path leaves the buffer empty, which is the answer then.
        // SAFETY: ids is a whole, zero-terminated ID list (ITEMIDLIST is byte-aligned).
        let _ = unsafe {
            windows::Win32::UI::Shell::SHGetPathFromIDListW(
                ids.as_ptr()
                    .cast::<windows::Win32::UI::Shell::Common::ITEMIDLIST>(),
                &mut path,
            )
        };
        let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        String::from_utf16_lossy(&path[..end])
    }

    /// Chat apps (WeChat) take files dragged from Explorer but not from Arke. Arke's drag of files
    /// from one folder is now shaped like Explorer's: the same formats in the same order, the same
    /// bytes for the file list and the first file's name, and shell IDs given as the folder plus
    /// one-level items, the items byte for byte. Before, they were full IDs under the desktop, a
    /// shape Explorer never drags. The folder's own ID differs between any two binds (a field
    /// changes each time, even between two Explorer objects), so it is compared by its path and
    /// its length.
    #[test]
    fn drags_from_one_folder_match_explorers() {
        let tmp_dir = crate::windows::long_tempdir("arke-drag-ex-");
        let dir = tmp_dir.path().to_path_buf();
        let a = dir.join("a.txt");
        let b = dir.join("b 報告.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let paths = [a, b];
        let _com = Com::init().unwrap();
        let arke = drag_data_object(&paths).unwrap();
        add_hdrop(&arke, &paths).unwrap();
        let explorer = explorer_object(&paths);
        assert_eq!(formats(&arke), formats(&explorer));
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) } as u16;
        // SAFETY: registers (or looks up) a format name.
        let name = unsafe { RegisterClipboardFormatW(w!("FileNameW")) } as u16;
        for (cf, what) in [(CF_HDROP.0, "CF_HDROP"), (name, "FileNameW")] {
            let theirs = bytes(&explorer, cf);
            assert!(theirs.is_some(), "Explorer offers {what}");
            assert_eq!(bytes(&arke, cf), theirs, "{what}");
        }
        let (our_folder, our_items) = cida(&bytes(&arke, ids).unwrap());
        let (their_folder, their_items) = cida(&bytes(&explorer, ids).unwrap());
        assert_eq!(our_items, their_items, "items");
        assert_eq!(path_of(&our_folder), dir.to_string_lossy());
        assert_eq!(path_of(&our_folder), path_of(&their_folder));
        assert_eq!(our_folder.len(), their_folder.len(), "folder ID length");
    }

    /// Items from different folders (search results) still go in one object, all of them.
    #[test]
    fn drags_from_several_folders_carry_every_id() {
        let tmp_dir = crate::windows::long_tempdir("arke-drag-mix-");
        let dir = tmp_dir.path().to_path_buf();
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let a = dir.join("a.txt");
        let b = sub.join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let paths = [a, b];
        let _com = Com::init().unwrap();
        let object = drag_data_object(&paths).unwrap();
        add_hdrop(&object, &paths).unwrap();
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) } as u16;
        assert_eq!(id_count(&object, ids), Some(2));
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(CF_HDROP.0)) }.unwrap();
        // SAFETY: a CF_HDROP medium holds an HGLOBAL.
        let hdrop = unsafe { medium.u.hGlobal };
        assert_eq!(parse_hdrop(HDROP(hdrop.0)), paths);
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
    }

    #[test]
    fn the_common_folder_is_found_only_when_all_share_it() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            common_parent(&[p(r"C:\a\x.txt"), p(r"C:\a\y")]),
            Some(Path::new(r"C:\a"))
        );
        assert_eq!(common_parent(&[p(r"C:\a\x.txt"), p(r"C:\b\y")]), None);
        assert_eq!(common_parent(&[p(r"C:\a\x.txt"), p(r"C:\a\sub\y")]), None);
        assert_eq!(common_parent(&[p(r"C:\")]), None, "a drive has no folder");
        assert_eq!(common_parent(&[]), None);
    }
}

#[cfg(test)]
mod mta_worker_tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    /// A worker that is multithreaded for another reason (a virtual drop reading the other
    /// program's data) can't set up an STA itself (#461).
    #[test]
    fn com_on_a_multithreaded_thread_goes_on_without_owning_it() {
        std::thread::spawn(|| {
            // SAFETY: initializes COM on this test thread, paired below.
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
            let com = Com::init().expect("RPC_E_CHANGED_MODE is not a failure");
            assert!(!com.owned);
            drop(com);
            // The thread's own COM is still up: a second guard is still refused the STA mode.
            assert!(!Com::init().unwrap().owned);
            // SAFETY: pairs with the CoInitializeEx above.
            unsafe { CoUninitialize() };
        })
        .join()
        .unwrap();
    }

    /// The copy engine runs on its own STA thread when the caller is multithreaded, and the
    /// moved file arrives.
    #[test]
    fn a_move_from_a_multithreaded_thread_runs_on_its_own_sta_thread() {
        let tmp = crate::windows::long_tempdir("arke-mta-");
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let file = from.join("link.url");
        std::fs::write(&file, "[InternetShortcut]\r\nURL=https://example.com/\r\n").unwrap();
        let dest = to.clone();
        std::thread::spawn(move || {
            // SAFETY: initializes COM on this test thread, paired below.
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
            let op = FileOp::Move {
                sources: vec![file],
                dest,
            };
            let result = run_on_sta(|| perform(&op, None, true)).unwrap();
            assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
            // SAFETY: pairs with the CoInitializeEx above.
            unsafe { CoUninitialize() };
        })
        .join()
        .unwrap();
        assert!(to.join("link.url").is_file());
        assert!(!from.join("link.url").exists());
    }
}
