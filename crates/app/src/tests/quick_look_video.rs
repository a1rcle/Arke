//! GPUI tests for videos playing in Quick Look (#37), with a fake video host (`FakeVideoHost`):
//! no process, no decoding, no graphics device.

use gpui::px;

use super::*;
use crate::explorer::{PreviewBody, VideoShown};
use crate::video_host::Command;

/// A folder of videos (and a text file, which Quick Look doesn't play), Quick Look open on the
/// first item.
fn look_at_videos<'a>(
    cx: &'a mut TestAppContext,
    names: &[&str],
) -> (Entity<Explorer>, Arc<FakeShell>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    let mut entries: Vec<Entry> = names.iter().map(|n| file(n, 4_000_000)).collect();
    entries.push(file("zz-notes.txt", 12));
    fs.insert_dir(r"C:\clips", entries);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\clips");
    wait_until(cx, &view, "load", loaded(r"C:\clips"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    (view, shell, cx)
}

fn shown(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<VideoShown> {
    view.update(cx, |v, cx| v.preview.read(cx).video_shown_for_test())
}

/// The commands the fake host got for session `id`.
fn commands_of(shell: &FakeShell, id: u64) -> Vec<Command> {
    shell
        .videos
        .commands()
        .into_iter()
        .filter(|(session, _)| *session == id)
        .map(|(_, command)| command)
        .collect()
}

/// Waits until the fake host got `command` for session `id` `times` times, and the answer it
/// sent first is taken in.
fn wait_for_command(
    cx: &mut VisualTestContext,
    view: &Entity<Explorer>,
    shell: &FakeShell,
    (id, command, times): (u64, &Command, usize),
) {
    wait_until(
        cx,
        view,
        &format!("{command:?} sent to session {id}"),
        |_| {
            commands_of(shell, id)
                .iter()
                .filter(|c| *c == command)
                .count()
                >= times
        },
    );
    cx.run_until_parked();
}

/// Quick Look on a video playing, its start answered by the host.
fn playing(cx: &mut VisualTestContext, view: &Entity<Explorer>, shell: &FakeShell, id: u64) {
    wait_for_command(cx, view, shell, (id, &Command::Play, 1));
    wait_until_app(cx, view, "the video plays", |v, cx| {
        v.preview.read(cx).video_shown_for_test() == Some(VideoShown::Playing)
    });
}

/// Quick Look on a video plays it at once, with sound: the player replaces the poster frame, the
/// control bar is drawn, and nothing warns.
#[gpui::test]
fn opening_a_video_shows_the_player(cx: &mut TestAppContext) {
    let (view, shell, cx) = look_at_videos(cx, &["trip.mp4"]);
    playing(cx, &view, &shell, 1);
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video").is_some(), "the player is drawn");
    assert!(cx.debug_bounds("ql-video-controls").is_some());
    assert!(cx.debug_bounds("ql-video-play").is_some());
    assert!(cx.debug_bounds("ql-video-mute").is_some(), "it has sound");
    assert!(cx.debug_bounds("ql-video-note").is_none());
    let first = commands_of(&shell, 1);
    assert_eq!(first.first(), Some(&Command::Play), "it starts playing");
    assert!(
        !first.contains(&Command::Mute { muted: true }),
        "with sound"
    );
}

/// K pauses and plays again (Space still closes Quick Look); Right and Left seek by 5 seconds and
/// stay on the item; the play button does what K does.
#[gpui::test]
fn player_keys_send_commands(cx: &mut TestAppContext) {
    let (view, shell, cx) = look_at_videos(cx, &["trip.mp4", "walk.mp4"]);
    playing(cx, &view, &shell, 1);

    cx.simulate_keystrokes("k");
    wait_for_command(cx, &view, &shell, (1, &Command::Pause, 1));
    assert_eq!(shown(&view, cx), Some(VideoShown::Paused));
    cx.simulate_keystrokes("k");
    wait_for_command(cx, &view, &shell, (1, &Command::Play, 2));
    assert_eq!(shown(&view, cx), Some(VideoShown::Playing));

    cx.simulate_keystrokes("right");
    wait_for_command(cx, &view, &shell, (1, &Command::Seek { seconds: 5. }, 1));
    assert_eq!(
        view.update(cx, |v, cx| v.preview.read(cx).video_position_for_test()),
        Some(5.)
    );
    cx.simulate_keystrokes("right right");
    wait_for_command(cx, &view, &shell, (1, &Command::Seek { seconds: 15. }, 1));
    cx.simulate_keystrokes("left");
    wait_for_command(cx, &view, &shell, (1, &Command::Seek { seconds: 10. }, 1));
    assert_eq!(
        view.update(cx, |v, cx| v.preview.read(cx).video_position_for_test()),
        Some(10.)
    );
    // The arrows seek; they don't move through the list.
    assert!(view.update(cx, |v, _| v.quick_look.open));
    assert_eq!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .shown()
            .map(|p| p.path.clone())),
        Some(PathBuf::from(r"C:\clips\trip.mp4"))
    );

    // The play button pauses, like K.
    cx.run_until_parked();
    let button = cx
        .debug_bounds("ql-video-play")
        .expect("the play button is drawn");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    wait_for_command(cx, &view, &shell, (1, &Command::Pause, 2));
    assert_eq!(shown(&view, cx), Some(VideoShown::Paused));

    // Space closes Quick Look, and with it the video.
    cx.simulate_keystrokes("space");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), None);
    wait_for_command(cx, &view, &shell, (1, &Command::Close, 1));
}

/// A video the host can't play falls back to its poster frame with a note and Open; K is no
/// player's then. One with no player at all shows the poster frame as before, with no note.
#[gpui::test]
fn a_host_error_falls_back_to_the_poster(cx: &mut TestAppContext) {
    let (view, _shell, cx) = look_at_videos(cx, &["nocodec.mp4", "noplayer.mp4"]);
    wait_until_app(cx, &view, "the video failed", |v, cx| {
        v.preview.read(cx).video_shown_for_test() == Some(VideoShown::Failed)
    });
    wait_until_app(cx, &view, "the poster frame", |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| matches!(p.body, PreviewBody::Image { .. }))
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video").is_none(), "no player");
    assert!(cx.debug_bounds("ql-video-note").is_some(), "the note");
    assert!(cx.debug_bounds("ql-video-open").is_some(), "and Open");
    cx.simulate_keystrokes("k");
    assert_eq!(shown(&view, cx), Some(VideoShown::Failed));

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the next video", |v, cx| {
        v.preview.read(cx).video_shown_for_test() == Some(VideoShown::Unavailable)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video-note").is_none(), "no note");
    assert!(cx.debug_bounds("ql-video").is_none());
}

/// Moving to another item closes the video in the host and plays the next one; an item that
/// isn't a video plays nothing.
#[gpui::test]
fn switching_items_closes_the_video(cx: &mut TestAppContext) {
    let (view, shell, cx) = look_at_videos(cx, &["a.mp4", "b.mkv"]);
    playing(cx, &view, &shell, 1);

    cx.simulate_keystrokes("down");
    wait_for_command(cx, &view, &shell, (1, &Command::Close, 1));
    playing(cx, &view, &shell, 2);
    assert_eq!(commands_of(&shell, 2).first(), Some(&Command::Play));
    assert_eq!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .shown()
            .map(|p| p.path.clone())),
        Some(PathBuf::from(r"C:\clips\b.mkv"))
    );

    cx.simulate_keystrokes("down");
    wait_for_command(cx, &view, &shell, (2, &Command::Close, 1));
    assert_eq!(shown(&view, cx), None, "a text file plays nothing");
    assert!(commands_of(&shell, 3).is_empty(), "no third session");
}

fn fullscreen(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.is_fullscreen())
}

/// A double click at `at`, as the platform reports one: a click, then a press and release that
/// count two.
fn double_click(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        position: at,
        button: gpui::MouseButton::Left,
        click_count: 2,
        ..Default::default()
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position: at,
        button: gpui::MouseButton::Left,
        click_count: 2,
        ..Default::default()
    });
    cx.run_until_parked();
}

/// F makes the window fullscreen with only the picture in it; Esc leaves fullscreen first, and a
/// second Esc closes Quick Look.
#[gpui::test]
fn f_and_esc_go_in_and_out_of_fullscreen(cx: &mut TestAppContext) {
    let (view, shell, cx) = look_at_videos(cx, &["trip.mp4"]);
    playing(cx, &view, &shell, 1);
    assert!(!fullscreen(cx));

    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    assert!(fullscreen(cx), "the window went fullscreen");
    assert!(
        cx.debug_bounds("ql-video-full").is_some(),
        "the picture fills it"
    );
    assert!(cx.debug_bounds("ql-stage").is_none(), "no card around it");
    assert!(cx.debug_bounds("ql-video-controls").is_some());

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!fullscreen(cx), "Esc leaves fullscreen first");
    assert!(
        view.update(cx, |v, _| v.quick_look.open),
        "Quick Look stays"
    );
    assert!(cx.debug_bounds("ql-stage").is_some());

    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    assert!(fullscreen(cx));
    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    assert!(!fullscreen(cx), "F again leaves it");

    cx.simulate_keystrokes("escape");
    assert!(
        !view.update(cx, |v, _| v.quick_look.open),
        "then Esc closes Quick Look"
    );
}

/// A double click on the picture and the fullscreen button do what F does (the double click's
/// first click doesn't leave it paused); moving to another item or closing Quick Look leaves
/// fullscreen.
#[gpui::test]
fn double_click_and_the_button_toggle_fullscreen(cx: &mut TestAppContext) {
    let (view, shell, cx) = look_at_videos(cx, &["a.mp4", "b.mp4"]);
    playing(cx, &view, &shell, 1);
    cx.run_until_parked();
    let picture = cx.debug_bounds("ql-video").expect("the player").center();
    double_click(cx, picture);
    assert!(fullscreen(cx));
    wait_for_command(cx, &view, &shell, (1, &Command::Play, 2));
    assert_eq!(shown(&view, cx), Some(VideoShown::Playing), "still playing");

    let button = cx
        .debug_bounds("ql-video-fullscreen")
        .expect("the fullscreen button")
        .center();
    cx.simulate_click(button, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(!fullscreen(cx), "the button leaves it");

    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    assert!(fullscreen(cx));
    cx.simulate_keystrokes("down");
    wait_for_command(cx, &view, &shell, (1, &Command::Close, 1));
    cx.run_until_parked();
    assert!(!fullscreen(cx), "another item leaves fullscreen");

    playing(cx, &view, &shell, 2);
    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    assert!(fullscreen(cx));
    // Space closes Quick Look (Esc would leave fullscreen first).
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    assert!(!fullscreen(cx), "closing Quick Look leaves fullscreen");
}

/// The controls hide after a while of quiet while the video plays, come back when the pointer
/// moves over the picture, and stay while it is paused.
#[gpui::test]
fn controls_hide_while_playing(cx: &mut TestAppContext) {
    let (view, shell, cx) = look_at_videos(cx, &["trip.mp4"]);
    playing(cx, &view, &shell, 1);
    cx.run_until_parked();
    assert!(view.update(cx, |v, cx| {
        v.preview.read(cx).video_controls_shown_for_test()
    }));

    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert!(
        !view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .video_controls_shown_for_test()),
        "hidden"
    );
    assert!(cx.debug_bounds("ql-video-controls").is_none());

    let picture = cx.debug_bounds("ql-video").expect("the player").center();
    cx.simulate_mouse_move(picture, None, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .video_controls_shown_for_test()),
        "back"
    );
    assert!(cx.debug_bounds("ql-video-controls").is_some());

    cx.simulate_keystrokes("k");
    wait_for_command(cx, &view, &shell, (1, &Command::Pause, 1));
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .video_controls_shown_for_test()),
        "paused, they stay"
    );
}

/// A video that stops making progress while it plays is given up like a crash: its host is to be
/// ended, and the poster frame comes back with the note.
#[gpui::test]
fn a_stalled_video_falls_back_to_the_poster(cx: &mut TestAppContext) {
    let (view, shell, cx) = look_at_videos(cx, &["trip.mp4"]);
    playing(cx, &view, &shell, 1);
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), Some(VideoShown::Playing), "not yet");

    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), Some(VideoShown::Failed));
    assert!(shell.videos.abandoned(1), "its host is ended, not kept");
    wait_for_command(cx, &view, &shell, (1, &Command::Close, 1));
    assert!(cx.debug_bounds("ql-video-note").is_some());
    assert!(cx.debug_bounds("ql-video").is_none());
}

/// New frames only swap the texture the next present draws: the pane doesn't render for them. It
/// renders again when the time it shows moves on.
#[gpui::test]
fn frames_do_not_render_the_pane(cx: &mut TestAppContext) {
    use crate::video_host::Report;
    let (view, shell, cx) = look_at_videos(cx, &["trip.mp4"]);
    playing(cx, &view, &shell, 1);
    cx.run_until_parked();
    let before = view.update(cx, |v, _| v.renders);
    for i in 0..30 {
        shell.videos.report(
            1,
            Report::Frame {
                session: 1,
                index: i % 3,
                position: 0.,
            },
        );
    }
    wait_until_app(cx, &view, "the last frame", |v, cx| {
        v.preview.read(cx).video_frame_for_test() == Some(29 % 3)
    });
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.renders),
        before,
        "no render for frames"
    );

    shell.videos.report(
        1,
        Report::Frame {
            session: 1,
            index: 0,
            position: 1.,
        },
    );
    wait_until_app(cx, &view, "the new time", |v, cx| {
        v.preview.read(cx).video_position_for_test() == Some(1.)
    });
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.renders) > before,
        "the time in the controls moved"
    );
}

/// A picture that changes size comes in a new ring from its next frame on.
#[gpui::test]
fn a_new_size_switches_the_ring(cx: &mut TestAppContext) {
    use crate::video_host::Report;
    let (view, shell, cx) = look_at_videos(cx, &["trip.mp4"]);
    playing(cx, &view, &shell, 1);
    shell.videos.report(
        1,
        Report::Resized {
            session: 1,
            width: 128,
            height: 72,
            handles: Vec::new(),
        },
    );
    shell.videos.report(
        1,
        Report::Frame {
            session: 1,
            index: 2,
            position: 0.,
        },
    );
    wait_until_app(cx, &view, "the new ring's frame", |v, cx| {
        v.preview.read(cx).video_frame_for_test() == Some(2)
    });
    assert_eq!(shown(&view, cx), Some(VideoShown::Playing));
}
