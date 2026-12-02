//! Videos playing in Quick Look (#37) are decoded in a separate process, `arke.exe --video-host`:
//! the decoders Windows picks may be anyone's (Store codec extensions, codec packs), and they must
//! never load into Arke. The host runs Media Foundation's media engine (`arke_platform`'s
//! `windows/video.rs`), which decodes on the GPU and plays the sound; each new frame is copied into
//! a ring of textures shared with Arke, which GPUI draws as a surface (`gpui::SharedTexture`).
//!
//! - Each video plays in a host of its own, so two Quick Looks (two panes, two windows) play at
//!   once, and a decoder that crashes or hangs costs only its own video. A host is started when a
//!   video is shown (on the video's own thread, never the UI's); when the video closes cleanly, one
//!   host stays as a spare for the next video and exits after [`IDLE`] unused, any other ends. So
//!   the processes cost memory only while videos are open, and for a minute after.
//! - A host that crashes, or doesn't answer an open within [`OPEN_TIMEOUT`], ends that video with
//!   an error: Quick Look falls back to the video's poster frame, and Arke carries on. Quick Look
//!   also gives up on a video that stops making progress while it plays (see
//!   `explorer/preview/video.rs`), and [`VideoSession::abandon`] then ends its host instead of
//!   keeping it.
//! - Hosts belong to a job object that ends them when Arke ends.
//!
//! # Protocol
//!
//! One JSON object per line over the host's stdin and stdout ([`Command`], [`Report`]).
//!
//! Arke → host: `open` (path, Arke's adapter LUID and process id, the largest frame worth making),
//! then `play`, `pause`, `seek` (seconds), `volume` (0 to 1), `mute`, and `close`. Commands after
//! an `open` are for that video; an `open` replaces whatever was playing.
//!
//! Host → Arke, each naming the session its `open` gave: `opened` (frame size, length, whether it
//! has sound, the ring's texture handles, already duplicated into Arke's process, and the adapter
//! the decoder got), `frame` (which texture of the ring holds the newest frame, and the position in
//! seconds), `position` (every [`HEARTBEAT`] while playing, so a picture that doesn't change still
//! shows progress), `resized` (the picture changed size mid-stream: a new ring, new handles),
//! `state` (playing, paused, ended), `error` (a line for the log; Quick Look shows its own words),
//! and `closed`.
//!
//! The handles in `opened` and `resized` are Arke's to close ([`VideoSession`] does it once the
//! video, or that ring, is done with), also for one that arrives after Arke moved on.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::platform::sys::{VideoEvent, VideoOpenRequest, VideoOpened};

/// Starts arke.exe as the video host only: no window, no tray, no settings.
pub(crate) const HOST_ARG: &str = "--video-host";
/// The host exits after this long without a video.
#[cfg(not(test))]
const IDLE: Duration = Duration::from_secs(60);
#[cfg(test)]
const IDLE: Duration = Duration::from_secs(5);
/// Longest an open may take before the host counts as stuck and is ended (the host itself gives
/// up loading after 10 s).
#[cfg(not(test))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
const OPEN_TIMEOUT: Duration = Duration::from_millis(1500);
/// After a host failed to start, how long before trying again.
const SPAWN_COOLDOWN: Duration = Duration::from_secs(60);
/// How long a closing video's host has to say it closed before it is ended instead of kept.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How often the host looks for a new frame while playing (and for a while after a command,
/// so a seek while paused shows its frame at once).
const TICK: Duration = Duration::from_millis(4);
/// ... and while paused.
const PAUSED_TICK: Duration = Duration::from_millis(50);
/// How long after a command the host keeps looking for frames at [`TICK`].
const BUSY: Duration = Duration::from_secs(1);
/// While playing, the host reports the position at least this often, frames or not.
const HEARTBEAT: Duration = Duration::from_millis(500);

// ───────────────────────── Protocol ─────────────────────────

/// What Arke asks of the host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub(crate) enum Command {
    /// Plays `path` (paused until `play`), replacing what was open. `adapter` is the LUID of the
    /// adapter Arke renders with, `pid` Arke's process; frames are made no larger than
    /// `max_width` × `max_height`.
    Open {
        session: u64,
        path: PathBuf,
        adapter: u64,
        pid: u32,
        max_width: u32,
        max_height: u32,
    },
    Play,
    Pause,
    /// Goes to this many seconds from the start.
    Seek {
        seconds: f64,
    },
    /// 0 (silent) to 1 (full).
    Volume {
        level: f64,
    },
    Mute {
        muted: bool,
    },
    /// Stops and closes the video.
    Close,
}

/// Whether a video plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlayState {
    Playing,
    Paused,
    Ended,
}

/// What the host tells Arke, about the session its `open` named.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "report", rename_all = "snake_case")]
pub(crate) enum Report {
    /// Ready: the frames' size, the length in seconds (`None`: unknown), whether there's sound,
    /// the ring's texture handles (valid in Arke's process), and the LUID of the adapter the
    /// decoder's device is on.
    Opened {
        session: u64,
        width: u32,
        height: u32,
        duration: Option<f64>,
        has_audio: bool,
        handles: Vec<u64>,
        #[serde(default)]
        adapter: u64,
    },
    /// The ring's texture `index` holds the newest frame, at `position` seconds.
    Frame {
        session: u64,
        index: usize,
        position: f64,
    },
    /// Where playback is, sent while playing even when the picture doesn't change.
    Position {
        session: u64,
        position: f64,
    },
    /// The picture changed size: frames now come in a new ring of this size, with these handles.
    Resized {
        session: u64,
        width: u32,
        height: u32,
        handles: Vec<u64>,
    },
    State {
        session: u64,
        state: PlayState,
    },
    /// The video can't be played (here, or any further): why, for the log.
    Error {
        session: u64,
        text: String,
    },
    /// Closed, as asked.
    Closed {
        session: u64,
    },
}

impl Report {
    /// The session the report is about.
    pub(crate) const fn session(&self) -> u64 {
        match self {
            Self::Opened { session, .. }
            | Self::Frame { session, .. }
            | Self::Position { session, .. }
            | Self::Resized { session, .. }
            | Self::State { session, .. }
            | Self::Error { session, .. }
            | Self::Closed { session } => *session,
        }
    }

    /// The texture handles the report hands over (Arke's to close).
    fn handles(&self) -> &[u64] {
        match self {
            Self::Opened { handles, .. } | Self::Resized { handles, .. } => handles,
            _ => &[],
        }
    }
}

/// One message as its line (without the line break).
pub(crate) fn encode<T: Serialize>(message: &T) -> Option<String> {
    serde_json::to_string(message).ok()
}

/// A line read from the other side; `None` for anything else (in tests, the harness's output).
pub(crate) fn decode<T: for<'de> Deserialize<'de>>(line: &str) -> Option<T> {
    serde_json::from_str(line.trim()).ok()
}

// ───────────────────────── Host side ─────────────────────────

/// What the host plays with: Media Foundation's player, or in tests one that only pretends.
trait HostPlayer: Sized {
    fn open(request: &VideoOpenRequest<'_>) -> Result<(Self, VideoOpened), String>;
    fn play(&self);
    fn pause(&self);
    fn seek(&self, seconds: f64);
    fn set_volume(&self, level: f64);
    fn set_muted(&self, muted: bool);
    fn playing(&self) -> bool;
    fn position(&self) -> f64;
    fn events(&mut self) -> Vec<VideoEvent>;
    fn tick(&mut self) -> Option<(usize, f64)>;
}

#[cfg(not(test))]
impl HostPlayer for crate::platform::sys::VideoPlayer {
    fn open(request: &VideoOpenRequest<'_>) -> Result<(Self, VideoOpened), String> {
        Self::open(request).map_err(|e| e.to_string())
    }
    fn play(&self) {
        self.play();
    }
    fn pause(&self) {
        self.pause();
    }
    fn seek(&self, seconds: f64) {
        self.seek(seconds);
    }
    fn set_volume(&self, level: f64) {
        self.set_volume(level);
    }
    fn set_muted(&self, muted: bool) {
        self.set_muted(muted);
    }
    fn playing(&self) -> bool {
        self.playing()
    }
    fn position(&self) -> f64 {
        self.position()
    }
    fn events(&mut self) -> Vec<VideoEvent> {
        self.events()
    }
    fn tick(&mut self) -> Option<(usize, f64)> {
        self.tick()
    }
}

/// Entry point of `arke.exe --video-host`: plays what Arke asks until Arke closes its input, or
/// for [`IDLE`] nothing is open.
pub(crate) fn run() {
    #[cfg(not(test))]
    serve_all::<crate::platform::sys::VideoPlayer>();
    #[cfg(test)]
    serve_all::<tests::FakePlayer>();
}

fn serve_all<P: HostPlayer>() {
    crate::platform::sys::precise_video_timer();
    let (tx, rx) = flume::unbounded::<Command>();
    crate::platform::spawn_thread("video-host-in", move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Some(command) = decode(&line)
                && tx.send(command).is_err()
            {
                break;
            }
        }
    });
    let mut out = std::io::stdout().lock();
    let mut send = |report: &Report| {
        encode(report)
            .is_some_and(|line| writeln!(out, "{line}").and_then(|()| out.flush()).is_ok())
    };
    let mut open: Option<(u64, P)> = None;
    let mut busy_until = Instant::now();
    let mut reported = Instant::now();
    loop {
        let wait = match &open {
            Some((_, player)) if player.playing() || Instant::now() < busy_until => TICK,
            Some(_) => PAUSED_TICK,
            None => IDLE,
        };
        match rx.recv_timeout(wait) {
            Ok(command) => {
                busy_until = Instant::now() + BUSY;
                if !serve(command, &mut open, &mut send) {
                    break;
                }
            }
            // Idle long enough with nothing open, or Arke is gone.
            Err(flume::RecvTimeoutError::Timeout) => {
                if open.is_none() {
                    break;
                }
            }
            Err(flume::RecvTimeoutError::Disconnected) => break,
        }
        let Some((session, player)) = open.as_mut() else {
            continue;
        };
        let session = *session;
        let mut ok = true;
        for event in player.events() {
            let report = match event {
                VideoEvent::Playing => Report::State {
                    session,
                    state: PlayState::Playing,
                },
                VideoEvent::Paused => Report::State {
                    session,
                    state: PlayState::Paused,
                },
                VideoEvent::Ended => Report::State {
                    session,
                    state: PlayState::Ended,
                },
                VideoEvent::Resized {
                    width,
                    height,
                    handles,
                } => Report::Resized {
                    session,
                    width,
                    height,
                    handles,
                },
                VideoEvent::Error(text) => Report::Error { session, text },
            };
            ok &= send(&report);
        }
        if let Some((index, position)) = player.tick() {
            ok &= send(&Report::Frame {
                session,
                index,
                position,
            });
            reported = Instant::now();
        } else if player.playing() && reported.elapsed() >= HEARTBEAT {
            ok &= send(&Report::Position {
                session,
                position: player.position(),
            });
            reported = Instant::now();
        }
        if !ok {
            // Arke is gone.
            break;
        }
    }
}

/// Carries out one command; false when Arke can't be told anything any more.
fn serve<P: HostPlayer>(
    command: Command,
    open: &mut Option<(u64, P)>,
    send: &mut impl FnMut(&Report) -> bool,
) -> bool {
    match command {
        Command::Open {
            session,
            path,
            adapter,
            pid,
            max_width,
            max_height,
        } => {
            // Whatever played stops first: one video per host.
            *open = None;
            let request = VideoOpenRequest {
                path: &path,
                adapter_luid: adapter,
                arke_pid: pid,
                max_width,
                max_height,
            };
            match P::open(&request) {
                Ok((player, opened)) => {
                    *open = Some((session, player));
                    send(&Report::Opened {
                        session,
                        width: opened.width,
                        height: opened.height,
                        duration: opened.duration,
                        has_audio: opened.has_audio,
                        handles: opened.handles,
                        adapter: opened.adapter_luid,
                    })
                }
                Err(text) => send(&Report::Error { session, text }),
            }
        }
        Command::Close => match open.take() {
            Some((session, player)) => {
                drop(player);
                send(&Report::Closed { session })
            }
            None => true,
        },
        command => {
            if let Some((_, player)) = open.as_ref() {
                match command {
                    Command::Play => player.play(),
                    Command::Pause => player.pause(),
                    Command::Seek { seconds } => player.seek(seconds),
                    Command::Volume { level } => player.set_volume(level),
                    Command::Mute { muted } => player.set_muted(muted),
                    Command::Open { .. } | Command::Close => {}
                }
            }
            true
        }
    }
}

// ───────────────────────── Arke side ─────────────────────────

/// A video opened in a host, as Quick Look holds it: commands go in, reports come out (only this
/// session's). Dropping it closes the video in the host and closes the texture handles it was
/// given.
pub(crate) struct VideoSession {
    pub(crate) id: u64,
    commands: flume::Sender<Command>,
    pub(crate) reports: flume::Receiver<Report>,
    /// Closes a texture handle the host gave (a no-op for a fake host).
    release: fn(u64),
    /// The handles taken in with [`VideoSession::keep_handles`] and not released yet.
    handles: Mutex<Vec<u64>>,
    /// Set by [`VideoSession::abandon`]: the host is ended rather than kept as a spare.
    abandoned: Arc<AtomicBool>,
}

impl VideoSession {
    /// A session whose commands and reports are the given channel ends; `release` closes a
    /// texture handle. The real host's is made by [`open`]; tests make their own.
    pub(crate) fn new(
        id: u64,
        commands: flume::Sender<Command>,
        reports: flume::Receiver<Report>,
        release: fn(u64),
    ) -> Self {
        Self {
            id,
            commands,
            reports,
            release,
            handles: Mutex::default(),
            abandoned: Arc::default(),
        }
    }

    /// Sends a command (never waits; a host that's gone has nothing to do with it).
    pub(crate) fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Takes texture handles (of an `opened` or `resized`) into the session's keeping, to be
    /// closed with it.
    pub(crate) fn keep_handles(&self, handles: &[u64]) {
        self.handles.lock().extend_from_slice(handles);
    }

    /// Closes handles kept before (a ring the video no longer draws into).
    pub(crate) fn release_handles(&self, handles: &[u64]) {
        let mut kept = self.handles.lock();
        kept.retain(|h| !handles.contains(h));
        drop(kept);
        for &handle in handles {
            (self.release)(handle);
        }
    }

    /// The video stopped making progress: its host is ended when the session closes, not kept.
    pub(crate) fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }

    /// Tests: the flag [`VideoSession::abandon`] sets, to be read after the session is gone.
    #[cfg(test)]
    pub(crate) fn abandoned_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.abandoned)
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
        for handle in self.handles.get_mut().drain(..) {
            (self.release)(handle);
        }
    }
}

/// The next session's id; 0 is never one.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// A host process: its input, and its reports as the reader thread parses them.
struct Host {
    child: Child,
    stdin: ChildStdin,
    reports: flume::Receiver<Report>,
}

impl Host {
    /// Sends a command; false when the host is gone.
    fn write(&mut self, command: &Command) -> bool {
        encode(command).is_some_and(|line| {
            writeln!(self.stdin, "{line}")
                .and_then(|()| self.stdin.flush())
                .is_ok()
        })
    }

    /// Whether the process still runs.
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A host left by a video that closed cleanly, for the next one to start faster. It exits on its
/// own after [`IDLE`].
static SPARE: Mutex<Option<Host>> = Mutex::new(None);
/// Until when not to try starting a host again, after one failed to start.
static BLOCKED_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// Opens `path` in a video host, on a thread of its own: the caller gets the session at once and
/// hears from it through its reports. `adapter` is the LUID of the adapter Arke renders with (0:
/// unknown, and the video falls back); `max` the largest frame worth making, in device pixels.
pub(crate) fn open(path: &Path, adapter: u64, max: (u32, u32)) -> VideoSession {
    let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    let (commands, from_session) = flume::unbounded();
    let (to_session, reports) = flume::unbounded();
    let open = Command::Open {
        session: id,
        path: path.to_path_buf(),
        adapter,
        pid: std::process::id(),
        max_width: max.0,
        max_height: max.1,
    };
    let session = VideoSession::new(
        id,
        commands,
        reports,
        crate::platform::sys::close_shared_handle,
    );
    let abandoned = Arc::clone(&session.abandoned);
    let shown = path.display().to_string();
    crate::platform::spawn_thread("video-session", move || {
        drive(&Drive {
            id,
            open,
            commands: from_session,
            reports: to_session,
            abandoned,
            adapter,
            shown,
        });
    });
    session
}

/// What a session's thread works with.
struct Drive {
    id: u64,
    open: Command,
    commands: flume::Receiver<Command>,
    reports: flume::Sender<Report>,
    abandoned: Arc<AtomicBool>,
    /// Arke's adapter, to say in the log whether the decoder got it.
    adapter: u64,
    /// The file, for the log.
    shown: String,
}

/// What a session's thread waits for.
enum Inbox {
    Command(Result<Command, flume::RecvError>),
    Report(Result<Report, flume::RecvError>),
}

/// A session's thread: gets a host, sends the open, then passes commands to the host and its
/// reports to Quick Look until the video closes, the host ends, or the open isn't answered.
fn drive(d: &Drive) {
    let fail = |text: &str| {
        log::info!("video {}: {text}", d.shown);
        let _ = d.reports.send(Report::Error {
            session: d.id,
            text: text.to_owned(),
        });
    };
    let mut host = match start(&d.open, true) {
        Ok(host) => host,
        Err(err) => {
            fail(&err);
            return;
        }
    };
    let started = Instant::now();
    let mut answered = false;
    let mut restarted = false;
    loop {
        let wait = if answered {
            Duration::from_secs(3600)
        } else {
            OPEN_TIMEOUT.saturating_sub(started.elapsed())
        };
        let next = flume::Selector::new()
            .recv(&d.commands, Inbox::Command)
            .recv(&host.reports, Inbox::Report)
            .wait_timeout(wait);
        match next {
            Ok(Inbox::Command(Ok(Command::Close) | Err(_))) => {
                finish(host, d.id, d.abandoned.load(Ordering::Relaxed));
                return;
            }
            Ok(Inbox::Command(Ok(command))) => {
                if !host.write(&command) {
                    fail("the video host ended");
                    return;
                }
            }
            Ok(Inbox::Report(Ok(report))) => {
                // A spare host's last words about the video it had before.
                if report.session() != d.id {
                    continue;
                }
                answered |= log_answer(d, &report);
                // Quick Look moved on meanwhile: nobody takes the textures.
                if let Err(flume::SendError(report)) = d.reports.send(report) {
                    close_handles(report.handles());
                }
            }
            Ok(Inbox::Report(Err(_))) => {
                // A spare that exited (its idle exit) as it was handed the video: once more in a
                // new host.
                if !answered && !restarted {
                    restarted = true;
                    match start(&d.open, false) {
                        Ok(new) => {
                            host = new;
                            continue;
                        }
                        Err(err) => {
                            fail(&err);
                            return;
                        }
                    }
                }
                fail("the video host ended");
                return;
            }
            Err(_) => {
                if !answered && started.elapsed() >= OPEN_TIMEOUT {
                    fail("the video host didn't answer");
                    end(host);
                    return;
                }
            }
        }
    }
}

/// Logs the host's answer to the open, once per session, so a report says what happened: the
/// size, the length, whether there's sound and whether the decoder got Arke's adapter, or why it
/// can't play. Returns whether `report` is that answer.
fn log_answer(d: &Drive, report: &Report) -> bool {
    match report {
        Report::Opened {
            width,
            height,
            duration,
            has_audio,
            adapter,
            ..
        } => {
            let length =
                duration.map_or_else(|| "length unknown".to_owned(), |s| format!("{s:.1} s"));
            let whose = if *adapter == d.adapter {
                "Arke's"
            } else {
                "not Arke's"
            };
            log::info!(
                "video {}: opened, {width} x {height}, {length}, sound: {has_audio}, adapter \
                 {adapter:#x} ({whose})",
                d.shown
            );
            true
        }
        Report::Error { text, .. } => {
            log::info!("video {}: {text}", d.shown);
            true
        }
        _ => false,
    }
}

/// A host with the open sent: the spare (if `spare` and there is one) or a new one; a spare that
/// can't take it is replaced by a new one.
fn start(open: &Command, spare: bool) -> Result<Host, String> {
    if spare {
        let kept = SPARE.lock().take();
        if let Some(mut host) = kept
            && host.alive()
            && host.write(open)
        {
            return Ok(host);
        }
    }
    if BLOCKED_UNTIL.lock().is_some_and(|t| Instant::now() < t) {
        return Err("the video host can't start (tried recently)".into());
    }
    let mut host = match spawn() {
        Ok(host) => host,
        Err(err) => {
            *BLOCKED_UNTIL.lock() = Some(Instant::now() + SPAWN_COOLDOWN);
            return Err(format!("the video host can't start: {err}"));
        }
    };
    if host.write(open) {
        Ok(host)
    } else {
        Err("the video host doesn't take requests".into())
    }
}

/// The session's video is done: the host is asked to close it and kept as the spare if it does in
/// time (and there's no spare yet); otherwise, or when `abandoned`, it is ended.
fn finish(mut host: Host, id: u64, abandoned: bool) {
    if abandoned || !host.write(&Command::Close) {
        end(host);
        return;
    }
    let deadline = Instant::now() + CLOSE_WAIT;
    loop {
        match host
            .reports
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(Report::Closed { session }) if session == id => break,
            // Textures of a video already closed on this side.
            Ok(report) if report.session() == id => close_handles(report.handles()),
            Ok(_) => {}
            Err(_) => {
                end(host);
                return;
            }
        }
    }
    let mut spare = SPARE.lock();
    if spare.is_none() {
        *spare = Some(host);
    }
}

/// Ends a host, and closes the handles of anything it handed over that wasn't read yet.
fn end(host: Host) {
    let reports = host.reports.clone();
    drop(host);
    while let Ok(report) = reports.recv_timeout(Duration::from_millis(500)) {
        close_handles(report.handles());
    }
}

fn close_handles(handles: &[u64]) {
    for &handle in handles {
        crate::platform::sys::close_shared_handle(handle);
    }
}

/// The command that starts a host: this exe with [`HOST_ARG`]; in tests the test binary running
/// only `tests::host_child`.
fn host_command() -> std::io::Result<Process> {
    let mut command = Process::new(std::env::current_exe()?);
    if cfg!(test) {
        command
            .args([
                "video_host::tests::host_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env("ARKE_VIDEO_HOST_CHILD", "1");
    } else {
        command.arg(HOST_ARG);
    }
    Ok(command)
}

fn spawn() -> std::io::Result<Host> {
    if std::env::var_os("ARKE_TEST_HOST_BLOCKED").is_some() {
        return Err(std::io::Error::other("blocked (test)"));
    }
    let mut command = host_command()?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Normal priority, unlike the other helpers: it plays sound and keeps time.
    let mut child = crate::platform::sys::without_console(&mut command).spawn()?;
    crate::platform::sys::end_with_arke(&child);
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Err(std::io::Error::other("no pipes to the video host"));
    };
    let (tx, reports) = flume::unbounded();
    std::thread::Builder::new()
        .name("video-host-read".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(report) = decode::<Report>(&line)
                    && let Err(flume::SendError(report)) = tx.send(report)
                {
                    // The host's owner is gone: nobody takes these textures.
                    close_handles(report.handles());
                }
            }
        })?;
    Ok(Host {
        child,
        stdin,
        reports,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;

    use super::*;

    /// The host process in tests: the test binary started by [`host_command`] runs only this,
    /// with [`FakePlayer`] in place of Media Foundation.
    #[test]
    #[ignore = "started by the video host tests as their host process"]
    #[expect(
        clippy::print_stdout,
        reason = "ends the harness's line so reports start on their own"
    )]
    fn host_child() {
        if std::env::var_os("ARKE_VIDEO_HOST_CHILD").is_some() {
            println!();
            run();
            std::process::exit(0);
        }
    }

    /// A player that decodes nothing: a 64 × 36 clip of ten seconds with sound, a frame every
    /// 30 ms while playing. File names choose what happens: `crash*` ends the process as it opens,
    /// `hang*` never answers the open, `resize*` changes size after its third frame, `still*`
    /// never makes a frame (only positions).
    pub(crate) struct FakePlayer {
        name: String,
        playing: Cell<bool>,
        position: Cell<f64>,
        last: Cell<Instant>,
        frames: usize,
        pending: Vec<VideoEvent>,
    }

    impl HostPlayer for FakePlayer {
        fn open(request: &VideoOpenRequest<'_>) -> Result<(Self, VideoOpened), String> {
            let name = request
                .path
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned());
            if name.starts_with("crash") {
                std::process::exit(3);
            }
            if name.starts_with("hang") {
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            if name.starts_with("broken") {
                return Err("no codec (test)".into());
            }
            let opened = VideoOpened {
                width: 64,
                height: 36,
                duration: Some(10.),
                has_audio: true,
                handles: Vec::new(),
                adapter_luid: request.adapter_luid,
            };
            let player = Self {
                name,
                playing: Cell::new(false),
                position: Cell::new(0.),
                last: Cell::new(Instant::now()),
                frames: 0,
                pending: Vec::new(),
            };
            Ok((player, opened))
        }
        fn play(&self) {
            self.playing.set(true);
            self.last.set(Instant::now());
        }
        fn pause(&self) {
            self.playing.set(false);
        }
        fn seek(&self, seconds: f64) {
            self.position.set(seconds);
        }
        fn set_volume(&self, _level: f64) {}
        fn set_muted(&self, _muted: bool) {}
        fn playing(&self) -> bool {
            self.playing.get()
        }
        fn position(&self) -> f64 {
            self.position.get()
        }
        fn events(&mut self) -> Vec<VideoEvent> {
            std::mem::take(&mut self.pending)
        }
        fn tick(&mut self) -> Option<(usize, f64)> {
            if !self.playing.get()
                || self.name.starts_with("still")
                || self.last.get().elapsed() < Duration::from_millis(30)
            {
                return None;
            }
            self.last.set(Instant::now());
            self.position.set(self.position.get() + 0.03);
            self.frames += 1;
            if self.frames == 3 && self.name.starts_with("resize") {
                self.pending.push(VideoEvent::Resized {
                    width: 128,
                    height: 72,
                    handles: Vec::new(),
                });
            }
            Some((self.frames % 3, self.position.get()))
        }
    }

    /// The tests start real host processes; one at a time keeps them quick.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn clip(name: &str) -> VideoSession {
        open(
            &PathBuf::from(format!(r"C:\clips\{name}")),
            0x1_0000_0042,
            (640, 360),
        )
    }

    /// Reports of `session` until `done` says so (or the deadline passes, failing the test).
    fn reports_until(session: &VideoSession, what: &str, mut done: impl FnMut(&Report) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let report = session
                .reports
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("no {what}: {e}"));
            if done(&report) {
                return;
            }
        }
    }

    /// Every message survives its line: tagged by kind, fields by name.
    #[test]
    fn messages_round_trip() {
        let commands = [
            Command::Open {
                session: 7,
                path: PathBuf::from(r"C:\clips\trip.mp4"),
                adapter: 0x1_0000_00ab,
                pid: 4242,
                max_width: 2560,
                max_height: 1440,
            },
            Command::Play,
            Command::Pause,
            Command::Seek { seconds: 12.5 },
            Command::Volume { level: 0.25 },
            Command::Mute { muted: true },
            Command::Close,
        ];
        for command in commands {
            let line = encode(&command).unwrap();
            assert!(!line.contains('\n'));
            assert_eq!(decode::<Command>(&line), Some(command));
        }
        let reports = [
            Report::Opened {
                session: 7,
                width: 1920,
                height: 1080,
                duration: Some(61.5),
                has_audio: true,
                handles: vec![0x4a8, 0x4ac, 0x4b0],
                adapter: 0x1_0000_00ab,
            },
            Report::Opened {
                session: 8,
                width: 640,
                height: 360,
                duration: None,
                has_audio: false,
                handles: vec![],
                adapter: 0,
            },
            Report::Frame {
                session: 7,
                index: 2,
                position: 3.25,
            },
            Report::Position {
                session: 7,
                position: 4.5,
            },
            Report::Resized {
                session: 7,
                width: 1280,
                height: 720,
                handles: vec![0x500, 0x504, 0x508],
            },
            Report::State {
                session: 7,
                state: PlayState::Ended,
            },
            Report::Error {
                session: 7,
                text: "can't play the file: no codec".into(),
            },
            Report::Closed { session: 7 },
        ];
        for report in reports {
            let line = encode(&report).unwrap();
            assert_eq!(decode::<Report>(&line), Some(report));
        }
    }

    /// The wire format is what the module documents; an `opened` without the adapter (an older
    /// host) still reads.
    #[test]
    fn lines_are_tagged_by_kind() {
        assert_eq!(encode(&Command::Play).unwrap(), r#"{"cmd":"play"}"#);
        assert_eq!(
            encode(&Command::Seek { seconds: 5.0 }).unwrap(),
            r#"{"cmd":"seek","seconds":5.0}"#
        );
        assert_eq!(
            encode(&Report::State {
                session: 3,
                state: PlayState::Playing
            })
            .unwrap(),
            r#"{"report":"state","session":3,"state":"playing"}"#
        );
        assert_eq!(
            decode::<Report>(r#"{"report":"frame","session":3,"index":1,"position":0.5}"#),
            Some(Report::Frame {
                session: 3,
                index: 1,
                position: 0.5
            })
        );
        assert!(matches!(
            decode::<Report>(
                r#"{"report":"opened","session":3,"width":2,"height":2,"duration":null,"has_audio":false,"handles":[]}"#
            ),
            Some(Report::Opened { adapter: 0, .. })
        ));
    }

    /// Lines that aren't messages (the test harness's own output, a truncated line) are skipped.
    #[test]
    fn other_lines_are_skipped() {
        assert_eq!(decode::<Report>("running 1 test"), None);
        assert_eq!(decode::<Report>(r#"{"report":"frame","session":3"#), None);
        assert_eq!(decode::<Command>(r#"{"cmd":"rewind"}"#), None);
        assert_eq!(decode::<Report>(""), None);
    }

    /// Each report names its session, and says which handles it hands over.
    #[test]
    fn reports_name_their_session() {
        assert_eq!(Report::Closed { session: 9 }.session(), 9);
        let resized = Report::Resized {
            session: 4,
            width: 2,
            height: 2,
            handles: vec![5, 6],
        };
        assert_eq!(resized.session(), 4);
        assert_eq!(resized.handles(), [5, 6]);
        assert!(
            Report::Position {
                session: 4,
                position: 1.
            }
            .handles()
            .is_empty()
        );
    }

    /// Dropping a session closes the video and the handles it kept, once; released handles are
    /// closed at once and not again.
    #[test]
    fn dropping_a_session_closes_it() {
        static CLOSED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
        let (commands, from_session) = flume::unbounded();
        let (_to_session, reports) = flume::unbounded();
        let session = VideoSession::new(1, commands, reports, |h| CLOSED.lock().push(h));
        session.keep_handles(&[11, 12, 13]);
        session.release_handles(&[11, 12, 13]);
        session.keep_handles(&[21, 22, 23]);
        session.send(Command::Play);
        drop(session);
        assert_eq!(
            from_session.try_iter().collect::<Vec<_>>(),
            [Command::Play, Command::Close]
        );
        assert_eq!(*CLOSED.lock(), [11, 12, 13, 21, 22, 23]);
    }

    /// Two videos play at once, each in its own host: both get frames while the other plays.
    #[test]
    fn two_videos_play_at_once() {
        let _serial = SERIAL.lock();
        let a = clip("a.mp4");
        let b = clip("b.mp4");
        for session in [&a, &b] {
            reports_until(session, "opened", |r| matches!(r, Report::Opened { .. }));
            session.send(Command::Play);
        }
        for session in [&a, &b] {
            let mut frames = 0;
            reports_until(session, "frames", |r| {
                frames += usize::from(matches!(r, Report::Frame { .. }));
                frames >= 5
            });
        }
    }

    /// A host that crashes ends only its own video; one that hangs on the open is given up after
    /// the timeout. The next video plays.
    #[test]
    fn a_failing_host_costs_only_its_video() {
        let _serial = SERIAL.lock();
        let crashed = clip("crash.mp4");
        reports_until(&crashed, "an error", |r| matches!(r, Report::Error { .. }));
        let hung = clip("hang.mp4");
        let started = Instant::now();
        reports_until(&hung, "an error", |r| matches!(r, Report::Error { .. }));
        assert!(started.elapsed() >= OPEN_TIMEOUT);
        let fine = clip("fine.mp4");
        reports_until(&fine, "opened", |r| matches!(r, Report::Opened { .. }));
    }

    /// While playing, a picture that doesn't change still reports its position.
    #[test]
    fn a_still_picture_reports_progress() {
        let _serial = SERIAL.lock();
        let still = clip("still.mp4");
        reports_until(&still, "opened", |r| matches!(r, Report::Opened { .. }));
        still.send(Command::Play);
        reports_until(&still, "a position", |r| {
            matches!(r, Report::Position { .. })
        });
    }

    /// A picture that changes size mid-stream comes back as a new ring.
    #[test]
    fn a_new_picture_size_is_reported() {
        let _serial = SERIAL.lock();
        let video = clip("resize.mp4");
        reports_until(&video, "opened", |r| matches!(r, Report::Opened { .. }));
        video.send(Command::Play);
        reports_until(&video, "resized", |r| {
            matches!(
                r,
                Report::Resized {
                    width: 128,
                    height: 72,
                    ..
                }
            )
        });
    }
}
