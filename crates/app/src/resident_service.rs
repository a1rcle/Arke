//! The resident Arke: a launch handing its request over to it, the requests it answers, and
//! quitting with the last window when it shouldn't stay.

use std::time::Instant;

use gpui::App;

use crate::explorer::Services;
use crate::instance::{Request, SendOutcome};
use crate::open_request::{handle_open, handle_search, select_items};
use crate::{api, instance, settings, update_quiet};

/// In resident mode with "Keep running in background" off: quit when the last window closes.
pub(crate) fn quit_with_last_window_unless_resident(cx: &mut App) {
    cx.on_window_closed(|cx, _| {
        let keep = settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .keep_running;
        if !keep && cx.windows().is_empty() {
            log::info!("background residency off: last window closed, quitting");
            update_quiet::quit(update_quiet::QuitReason::User, cx);
        }
    })
    .detach();
}

pub(crate) enum HandOff {
    /// Resident process opened the window; this process can exit
    Done,
    /// No resident process; this one becomes resident
    BecomeResident(instance::Listener),
    /// Resident process unresponsive (or we lost the race and can't connect); open a window here
    /// without residency
    Standalone,
}

pub(crate) fn hand_off(request: &Request) -> HandOff {
    for _ in 0..2 {
        match instance::send(request, instance::CLIENT_TIMEOUT) {
            SendOutcome::Delivered => return HandOff::Done,
            SendOutcome::Failed => {
                log::warn!("resident process did not respond in time, running standalone");
                return HandOff::Standalone;
            }
            SendOutcome::NoServer => {
                if matches!(request, Request::Quit) {
                    return HandOff::Standalone;
                }
                if let Some(listener) = instance::listen() {
                    return HandOff::BecomeResident(listener);
                }
                // Two Arkes launched together and the other became resident first: retry the
                // handoff once.
            }
        }
    }
    HandOff::Standalone
}

pub(crate) fn start_resident_service(
    cx: &mut App,
    listener: instance::Listener,
    services: Services,
    api_queue: flume::Sender<api::Action>,
) {
    let (tx, rx) = flume::unbounded::<(Request, Instant, flume::Sender<bool>)>();
    instance::serve(listener, move |request| {
        // `arke.exe --api`: answered here, from the snapshot, without waiting for the UI thread.
        if let Request::Api(json) = &request {
            return instance::Reply::Data(api::serve(
                json.as_bytes(),
                api::Target::LastUsed,
                &api_queue,
            ));
        }
        let received = Instant::now();
        let (ack_tx, ack_rx) = flume::bounded(1);
        if tx.send((request, received, ack_tx)).is_err() {
            return instance::Reply::Status(false);
        }
        // If the UI thread doesn't handle it in time, reply failure so the sender opens its own
        // window.
        instance::Reply::Status(
            ack_rx
                .recv_timeout(instance::SERVER_ACK_TIMEOUT)
                .unwrap_or(false),
        )
    });
    cx.spawn(async move |cx| {
        while let Ok((request, received, ack)) = rx.recv_async().await {
            let handled = cx.update(|cx| match request {
                Request::Quit => {
                    update_quiet::quit(update_quiet::QuitReason::Other, cx);
                    true
                }
                Request::Select { folder, items } => select_items(cx, &services, &folder, &items),
                Request::Open(open) => handle_open(cx, &services, open, received),
                Request::Search(text) => handle_search(cx, &services, text, received),
                // Answered on the pipe thread.
                Request::Api(_) => false,
            });
            let _ = ack.send(handled);
        }
    })
    .detach();
}
