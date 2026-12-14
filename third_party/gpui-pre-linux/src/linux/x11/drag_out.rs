//! Arke: dragging files out of a window into other programs, as the XDND source
//! (<https://freedesktop.org/wiki/Specifications/XDND/>).
//!
//! The press's implicit grab becomes an active grab of the pointer (and of the keyboard, for
//! Escape) on the window the drag started in, so the client sees the pointer over every window.
//! Under the pointer, the top-level window that is `XdndAware` (or the proxy it names) is the
//! target: it gets `XdndEnter` with the types offered (`text/uri-list` and text), then
//! `XdndPosition` with the action suggested (copy, or what Shift and Ctrl ask for), one at a time
//! as it answers with `XdndStatus`. Releasing the button sends `XdndDrop` to a target that took
//! the drag (`XdndLeave` otherwise); the drop is over at its `XdndFinished`, or after a timeout.
//! The window owns `XdndSelection` meanwhile and answers the target's requests for the data.
//!
//! The client's own windows are targets like any other: their XDND target turns the drag back
//! into the app's (`FileDropEvent::Entered`), so a drop there is the app's own drop.

use std::path::PathBuf;
use std::time::Duration;

use calloop::{
    RegistrationToken,
    timer::{TimeoutAction, Timer},
};
use gpui::{CursorStyle, FileDragActions, FileDragOutcome, FileDropEvent, PlatformInput};
use x11rb::{
    connection::Connection as _,
    protocol::{
        Event,
        xproto::{
            self, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, GrabMode,
            GrabStatus, KeyButMask, PropMode, SelectionNotifyEvent, SelectionRequestEvent,
        },
    },
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};
use xkbcommon::xkb as xkbc;

use super::{X11Client, X11ClientState, X11ClientStatePtr, X11WindowStatePtr};

x11rb::atom_manager! {
    DragAtoms: DragAtomsCookie {
        XdndAware,
        XdndProxy,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndSelection,
        XdndTypeList,
        XdndActionCopy,
        XdndActionMove,
        XdndActionLink,
        XdndActionList,
        TARGETS,
        UTF8_STRING,
        TEXT_URI_LIST: b"text/uri-list",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
    }
}

/// The newest XDND version spoken here.
const XDND_VERSION: u32 = 5;
/// The oldest one a target may speak: older ones have no actions.
const XDND_MIN_VERSION: u32 = 3;
/// How long a release waits for the target's answer to the last position before giving up.
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the target of a drop gets to say it is done with it (`XdndFinished`).
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
/// How deep under a top-level window an `XdndAware` window is looked for.
const MAX_DEPTH: usize = 8;

/// An action on offer, before it is an atom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Copy,
    Move,
    Link,
}

/// The actions offered now, the first one the suggested one: what Shift (move), Ctrl (copy) or
/// both (link) ask for when it is allowed, as GTK does, or else every allowed one, copy first.
fn offered_actions(allowed: FileDragActions, shift: bool, ctrl: bool) -> Vec<Action> {
    let all: Vec<Action> = [
        (allowed.copy, Action::Copy),
        (allowed.moves, Action::Move),
        (allowed.link, Action::Link),
    ]
    .into_iter()
    .filter_map(|(on, action)| on.then_some(action))
    .collect();
    let wanted = match (shift, ctrl) {
        (true, true) => Some(Action::Link),
        (true, false) => Some(Action::Move),
        (false, true) => Some(Action::Copy),
        (false, false) => None,
    };
    match wanted {
        Some(action) if all.contains(&action) => vec![action],
        _ => all,
    }
}

/// Where the pointer was, and when.
#[derive(Clone, Copy, Debug)]
struct Motion {
    x: i16,
    y: i16,
    time: u32,
    shift: bool,
    ctrl: bool,
}

/// An `XdndAware` window found under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Found {
    /// The window under the pointer, named in the messages.
    window: xproto::Window,
    /// Where the messages go: the window, or the proxy it names.
    deliver_to: xproto::Window,
    /// The XDND version both sides speak.
    version: u32,
}

/// The window the drag is over.
struct Target {
    found: Found,
    /// An `XdndPosition` went to it and its `XdndStatus` hasn't come yet.
    awaiting: bool,
    /// Its last `XdndStatus` took the drag.
    accepted: bool,
    /// The action its last `XdndStatus` took the drag with.
    action: xproto::Atom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The button is down.
    Dragging,
    /// Let go while the target's answer to the last position hadn't come: the drop goes to it
    /// once the answer takes it.
    Releasing { time: u32 },
    /// `XdndDrop` sent; waiting for `XdndFinished`.
    Dropped,
}

/// What handling an event asks of the client around the drag.
#[derive(Default)]
struct Step {
    /// The event was the drag's: no window gets it.
    taken: bool,
    /// The pointer's shape now.
    cursor: Option<CursorStyle>,
    /// Wait this long for the target, then give up on it.
    wait: Option<Duration>,
    /// The drag is over, with this outcome.
    end: Option<FileDragOutcome>,
}

impl Step {
    fn taken() -> Self {
        Self {
            taken: true,
            ..Self::default()
        }
    }

    fn end(outcome: FileDragOutcome) -> Self {
        Self {
            taken: true,
            end: Some(outcome),
            ..Self::default()
        }
    }
}

/// A drag of files out of a window that runs (`X11ClientState::drag_out`).
pub(crate) struct DragOut {
    /// The client, for the timer's callback.
    client: X11ClientStatePtr,
    /// The window the drag started in: it holds the grabs, owns `XdndSelection` and is the
    /// source in the messages.
    source: X11WindowStatePtr,
    root: xproto::Window,
    atoms: DragAtoms,
    uri_list: Vec<u8>,
    text: Vec<u8>,
    allowed: FileDragActions,
    /// What is on offer now (`XdndActionList`); the first is suggested.
    offered: Vec<Action>,
    target: Option<Target>,
    /// A position not sent yet: the target hasn't answered the last one.
    pending: Option<Motion>,
    /// The top-level window last under the pointer, and the target found in it.
    under: Option<(xproto::Window, Option<Found>)>,
    /// The button that holds the drag: letting it go drops.
    button: xproto::Button,
    phase: Phase,
    /// The timeout running, and which one it is.
    timer: Option<(RegistrationToken, u64)>,
    timers: u64,
    done: Option<Box<dyn FnOnce(FileDragOutcome)>>,
}

impl X11ClientStatePtr {
    /// Starts a drag of `paths` out of `source` into other programs, offering `actions`
    /// (`PlatformWindow::start_file_drag_out`). `false` if it can't: another one runs, the
    /// button is already up, or the pointer can't be grabbed.
    pub(crate) fn start_file_drag_out(
        &self,
        source: &X11WindowStatePtr,
        paths: &[PathBuf],
        actions: FileDragActions,
        done: Box<dyn FnOnce(FileDragOutcome)>,
    ) -> bool {
        let Some(client) = self.get_client() else {
            return false;
        };
        let mut state = client.0.borrow_mut();
        if state.drag_out.is_some() {
            return false;
        }
        let offered = offered_actions(actions, false, false);
        let uri_list = crate::linux::file_drag::uri_list(paths);
        if offered.is_empty() || uri_list.is_empty() {
            return false;
        }
        let connection = state.xcb_connection.clone();
        let xcb: &XCBConnection = &connection;
        let atoms = DragAtoms::new(xcb)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        let Some(atoms) = atoms else {
            log::warn!("X11: no atoms for dragging files out");
            return false;
        };
        let root = xcb.setup().roots[state.x_root_index].root;
        let window = source.x_window;
        let cursor = state
            .get_cursor_icon(CursorStyle::OperationNotAllowed)
            .unwrap_or(x11rb::NONE);

        // The press's implicit grab only reports the pointer over this window's tree: an
        // active grab reports it everywhere.
        if let Ok(cookie) = xcb.ungrab_pointer(x11rb::CURRENT_TIME) {
            cookie.ignore_error();
        }
        let grabbed = xcb
            .grab_pointer(
                false,
                window,
                pointer_events(),
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                cursor,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.status == GrabStatus::SUCCESS);
        // The button holding the drag. None: it was let go before the grab, and nothing would
        // end the drag.
        let button: Option<xproto::Button> = xcb
            .query_pointer(root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| {
                [
                    (KeyButMask::BUTTON1, 1),
                    (KeyButMask::BUTTON3, 3),
                    (KeyButMask::BUTTON2, 2),
                ]
                .into_iter()
                .find_map(|(mask, button)| reply.mask.contains(mask).then_some(button))
            });
        let held = button.is_some();
        if !grabbed || !held {
            log::info!("X11: no drag out (pointer grabbed: {grabbed}, button held: {held})");
            if let Ok(cookie) = xcb.ungrab_pointer(x11rb::CURRENT_TIME) {
                cookie.ignore_error();
            }
            xcb.flush().ok();
            return false;
        }
        let keyboard = xcb
            .grab_keyboard(
                false,
                window,
                x11rb::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.status == GrabStatus::SUCCESS);
        if !keyboard {
            log::info!("X11: keyboard not grabbed for a drag out: Escape may not cancel it");
        }
        ignore(xcb.set_selection_owner(window, atoms.XdndSelection, x11rb::CURRENT_TIME));
        ignore(xcb.change_property32(
            PropMode::REPLACE,
            window,
            atoms.XdndTypeList,
            AtomEnum::ATOM,
            &[atoms.TEXT_URI_LIST, atoms.TEXT_PLAIN_UTF8, atoms.TEXT_PLAIN],
        ));
        set_action_list(xcb, window, &atoms, &offered);
        xcb.flush().ok();

        state.drag_out = Some(DragOut {
            client: self.clone(),
            source: source.clone(),
            root,
            atoms,
            uri_list: uri_list.into_bytes(),
            text: crate::linux::file_drag::text_list(paths).into_bytes(),
            allowed: actions,
            offered,
            target: None,
            pending: None,
            under: None,
            button: button.unwrap_or(1),
            phase: Phase::Dragging,
            timer: None,
            timers: 0,
            done: Some(done),
        });
        true
    }
}

impl X11Client {
    /// Hands `event` to the drag out that runs, if one does. `true`: it was the drag's, and
    /// nothing else gets it.
    pub(crate) fn drag_out_event(&self, event: &Event) -> bool {
        let mut state = self.0.borrow_mut();
        let step = {
            let state = &mut *state;
            let Some(drag) = state.drag_out.as_mut() else {
                return false;
            };
            drag.handle(event, &state.xcb_connection, &state.xkb)
        };
        let taken = step.taken;
        apply(state, step);
        taken
    }

    /// The timer `id` ran out: the target took too long to answer.
    fn drag_out_timed_out(&self, id: u64) {
        let mut state = self.0.borrow_mut();
        let step = {
            let state = &mut *state;
            let Some(drag) = state.drag_out.as_mut() else {
                return;
            };
            if drag
                .timer
                .as_ref()
                .is_none_or(|(_, current)| *current != id)
            {
                return;
            }
            // This timer is the one running; calloop drops it once this returns.
            drag.timer = None;
            drag.timed_out(&state.xcb_connection)
        };
        apply(state, step);
    }
}

/// Carries out what handling an event asked for: the pointer's shape, a timeout, the end.
fn apply(mut state: std::cell::RefMut<'_, X11ClientState>, step: Step) {
    if let Some(style) = step.cursor
        && state
            .drag_out
            .as_ref()
            .is_some_and(|drag| drag.phase == Phase::Dragging)
        && let Some(cursor) = state.get_cursor_icon(style)
    {
        let xcb: &XCBConnection = &state.xcb_connection;
        ignore(xcb.change_active_pointer_grab(cursor, x11rb::CURRENT_TIME, pointer_events()));
        xcb.flush().ok();
    }
    if let Some(after) = step.wait {
        set_timer(&mut state, after);
    }
    if let Some(outcome) = step.end {
        end(state, outcome);
    }
}

/// Starts the timeout, in place of the one running.
fn set_timer(state: &mut X11ClientState, after: Duration) {
    let Some(drag) = state.drag_out.as_mut() else {
        return;
    };
    if let Some((token, _)) = drag.timer.take() {
        state.loop_handle.remove(token);
    }
    drag.timers += 1;
    let id = drag.timers;
    let client = drag.client.clone();
    let token = state
        .loop_handle
        .insert_source(Timer::from_duration(after), move |_, _, _| {
            if let Some(client) = client.get_client() {
                client.drag_out_timed_out(id);
            }
            TimeoutAction::Drop
        })
        .ok();
    if let Some(drag) = state.drag_out.as_mut() {
        drag.timer = token.map(|token| (token, id));
    }
}

/// Ends the drag: lets go of the grabs, tells the window the system's drag is over (which ends
/// the app's drag it kept aside), and reports `outcome`.
fn end(mut state: std::cell::RefMut<'_, X11ClientState>, outcome: FileDragOutcome) {
    let Some(mut drag) = state.drag_out.take() else {
        return;
    };
    if let Some((token, _)) = drag.timer.take() {
        state.loop_handle.remove(token);
    }
    let connection = state.xcb_connection.clone();
    drop(state);
    let xcb: &XCBConnection = &connection;
    ungrab(xcb);
    xcb.flush().ok();
    drag.source
        .handle_input(PlatformInput::FileDrop(FileDropEvent::Ended));
    if let Some(done) = drag.done.take() {
        done(outcome);
    }
}

/// What the pointer grab reports: moves and the release.
fn pointer_events() -> EventMask {
    EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE
}

fn ungrab(xcb: &XCBConnection) {
    ignore(xcb.ungrab_pointer(x11rb::CURRENT_TIME));
    ignore(xcb.ungrab_keyboard(x11rb::CURRENT_TIME));
}

/// Sends a request whose errors (a window that has gone) don't matter.
fn ignore(
    request: Result<x11rb::cookie::VoidCookie<'_, XCBConnection>, x11rb::errors::ConnectionError>,
) {
    if let Ok(cookie) = request {
        cookie.ignore_error();
    }
}

/// Sends XDND message `kind` about `to.window` to `to.deliver_to`.
fn message(xcb: &XCBConnection, to: Found, kind: xproto::Atom, data: [u32; 5]) {
    let event = ClientMessageEvent::new(32, to.window, kind, data);
    ignore(xcb.send_event(false, to.deliver_to, EventMask::NO_EVENT, event));
}

/// Publishes the actions on offer (`XdndActionList`), which GTK and Qt read.
fn set_action_list(
    xcb: &XCBConnection,
    window: xproto::Window,
    atoms: &DragAtoms,
    offered: &[Action],
) {
    let list: Vec<xproto::Atom> = offered
        .iter()
        .map(|action| action_atom(atoms, *action))
        .collect();
    ignore(xcb.change_property32(
        PropMode::REPLACE,
        window,
        atoms.XdndActionList,
        AtomEnum::ATOM,
        &list,
    ));
}

fn action_atom(atoms: &DragAtoms, action: Action) -> xproto::Atom {
    match action {
        Action::Copy => atoms.XdndActionCopy,
        Action::Move => atoms.XdndActionMove,
        Action::Link => atoms.XdndActionLink,
    }
}

/// What a drop the target did `action` with came to. An action this side doesn't know (a
/// private one, or none from an older target) counts as a copy: the files are still here.
fn outcome_of(atoms: &DragAtoms, action: xproto::Atom) -> FileDragOutcome {
    if action == atoms.XdndActionMove {
        FileDragOutcome::Moved
    } else if action == atoms.XdndActionLink {
        FileDragOutcome::Linked
    } else {
        FileDragOutcome::Copied
    }
}

/// The first value of `window`'s `property`, if it has one in format 32.
fn property_value(
    xcb: &XCBConnection,
    window: xproto::Window,
    property: xproto::Atom,
) -> Option<u32> {
    xcb.get_property(false, window, property, AtomEnum::ANY, 0, 1)
        .ok()?
        .reply()
        .ok()?
        .value32()?
        .next()
}

/// `window` as a target, if it (or the proxy it names) is `XdndAware` with a version spoken here.
/// A proxy counts only if it names itself too: the spec's check that it is still there.
fn aware(xcb: &XCBConnection, atoms: &DragAtoms, window: xproto::Window) -> Option<Found> {
    let proxy = property_value(xcb, window, atoms.XdndProxy)
        .filter(|&proxy| proxy != x11rb::NONE)
        .filter(|&proxy| property_value(xcb, proxy, atoms.XdndProxy) == Some(proxy));
    let deliver_to = proxy.unwrap_or(window);
    let version = property_value(xcb, deliver_to, atoms.XdndAware)?;
    (version >= XDND_MIN_VERSION).then_some(Found {
        window,
        deliver_to,
        version: version.min(XDND_VERSION),
    })
}

/// The child of `window` under the root point (`x`, `y`), if any.
fn child_at(
    xcb: &XCBConnection,
    root: xproto::Window,
    window: xproto::Window,
    x: i16,
    y: i16,
) -> Option<xproto::Window> {
    let child = xcb
        .translate_coordinates(root, window, x, y)
        .ok()?
        .reply()
        .ok()?
        .child;
    (child != x11rb::NONE).then_some(child)
}

/// The target in `top` (a child of the root) at (`x`, `y`): the first `XdndAware` window going
/// down from it (the window manager's frame comes first, the program's window under it).
fn target_in(
    xcb: &XCBConnection,
    atoms: &DragAtoms,
    root: xproto::Window,
    top: xproto::Window,
    x: i16,
    y: i16,
) -> Option<Found> {
    let mut window = top;
    for _ in 0..MAX_DEPTH {
        if let Some(found) = aware(xcb, atoms, window) {
            return Some(found);
        }
        window = child_at(xcb, root, window, x, y)?;
    }
    None
}

impl DragOut {
    fn handle(&mut self, event: &Event, xcb: &XCBConnection, xkb: &xkbc::State) -> Step {
        let dragging = self.phase == Phase::Dragging;
        let source = self.source.x_window;
        match event {
            Event::MotionNotify(e) if dragging => self.motion(
                xcb,
                Motion {
                    x: e.root_x,
                    y: e.root_y,
                    time: e.time,
                    shift: e.state.contains(KeyButMask::SHIFT),
                    ctrl: e.state.contains(KeyButMask::CONTROL),
                },
            ),
            // Only the button holding the drag drops: not another one, nor the wheel's clicks
            // (buttons 4 and up).
            Event::ButtonRelease(e) if dragging && e.detail == self.button => {
                self.release(xcb, e.time)
            }
            Event::ButtonPress(_) | Event::ButtonRelease(_) if dragging => Step::taken(),
            Event::KeyPress(e) if dragging => {
                let code: xkbc::Keycode = e.detail.into();
                if xkb.key_get_one_sym(code) == xkbc::Keysym::Escape {
                    self.cancel(xcb)
                } else {
                    Step::taken()
                }
            }
            Event::ClientMessage(e) if e.window == source && e.type_ == self.atoms.XdndStatus => {
                self.status(xcb, e.data.as_data32())
            }
            Event::ClientMessage(e) if e.window == source && e.type_ == self.atoms.XdndFinished => {
                self.finished(e.data.as_data32())
            }
            Event::SelectionRequest(e)
                if e.owner == source && e.selection == self.atoms.XdndSelection =>
            {
                self.answer(xcb, e);
                Step::taken()
            }
            // The window went away, and its grabs with it: nothing would end the drag. The
            // window still gets the event.
            Event::UnmapNotify(e) if e.window == source && dragging => {
                let mut step = self.cancel(xcb);
                step.taken = false;
                step
            }
            _ => Step::default(),
        }
    }

    /// The target under (`x`, `y`), the top-level window's found once while the pointer stays
    /// over it.
    fn find(&mut self, xcb: &XCBConnection, x: i16, y: i16) -> Option<Found> {
        let Some(top) = child_at(xcb, self.root, self.root, x, y) else {
            self.under = None;
            return None;
        };
        if let Some((window, found)) = self.under
            && window == top
        {
            return found;
        }
        let found = target_in(xcb, &self.atoms, self.root, top, x, y);
        self.under = Some((top, found));
        found
    }

    fn motion(&mut self, xcb: &XCBConnection, motion: Motion) -> Step {
        let offered = offered_actions(self.allowed, motion.shift, motion.ctrl);
        if offered != self.offered {
            set_action_list(xcb, self.source.x_window, &self.atoms, &offered);
            self.offered = offered;
        }
        let found = self.find(xcb, motion.x, motion.y);
        let mut step = Step::taken();
        let same = match (&self.target, found) {
            (Some(target), Some(found)) => target.found == found,
            (None, None) => true,
            _ => false,
        };
        if same {
            if self.target.as_ref().is_some_and(|target| target.awaiting) {
                self.pending = Some(motion);
            } else {
                self.send_position(xcb, motion);
            }
        } else {
            if let Some(old) = self.target.take() {
                self.leave(xcb, old.found);
            }
            self.pending = None;
            if let Some(found) = found {
                let source = self.source.x_window;
                message(
                    xcb,
                    found,
                    self.atoms.XdndEnter,
                    [
                        source,
                        found.version << 24,
                        self.atoms.TEXT_URI_LIST,
                        self.atoms.TEXT_PLAIN_UTF8,
                        self.atoms.TEXT_PLAIN,
                    ],
                );
                self.target = Some(Target {
                    found,
                    awaiting: false,
                    accepted: false,
                    action: x11rb::NONE,
                });
                self.send_position(xcb, motion);
            }
            step.cursor = Some(self.cursor_style());
        }
        xcb.flush().ok();
        step
    }

    fn send_position(&mut self, xcb: &XCBConnection, motion: Motion) {
        let suggested = self
            .offered
            .first()
            .map_or(self.atoms.XdndActionCopy, |action| {
                action_atom(&self.atoms, *action)
            });
        let source = self.source.x_window;
        let Some(target) = self.target.as_mut() else {
            return;
        };
        // Root coordinates, x in the high half, as 16-bit values.
        let at = (u32::from(motion.x as u16) << 16) | u32::from(motion.y as u16);
        message(
            xcb,
            target.found,
            self.atoms.XdndPosition,
            [source, 0, at, motion.time, suggested],
        );
        target.awaiting = true;
    }

    fn leave(&self, xcb: &XCBConnection, found: Found) {
        message(
            xcb,
            found,
            self.atoms.XdndLeave,
            [self.source.x_window, 0, 0, 0, 0],
        );
    }

    fn drop_on(&mut self, xcb: &XCBConnection, found: Found, time: u32) -> Step {
        message(
            xcb,
            found,
            self.atoms.XdndDrop,
            [self.source.x_window, 0, time, 0, 0],
        );
        xcb.flush().ok();
        self.phase = Phase::Dropped;
        Step {
            taken: true,
            wait: Some(FINISH_TIMEOUT),
            ..Step::default()
        }
    }

    /// The pointer's shape for the target's last answer.
    fn cursor_style(&self) -> CursorStyle {
        match &self.target {
            Some(target) if target.accepted => {
                if target.action == self.atoms.XdndActionMove {
                    CursorStyle::ClosedHand
                } else if target.action == self.atoms.XdndActionLink {
                    CursorStyle::DragLink
                } else {
                    CursorStyle::DragCopy
                }
            }
            _ => CursorStyle::OperationNotAllowed,
        }
    }

    /// The target answered a position (`XdndStatus`).
    fn status(&mut self, xcb: &XCBConnection, data: [u32; 5]) -> Step {
        let Some(target) = self.target.as_mut() else {
            return Step::taken();
        };
        if data[0] != target.found.window {
            return Step::taken();
        }
        target.awaiting = false;
        target.accepted = data[1] & 1 != 0;
        target.action = if target.accepted {
            data[4]
        } else {
            x11rb::NONE
        };
        let (found, accepted) = (target.found, target.accepted);
        match self.phase {
            Phase::Dragging => {
                if let Some(motion) = self.pending.take() {
                    self.send_position(xcb, motion);
                    xcb.flush().ok();
                }
                Step {
                    taken: true,
                    cursor: Some(self.cursor_style()),
                    ..Step::default()
                }
            }
            Phase::Releasing { time } if accepted => self.drop_on(xcb, found, time),
            Phase::Releasing { .. } => {
                self.leave(xcb, found);
                xcb.flush().ok();
                Step::end(FileDragOutcome::Cancelled)
            }
            Phase::Dropped => Step::taken(),
        }
    }

    /// The button was let go.
    fn release(&mut self, xcb: &XCBConnection, time: u32) -> Step {
        ungrab(xcb);
        self.pending = None;
        let Some(target) = self.target.as_ref() else {
            xcb.flush().ok();
            return Step::end(FileDragOutcome::Cancelled);
        };
        let (found, awaiting, accepted) = (target.found, target.awaiting, target.accepted);
        if awaiting {
            self.phase = Phase::Releasing { time };
            xcb.flush().ok();
            Step {
                taken: true,
                wait: Some(STATUS_TIMEOUT),
                ..Step::default()
            }
        } else if accepted {
            self.drop_on(xcb, found, time)
        } else {
            self.leave(xcb, found);
            xcb.flush().ok();
            Step::end(FileDragOutcome::Cancelled)
        }
    }

    /// Escape: the target is left, and nothing is dropped.
    fn cancel(&mut self, xcb: &XCBConnection) -> Step {
        if let Some(target) = self.target.take() {
            self.leave(xcb, target.found);
        }
        xcb.flush().ok();
        Step::end(FileDragOutcome::Cancelled)
    }

    /// The target is done with the drop (`XdndFinished`).
    fn finished(&mut self, data: [u32; 5]) -> Step {
        let Some(target) = self.target.as_ref() else {
            return Step::taken();
        };
        if self.phase != Phase::Dropped || data[0] != target.found.window {
            return Step::taken();
        }
        // Version 5 says whether the drop worked and what it did; older ones only that it's over.
        let (worked, action) = if target.found.version >= 5 {
            (data[1] & 1 != 0, data[2])
        } else {
            (true, target.action)
        };
        Step::end(if worked {
            outcome_of(&self.atoms, action)
        } else {
            FileDragOutcome::Cancelled
        })
    }

    /// The target took too long to answer.
    fn timed_out(&mut self, xcb: &XCBConnection) -> Step {
        let Some((found, action)) = self.target.as_ref().map(|t| (t.found, t.action)) else {
            return Step::end(FileDragOutcome::Cancelled);
        };
        match self.phase {
            Phase::Dragging => Step::default(),
            Phase::Releasing { .. } => {
                self.leave(xcb, found);
                xcb.flush().ok();
                Step::end(FileDragOutcome::Cancelled)
            }
            // It took the drop and never said it was done: what it took it as.
            Phase::Dropped => Step::end(outcome_of(&self.atoms, action)),
        }
    }

    /// Answers the target's request for the data (ICCCM): the list of types, the URIs, or the
    /// paths as text.
    fn answer(&self, xcb: &XCBConnection, request: &SelectionRequestEvent) {
        let atoms = &self.atoms;
        // An old requestor names no property: the target is the property then.
        let property = if request.property == x11rb::NONE {
            request.target
        } else {
            request.property
        };
        let target = request.target;
        let written = if target == atoms.TARGETS {
            let targets = [
                atoms.TARGETS,
                atoms.TEXT_URI_LIST,
                atoms.TEXT_PLAIN_UTF8,
                atoms.TEXT_PLAIN,
                atoms.UTF8_STRING,
            ];
            Some(xcb.change_property32(
                PropMode::REPLACE,
                request.requestor,
                property,
                AtomEnum::ATOM,
                &targets,
            ))
        } else if target == atoms.TEXT_URI_LIST {
            Some(xcb.change_property8(
                PropMode::REPLACE,
                request.requestor,
                property,
                target,
                &self.uri_list,
            ))
        } else if [atoms.TEXT_PLAIN_UTF8, atoms.TEXT_PLAIN, atoms.UTF8_STRING].contains(&target) {
            Some(xcb.change_property8(
                PropMode::REPLACE,
                request.requestor,
                property,
                target,
                &self.text,
            ))
        } else {
            None
        };
        let written =
            written.is_some_and(|sent| sent.map(x11rb::cookie::VoidCookie::ignore_error).is_ok());
        let reply = SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target,
            property: if written { property } else { x11rb::NONE },
        };
        ignore(xcb.send_event(false, request.requestor, EventMask::NO_EVENT, reply));
        xcb.flush().ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: FileDragActions = FileDragActions {
        copy: true,
        moves: true,
        link: true,
    };

    #[test]
    fn no_keys_offer_every_action_copy_first() {
        assert_eq!(
            offered_actions(ALL, false, false),
            [Action::Copy, Action::Move, Action::Link]
        );
    }

    #[test]
    fn keys_ask_for_one_action() {
        assert_eq!(offered_actions(ALL, true, false), [Action::Move]);
        assert_eq!(offered_actions(ALL, false, true), [Action::Copy]);
        assert_eq!(offered_actions(ALL, true, true), [Action::Link]);
    }

    #[test]
    fn a_key_for_an_action_not_allowed_changes_nothing() {
        let no_move = FileDragActions {
            copy: true,
            moves: false,
            link: true,
        };
        assert_eq!(
            offered_actions(no_move, true, false),
            [Action::Copy, Action::Link]
        );
    }

    #[test]
    fn nothing_allowed_offers_nothing() {
        assert!(offered_actions(FileDragActions::default(), false, false).is_empty());
    }
}
