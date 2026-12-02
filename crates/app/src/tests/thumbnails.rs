//! GPUI tests: icons and thumbnails.

use super::*;

/// Types the theme has no icon for (a CAD drawing) get Windows' icon for the type, asked once
/// per extension and also on a network share, where file icons and thumbnails aren't loaded.
/// Types no program registered keep the theme icon; known ones never ask.
#[gpui::test]
fn unknown_types_get_the_registered_icon(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let cad = vec![
        file("floor.dwg", 100),
        file("roof.DWG", 100),
        file("data.qqq", 100),
        file("notes.txt", 100),
        file("app.exe", 100),
    ];
    fs.insert_dir(r"C:\cad", cad.clone());
    fs.insert_dir(r"\\nas\share\cad", cad);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\cad");
    wait_until(cx, &view, "load", loaded(r"C:\cad"));
    let dwg = (PathBuf::from("*.dwg"), MediaKind::SystemIcon);
    let exe = (PathBuf::from(r"C:\cad\app.exe"), MediaKind::SystemIcon);
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != [exe.clone(), dwg.clone()] {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut asked = shell.type_icons.lock().clone();
    asked.sort();
    assert_eq!(
        asked,
        ["dwg", "qqq"],
        "once per type; never for .txt or .exe"
    );
    let sizes = shell.type_icon_sizes.lock().clone();
    assert_eq!(sizes.len(), 2);
    assert!(
        sizes.iter().all(|px| (16..=64).contains(px)),
        "asked at the drawn size, not the largest: {sizes:?}"
    );

    // A network share: the type icon is already there; no file icon is loaded.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\nas\share\cad"), NavKind::New, cx);
    });
    wait_until(cx, &view, "share", loaded(r"\\nas\share\cad"));
    let icons = view.update(cx, |v, cx| {
        let len = v.view().map_or(0, |e| e.len());
        let entries: Vec<_> = (0..len)
            .filter_map(|i| v.view().and_then(|e| e.get(i).cloned()))
            .collect();
        v.media_for(&entries, 0..len, false, cx)
    });
    let names: Vec<String> = view.update(cx, |v, _| {
        let len = v.view().map_or(0, |e| e.len());
        (0..len)
            .filter_map(|i| v.view().and_then(|e| e.get(i).map(|e| e.name.to_string())))
            .collect()
    });
    let with_icon: Vec<&str> = names
        .iter()
        .zip(&icons)
        .filter(|(_, icon)| icon.is_some())
        .map(|(n, _)| n.as_str())
        .collect();
    assert_eq!(with_icon, ["floor.dwg", "roof.DWG"]);
    assert_eq!(shell.type_icons.lock().len(), 2, "not asked again");
    assert_eq!(
        shell.icons.lock().as_slice(),
        [PathBuf::from(r"C:\cad\app.exe")],
        "no file icon on the share"
    );
}

/// A type whose registered icon is the file itself (`DefaultIcon` `%1`) has no icon by extension
/// (Windows gives the blank document), so each file is asked for its own, like `.ico`. Other
/// unknown types keep one shared icon per extension. The registry is read off the UI thread, so
/// until the answer is in the type icon stays; an online-only cloud file is never read.
#[test]
fn per_file_icon_types_are_asked_per_file() {
    let dir = Path::new(r"C:\cad");
    let (tx, rx) = flume::unbounded::<()>();
    let caller = std::thread::current().id();
    crate::media::start_icon_probe(
        move |ext| {
            assert_ne!(
                std::thread::current().id(),
                caller,
                "read on the asking thread"
            );
            (ext == "dwf").then(|| "\"%1\"".to_owned())
        },
        move || {
            let _ = tx.send(());
        },
    );
    let key = |name: &str, attributes: u32| {
        let entry = Entry::new(name, EntryKind::File, 10, None, attributes);
        MediaKey::sized(dir, &entry, None).unwrap()
    };
    assert_eq!(
        key("plan.dwf", 0).path,
        PathBuf::from("*.dwf"),
        "not known yet"
    );
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let per_file = key("plan.dwf", 0);
    assert_eq!(per_file.path, PathBuf::from(r"C:\cad\plan.dwf"));
    assert_eq!(per_file.kind, MediaKind::SystemIcon);
    assert_eq!(key("plan.dwg", 0).path, PathBuf::from("*.dwg"));
    // Online-only (recall on data access): reading it would download it, so the type icon.
    assert_eq!(key("plan.dwf", 0x40_0000).path, PathBuf::from("*.dwf"));
    let online = Entry::new("plan.dwf", EntryKind::File, 10, None, 0x40_0000);
    assert!(MediaKey::type_icon(&online).is_some());
    // No type icon to show where file icons aren't loaded (network shares): the theme icon stays.
    assert!(MediaKey::type_icon(&file("plan.dwf", 10)).is_none());
    assert!(MediaKey::type_icon(&file("plan.dwg", 10)).is_some());
}

/// Grid view: thumbnails for local images, system icons only for .exe. One hung image doesn't
/// block other thumbnails or input.
#[gpui::test]
fn grid_view_loads_thumbnails_and_icons_without_blocking(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\pics",
        vec![
            file("a.png", 100),
            file("b.png", 100),
            file("stuck.png", 100),
            file("app.exe", 100),
            file("notes.txt", 100),
        ],
    );
    fs.set_content(r"C:\pics\a.png", png_bytes(400, 200));
    fs.set_content(r"C:\pics\b.png", png_bytes(50, 50));
    fs.set_content(r"C:\pics\stuck.png", png_bytes(10, 10));
    fs.hang(r"C:\pics\stuck.png");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pics");
    wait_until(cx, &view, "load", loaded(r"C:\pics"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\pics\a.png"), MediaKind::Thumbnail),
        (PathBuf::from(r"C:\pics\app.exe"), MediaKind::SystemIcon),
        (PathBuf::from(r"C:\pics\b.png"), MediaKind::Thumbnail),
    ];
    // A system icon is loaded per drawn size: the Details view's and the grid's both stay.
    let loaded_once = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        let mut media = loaded_media(view, cx);
        media.dedup();
        media
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_once(&view, cx) != expected {
        assert!(
            Instant::now() < deadline,
            "thumbnails not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut icons = shell.icons.lock().clone();
    icons.dedup();
    assert_eq!(
        icons,
        [PathBuf::from(r"C:\pics\app.exe")],
        "only .exe/.lnk/.ico should get system icons"
    );

    // The hung image is still loading; grid keyboard navigation works as usual.
    view.update(cx, |v, _| assert!(v.measured.grid_cols > 1));
    cx.simulate_keystrokes("home right");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(1));
    cx.simulate_keystrokes("down");
    assert_eq!(
        view.update(cx, |v, _| v.cursor),
        Some(4),
        "down a row past the end should stop at the last item"
    );
    cx.simulate_keystrokes("ctrl-shift-6 down");
    assert_eq!(
        view.update(cx, |v, _| v.view_mode),
        crate::explorer::ViewMode::Details
    );
    fs.release_all();
}

/// Grid view: videos get a frame from the shell (asked off the UI thread), shown like a photo. A
/// video without one keeps its type icon and isn't asked again when it scrolls back into view.
#[gpui::test]
fn grid_view_shows_video_frames(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\clips",
        vec![
            file("broken.mp4", 100),
            file("holiday.mkv", 100),
            file("notes.txt", 100),
            file("trip.mp4", 100),
            file("unavailable.mp4", 100),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\clips");
    wait_until(cx, &view, "load", loaded(r"C:\clips"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\clips\holiday.mkv"), MediaKind::Video),
        (PathBuf::from(r"C:\clips\trip.mp4"), MediaKind::Video),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected
        || !shell
            .video_thumbs
            .lock()
            .contains(&PathBuf::from(r"C:\clips\broken.mp4"))
    {
        assert!(
            Instant::now() < deadline,
            "video frames not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shell
        .video_thumbs
        .lock()
        .contains(&PathBuf::from(r"C:\clips\unavailable.mp4"))
    {
        assert!(Instant::now() < deadline, "unavailable.mp4 never asked");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut asked = shell.video_thumbs.lock().clone();
    asked.sort();
    asked.dedup();
    assert_eq!(
        asked,
        [
            PathBuf::from(r"C:\clips\broken.mp4"),
            PathBuf::from(r"C:\clips\holiday.mkv"),
            PathBuf::from(r"C:\clips\trip.mp4"),
            PathBuf::from(r"C:\clips\unavailable.mp4"),
        ],
        "only videos"
    );
    // Back to details and to the grid again: nothing is asked for twice.
    cx.simulate_keystrokes("ctrl-shift-6");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-2");
    for _ in 0..20 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = shell.video_thumbs.lock().clone();
    let times = |name: &str| asked.iter().filter(|p| p.ends_with(name)).count();
    assert_eq!(
        times("broken.mp4"),
        1,
        "a video without a thumbnail isn't asked twice"
    );
    assert_eq!(times("trip.mp4"), 1, "a loaded one comes from the cache");
    assert!(
        times("unavailable.mp4") >= 2,
        "asked again when the host couldn't be reached: {asked:?}"
    );
}

/// A thumbnail whose decoded image was freed comes back in the next frame from its compressed
/// copy, without reading the file again (here the file can't be read at all).
#[gpui::test]
fn freed_thumbnails_come_back_from_the_compressed_copy_at_once(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("a.png", 100), file("b.png", 100)]);
    fs.set_content(r"C:\pics\a.png", png_bytes(400, 200));
    fs.set_content(r"C:\pics\b.png", png_bytes(50, 50));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\pics");
    wait_until(cx, &view, "load", loaded(r"C:\pics"));
    cx.simulate_keystrokes("ctrl-shift-2");
    let both = vec![
        (PathBuf::from(r"C:\pics\a.png"), MediaKind::Thumbnail),
        (PathBuf::from(r"C:\pics\b.png"), MediaKind::Thumbnail),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != both {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }

    fs.hang(r"C:\pics\a.png");
    fs.hang(r"C:\pics\b.png");
    view.update(cx, |v, cx| v.media.update(cx, |m, cx| m.drop_decoded(cx)));
    assert!(loaded_media(&view, cx).is_empty());
    let loads = crate::media::THUMBNAIL_LOADS.load(std::sync::atomic::Ordering::Relaxed);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(loaded_media(&view, cx), both);
    assert_eq!(
        crate::media::THUMBNAIL_LOADS.load(std::sync::atomic::Ordering::Relaxed),
        loads,
        "decoded in the frame, not handed to the loader"
    );
    fs.release_all();
}

/// A `w`×`h` JPEG, as design files embed their thumbnails.
fn jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([30, 120, 200]));
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut out)
        .encode_image(&img)
        .unwrap();
    out
}

/// A Photoshop file whose image resources hold `jpeg` as its thumbnail (resource 1036).
fn psd_with_thumbnail(jpeg: &[u8]) -> Vec<u8> {
    let mut thumb = Vec::new();
    for v in [
        1u32,
        160,
        90,
        480,
        43200,
        u32::try_from(jpeg.len()).unwrap(),
    ] {
        thumb.extend_from_slice(&v.to_be_bytes());
    }
    thumb.extend_from_slice(&24u16.to_be_bytes());
    thumb.extend_from_slice(&1u16.to_be_bytes());
    thumb.extend_from_slice(jpeg);
    let mut resource = b"8BIM".to_vec();
    resource.extend_from_slice(&1036u16.to_be_bytes());
    // An empty name, padded to two bytes.
    resource.extend_from_slice(&[0, 0]);
    resource.extend_from_slice(&u32::try_from(thumb.len()).unwrap().to_be_bytes());
    let odd = thumb.len() % 2 == 1;
    resource.extend(thumb);
    if odd {
        resource.push(0);
    }
    let mut out = b"8BPS".to_vec();
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&900u32.to_be_bytes());
    out.extend_from_slice(&1600u32.to_be_bytes());
    out.extend_from_slice(&8u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes());
    // No color mode data.
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&u32::try_from(resource.len()).unwrap().to_be_bytes());
    out.extend(resource);
    // The layers and the image data would follow.
    out.extend_from_slice(&[0; 32]);
    out
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Design files show the thumbnail they carry (#365), read by Arke itself: Photoshop's from its
/// image resources, Illustrator's from its XMP. One without a thumbnail falls back to its type's
/// icon from then on. Windows is never asked for their thumbnails.
#[gpui::test]
fn design_files_show_the_thumbnail_they_carry(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\art365",
        vec![
            file("logo.ai", 100),
            file("plain.ai", 100),
            file("poster.psd", 100),
        ],
    );
    let jpeg = jpeg_bytes(160, 90);
    fs.set_content(r"C:\art365\poster.psd", psd_with_thumbnail(&jpeg));
    let xmp = format!(
        "%PDF-1.6\n<x:xmpmeta><xmpGImg:format>JPEG</xmpGImg:format><xmpGImg:image>{}</xmpGImg:image></x:xmpmeta>",
        base64(&jpeg)
    );
    fs.set_content(r"C:\art365\logo.ai", xmp.into_bytes());
    fs.set_content(r"C:\art365\plain.ai", b"%PDF-1.6\nno metadata".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\art365");
    wait_until(cx, &view, "load", loaded(r"C:\art365"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\art365\logo.ai"), MediaKind::Thumbnail),
        (PathBuf::from(r"C:\art365\poster.psd"), MediaKind::Thumbnail),
    ];
    let px = view.update(cx, |v, _| v.thumbnail_px());
    let plain_key = || {
        MediaKey::sized(Path::new(r"C:\art365"), &file("plain.ai", 100), Some(px))
            .map(|key| key.path)
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected || plain_key() != Some(PathBuf::from("*.ai")) {
        assert!(
            Instant::now() < deadline,
            "{:?} {:?}",
            loaded_media(&view, cx),
            plain_key()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        shell.video_thumbs.lock().is_empty(),
        "Windows' thumbnails aren't asked for"
    );
    assert!(
        shell.type_icons.lock().iter().any(|ext| ext == "ai"),
        "the type's icon is asked for in its place"
    );
}

/// Songs get the cover art they hold, from the same host as video frames; one without keeps its
/// icon (#449). Neither wears the play mark videos get in the icons view (#481).
#[gpui::test]
fn songs_show_their_cover_and_videos_a_play_mark(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\music449",
        vec![
            file("broken.flac", 100),
            file("song.mp3", 100),
            file("trip.mp4", 100),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\music449");
    wait_until(cx, &view, "load", loaded(r"C:\music449"));

    cx.simulate_keystrokes("ctrl-shift-1");
    let expected = vec![
        (PathBuf::from(r"C:\music449\song.mp3"), MediaKind::Video),
        (PathBuf::from(r"C:\music449\trip.mp4"), MediaKind::Video),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected
        || !shell
            .video_thumbs
            .lock()
            .contains(&PathBuf::from(r"C:\music449\broken.flac"))
    {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let badge = cx
        .debug_bounds("video-badge")
        .expect("the video's play mark");
    let frame = cx
        .debug_bounds("name:trip.mp4")
        .expect("the video's name under its tile");
    assert!(
        badge.origin.x < frame.origin.x + frame.size.width && badge.origin.y < frame.origin.y,
        "the mark sits on the video's tile, above its name: {badge:?} {frame:?}"
    );
}

/// Folders customized in File Explorer show their own icon (#274), from the file their
/// `desktop.ini` names: at the list icon's size in Details, at the tile's in large icons (the
/// largest frame of an `.ico`). Only folders Windows reads a `desktop.ini` for (read-only or
/// system), and never the icons Windows gives its own folders. Nothing is written.
#[gpui::test]
fn customized_folders_show_their_own_icon(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let folder =
        |name: &str, attributes: u32| Entry::new(name, EntryKind::Dir, 0, None, attributes);
    fs.insert_dir(
        r"C:\art274",
        vec![
            folder("Covers", 0x11),
            folder("Docs", 0x11),
            folder("Plain", 0x10),
            folder("Team", 0x14),
        ],
    );
    let utf16 = |text: &str| {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    };
    let cover = "[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n";
    fs.set_content(r"C:\art274\Covers\desktop.ini", utf16(cover));
    fs.set_content(r"C:\art274\Plain\desktop.ini", utf16(cover));
    fs.set_content(
        r"C:\art274\Docs\desktop.ini",
        utf16("[.ShellClassInfo]\r\nIconResource=%SystemRoot%\\system32\\imageres.dll,-112\r\n"),
    );
    fs.set_content(
        r"C:\art274\Team\desktop.ini",
        b"[.ShellClassInfo]\r\nIconFile=\"D:\\icons\\team.ico\"\r\nIconIndex=2\r\n".to_vec(),
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\art274");
    wait_until(cx, &view, "load", loaded(r"C:\art274"));

    let expected = vec![
        (PathBuf::from(r"C:\art274\Covers"), MediaKind::FolderIcon),
        (PathBuf::from(r"C:\art274\Team"), MediaKind::FolderIcon),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = shell.resource_icons.lock().clone();
    let cover_ico = PathBuf::from(r"C:\art274\Covers\cover.ico");
    assert!(
        asked
            .iter()
            .any(|(file, index, px)| *file == cover_ico && *index == 0 && *px <= 64),
        "the list asks at its icon's size: {asked:?}"
    );
    assert!(
        asked
            .iter()
            .any(|(file, index, _)| file == Path::new(r"D:\icons\team.ico") && *index == 2),
        "{asked:?}"
    );
    assert!(
        asked
            .iter()
            .all(|(file, ..)| !file.starts_with(r"C:\art274\Plain")
                && !file.starts_with(r"C:\Windows")),
        "neither a plain folder's desktop.ini nor Windows' own folder icon: {asked:?}"
    );

    // Extra large icons: the icon at the tile's size, which fills it like a thumbnail.
    cx.simulate_keystrokes("ctrl-shift-1");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shell
        .resource_icons
        .lock()
        .iter()
        .any(|(file, _, px)| *file == cover_ico && *px >= 192)
    {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            shell.resource_icons.lock()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Read off the UI thread, as everything that reads the disk.
    let ini = std::thread::spawn(move || {
        arke_core::Fs::read(&*fs, Path::new(r"C:\art274\Covers\desktop.ini"), 1024).unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(ini, utf16(cover), "desktop.ini is left as it was");
}

/// Network locations get no thumbnails and no system icons (local disks only).
#[gpui::test]
fn network_folders_get_no_thumbnails_or_system_icons(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"\\server\share",
        vec![file("a.png", 100), file("app.exe", 100)],
    );
    fs.set_content(r"\\server\share\a.png", png_bytes(10, 10));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"\\server\share");
    wait_until(cx, &view, "load", loaded(r"\\server\share"));
    cx.simulate_keystrokes("ctrl-shift-2");
    for _ in 0..20 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(loaded_media(&view, cx).is_empty());
    assert!(shell.icons.lock().is_empty());

    // With "thumbnails on network locations" enabled: images are read and exe icons requested.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.network_thumbnails = true, cx));
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx).is_empty() || shell.icons.lock().is_empty() {
        assert!(
            Instant::now() < deadline,
            "no thumbnails or icons after enabling the setting"
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}
