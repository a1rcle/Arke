//! Several files opened by one call (#747): the Shell's default verb on all of them at once, as
//! File Explorer does for Enter on a selection. A player then gets the files as one playlist in
//! one window, and a program registered as single-instance gets them in the one it has, instead
//! of one window per file. The verb's own registration (`MultiSelectModel`: Player, Document or
//! Single) decides how they reach the program: Windows runs a `Single` verb once per file itself.
//!
//! Asked with `CMF_DEFAULTONLY`, which keeps Windows from loading the context-menu extensions
//! it would otherwise ask for their items: only the file type's own verbs are read, as when
//! `ShellExecuteEx` opens one file.

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_DEFAULTONLY, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, ILFindLastID,
    ILFree, IShellFolder, SHBindToParent, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GET_MENU_DEFAULT_ITEM_FLAGS, GetMenuDefaultItem, SW_SHOWNORMAL,
};
use windows::core::{PCSTR, PCWSTR};

use crate::error::PlatformError;

/// Not exported by the `windows` crate (see `menu.rs`).
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
use arke_core::wide;

/// Absolute PIDLs, freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for &pidl in &self.0 {
            // SAFETY: each pidl was allocated by SHParseDisplayName and is freed once, here.
            unsafe { ILFree(Some(pidl.cast_const())) };
        }
    }
}

/// Runs the default verb of `files` (all in one folder) as one command. Fails, with nothing
/// started, when they are not in one folder or their type has no default verb: the caller opens
/// them one by one then. Returns once the verb has been handed to its program. Background
/// thread: it runs the file types' own Shell code.
pub fn open_together(files: &[PathBuf]) -> Result<(), PlatformError> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    let Some(folder) = files.first().and_then(|f| f.parent()) else {
        return Err(PlatformError::Unsupported);
    };
    if files.iter().any(|f| f.parent() != Some(folder)) {
        return Err(PlatformError::Unsupported);
    }
    let directory = wide(folder.as_os_str());
    // SAFETY: initializes STA on this dedicated background thread; the Shell needs COM.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let result = invoke_default(files, &directory);
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    result
}

fn invoke_default(files: &[PathBuf], directory: &[u16]) -> Result<(), PlatformError> {
    let mut pidls = Pidls(Vec::new());
    for file in files {
        let name = wide(file.as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; pidl is a valid out pointer, owned by `pidls` on success.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }
            .map_err(|source| PlatformError::Path {
                path: file.clone(),
                source: source.into(),
            })?;
        pidls.0.push(pidl);
    }
    // SAFETY: the first PIDL is a valid absolute one, alive until `pidls` is dropped.
    let parent: IShellFolder = unsafe { SHBindToParent(pidls.0[0], None) }?;
    let children: Vec<*const ITEMIDLIST> = pidls
        .0
        .iter()
        // SAFETY: ILFindLastID points into the same allocation, valid until `pidls` is dropped.
        .map(|&p| unsafe { ILFindLastID(p) }.cast_const())
        .collect();
    // SAFETY: the child PIDLs are valid for the call.
    let menu: IContextMenu = unsafe { parent.GetUIObjectOf(HWND::default(), &children, None) }?;
    // SAFETY: creates an empty popup menu; destroyed below.
    let hmenu = unsafe { CreatePopupMenu() }?;
    let result = (|| {
        // SAFETY: hmenu is valid; command IDs range over 1..=0x7FFF.
        unsafe { menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_DEFAULTONLY) }.ok()?;
        // SAFETY: hmenu is valid. The command's ID, not its position; -1 when there is no default.
        let id = unsafe { GetMenuDefaultItem(hmenu, 0, GET_MENU_DEFAULT_ITEM_FLAGS(0)) };
        if id == u32::MAX {
            return Err(PlatformError::Unsupported);
        }
        // MAKEINTRESOURCE: the offset of the command (IDs start at 1 in QueryContextMenu).
        let verb = id.saturating_sub(1) as usize;
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE,
            lpVerb: PCSTR(verb as *const u8),
            lpVerbW: PCWSTR(verb as *const u16),
            lpDirectoryW: PCWSTR(directory.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: info is fully initialized with a correct cbSize, so it may be passed as a
        // CMINVOKECOMMANDINFO; the verb is an offset, not a pointer.
        unsafe { menu.InvokeCommand((&raw const info).cast::<CMINVOKECOMMANDINFO>()) }?;
        Ok(())
    })();
    // Ignored: it fails only for a menu that is already gone.
    // SAFETY: hmenu was created above and not yet destroyed.
    let _ = unsafe { DestroyMenu(hmenu) };
    result
}
