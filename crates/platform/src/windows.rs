//! The Windows layer: Win32, COM and WinRT behind the neutral types of the crate root. Each
//! module wraps one part of the system (the Recycle Bin, the shell's menus, network shares...);
//! the plain system queries are here.

pub mod app_id;
pub(crate) mod bin_evict;
pub(crate) mod bin_usage;
pub mod cloud;
pub mod devnotify;
pub mod dll;
pub mod dragimage;
pub mod e_hook;
pub mod eject;
pub mod elevation;
pub mod everything;
pub mod external_pipe;
pub mod fast_copy;
pub(crate) mod fast_move;
pub mod fast_recycle;
pub mod fileops;
pub mod folder_visit;
pub mod hotkey;
pub mod http;
pub mod icons;
pub(crate) mod inuse;
pub mod jumplist;
pub mod long_path;
pub mod media_info;
pub mod menu;
pub mod menu_parts;
pub mod net;
pub mod openinfolder;
pub mod optical;
pub mod packaged;
pub mod pdf;
pub mod picker;
pub(crate) mod power;
pub mod process;
pub mod program_drop;
pub(crate) mod purge;
pub mod quick_access;
pub mod recycle;
pub mod redirection_guard;
pub mod registry;
pub mod shell_drop;
pub mod takeover;
pub mod text;
pub mod tray;
pub mod video;
pub mod viewsite;
pub mod virtual_drop;

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::wide;
use windows::Win32::Globalization::{
    GetUserDefaultLocaleName, GetUserDefaultUILanguage, LCIDToLocaleName,
};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, QueryDosDeviceW};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::core::PCWSTR;

use crate::types::WindowRef;

/// `GetDriveTypeW`: a fixed disk.
const DRIVE_FIXED: u32 = 3;

/// Lowers this thread's I/O, CPU and memory priority so index builds don't compete for the disk.
pub fn lower_io_priority() {
    use windows::Win32::System::Threading::{
        SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
        THREAD_PRIORITY_LOWEST, ThreadPowerThrottling,
    };
    // Background mode lowers I/O and memory priority only, so CPU is lowered separately; EcoQoS
    // keeps the thread on efficiency cores. Each is a hint: the index builds either way.
    // SAFETY: GetCurrentThread returns a pseudo handle that needs no closing.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: thread is this thread's pseudo handle; only this thread changes.
    if let Err(err) = unsafe { SetThreadPriority(thread, THREAD_MODE_BACKGROUND_BEGIN) } {
        log::debug!("could not lower I/O priority: {err}");
    }
    // SAFETY: as above.
    if let Err(err) = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_LOWEST) } {
        log::debug!("could not lower CPU priority: {err}");
    }
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    };
    // SAFETY: as above; state is a valid THREAD_POWER_THROTTLING_STATE of the size passed.
    let throttled = unsafe {
        SetThreadInformation(
            thread,
            ThreadPowerThrottling,
            (&raw const state).cast(),
            u32::try_from(size_of::<THREAD_POWER_THROTTLING_STATE>()).unwrap_or(12),
        )
    };
    if let Err(err) = throttled {
        log::debug!("could not turn on EcoQoS: {err}");
    }
}

/// Whether heavy background work (rebuilding the search index) is OK now: memory isn't low and
/// Windows isn't saving energy (`windows/power.rs`). Cheap system query; called from a background
/// thread.
pub fn background_work_ok() -> bool {
    use windows::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };
    // Created once and kept; the system picks the threshold.
    static LOW_MEMORY: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();
    let handle = *LOW_MEMORY.get_or_init(|| {
        // SAFETY: creates a system memory notification; the handle lives until the process exits.
        unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) }
            .ok()
            .map(|h| h.0 as isize)
    });
    if let Some(handle) = handle {
        let mut low = windows::core::BOOL::from(false);
        // SAFETY: handle is the notification created above and still open; low is an out param.
        let asked = unsafe {
            QueryMemoryResourceNotification(
                windows::Win32::Foundation::HANDLE(handle as *mut core::ffi::c_void),
                &raw mut low,
            )
        };
        if asked.is_ok() && low.as_bool() {
            return false;
        }
    }
    !crate::windows::power::saving_energy()
}

/// Why [`run_elevated`] did not get an exit code.
#[derive(Debug, thiserror::Error)]
pub enum ElevateError {
    /// The program could not be started, including a declined UAC prompt.
    #[error("{}", .0.message())]
    Launch(#[from] windows::core::Error),
    /// Windows started it but returned no process handle.
    #[error("no process")]
    NoProcess,
    /// It did not exit within two minutes.
    #[error("timed out")]
    TimedOut,
}

/// Runs `exe` elevated (UAC prompt) and waits for it to exit.
/// Returns the exit code; a cancelled prompt is `Err`. Call from a background thread.
pub fn run_elevated(exe: &Path, args: &str) -> Result<u32, ElevateError> {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::SEE_MASK_NOCLOSEPROCESS;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::Owned;
    debug_assert!(!arke_core::fs::is_ui_thread());
    let verb = wide("runas");
    let file = wide(exe.as_os_str());
    let params = wide(args);
    // SAFETY: initializes STA on this background thread; ShellExecuteEx needs COM.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info stay valid for the call.
    let started = unsafe { ShellExecuteExW(&raw mut info) };
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    started?;
    // SAFETY: ShellExecuteExW handed this process handle to us (NOCLOSEPROCESS); Owned closes it
    // once, on every path out of here. An invalid one is not closed.
    let process = unsafe { Owned::new(info.hProcess) };
    if process.is_invalid() {
        return Err(ElevateError::NoProcess);
    }
    // SAFETY: process is a valid process handle, open until it drops.
    let waited = unsafe { WaitForSingleObject(*process, 120_000) };
    let mut code = 1u32;
    // SAFETY: as above; code is a valid out pointer.
    let ok =
        waited == WAIT_OBJECT_0 && unsafe { GetExitCodeProcess(*process, &raw mut code) }.is_ok();
    ok.then_some(code).ok_or(ElevateError::TimedOut)
}

/// Whether Windows animation effects are on (Settings > Accessibility > Visual effects).
/// Assumes on if the query fails. Reads one system parameter, fine on the UI thread.
pub fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows::core::BOOL::from(true);
    // SAFETY: on is a correctly sized out param.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_err() || on.as_bool()
}

/// The system double-click time (Settings > Bluetooth & devices > Mouse); 500 ms by default.
pub fn double_click_time() -> std::time::Duration {
    // SAFETY: no arguments, no side effects.
    let ms = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
    std::time::Duration::from_millis(u64::from(if ms == 0 { 500 } else { ms }))
}

/// How long the pointer must rest on an item to select it in single-click mode (Settings >
/// Mouse; `SPI_GETMOUSEHOVERTIME`, 400 ms by default). Reads one system parameter, fine on the
/// UI thread.
pub fn mouse_hover_time() -> std::time::Duration {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETMOUSEHOVERTIME, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut ms = 0u32;
    // SAFETY: ms is a correctly sized out param.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEHOVERTIME,
            0,
            Some((&raw mut ms).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    std::time::Duration::from_millis(if asked.is_err() || ms == 0 {
        400
    } else {
        u64::from(ms)
    })
}

/// Windows accent color as 0xRRGGBB. Asks DWM only (no registry); cheap enough for the UI thread.
pub fn system_accent() -> Option<u32> {
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut color = 0u32;
    let mut opaque = windows::core::BOOL::default();
    // SAFETY: both are correctly sized out params.
    unsafe { DwmGetColorizationColor(&raw mut color, &raw mut opaque) }.ok()?;
    Some(color & 0x00ff_ffff)
}

/// Sets a dark or light window frame (title bar, Mica). Needed when the app theme differs from
/// the system's, otherwise Mica keeps the system color and looks washed out. Per window only.
pub fn set_dark_frame(window: WindowRef, dark: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let hwnd = window.raw();
    let value = windows::core::BOOL::from(dark);
    // SAFETY: hwnd is Arke's own live window; value is valid and correctly sized for the call.
    let set = unsafe {
        DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const value).cast(),
            u32::try_from(size_of::<windows::core::BOOL>()).unwrap_or(4),
        )
    };
    // The frame then keeps the system's color; logged, as it explains a washed-out title bar.
    if let Err(err) = set {
        log::debug!("could not set a dark ({dark}) window frame: {err}");
    }
}

/// Windows version (major, minor, build). RtlGetVersion ignores the compatibility manifest.
pub fn windows_version() -> Option<(u32, u32, u32)> {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(size_of::<OSVERSIONINFOW>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: info has its size set and is a valid out pointer.
    let status = unsafe { RtlGetVersion(&raw mut info) };
    status
        .is_ok()
        .then_some((info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber))
}

/// The HTTP transport WebDAV uses: WinHTTP. `None` when it can't be had (logged): without
/// winhttp.dll (a stripped Windows) opening it would be a failed delayed load.
pub fn webdav_transport() -> Option<Arc<dyn arke_remote::dav::Transport>> {
    match dll::system_dll("winhttp.dll").then(arke_remote::http::WinHttp::new) {
        Some(Ok(http)) => Some(Arc::new(http)),
        Some(Err(err)) => {
            log::error!("WinHTTP unavailable, WebDAV disabled: {err}");
            None
        }
        None => None,
    }
}

/// Whether a program has the file open: opening it without sharing then fails.
pub fn file_in_use(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .is_err()
}

/// Sets all of a file's times to `when`, the creation time included (tests).
#[cfg(any(test, feature = "test-support"))]
pub fn set_file_times(path: &Path, when: std::time::SystemTime) -> std::io::Result<()> {
    use std::os::windows::fs::FileTimesExt as _;
    let file = std::fs::File::options().write(true).open(path)?;
    let times = std::fs::FileTimes::new()
        .set_accessed(when)
        .set_modified(when)
        .set_created(when);
    file.set_times(times)
}

/// Whether Windows is shutting down or restarting.
pub fn shutting_down() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
    // SAFETY: no arguments to get wrong; it only reads a system flag.
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

/// Whether Windows says the connection costs by the byte, roams or is over its limit (Settings >
/// Network > "Metered connection").
pub fn connection_metered() -> bool {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};
    let Ok(cost) = NetworkInformation::GetInternetConnectionProfile()
        .and_then(|profile| profile.GetConnectionCost())
    else {
        return false;
    };
    matches!(
        cost.NetworkCostType(),
        Ok(NetworkCostType::Fixed | NetworkCostType::Variable)
    ) || cost.Roaming().unwrap_or(false)
        || cost.OverDataLimit().unwrap_or(false)
}

/// This process's command line as the system passed it, before it was split into arguments.
pub fn raw_command_line() -> String {
    // SAFETY: GetCommandLineW returns this process's command line, valid for its life.
    let line = unsafe { windows::Win32::System::Environment::GetCommandLineW() };
    // SAFETY: as above, a NUL-terminated string that stays valid.
    unsafe { line.to_string() }.unwrap_or_default()
}

/// The class of Arke's normal windows (`third_party/gpui-pre-windows`).
const WINDOW_CLASS: &str = "ArkeWindow";

/// This process's `ArkeWindow`s (their HWNDs), front to back.
pub fn windows_front_to_back() -> Vec<isize> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY: hwnd comes from EnumWindows; pid is a valid out pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        if pid != std::process::id() {
            return BOOL(1);
        }
        let mut class = [0u16; 64];
        // SAFETY: hwnd comes from EnumWindows; class is writable for its length.
        let len = unsafe { GetClassNameW(hwnd, &mut class) };
        let ours = usize::try_from(len)
            .ok()
            .and_then(|len| class.get(..len))
            .is_some_and(|name| String::from_utf16_lossy(name) == WINDOW_CLASS);
        if ours {
            // SAFETY: lparam is the &mut Vec passed below, valid until EnumWindows returns.
            let found = unsafe { &mut *(lparam.0 as *mut Vec<isize>) };
            found.push(hwnd.0 as isize);
        }
        BOOL(1)
    }

    let mut found: Vec<isize> = Vec::new();
    // Ignored: `each` never stops the enumeration, so a failure is the system's, and the windows
    // found until then are still the best answer.
    // SAFETY: the callback only uses the address of `found` while EnumWindows runs.
    let _ = unsafe { EnumWindows(Some(each), LPARAM((&raw mut found) as isize)) };
    found
}

/// `s` as UTF-16 units, exactly (an unpaired surrogate stays as it is).
pub fn os_str_to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().collect()
}

/// The OS string `units` ([`os_str_to_wide`]) stand for.
pub fn os_string_from_wide(units: &[u16]) -> std::ffi::OsString {
    use std::os::windows::ffi::OsStringExt as _;
    std::ffi::OsString::from_wide(units)
}

/// Windows 11 (build 22000+), which Mica needs. RtlGetVersion ignores the compatibility manifest.
pub fn supports_mica() -> bool {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(size_of::<OSVERSIONINFOW>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: info has its size set and is a valid out pointer.
    let status = unsafe { RtlGetVersion(&raw mut info) };
    status.is_ok() && info.dwMajorVersion >= 10 && info.dwBuildNumber >= 22000
}

/// UI language: `ARKE_LANG` wins, otherwise the user locale. Traditional Chinese locales
/// (TW, HK, MO, Hant) map to zh-TW, other Chinese ones (CN, SG, Hans, plain zh) to zh-CN,
/// Japanese, German, Spanish and Portuguese ones to ja, de, es and pt-BR, everything else to
/// English.
pub fn ui_locale() -> String {
    if let Ok(lang) = std::env::var("ARKE_LANG") {
        return lang;
    }
    system_locale().to_owned()
}

/// UI language Windows itself is set to (`zh-TW`, `zh-CN`, `ja`, `de`, `es`, `pt-BR` or `en`), ignoring `ARKE_LANG` and the
/// Language setting.
pub(crate) fn system_locale() -> &'static str {
    locale_for(&user_locale_name())
}

/// The user's locale name as Windows reports it (`zh-HK`, `en-US`), empty if it can't be read.
pub fn user_locale_name() -> String {
    let mut buf = [0u16; 85];
    // SAFETY: buf is a valid out buffer (LOCALE_NAME_MAX_LENGTH = 85).
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    usize::try_from(len)
        .ok()
        .filter(|&n| n > 0)
        .map_or_default(|n| String::from_utf16_lossy(&buf[..n - 1]))
}

/// Locale text is laid out in for UI language `ui` on a system whose user locale is `system`
/// (as [`user_locale_name`] reports it), or `None` to keep the system's.
///
/// DirectWrite picks the font for characters the UI font lacks by this locale, and Han characters
/// shared by Chinese, Japanese and Korean take its shapes (U+7F29 in 「压缩」 is drawn
/// Traditional under `zh-TW`). A CJK UI language sets its own locale unless the system's is
/// already of that language and script, which keeps its region (`zh-HK` for a Traditional UI on
/// a Hong Kong system). Other UI languages keep the system's: the file names on it are most
/// likely written in its language.
pub fn text_locale(ui: &str, system: &str) -> Option<&'static str> {
    let lower = system.to_ascii_lowercase();
    let (own, same) = match ui {
        "zh-TW" => ("zh-TW", locale_for(system) == "zh-TW"),
        // A bare `zh` names no script, so it doesn't count as Simplified here.
        "zh-CN" => ("zh-CN", locale_for(system) == "zh-CN" && lower != "zh"),
        "ja" => ("ja-JP", is_language(&lower, "ja")),
        "ko" => ("ko-KR", is_language(&lower, "ko")),
        _ => return None,
    };
    (!same).then_some(own)
}

/// The language Windows shows its own texts in (File Explorer's type names), as one of Arke's
/// locales; `None` when Arke has no translation for it. Not the regional format of
/// [`system_locale`].
pub fn system_display_locale() -> Option<&'static str> {
    let mut buf = [0u16; 85];
    // SAFETY: no arguments.
    let lcid = u32::from(unsafe { GetUserDefaultUILanguage() });
    // SAFETY: buf is a valid out buffer (LOCALE_NAME_MAX_LENGTH = 85).
    let len = unsafe { LCIDToLocaleName(lcid, Some(&mut buf), 0) };
    let len = usize::try_from(len).ok().filter(|&n| n > 0)?;
    display_locale_for(&String::from_utf16_lossy(&buf[..len - 1]))
}

/// [`locale_for`], but `None` for a language Arke has no locale for (it would read as English).
fn display_locale_for(name: &str) -> Option<&'static str> {
    let locale = locale_for(name);
    (locale != "en" || is_language(&name.to_ascii_lowercase(), "en")).then_some(locale)
}

/// The temp folder under its long name. Some machines (CI runners) report it as 8.3 short names
/// (`C:\Users\RUNNER~1\...`) while the shell hands back long paths, so tests that compare paths
/// returned by the shell must start from this.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn long_temp_dir() -> PathBuf {
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    let short = std::env::temp_dir();
    let wide = windows::core::HSTRING::from(short.as_os_str());
    let mut buf = vec![0u16; 32_768];
    // SAFETY: `wide` is a NUL-terminated path and `buf` is a writable buffer of its full length.
    let len = unsafe { GetLongPathNameW(&wide, Some(&mut buf)) } as usize;
    if len == 0 || len > buf.len() {
        return short;
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..len]))
}

/// A new folder under [`long_temp_dir`], named from `prefix`, deleted when dropped (also when a
/// test panics).
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::unwrap_used,
    reason = "tests only: a temp folder that can't be made stops the test"
)]
pub fn long_tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(long_temp_dir())
        .unwrap()
}

fn locale_for(system: &str) -> &'static str {
    let lower = system.to_ascii_lowercase();
    // Traditional first: "zh-Hant-CN" style names would otherwise look Simplified.
    if lower.starts_with("zh-tw")
        || lower.starts_with("zh-hk")
        || lower.starts_with("zh-mo")
        || lower.contains("hant")
    {
        "zh-TW"
    } else if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") {
        // zh-CN, zh-SG, zh-Hans-*, and plain zh default to Simplified.
        "zh-CN"
    } else if is_language(&lower, "ja") {
        "ja"
    } else if is_language(&lower, "de") {
        "de"
    } else if is_language(&lower, "es") {
        "es"
    } else if is_language(&lower, "pt") {
        // Portugal's Portuguese reads Brazilian text far better than English.
        "pt-BR"
    } else {
        "en"
    }
}

/// Whether the lower-case locale name is `code` itself or one of its regions (`de`, `de-AT`).
fn is_language(lower: &str, code: &str) -> bool {
    lower
        .strip_prefix(code)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_']))
}

/// The device behind a drive letter (`\Device\Floppy0`, `\Device\HarddiskVolume3`...), from the
/// DOS device table only: no drive is touched. A `subst` drive maps to `\??\` plus its folder.
pub fn dos_device(letter: char) -> Option<String> {
    let name = wide(format!("{letter}:"));
    let mut buf = [0u16; 512];
    // SAFETY: name is NUL-terminated; buf outlives the call and its length is passed.
    let len = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut buf)) } as usize;
    // The result is a list of NUL-terminated strings; the first is the current mapping.
    let first = buf.get(..len)?.split(|&c| c == 0).next()?;
    (!first.is_empty()).then(|| String::from_utf16_lossy(first))
}

/// Fixed drive roots (`C:\`). Only asks for the drive type, no disk access; fine on the UI thread.
pub fn fixed_drive_roots() -> Vec<PathBuf> {
    // SAFETY: no arguments; reads the current drive letter bitmask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", char::from(b'A' + i)))
        .filter(|root| {
            let w = wide(root);
            // SAFETY: w is a NUL-terminated "X:\" wide string; reads the recorded drive type only.
            (unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) }) == DRIVE_FIXED
        })
        .map(PathBuf::from)
        .collect()
}

/// Network drive roots (`X:\`). Only asks for the drive type, no network; fine on the UI thread.
pub fn network_drive_roots() -> Vec<PathBuf> {
    // SAFETY: no arguments; reads the current drive letter bitmask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", char::from(b'A' + i)))
        .filter(|root| {
            let w = wide(root);
            // SAFETY: w is a NUL-terminated "X:\" wide string; reads the recorded drive type only.
            (unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) }) == 4
        })
        .map(PathBuf::from)
        .collect()
}

/// Whether a path is on the network (`\\server\share\…` or a mapped drive). Uses the path and the
/// drive type Windows records, no network access.
pub fn is_network_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if text.starts_with(r"\\") && !text.starts_with(r"\\?\") && !text.starts_with(r"\\.\") {
        return true;
    }
    path.components().next().is_some_and(|first| {
        let root = PathBuf::from(format!("{}\\", first.as_os_str().to_string_lossy()));
        network_drive_roots().contains(&root)
    })
}

/// Names of a registry key's subkeys (empty if it can't be opened). Read only.
pub fn reg_subkeys(root: windows::Win32::System::Registry::HKEY, key: &str) -> Vec<String> {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegEnumKeyExW, RegOpenKeyExW};
    use windows::core::Owned;
    let name = wide(key);
    let mut handle = HKEY::default();
    // SAFETY: name is NUL-terminated; the handle is closed by the Owned below.
    let opened =
        unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, KEY_READ, &raw mut handle) };
    if opened.is_err() {
        return Vec::new();
    }
    // SAFETY: RegOpenKeyExW just opened this key for us; Owned closes it once, when it drops.
    let handle = unsafe { Owned::new(handle) };
    let mut out = Vec::new();
    let mut buf = [0u16; 256];
    for index in 0.. {
        let mut len = buf.len() as u32;
        // SAFETY: buf holds len UTF-16 units; the other out params are optional.
        let result = unsafe {
            RegEnumKeyExW(
                *handle,
                index,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &raw mut len,
                None,
                None,
                None,
                None,
            )
        };
        if result.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

/// A `REG_DWORD` value, or `None`.
pub fn read_reg_dword(
    root: windows::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<u32> {
    use windows::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};
    let (key, value) = (wide(key), wide(value));
    let mut data = 0u32;
    let mut bytes = 4u32;
    // SAFETY: names are NUL-terminated; data is the 4-byte buffer RRF_RT_REG_DWORD needs.
    unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast()),
            Some(&raw mut bytes),
        )
    }
    .is_ok()
    .then_some(data)
}

/// A string value from the registry (`REG_SZ` or `REG_EXPAND_SZ`, unexpanded), or `None`.
pub fn read_reg_string(
    root: windows::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<String> {
    use windows::Win32::System::Registry::{
        RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let (key, value) = (wide(key), wide(value));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut bytes = 0u32;
    // SAFETY: both names are NUL-terminated; this call only reads the size.
    let sized = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            None,
            None,
            Some(&raw mut bytes),
        )
    };
    if sized.is_err() || bytes == 0 {
        return None;
    }
    let mut buf = vec![0u16; bytes as usize / 2 + 1];
    // SAFETY: `buf` holds at least `bytes` bytes; the names are NUL-terminated.
    let read = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&raw mut bytes),
        )
    };
    if read.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod locale_tests {
    use super::{display_locale_for, locale_for, text_locale};

    #[test]
    fn display_language_without_a_translation_is_none() {
        assert_eq!(display_locale_for("en-US"), Some("en"));
        assert_eq!(display_locale_for("zh-TW"), Some("zh-TW"));
        assert_eq!(display_locale_for("fr-FR"), None);
    }

    /// A CJK UI language lays text out in its own locale, unless the system's is already of that
    /// language and script; other UI languages keep the system's.
    #[test]
    fn maps_ui_languages_to_text_locales() {
        for system in ["en-US", "zh-CN", "ja-JP", "ko-KR", "de-DE", ""] {
            assert_eq!(text_locale("zh-TW", system), Some("zh-TW"), "{system}");
        }
        for system in ["en-US", "zh-TW", "zh-HK", "ja-JP", "ko-KR", "zh", ""] {
            assert_eq!(text_locale("zh-CN", system), Some("zh-CN"), "{system}");
        }
        for system in ["en-US", "zh-TW", "zh-CN", "ko-KR", "jav"] {
            assert_eq!(text_locale("ja", system), Some("ja-JP"), "{system}");
        }
        for system in ["en-US", "zh-TW", "zh-CN", "ja-JP", "kok-IN"] {
            assert_eq!(text_locale("ko", system), Some("ko-KR"), "{system}");
        }
        // The system's own region stays (Hong Kong, Macao, Singapore glyph conventions).
        for (ui, system) in [
            ("zh-TW", "zh-TW"),
            ("zh-TW", "zh-HK"),
            ("zh-TW", "zh-MO"),
            ("zh-TW", "zh-Hant-TW"),
            ("zh-CN", "zh-CN"),
            ("zh-CN", "zh-SG"),
            ("zh-CN", "zh-Hans-HK"),
            ("ja", "ja-JP"),
            ("ja", "JA"),
            ("ko", "ko-KR"),
        ] {
            assert_eq!(text_locale(ui, system), None, "{ui} on {system}");
        }
        for ui in ["en", "de", "es", "pt-BR", ""] {
            for system in ["en-US", "zh-TW", "zh-CN", "ja-JP", "ko-KR"] {
                assert_eq!(text_locale(ui, system), None, "{ui} on {system}");
            }
        }
    }

    #[test]
    fn maps_system_locales_to_ui_languages() {
        for tw in [
            "zh-TW",
            "zh-HK",
            "zh-MO",
            "zh-Hant",
            "zh-Hant-TW",
            "zh-Hant-CN",
        ] {
            assert_eq!(locale_for(tw), "zh-TW", "{tw}");
        }
        for cn in [
            "zh-CN",
            "zh-SG",
            "zh-Hans",
            "zh-Hans-CN",
            "zh-Hans-HK",
            "zh",
            "ZH-cn",
        ] {
            assert_eq!(locale_for(cn), "zh-CN", "{cn}");
        }
        for (system, ui) in [
            ("ja-JP", "ja"),
            ("de-DE", "de"),
            ("de-AT", "de"),
            ("es-ES", "es"),
            ("es-MX", "es"),
            ("pt-BR", "pt-BR"),
            ("pt-PT", "pt-BR"),
            ("DE", "de"),
        ] {
            assert_eq!(locale_for(system), ui, "{system}");
        }
        for en in ["en-US", "fr-FR", "", "zhx", "dex", "jav", "ko-KR"] {
            assert_eq!(locale_for(en), "en", "{en}");
        }
    }
}
