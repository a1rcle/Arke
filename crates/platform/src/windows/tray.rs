//! Notification area icon (resident mode only).
//!
//! With its last window closed Arke keeps running in the background; without an icon there's no
//! sign of it and no way to bring it back or quit.
//! - Left click opens a new window. Right click shows a small menu (new window, quit Arke).
//! - The icon is the exe's own resource (id 1); no separate file.
//! - Re-added automatically when Explorer restarts (taskbar recreated).
//!
//! A hidden message-only window on the UI thread receives notifications; actions are queued for the
//! gpui side, since the window procedure has no gpui `cx`. Touches only its own window and the
//! notification area, no registry.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use arke_core::wide;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos,
    GetSystemMetrics, HICON, HWND_MESSAGE, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW, LoadImageW,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, RegisterClassW, RegisterWindowMessageW,
    SM_CXSMICON, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
};
use windows::core::{Owned, PCWSTR, w};

use crate::tray::TrayCommand;

/// Message the notification area uses to report mouse actions
const WM_TRAY: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;
const MENU_TAKEOVER: usize = 3;
const MENU_UPDATE: usize = 4;

/// The menu's words, in the user's language when the menu opens.
pub struct Labels {
    /// Opens a new window.
    pub open: String,
    /// Switches "Open folders in Arke" on or off.
    pub takeover: String,
    /// Quits Arke.
    pub quit: String,
    /// Shows the update that was found; `None` when there is none.
    pub update: Option<String>,
}

static COMMANDS: OnceLock<flume::Sender<TrayCommand>> = OnceLock::new();
/// Gives the menu's words, with the version of the update found (if any); set by [`install`].
static LABELS: OnceLock<fn(Option<&str>) -> Labels> = OnceLock::new();
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Whether "Open folders in Arke" is on, for the menu's check mark.
static TAKEOVER: AtomicBool = AtomicBool::new(false);
/// Version of an update that was found and isn't installed, for the menu.
static UPDATE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
/// Message Windows broadcasts when the taskbar is recreated (id registered at runtime)
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Set up the command receiver (once); `labels` gives the menu's words each time it opens. Show
/// the icon separately with [`set_visible`]. Call on the UI thread.
pub fn install(labels: fn(Option<&str>) -> Labels) -> Option<flume::Receiver<TrayCommand>> {
    let (tx, rx) = flume::unbounded();
    COMMANDS.set(tx).ok()?;
    // Ignored: only the first install gets here (COMMANDS is set once), and it sets this.
    let _ = LABELS.set(labels);
    Some(rx)
}

/// Show or hide the icon (the setting can turn it off). No-op if already in that state. Call on the
/// UI thread.
pub fn set_visible(visible: bool) -> bool {
    let shown = WINDOW.load(Ordering::Relaxed) != 0;
    if visible == shown {
        return true;
    }
    if !visible {
        remove();
        return true;
    }
    // SAFETY: the module handle of this exe; nothing is passed.
    let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
        return false;
    };
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: module.into(),
        lpszClassName: w!("ArkeTray"),
        ..Default::default()
    };
    // Its result is ignored: registering again (the icon shown a second time) fails harmlessly,
    // and a class that really is missing makes CreateWindowExW fail below.
    // SAFETY: on the UI thread; the class struct is fully initialized and the window procedure is
    // a 'static fn.
    unsafe { RegisterClassW(&raw const class) };
    // SAFETY: the name is a NUL-terminated literal.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED.store(taskbar_created, Ordering::Relaxed);
    // SAFETY: on the UI thread, a message-only window of the class registered above.
    let created = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("ArkeTray"),
            w!("Arke"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(module.into()),
            None,
        )
    };
    let Ok(hwnd) = created else {
        return false;
    };
    WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
    add_icon(hwnd)
}

/// Tells the menu whether "Open folders in Arke" is on (shown as a check mark).
pub fn set_takeover(on: bool) {
    TAKEOVER.store(on, Ordering::Relaxed);
}

/// Tells the menu about an update that was found (`None` once there is none to offer).
pub fn set_update(version: Option<String>) {
    *UPDATE.lock() = version;
}

/// Remove the icon (before quitting or when the setting is turned off). No-op if never added.
pub fn remove() {
    let raw = WINDOW.swap(0, Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    let data = icon_data(hwnd);
    // Ignored: the icon is going away (setting turned off, or Arke quitting); if the shell still
    // has it, it goes once the window does.
    // SAFETY: data describes the icon we added, on a window we created.
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &raw const data) };
    // Ignored: nothing to do if it fails; the window ends with the process.
    // SAFETY: a window we created, on the thread that created it.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn add_icon(hwnd: HWND) -> bool {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    // Request the notification area size directly (16px at 100%); LoadIconW returns 32px and system
    // downscaling blurs it.
    // SAFETY: no pointers; it only reads a system metric.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    // SAFETY: the module handle of this exe; nothing is passed.
    let module = unsafe { GetModuleHandleW(None) }.ok();
    // Resource id 1 is the icon arke.rc compiles into the exe; MAKEINTRESOURCE passes the id as
    // a pointer. LoadImageW without LR_SHARED makes a new icon each time (every re-add after an
    // Explorer restart too), so it is owned here; the shell keeps its own copy on NIM_ADD, so
    // it is destroyed once that call returns.
    let loaded = module.and_then(|module| {
        // SAFETY: as above; module is this exe.
        let image = unsafe {
            LoadImageW(
                Some(module.into()),
                PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
        };
        image.ok().map(|h| {
            // SAFETY: a new icon from LoadImageW (not LR_SHARED) that only this function holds;
            // destroyed on drop.
            unsafe { Owned::new(HICON(h.0)) }
        })
    });
    data.hIcon = match &loaded {
        Some(icon) => **icon,
        // LoadIconW returns a shared icon, which must not be destroyed.
        None => module
            .and_then(|module| {
                // SAFETY: as above; module is this exe.
                unsafe { LoadIconW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1))) }
                    .ok()
            })
            .unwrap_or_default(),
    };
    for (slot, unit) in data.szTip.iter_mut().zip("Arke".encode_utf16()) {
        *slot = unit;
    }
    // SAFETY: data's fields are valid for the call.
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const data) }.as_bool();
    // The shell has copied the icon (or failed); ours is no longer needed.
    drop(loaded);
    added
}

fn send(command: TrayCommand) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.send(command);
    }
}

/// Context menu: the system popup menu (the convention for tray icons); returns what was chosen.
fn show_menu(hwnd: HWND) {
    let Some(labels) = LABELS.get() else {
        return;
    };
    let labels = labels(UPDATE.lock().as_deref());
    let open = wide(&labels.open);
    let takeover = wide(&labels.takeover);
    let quit = wide(&labels.quit);
    let update: Option<Vec<u16>> = labels.update.as_deref().map(wide);
    // SAFETY: a new popup menu; nothing is passed.
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    // SAFETY: the menu was just created and only this function holds it; destroyed on drop.
    let menu = unsafe { Owned::new(menu) };
    // The AppendMenuW results below are ignored: an item that can't be added is missing from the
    // menu, and the rest still works.
    if let Some(update) = &update {
        // SAFETY: the menu is ours; the string outlives the call.
        let _ = unsafe { AppendMenuW(*menu, MF_STRING, MENU_UPDATE, PCWSTR(update.as_ptr())) };
        // SAFETY: the menu is ours.
        let _ = unsafe { AppendMenuW(*menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    }
    // SAFETY: the menu is ours; the string outlives the call.
    let _ = unsafe { AppendMenuW(*menu, MF_STRING, MENU_OPEN, PCWSTR(open.as_ptr())) };
    let checked = if TAKEOVER.load(Ordering::Relaxed) {
        MF_CHECKED
    } else {
        MF_UNCHECKED
    };
    // SAFETY: the menu is ours; the string outlives the call.
    let _ = unsafe {
        AppendMenuW(
            *menu,
            MF_STRING | checked,
            MENU_TAKEOVER,
            PCWSTR(takeover.as_ptr()),
        )
    };
    // SAFETY: the menu is ours.
    let _ = unsafe { AppendMenuW(*menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    // SAFETY: the menu is ours; the string outlives the call.
    let _ = unsafe { AppendMenuW(*menu, MF_STRING, MENU_QUIT, PCWSTR(quit.as_ptr())) };
    let mut at = POINT::default();
    // Ignored: without the cursor position the menu opens at the screen's corner.
    // SAFETY: at is a valid out pointer.
    let _ = unsafe { GetCursorPos(&raw mut at) };
    // SetForegroundWindow makes the menu close on outside clicks. Ignored: when refused, the menu
    // still works, it only stays open until Escape or a choice.
    // SAFETY: a window we created.
    let _ = unsafe { SetForegroundWindow(hwnd) };
    // SAFETY: the menu is ours and the window is ours; the call returns once the menu closes.
    let chosen = unsafe {
        TrackPopupMenu(
            *menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        )
    };
    drop(menu);
    let chosen = chosen.0 as usize;
    match chosen {
        MENU_OPEN => send(TrayCommand::Open),
        MENU_TAKEOVER => send(TrayCommand::ToggleTakeover),
        MENU_QUIT => send(TrayCommand::Quit),
        MENU_UPDATE => send(TrayCommand::Update),
        _ => {}
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_TRAY {
        // Low 16 bits are the mouse message.
        match (lparam.0 as u32) & 0xFFFF {
            WM_LBUTTONUP => send(TrayCommand::Open),
            WM_RBUTTONUP => show_menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    if message != 0 && message == TASKBAR_CREATED.load(Ordering::Relaxed) {
        // Explorer restarted and the icon is gone: add it back.
        add_icon(hwnd);
        return LRESULT(0);
    }
    // SAFETY: other messages get default handling.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
