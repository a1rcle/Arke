//! The resident Arke's named pipe (`instance.rs` has the protocol): the first Arke holds its first
//! instance and serves it on a thread; later launches connect, send one message and read the reply.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE,
    FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT, SetNamedPipeHandleState, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::{Owned, PCWSTR};

use crate::instance::{
    Asked, CLIENT_TIMEOUT, Quit, Reply, Request, SendOutcome, decode, encode, same_file,
};

/// Max message size: paths up to 32767 UTF-16 units plus the other fields.
const MAX_MESSAGE_BYTES: usize = 128 * 1024;

fn pipe_name() -> Vec<u16> {
    let mut session = 0u32;
    // SAFETY: no arguments; returns this process's ID.
    let pid = unsafe { GetCurrentProcessId() };
    // Ignored: on failure session stays 0, which only affects the name.
    // SAFETY: valid out pointer.
    let _ = unsafe { ProcessIdToSessionId(pid, &raw mut session) };
    let user = std::env::var("USERNAME").unwrap_or_default();
    let profile = if cfg!(debug_assertions) { "-dbg" } else { "" };
    // A portable copy is an Arke of its own (#345): it neither takes nor hands over the folders
    // another copy is asked to open.
    let portable = crate::platform::paths::portable_dir().map_or_else(String::new, |dir| {
        let key = dir.to_string_lossy().to_lowercase();
        format!("-p{:016x}", arke_core::hash::fnv1a(key.as_bytes()))
    });
    let name = format!(r"\\.\pipe\arke{profile}{portable}.{session}.{user}");
    arke_core::wide(name)
}

/// Owns a pipe HANDLE, closed on drop.
struct Pipe(Owned<HANDLE>);

// SAFETY: a HANDLE is a kernel object reference usable from any thread; only the owner uses it at a
// time.
unsafe impl Send for Pipe {}

impl Pipe {
    /// Takes ownership of `handle`.
    ///
    /// # Safety
    /// `handle` is an open pipe handle that nothing else closes.
    unsafe fn new(handle: HANDLE) -> Self {
        // SAFETY: the caller hands over sole ownership of an open handle.
        Self(unsafe { Owned::new(handle) })
    }
}

/// The first pipe instance; holding it means this process is the resident one.
pub(crate) struct Listener {
    first: Pipe,
    name: Vec<u16>,
}

fn create_instance(name: &[u16], first: bool) -> Option<Pipe> {
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // SAFETY: name is a NUL-terminated UTF-16 string valid for the call.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            MAX_MESSAGE_BYTES as u32,
            0,
            None,
        )
    };
    if handle.is_invalid() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: CreateNamedPipeW returned a new handle that only this function holds.
    Some(unsafe { Pipe::new(handle) })
}

/// Whether a resident process runs (its pipe exists), without connecting to it or creating it.
pub(crate) fn resident_exists() -> bool {
    let name = pipe_name();
    // SAFETY: name is NUL-terminated and outlives the call; waits 1 ms at most.
    if unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 1) }.as_bool() {
        return true;
    }
    // Busy (every instance taken) means it exists too.
    // SAFETY: no arguments; reads this thread's last error, set by the call above.
    let error = unsafe { GetLastError() };
    error != ERROR_FILE_NOT_FOUND
}

/// Try to become the resident process. Returns `None` if another one already is.
pub(crate) fn listen() -> Option<Listener> {
    listen_at(pipe_name())
}

fn listen_at(name: Vec<u16>) -> Option<Listener> {
    let first = create_instance(&name, true)?;
    Some(Listener { first, name })
}

/// Handle requests on a background thread. `handler` returns `true` when handled (e.g. the window
/// opened), or the reply to an API request.
pub(crate) fn serve<R: Into<Reply>>(
    listener: Listener,
    handler: impl Fn(Request) -> R + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name("arke-instance".into())
        .spawn(move || {
            let Listener { first, name } = listener;
            let mut current = first;
            loop {
                // SAFETY: current.0 is a valid pipe HANDLE; synchronous mode needs no OVERLAPPED.
                let connected = unsafe { ConnectNamedPipe(*current.0, None) };
                if let Err(err) = connected
                    && err.code() != ERROR_PIPE_CONNECTED.to_hresult()
                {
                    log::warn!("resident pipe connect failed: {err}");
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                // Create the next instance before handling this connection so the pipe name always
                // exists; otherwise an Arke launched in the gap would see no server and become a
                // second resident.
                let Some(next) = create_instance(&name, false) else {
                    log::error!("cannot create next pipe instance, stopping resident service");
                    return;
                };
                handle_connection(&current, &handler);
                // Logged only: the next connection goes to the next instance either way, and this
                // one is closed below.
                // SAFETY: current.0 is a valid, connected pipe HANDLE.
                if let Err(err) = unsafe { FlushFileBuffers(*current.0) } {
                    log::debug!("resident pipe flush failed: {err}");
                }
                // SAFETY: current.0 is a valid, connected pipe HANDLE.
                if let Err(err) = unsafe { DisconnectNamedPipe(*current.0) } {
                    log::debug!("resident pipe disconnect failed: {err}");
                }
                current = next;
            }
        });
    if let Err(err) = spawned {
        log::error!("cannot start resident service thread: {err}");
    }
}

fn handle_connection<R: Into<Reply>>(pipe: &Pipe, handler: &impl Fn(Request) -> R) {
    let mut buf = vec![0u8; MAX_MESSAGE_BYTES];
    let mut read = 0u32;
    // SAFETY: buf is valid and writable for the call; read is a valid out pointer.
    let ok = unsafe { ReadFile(*pipe.0, Some(&mut buf), Some(&raw mut read), None) };
    let reply = if let Err(err) = ok {
        log::warn!("resident pipe read failed: {err}");
        Reply::Status(false)
    } else if let Some(req) = decode(&buf[..read as usize]) {
        handler(req).into()
    } else {
        log::warn!("resident pipe got an unparsable message ({read} bytes)");
        Reply::Status(false)
    };
    let bytes = match reply {
        Reply::Status(status) => vec![u8::from(status)],
        Reply::Data(data) => data,
    };
    let mut written = 0u32;
    // Logged only: a client that gets no reply opens its own window, and there is no one else to
    // tell.
    // SAFETY: bytes is valid for the call; written is a valid out pointer.
    if let Err(err) = unsafe { WriteFile(*pipe.0, Some(&bytes), Some(&raw mut written), None) } {
        log::debug!("resident pipe reply failed: {err}");
    }
}

/// Hand the request to the resident process. The exchange runs on a helper thread and the main
/// thread waits at most `timeout`; if the resident process hangs, the helper is abandoned and this
/// process opens its own window.
pub(crate) fn send(req: &Request, timeout: Duration) -> SendOutcome {
    send_to(pipe_name(), req, timeout)
}

fn send_to(name: Vec<u16>, req: &Request, timeout: Duration) -> SendOutcome {
    let message = encode(req);
    let (tx, rx) = flume::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("arke-instance-client".into())
        .spawn(move || {
            let _ = tx.send(exchange(&name, &message));
        });
    if spawned.is_err() {
        return SendOutcome::Failed;
    }
    rx.recv_timeout(timeout).unwrap_or(SendOutcome::Failed)
}

fn exchange(name: &[u16], message: &[u8]) -> SendOutcome {
    match connect(name) {
        Ok(pipe) => talk(&pipe, message),
        Err(outcome) => outcome,
    }
}

/// Opens a client end of the resident pipe in message mode.
fn connect(name: &[u16]) -> Result<Pipe, SendOutcome> {
    let pipe = loop {
        // SAFETY: name is a NUL-terminated UTF-16 string valid for the call.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match opened {
            Ok(handle) => {
                // SAFETY: CreateFileW returned a new handle that only this function holds.
                break unsafe { Pipe::new(handle) };
            }
            Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                return Err(SendOutcome::NoServer);
            }
            Err(err) if err.code() == ERROR_PIPE_BUSY.to_hresult() => {
                // SAFETY: same as above.
                if unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 1000) }.as_bool() {
                    continue;
                }
                return Err(SendOutcome::Failed);
            }
            Err(err) => {
                log::warn!("resident pipe connect failed: {err}");
                return Err(SendOutcome::Failed);
            }
        }
    };
    let mode = PIPE_READMODE_MESSAGE;
    // Logged, not returned: the exchange is still tried, as before.
    // SAFETY: pipe.0 is a valid pipe HANDLE; mode is valid for the call.
    if let Err(err) = unsafe { SetNamedPipeHandleState(*pipe.0, Some(&raw const mode), None, None) }
    {
        log::debug!("resident pipe: could not set message mode: {err}");
    }

    Ok(pipe)
}

/// The process at the other end of a connected client pipe.
fn server_pid(pipe: &Pipe) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: pipe.0 is a valid pipe HANDLE; pid is a valid out pointer.
    unsafe { GetNamedPipeServerProcessId(*pipe.0, &raw mut pid) }
        .is_ok()
        .then_some(pid)
}

/// Sends one message on a connected pipe and reads the reply.
fn talk(pipe: &Pipe, message: &[u8]) -> SendOutcome {
    // This process was just launched by the user and holds foreground rights; pass them to the
    // resident process so its new window can come to front.
    if let Some(pid) = server_pid(pipe) {
        // Ignored: only a hint; when refused, the resident's window opens behind the foreground
        // one.
        // SAFETY: plain Win32 call with no pointer arguments.
        let _ = unsafe { AllowSetForegroundWindow(pid) };
    }

    let mut written = 0u32;
    // SAFETY: message is valid for the call; written is a valid out pointer.
    if unsafe { WriteFile(*pipe.0, Some(message), Some(&raw mut written), None) }.is_err() {
        return SendOutcome::Failed;
    }
    let mut reply = [0u8; 1];
    let mut read = 0u32;
    // SAFETY: reply is valid and writable for the call; read is a valid out pointer.
    match unsafe { ReadFile(*pipe.0, Some(&mut reply), Some(&raw mut read), None) } {
        Ok(()) if read == 1 && reply[0] == 1 => SendOutcome::Delivered,
        _ => SendOutcome::Failed,
    }
}

/// Sends an integration API request (`arke.exe --api <json>`) to the resident process and waits
/// at most `timeout` for its reply, on a helper thread like [`send`].
pub(crate) fn ask(json: &str, timeout: Duration) -> Asked {
    ask_at(pipe_name(), json, timeout)
}

fn ask_at(name: Vec<u16>, json: &str, timeout: Duration) -> Asked {
    let message = encode(&Request::Api(json.to_owned()));
    let (tx, rx) = flume::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("arke-instance-api".into())
        .spawn(move || {
            let asked = match connect(&name) {
                Ok(pipe) => talk_for_reply(&pipe, &message),
                Err(SendOutcome::NoServer) => Asked::NoServer,
                Err(_) => Asked::Failed,
            };
            let _ = tx.send(asked);
        });
    if spawned.is_err() {
        return Asked::Failed;
    }
    rx.recv_timeout(timeout).unwrap_or(Asked::Failed)
}

/// Sends one message on a connected pipe and reads a reply of any length.
fn talk_for_reply(pipe: &Pipe, message: &[u8]) -> Asked {
    // As in `talk`: an `open` may bring a window to the front.
    if let Some(pid) = server_pid(pipe) {
        // Ignored: only a hint; when refused, the resident's window opens behind the foreground
        // one.
        // SAFETY: plain Win32 call with no pointer arguments.
        let _ = unsafe { AllowSetForegroundWindow(pid) };
    }
    let mut written = 0u32;
    // SAFETY: message is valid for the call; written is a valid out pointer.
    if unsafe { WriteFile(*pipe.0, Some(message), Some(&raw mut written), None) }.is_err() {
        return Asked::Failed;
    }
    match read_message(pipe) {
        // A single status byte: an older Arke, which can't read API requests.
        Some(reply) if reply.len() > 1 => Asked::Replied(reply),
        _ => Asked::Failed,
    }
}

/// Reads one whole message, however long (a `state` reply can list many selected paths).
fn read_message(pipe: &Pipe) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::ERROR_MORE_DATA;
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let mut read = 0u32;
        // SAFETY: chunk is valid and writable for the call; read is a valid out pointer.
        let ok = unsafe { ReadFile(*pipe.0, Some(&mut chunk), Some(&raw mut read), None) };
        out.extend_from_slice(&chunk[..read as usize]);
        match ok {
            Ok(()) => return Some(out),
            Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => {}
            Err(_) => return None,
        }
    }
}

/// Whether a resident process's pipe exists. Only waits on the name, never connects, so the
/// resident process sees nothing.
fn pipe_exists(name: &[u16]) -> bool {
    use windows::Win32::Foundation::{ERROR_SEM_TIMEOUT, GetLastError};
    // SAFETY: name is a NUL-terminated UTF-16 string valid for the call.
    let free = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 1) }.as_bool();
    // SAFETY: reads this thread's last error, set by the call above.
    free || unsafe { GetLastError() } == ERROR_SEM_TIMEOUT
}

/// Asks the resident Arke to quit and waits up to `timeout` for it to be gone (`--quit`, the
/// installer, uninstall), but only when it runs `exe`. The pipe is per user, not per copy: with a
/// second copy of Arke installed, the resident one may be the other copy, which must keep running.
pub(crate) fn quit_resident_of(exe: &Path, timeout: Duration) -> Quit {
    quit_at(&pipe_name(), exe, timeout)
}

fn quit_at(name: &[u16], exe: &Path, timeout: Duration) -> Quit {
    if !pipe_exists(name) {
        return Quit::Gone;
    }
    let (tx, rx) = flume::bounded(1);
    let (pipe_name, exe) = (name.to_vec(), exe.to_path_buf());
    let spawned = std::thread::Builder::new()
        .name("arke-instance-quit".into())
        .spawn(move || {
            let Ok(pipe) = connect(&pipe_name) else {
                let _ = tx.send(None);
                return;
            };
            let other = server_pid(&pipe)
                .and_then(process_exe)
                .filter(|server| !same_file(server, &exe));
            if other.is_none() {
                let _ = talk(&pipe, &encode(&Request::Quit));
            }
            // Dropping the pipe without a message makes the other copy log one warning.
            let _ = tx.send(other);
        });
    if spawned.is_err() {
        return Quit::StillRunning;
    }
    if let Ok(Some(other)) = rx.recv_timeout(CLIENT_TIMEOUT) {
        return Quit::OtherCopy(other);
    }
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !pipe_exists(name) {
            // The pipe closes as the process exits; give it a moment to finish.
            std::thread::sleep(Duration::from_millis(300));
            return Quit::Gone;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Quit::StillRunning
}

/// The full path of the exe process `pid` runs, if it can be read.
pub(crate) fn process_exe(pid: u32) -> Option<PathBuf> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    // SAFETY: plain Win32 call; no pointers.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: OpenProcess returned a new handle that only this function holds.
    let process = unsafe { Owned::new(process) };
    let mut buf = [0u16; 1024];
    let mut len = u32::try_from(buf.len()).unwrap_or(0);
    // SAFETY: `buf` is writable for `len` characters; the handle has query access.
    let named = unsafe {
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
    };
    named.ok()?;
    Some(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::instance::OpenRequest;

    /// Each test uses its own pipe name so it never touches a running Arke.
    fn test_pipe(tag: &str) -> Vec<u16> {
        arke_core::wide(format!(r"\\.\pipe\arke-test.{tag}.{}", std::process::id()))
    }

    fn open_req(ms: u64) -> Request {
        Request::Open(OpenRequest {
            // Non-ASCII on purpose: paths must survive the pipe intact.
            path: Some(PathBuf::from(r"C:\測試")),
            bench: None,
            bench_out: None,
            launched_unix_ms: ms,
            page: None,
            new_window: false,
        })
    }

    #[test]
    fn pipe_single_instance_and_delivery() {
        let name = test_pipe("deliver");
        assert_eq!(
            send_to(name.clone(), &open_req(1), Duration::from_secs(2)),
            SendOutcome::NoServer
        );
        let listener = listen_at(name.clone()).unwrap();
        // With a resident process present, a second one can't become resident.
        assert!(listen_at(name.clone()).is_none());

        let (tx, rx) = flume::unbounded();
        serve(listener, move |req| {
            let _ = tx.send(req);
            true
        });
        // Send several times: the pipe name must persist after each handled connection.
        for ms in 1..=5 {
            assert_eq!(
                send_to(name.clone(), &open_req(ms), Duration::from_secs(2)),
                SendOutcome::Delivered
            );
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(1)).unwrap(),
                open_req(ms)
            );
        }
        assert!(listen_at(name).is_none());
    }

    /// `--quit` from one copy of Arke leaves another copy's resident process running.
    #[test]
    fn quit_only_asks_the_same_exe() {
        let name = test_pipe("quit");
        let (tx, rx) = flume::unbounded();
        serve(listen_at(name.clone()).unwrap(), move |req| {
            let _ = tx.send(req);
            true
        });
        // The resident process is this test binary.
        let me = std::env::current_exe().unwrap();
        let other = Path::new(r"C:\Program Files\Arke\arke.exe");
        match quit_at(&name, other, Duration::from_millis(100)) {
            Quit::OtherCopy(exe) => assert!(same_file(&exe, &me), "{}", exe.display()),
            outcome => panic!("expected another copy, got {outcome:?}"),
        }
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        // Its own exe is asked; this server only records the request and keeps running.
        assert_eq!(
            quit_at(&name, &me, Duration::from_millis(100)),
            Quit::StillRunning
        );
        // `quit_at` stops waiting for its pipe thread after `CLIENT_TIMEOUT`; on a busy CI runner
        // the request can still be on its way then.
        assert_eq!(rx.recv_timeout(CLIENT_TIMEOUT).unwrap(), Request::Quit);
    }

    #[test]
    fn pipe_rejection_and_hang_fall_back() {
        let name = test_pipe("hang");
        let listener = listen_at(name.clone()).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls;
        serve(listener, move |_| {
            // First reports failure, second simulates a hung resident process.
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                false
            } else {
                std::thread::sleep(Duration::from_secs(5));
                true
            }
        });
        assert_eq!(
            send_to(name.clone(), &open_req(1), Duration::from_secs(2)),
            SendOutcome::Failed
        );
        let started = std::time::Instant::now();
        assert_eq!(
            send_to(name, &open_req(2), Duration::from_millis(300)),
            SendOutcome::Failed
        );
        // The sender doesn't hang with it.
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// The resident process's reply to an API request comes back whole, also when it is longer
    /// than one read.
    #[test]
    fn api_replies_come_back_whole() {
        let name = test_pipe("api");
        assert_eq!(
            ask_at(name.clone(), "{}", Duration::from_secs(2)),
            Asked::NoServer
        );
        let long = "x".repeat(300 * 1024);
        let reply = format!(r#"{{"v":1,"long":"{long}"}}"#);
        let expected = reply.clone().into_bytes();
        serve(listen_at(name.clone()).unwrap(), move |req| match req {
            Request::Api(json) if json == "{}" => Reply::Data(reply.clone().into_bytes()),
            _ => Reply::Status(false),
        });
        assert_eq!(
            ask_at(name.clone(), "{}", Duration::from_secs(5)),
            Asked::Replied(expected)
        );
        // Old kinds still get their status byte.
        assert_eq!(
            send_to(name, &Request::Quit, Duration::from_secs(2)),
            SendOutcome::Failed
        );
    }

    /// An Arke from before the API answers with one status byte, which is no reply.
    #[test]
    fn an_older_resident_is_no_reply() {
        let name = test_pipe("api-old");
        serve(listen_at(name.clone()).unwrap(), |_| false);
        assert_eq!(
            ask_at(name, r#"{"v":1,"cmd":"state"}"#, Duration::from_secs(2)),
            Asked::Failed
        );
    }

    #[test]
    fn sees_a_pipe_without_connecting() {
        let name = test_pipe("exists");
        assert!(!pipe_exists(&name));
        assert_eq!(
            quit_at(
                &name,
                Path::new(r"C:\x\arke.exe"),
                Duration::from_millis(10)
            ),
            Quit::Gone,
            "nothing to quit"
        );
        let listener = listen_at(name.clone()).unwrap();
        assert!(pipe_exists(&name));
        drop(listener);
        assert!(!pipe_exists(&name));
    }
}
