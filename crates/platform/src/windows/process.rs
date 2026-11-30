//! Arke's own processes: their priority and memory while they wait in the background (the
//! resident Arke, the context menu host), and how the helper processes Arke starts are started.

use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::process::{Child, Command};
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Memory::{
    GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MAX_ENABLE,
    QUOTA_LIMITS_HARDWS_MIN_DISABLE, SetProcessWorkingSetSizeEx,
};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, Owned};

/// No console window for a console process.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
/// No console at all for the new process, not even an inherited one.
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// `command` starts its process without a console window (a debug build of Arke is a console
/// program).
pub fn without_console(command: &mut Command) -> &mut Command {
    command.creation_flags(CREATE_NO_WINDOW)
}

/// `command` starts its process with no console at all, not even this one's: a script reading this
/// process's output isn't held open by it.
pub fn without_any_console(command: &mut Command) -> &mut Command {
    command.creation_flags(DETACHED_PROCESS)
}

/// `command` starts a helper that works in the background (the thumbnail host): no console window,
/// below normal priority.
pub fn as_background_helper(command: &mut Command) -> &mut Command {
    command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
}

/// Lets the process `pid` bring its windows to the front while Arke owns the foreground.
pub fn allow_foreground(pid: u32) {
    // Ignored: only a hint to Windows. When it is refused, the helper's window opens behind Arke's
    // instead of in front, and there is nothing else to try.
    // SAFETY: plain Win32 call taking the process's PID.
    let _ = unsafe { AllowSetForegroundWindow(pid) };
}

/// Moves this process's pages out of its working set; they stay in memory as standby pages until
/// Windows needs the memory. False when that failed.
pub fn trim_working_set() -> bool {
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle, valid for the whole call.
    unsafe { K32EmptyWorkingSet(process) }.as_bool()
}

/// Puts a hard limit of `cap` bytes on this process's working set; the limits it had before.
pub fn cap_working_set(cap: usize) -> Option<(usize, usize)> {
    let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; the out pointers are valid locals.
    unsafe { GetProcessWorkingSetSizeEx(process, &raw mut min, &raw mut max, &raw mut flags) }
        .ok()
        .ok()?;
    // SAFETY: `process` is this process's pseudo handle; no pointers.
    unsafe {
        SetProcessWorkingSetSizeEx(
            process,
            min.min(cap / 2),
            cap,
            QUOTA_LIMITS_HARDWS_MAX_ENABLE | QUOTA_LIMITS_HARDWS_MIN_DISABLE,
        )
    }
    .ok()?;
    Some((min, max))
}

/// Takes off the limit [`cap_working_set`] put on, back to the limits it gave (`min`, `max`).
pub fn lift_working_set_cap(min: usize, max: usize) -> Result<(), impl std::fmt::Display> {
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; no pointers.
    unsafe {
        SetProcessWorkingSetSizeEx(
            process,
            min,
            max,
            QUOTA_LIMITS_HARDWS_MAX_DISABLE | QUOTA_LIMITS_HARDWS_MIN_DISABLE,
        )
    }
}

/// Whether this process still has a visible window (extension dialogs, progress windows).
pub fn has_visible_window() -> bool {
    unsafe extern "system" fn check(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY: hwnd comes from EnumWindows; pid is a valid out pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        // SAFETY: hwnd comes from EnumWindows.
        if pid == std::process::id() && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            // SAFETY: lparam is the &mut bool passed below, valid until EnumWindows returns.
            unsafe { *(lparam.0 as *mut bool) = true };
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = false;
    // Ignored: EnumWindows reports an error when the callback stops it early, which is what it
    // does on finding a window, so the error says nothing; `found` holds the answer.
    // SAFETY: the callback only uses the address of `found` while EnumWindows runs.
    let _ = unsafe { EnumWindows(Some(check), LPARAM((&raw mut found) as isize)) };
    found
}

/// Memory priority low (or normal) and EcoQoS on (or left to Windows) for the whole process.
pub fn set_background_priority(background: bool) {
    use windows::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    };
    set_memory_priority_low(background);
    // Control 0 with state 0 hands the decision back to Windows (its default).
    let throttle = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: if background {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
        StateMask: if background {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; the structure is the one its information
    // class takes, passed with its size.
    if let Err(err) = unsafe {
        SetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&raw const throttle).cast(),
            u32::try_from(size_of::<PROCESS_POWER_THROTTLING_STATE>()).unwrap_or(12),
        )
    } {
        log::debug!("could not set power throttling: {err}");
    }
}

/// Memory priority low (or normal) for the whole process: under memory pressure Windows takes
/// low-priority pages first. Costs nothing while memory is plentiful.
pub fn set_memory_priority_low(low: bool) {
    use windows::Win32::System::Threading::{
        MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, MEMORY_PRIORITY_NORMAL,
        ProcessMemoryPriority, SetProcessInformation,
    };
    let memory = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: if low {
            MEMORY_PRIORITY_LOW
        } else {
            MEMORY_PRIORITY_NORMAL
        },
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; the structure is the one its information
    // class takes, passed with its size.
    if let Err(err) = unsafe {
        SetProcessInformation(
            process,
            ProcessMemoryPriority,
            (&raw const memory).cast(),
            u32::try_from(size_of::<MEMORY_PRIORITY_INFORMATION>()).unwrap_or(4),
        )
    } {
        log::debug!("could not set memory priority: {err}");
    }
}

/// The job helper processes run in, created once and kept open until Arke exits (as a raw value:
/// handles aren't Send).
static JOB: OnceLock<Option<isize>> = OnceLock::new();

/// Puts a helper process (the thumbnail host) in a job object that ends its processes when Arke's
/// last handle to it closes, which happens when Arke exits however it exits. Without it a
/// thumbnail host stuck in a decoder would outlive Arke.
pub fn end_with_arke(child: &Child) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    let job = JOB.get_or_init(|| {
        // SAFETY: plain Win32 call; no pointers.
        let job = unsafe { CreateJobObjectW(None, None) }.ok()?;
        // SAFETY: the job was just created and only this closure holds it: closed when it cannot
        // be set up, kept open below once it is.
        let job = unsafe { Owned::new(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job` is open; the limit struct is fully initialized and passed with its size.
        unsafe {
            SetInformationJobObject(
                *job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .ok()?;
        let raw = (*job).0 as isize;
        // Deliberately kept open for the process's lifetime: closing Arke's last handle to the job
        // is what ends the helpers.
        std::mem::forget(job);
        Some(raw)
    });
    if let Some(job) = *job {
        // SAFETY: both handles are valid: the job is kept open, the child is alive here.
        let assigned = unsafe {
            AssignProcessToJobObject(HANDLE(job as *mut _), HANDLE(child.as_raw_handle().cast()))
        };
        if let Err(err) = assigned {
            log::info!("thumbnail host: not in a job ({err}); it may outlive Arke if stuck");
        }
    }
}

/// Whether `child` is in the job [`end_with_arke`] puts helpers in (tests). `child` must still run.
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::expect_used,
    reason = "tests only: a helper outside a job stops the test"
)]
pub fn in_helper_job(child: &Child) -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::IsProcessInJob;
    let job = JOB.get().copied().flatten().expect("a job");
    let mut inside = BOOL::default();
    // SAFETY: both handles are valid while the child is alive and the job is kept open.
    unsafe {
        IsProcessInJob(
            HANDLE(child.as_raw_handle().cast()),
            Some(HANDLE(job as *mut _)),
            &raw mut inside,
        )
    }
    .expect("IsProcessInJob");
    inside.as_bool()
}

/// Whether the process `pid` is still running (tests).
#[cfg(any(test, feature = "test-support"))]
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::STILL_ACTIVE;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 call; no pointers.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    // SAFETY: OpenProcess returned a new handle that only this function holds.
    let process = unsafe { Owned::new(process) };
    let mut code = 0u32;
    // SAFETY: `process` is open; the exit code is a valid out pointer.
    let read = unsafe { GetExitCodeProcess(*process, &raw mut code) };
    read.is_ok() && code == STILL_ACTIVE.0 as u32
}

/// What the crash filter of [`on_crash`] calls.
static CRASH_HANDLER: OnceLock<fn(u32, usize, &str)> = OnceLock::new();

/// Calls `handler` when a crash is about to end the process (a last-chance exception filter): with
/// the exception code, its address and the path of the module it is in. Windows then goes on with
/// error reporting and termination.
pub fn on_crash(handler: fn(u32, usize, &str)) {
    use windows::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
    };

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the pointer from Windows is null or valid for the duration of the callback;
        // read only.
        let info = unsafe { info.as_ref() };
        let (code, address) = info
            // SAFETY: as above, for the exception record it points to.
            .and_then(|i| unsafe { i.ExceptionRecord.as_ref() })
            .map_or((0u32, 0usize), |r| {
                (
                    r.ExceptionCode.0.cast_unsigned(),
                    r.ExceptionAddress as usize,
                )
            });
        let module = module_at(address);
        if let Some(handler) = CRASH_HANDLER.get() {
            handler(code, address, &module);
        }
        // EXCEPTION_CONTINUE_SEARCH: Windows proceeds with error reporting and termination.
        0
    }

    let _ = CRASH_HANDLER.set(handler);
    // SAFETY: registers a process-wide callback; the callback is a 'static fn.
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
}

/// Path of the module (DLL or exe) containing `address`.
fn module_at(address: usize) -> String {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = HMODULE::default();
    // SAFETY: with FROM_ADDRESS the second argument is any address inside the module, not a
    // string; `module` is the out parameter.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            windows::core::PCWSTR(address as *const u16),
            &raw mut module,
        )
    };
    if found.is_err() {
        return "?".into();
    }
    let mut buf = [0u16; 520];
    // SAFETY: `buf` is a correctly sized output buffer.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

/// Whether the process `pid` still runs.
pub fn process_running(pid: u32) -> bool {
    use windows::Win32::Foundation::WAIT_TIMEOUT;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: only requests wait access; no pointers.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        return false;
    };
    // SAFETY: OpenProcess returned a new handle that only this function holds.
    let handle = unsafe { Owned::new(handle) };
    // SAFETY: `handle` is open with wait access; a zero timeout only polls.
    unsafe { WaitForSingleObject(*handle, 0) == WAIT_TIMEOUT }
}

/// This process's memory in bytes: its peak working set, working set, peak private bytes and
/// private bytes (committed memory only it uses).
pub fn memory_use() -> Option<(u64, u64, u64, u64)> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let cb = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).ok()?;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb,
        ..Default::default()
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; counters is a PROCESS_MEMORY_COUNTERS of
    // size `cb`, valid for the call.
    unsafe { GetProcessMemoryInfo(process, &raw mut counters, cb) }.ok()?;
    Some((
        counters.PeakWorkingSetSize as u64,
        counters.WorkingSetSize as u64,
        counters.PeakPagefileUsage as u64,
        counters.PagefileUsage as u64,
    ))
}

/// Makes stdout/stderr reach the terminal that started this process (a GUI program has no console
/// of its own). Returns whether it attached to the parent's console (false when the handles
/// already work: debug build, redirected output).
pub fn attach_parent_console() -> bool {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    if has_stdout() {
        return false;
    }
    // SAFETY: no pointers; fails harmlessly when the parent has no console (Explorer).
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
        return false;
    }
    if !has_stdout() {
        // Std handles weren't set up by attaching: point them at the console directly.
        open_conout();
    }
    true
}

fn has_stdout() -> bool {
    use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
    // SAFETY: reads this process's standard handle; nothing is passed.
    unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_ok_and(|h| !h.0.is_null())
}

fn open_conout() {
    use std::os::windows::io::IntoRawHandle as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
    else {
        return;
    };
    // Kept open for the rest of the process as its stdout and stderr.
    let handle = HANDLE(file.into_raw_handle());
    // Logged, not returned: without it the output just doesn't reach the terminal.
    // SAFETY: handle is an open console handle that is never closed.
    if let Err(err) = unsafe { SetStdHandle(STD_OUTPUT_HANDLE, handle) } {
        log::debug!("could not point stdout at the console: {err}");
    }
    // SAFETY: handle is an open console handle that is never closed.
    if let Err(err) = unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) } {
        log::debug!("could not point stderr at the console: {err}");
    }
}

/// Waits up to `timeout` for the process `pid` to end; returns at once when there is no such
/// process.
pub fn wait_for_process(pid: u32, timeout: std::time::Duration) {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: only requests wait access; no pointers.
    if let Ok(handle) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        // SAFETY: OpenProcess returned a new handle that only this function holds.
        let handle = unsafe { Owned::new(handle) };
        // Ignored: the caller goes on the same way whether the process ended or the wait timed
        // out.
        // SAFETY: `handle` is open with wait access.
        let _ = unsafe { WaitForSingleObject(*handle, ms) };
    }
}

/// This thread at background priority: CPU, disk and memory.
pub fn set_thread_background_priority() -> Result<(), impl std::fmt::Display> {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    };
    // SAFETY: no arguments; the pseudo handle of the current thread needs no closing.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: `thread` is this thread's pseudo handle.
    unsafe { SetThreadPriority(thread, THREAD_MODE_BACKGROUND_BEGIN) }
}
