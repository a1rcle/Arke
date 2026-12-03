//! Dragging files out to other programs: the data object, Windows' drag loop, and the drop
//! source that hands the drag back to Arke when the cursor returns to its window.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use arke_core::wide;
use windows::Win32::Foundation::{HGLOBAL, HWND, POINT};
use windows::Win32::System::Ole::CF_HDROP;
use windows::core::PCWSTR;

use super::clipboard::{Global, hdrop_bytes};
use crate::error::PlatformError;
use crate::windows::long_path;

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
    offers: crate::types::DragOffers,
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
) -> Result<Option<DragOutcome>, PlatformError> {
    use windows::Win32::System::Ole::{
        DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    };

    if paths.is_empty() {
        return Ok(None);
    }
    let effect = |offered: bool, effect: DROPEFFECT| if offered { effect } else { DROPEFFECT_NONE };
    let effects = DROPEFFECT(
        effect(offers.copy, DROPEFFECT_COPY).0
            | effect(offers.moves, DROPEFFECT_MOVE).0
            | effect(offers.links, DROPEFFECT_LINK).0,
    );
    let data = drag_data_object(paths)?;
    add_hdrop(&data, paths)?;
    drag_object_out(&data, image, after_lost_press, effects)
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
pub(super) fn common_parent(paths: &[PathBuf]) -> Option<&Path> {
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

#[cfg(test)]
mod drag_tests {
    use super::*;
    use windows::Win32::System::Com::{
        CoCreateInstance, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL,
    };
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::HDROP;
    use windows::core::w;

    use crate::windows::fileops::Com;
    use crate::windows::fileops::clipboard::parse_hdrop;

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
}
