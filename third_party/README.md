# Patched upstream crates

Copies of crates.io packages with Arke's fixes on top. `[patch.crates-io]` in the workspace
`Cargo.toml` uses them instead of the published version. They keep their own license
(`LICENSE-APACHE`) and are listed in `THIRD_PARTY_LICENSES.md` like any other dependency.

The lists below describe each change. The changes themselves are also kept as patches against
the pristine package, so an upgrade re-applies them and a check catches an edit nobody recorded.

## Patch files

`third_party/patches/<crate>/` holds, for each crate:

- `NNNN-name.patch`: one change each, applied in name order with `git apply`. The text above a
  patch's first `diff --git` line is its description; name the change as in the lists below.
- `removed.txt`: what the copy leaves out of the package (the `examples`, `tests` and `benches`
  folders), applied before the patches so they don't carry deleted files.
- `version.txt`: the package version the patches apply to.

The first patches are committed with the upgrade to 0.3.14; until then the folder doesn't exist
and `check` says so.

`cargo xtask gpui-patches` (`tools/xtask/src/gpui_patches.rs`) keeps them and the copies in step.
It downloads the pristine package once from crates.io, checks its SHA-256 against the crates.io
index and caches it in `target/gpui-upstream/`. Line endings are compared as LF, and the files
`cargo package` adds (`Cargo.toml.orig`, `Cargo.lock`, `.cargo_vcs_info.json`) are left out.

| Command | Does |
| --- | --- |
| `check` | Fails unless each copy is exactly its package plus the patches, naming the files that differ. |
| `export [--per-file]` | Writes the patches from the copies. Existing patches keep their order and description and are rewritten as what they change in the copy's version; changes no patch has go into a new last patch, `NNNN-unsorted.patch`. With no patches yet, or `--per-file`, one patch per changed file. |
| `apply <version> [--force]` | Builds the pristine `<version>` plus the patches in `target/gpui-upstream/work/`, reports each patch as applied, merged (3-way), already upstream or conflicting, and only then swaps the copy in (the old one goes to `target/gpui-upstream/backup/`). With a conflict it replaces nothing, unless `--force` puts the result with its conflict markers in place. |

Each takes `--crate gpui-pre` or `--crate gpui-pre-windows` for one crate, and `--root <dir>` to
work on the `third_party` folder in `<dir>` instead of the workspace's.

To change GPUI:
1. Edit the copy and test the change.
2. `cargo xtask gpui-patches export`. The change lands in `NNNN-unsorted.patch`: rename it for a
   new change, or move its hunks into the patch of the change it extends (see below).
3. Add or update the change's entry in the lists below.
4. `cargo xtask gpui-patches check`.

To split or regroup patches (the first export writes one patch per file, not per change): a
patch is a plain `git diff`, so a hunk can be moved to another patch with its file's
`diff --git`, `index`, `---` and `+++` lines, keeping each file's hunks in order. For larger
moves, apply the patches as commits in a scratch repository (`git init`, then the pristine
package from `target/gpui-upstream/<crate>-<version>/` and one commit per patch), split or
squash them there (`git rebase -i`, `git add -p`), and write each commit back with
`git show --format=%B --full-index --binary <commit> > NNNN-name.patch`. Then run `export`, which
re-applies the patches in order and rewrites their line numbers, and `check`.

When gpui-pre is upgraded:
1. `cargo xtask gpui-patches apply <new version>`. On a conflict, update the patch by hand and
   run it again, or run it with `--force` and fix the conflict markers in the copy.
2. Set the `=` versions of `gpui`, `gpui_platform` and `gpui_windows` in the workspace
   `Cargo.toml`, then build and test.
3. `cargo xtask gpui-patches export` rebases the patches on the new version. It drops the ones
   upstream now has and reports the ones that no longer apply (their changes go to
   `NNNN-unsorted.patch`; sort them back in).
4. `cargo xtask gpui-patches check`, then update the versions in the headings below and drop
   the entries of changes upstream has.

## gpui-pre-windows 0.3.14

Zed's Windows platform crate (Apache-2.0), unchanged except for:

- `Cargo.toml` `image` features: only `bmp`, `gif`, `jpeg`, `png`, `rayon`, `tiff` and `webp`,
  as in gpui-pre below.
- Right-to-left text (`src/direct_write.rs` `DrawGlyphRun`, `StringIndexConverter`,
  `glyph_utf16_start_indices`): zed-industries/zed#67281 (which supersedes #57237), still open
  upstream. DirectWrite has already reordered and shaped the run; upstream dropped its
  `bidiLevel` and `baselineOriginX`, so Arabic, Hebrew and Persian came out reversed. A
  right-to-left run is now laid out leftwards from its baseline origin, glyphs are sorted left
  to right, the run width ignores glyph offsets, and UTF-16 positions map to UTF-8 through a
  table (none for ASCII) because such runs report their clusters in descending order. Since
  0.3.14 the PR's tab hunk is in too: a tab's invisible glyph sits where the layout's hit test
  puts it (`metrics.left`) instead of at the end of the line so far, and the width is the
  furthest right edge. Its tests come along: the pure ones (`test_cluster_map`,
  `test_cluster_map_handles_rtl_clusters` and
  `test_string_index_converter_handles_descending_utf16_indices`) and
  `rtl_runs_are_laid_out_in_visual_order` (DirectWrite with Segoe UI); as in the PR, the Hebrew
  strings leave `tabs_preserve_native_advances_and_cursor`. Drop this once upstream has it; see
  `LineLayout::split_at` under gpui-pre for the other half, and the wrapped right-to-left text
  there for `wrapped_rtl_names_fill_their_lines_and_end_with_the_ellipsis`. (#277)
- `src/platform.rs` `Platform::drag_threshold`: reports `SM_CXDRAG` and `SM_CYDRAG` (at 96 DPI, so
  logical pixels) for the drag threshold of gpui-pre (see there). Usually 4 px; GPUI's own was 2 px,
  twice as sensitive as File Explorer.
- `src/directx_renderer.rs` `DirectXResources::depth_stencil_texture`, `ensure_depth_buffer`,
  `is_opaque_rectangle`, `render`, `pre_draw`: a window's depth buffer is made on the first frame
  that has an opaque rectangle, and dropped when the window is resized or on the next frame
  without one, instead of being kept for every window at all times. The depth buffer
  (`D32_FLOAT`, 4 bytes per window pixel) came with 0.3.14: opaque rectangles (solid, fully
  opaque, square corners, no border) are drawn first, front to back, writing depth, and every
  later pass skips the pixels they cover. That pass is the only one that writes depth, so a frame
  without such a quad skips it and binds no depth buffer, which turns the depth test off and
  changes nothing; `is_opaque_rectangle` is the shader's test of the same name (a quad it missed
  would not be drawn, `opaque_rectangles_match_the_shader`). `RUST_LOG=gpui_windows=debug` logs
  each time the buffer is made or dropped. Per window pixel: the swap chain's 3 buffers take 12
  bytes. 0.3.11 added 20 for the path intermediate textures (one of them 4x MSAA), which Arke
  made only while paths were drawn; 0.3.14 draws paths in tiles without them (that half of this
  patch is gone), and adds the 4 of the depth buffer. So a window now takes 12 bytes per pixel
  on frames without opaque rectangles and 16 with them (upstream: 16 always). A window that
  draws an opaque rectangle costs 4 bytes per pixel more than with 0.3.11 and Arke's patch, about
  21 MB for a maximized window on a 2880x1800 screen. On GPUs that share system memory
  (integrated graphics), that memory counts as the process's private bytes. (#95)
- Idle vsync (`src/frame_gate.rs`, new; `src/platform.rs` `begin_vsync_thread`; `src/window.rs`
  `frame_waker`, `schedule_frame` and `draw`; `src/events.rs` `draw_window`, `report_visibility`,
  and the resize failure path). Upstream, the `VSyncProvider` thread invalidates every window on
  every vblank, so an idle Arke woke its UI thread about twice per refresh (about 1,300 context
  switches a second at 164 Hz), minimized, or with no window at all in the tray. GPUI's core
  already calls a window's `frame_waker` and `schedule_frame` whenever it needs a frame, and
  macOS uses that to pause its display link; Windows returned no waker. With this change:
  - A window goes idle after a vsync tick in which GPUI neither presented nor asked for a frame.
    A present keeps it ticking one more time, which serves anything deferred meanwhile.
  - The vsync thread skips idle, hidden and minimized windows, and when none is left it waits on
    an event instead of `DwmFlush`. The frame waker, `schedule_frame`, showing or restoring a
    window, a re-entrant draw that had to be deferred, and a failed resize all wake it.
  - While it sleeps, `ID3D11Device4::RegisterDeviceRemovedEvent` wakes it on a lost device, so
    recovery doesn't wait for the next frame.

  Worth offering upstream (Zed has the same loop).
- Quieter log (`src/window.rs` `calculate_window_bounds` and `mouse_position`): a failed
  `GetWindowPlacement` is logged only while the window still exists (it fails for every window
  being closed), and a failed `GetCursorPos` (the screen is locked) is a debug line, not an
  error.
- Touchpad gestures over an idle window (`src/events.rs` `handle_dm_pointer_hit_test` and
  `draw_window`, `src/direct_manipulation.rs` `interacting`): Direct Manipulation's updates are
  only read in `draw_window`, and an idle window doesn't draw (see Idle vsync above). A touchpad
  contact now wakes the window, and the window keeps drawing while the gesture runs or glides
  on (`RUNNING`, `INERTIA`). Before, a two-finger scroll over a window that hadn't been clicked
  read one update and stopped until a click woke the window. (#258)
- `src/window.rs` `PlatformWindow::start_window_move` (upstream's Windows window leaves the
  default, which does nothing): posts `WM_NCLBUTTONDOWN` with `HTCAPTION` at the cursor after
  `ReleaseCapture`, so the system's move loop takes over as if the title bar had been pressed.
  Arke uses it when the search box is dragged.
- `src/window.rs` `impl Drop for WindowsWindow`: a window closed from its title bar has already
  been destroyed by Windows when GPUI drops it, so hiding it, revoking its drop target and
  destroying it again each failed and logged an "invalid window handle" error (four per closed
  Properties window). They are skipped when `IsWindow` says the window is gone.
- `src/window.rs` `WindowsDragDropHandler::Drop`: the dropped files are asked for again when the
  drop happens, not only when the drag enters. 7-Zip and NanaZip list placeholder paths during the
  drag and only extract to a temp folder when asked after the button is released (and delete it
  once the drop returns), so dropping from them moved files that didn't exist (#168). When the
  list changed, the drag is entered again with the new list before the drop.
- `src/virtual_drop.rs` (new) and `src/window.rs` `dropped_paths`, `DragEnter` and `Drop`: drops of
  virtual files, which a source describes with `FileGroupDescriptorW` (or the ANSI
  `FileGroupDescriptor`) and hands over through `FileContents` instead of listing files on disk
  (Outlook attachments, browser images, zip folders, phones). Upstream accepts only `CF_HDROP`, so
  these were refused (#206). Such a drop lists one marker path (`VIRTUAL_DROP_ROOT`), and while it
  is dispatched the app takes the data object with `take_dropped_data_object` to read the files
  (Arke's `platform/windows/virtual_drop.rs`). `CF_HDROP` still wins when a source offers both. A drag offering
  neither logs its formats, so a report says what the source offered.
- `src/virtual_drop.rs` and `src/window.rs` `dropped_paths` and `Drop`: a source whose `CF_HDROP`
  names no files (Bandizip's "fast drag and drop", which extracts straight into the folder its
  shell drag-and-drop handler is told about) lists the marker `SHELL_DROP_ROOT`, and its data
  object is taken the same way, for Arke to hand to the folder's drop target in the shell (#553;
  Arke's `platform/windows/shell_drop.rs`). Upstream entered such a drag with no paths, so the
  drop did nothing.
- `src/drop_effect.rs` (new) and `src/window.rs` `WindowsDragDropHandler` (`report_keys`,
  `DragEnter`, `DragOver`, `DragLeave`, `Drop`): drags from other programs follow the keys held
  and say what a drop would do. Upstream ignored the key state OLE passes and always answered
  copy; the window's modifiers stayed as they were before the drag, since the source has the
  keyboard while it drags, so Shift held while dragging from the desktop still copied (#609).
  When the drag's keys change, a `ModifiersChanged` event goes to GPUI before the
  `FileDropEvent`, so `Window::modifiers` is right while the drag and the drop are handled. The
  app answers what the drop would do with `set_drop_effect` while it handles the drag move, and
  that effect, if the source allows it (else the first it allows of copy, move and link), goes
  back to OLE and the cursor; nothing said is a copy, as before. `drop_allows` tells the app what
  the source allows while its drag is dispatched. The drop itself still reports a copy to the
  source, since Arke moves the files itself and a source told "moved" may delete them.
- `src/drop_effect.rs` (`note_button`, `dragged_with_right_button`) and `src/window.rs`
  `DragEnter`, `DragOver`: a drag from another program made with the right button is noted from
  `MK_RBUTTON` in its key state, and `dragged_with_right_button` tells the app so while the drag
  and the drop are dispatched, until the drag ends. Upstream dropped the button, so a right drag
  from File Explorer was a plain left drop; Arke now opens its copy/move menu on the drop, as
  File Explorer does (#667). The drop's own key state no longer has the button (it was released),
  so the drop goes by what the drag reported while it moved.
- `src/window.rs` `listed_paths`: a source that answers `QueryGetData` for `CF_HDROP` but refuses
  `GetData` with `DV_E_FORMATETC` while the drag passes over (WeChat hands it over only on the drop)
  is logged at debug level, not as an error (#482).
- `src/events.rs` `WM_MOUSEACTIVATE` (`mouse_activate_answer`, `handle_mouse_activate_msg`,
  `handle_mouse_down_msg`, `handle_mouse_up_msg`) and `src/window.rs` `activate_on_release`: a left
  press in the client area of an inactive window answers `MA_NOACTIVATE`, and the window is
  activated when that button is released over it. Upstream activates on every press, so dragging a
  file from a maximized Arke behind a chat window brought Arke to the front, covering the window
  the file was meant for. File Explorer stays behind in the same case. Title bar, caption buttons,
  borders and the other buttons still activate at once. That press is reported with `first_mouse`
  set.
- `WindowKind::AnchoredPopup` (`src/window.rs` `WindowsWindow::new`, `popup_rect`, `activate`,
  `set_popup_mouse_passthrough`; `src/platform.rs` `open_window`; `src/events.rs`
  `handle_mouse_activate_msg`, `handle_hit_test_msg`). Upstream rejects popups on Windows, so
  menus could only be drawn inside the window they belong to: near its edge they were squeezed,
  and none could reach past it. A popup is now a `WS_POPUP` window owned by
  `PopupOptions::parent` (it stays above it without being topmost over other programs), with
  `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` (no taskbar button, no Alt+Tab entry). It is made at the
  `anchor` point of `anchor_rect` plus `offset`, extending toward `gravity`, sized from
  `window_bounds` at that monitor's scale, so it gets that monitor's DPI from the start.
  `constraint_adjustment` and `grab` are not applied: Arke places its menus itself against the
  monitor's work area and moves them with `SetWindowPos` (`crates/ui/src/popup.rs`). A popup is
  never activated: `WM_MOUSEACTIVATE` answers `MA_NOACTIVATE`, and `activate` only shows it, so
  focus and the keyboard stay in the parent. It is all client area to hit testing, or
  `HTTRANSPARENT` after `set_popup_mouse_passthrough` (a closed menu fading out lets presses
  through to the window below). It takes no drops.
- `src/events.rs` `handle_capture_changed_msg`, `button_bit`, `handle_mouse_down_msg`,
  `handle_mouse_up_msg`, `handle_mouse_move_msg` and `src/window.rs` `pressed_buttons`: when
  another program takes the mouse capture in the middle of a press, each button still down gets a
  `MouseUp` at a point far outside the window with `click_count` 0. GPUI keeps a press armed (a
  click, or a drag once the mouse moves) until it hears a mouse up, and upstream never sent one
  when the release went to another window: after a double-click opened a file in a program that
  came up under the cursor, the next move with no button down dragged the file and the next
  click dropped it. Capture moving to a window of the same thread (menus, OLE drag and drop, the
  move loop) is left alone. Arke's `crates/app/src/press_guard.rs` sends the same release when a
  move or press shows a button is up, and treats `click_count` 0 as "cancelled".
- Window classes and the integration API (`src/window.rs` `WINDOW_CLASS_NAME`, `POPUP_CLASS_NAME`,
  `window_class_for`, `register_window_class`, `set_copydata_handler`, `answer_copydata`,
  `window_procedure`; `src/gpui_windows.rs` exports). Upstream registers every window as
  `Zed::Window`. Normal windows are now `ArkeWindow`, the class other programs find Arke by
  (`ahk_class ArkeWindow`), and every other kind (menus, tooltips, dialogs) is
  `ArkeWindow.Popup`, so such a search never lands on a menu. The window procedure answers
  `WM_COPYDATA` tagged `COPYDATA_ID` ("ARKE") through the handler the app sets: it gets the
  request bytes, and its reply goes straight back to the sender's window (`wParam`) as a
  `WM_COPYDATA` with the same tag (`SendMessageTimeoutW`, so a hung sender can't hang Arke)
  before the message returns `TRUE`. This runs before the window state is looked at, and the
  handler must not touch GPUI (Arke answers from a snapshot, see `crates/app/src/api.rs` and
  `docs/integration.md`). Other `WM_COPYDATA` messages get the default handling. (#193)
- `src/window.rs` `set_destroy_handler`, `window_procedure`; `src/gpui_windows.rs` export: the
  app can set a handler that runs with each window's HWND on `WM_DESTROY`, before GPUI handles the
  message, without looking at the window state (the same rules as the `WM_COPYDATA` handler).
  Arke takes the taskbar's AppUserModel properties off its windows there, as Windows requires
  before a window is gone (`crates/platform/src/windows/app_id.rs`). (#589)
- `src/direct_write.rs` `get_name`: a font with no name in the UI locale or in en-us (a Chinese
  font named only in zh-TW, on a zh-CN system) takes its first name instead of failing, so it is
  no longer left out of the font list with a "No localised string" error per font. (#343)
- `src/window.rs` `begin_modal_drag`, `DispatchingInput` and `on_input`, and `src/events.rs`
  `handle_hit_test_msg`: while an input callback runs (the app is borrowed then) or while Arke runs
  Windows' modal drag loop, `WM_NCHITTEST` doesn't ask the app where the window controls are.
  Asking could only fail: during a drag out of Arke it logged a "RefCell already borrowed" error on
  every mouse move. Arke's `crates/app/src/platform/windows/fileops.rs` `drag_out` holds the drag guard; the
  input count is kept by the wrapper `on_input` puts around the callback. (#338, #343)
- `src/window.rs` `a11y_init`: the accessibility adapter starts out knowing the window is focused
  when it is the active window (`GetActiveWindow`, what `WM_ACTIVATE` reports), not only when it
  is the foreground window. The first `WM_ACTIVATE` comes before the adapter exists, and the
  window isn't always the foreground one yet at that point; when it becomes so, no second
  `WM_ACTIVATE` follows. The adapter then thought the window never had focus, so screen readers
  were given no focused element: NVDA read nothing in the main window or Settings. (#322)
- `src/window.rs` `a11y_init` (second change) and `src/destination_list.rs`: some stripped
  Windows installs lack DLLs that Arke delay-loads, and a failed delayed load ends the process.
  `a11y_init` returns without making the adapter when `uiautomationcore.dll` can't be mapped from
  the system folder, so there is no screen reader support but also no crash (every other a11y
  path does nothing without an adapter). `create_destination_list` counts the description's
  UTF-16 units itself instead of calling ICU's `u_strlen`, so `icuuc.dll` isn't needed. (#462)
- Windows 10 top border, ported from Zed PR #63821 (not merged upstream yet; every hunk is marked
  `zed#63821`): `src/util.rs` `is_windows_10`, `top_border_color` and `configure_dwm_dark_mode`;
  `src/events.rs` `top_border_height`, `needs_win10_top_border`, `update_top_border`,
  `update_frame_margins`, `handle_size_msg`, `handle_activate_msg`, `handle_create_msg` and
  `handle_system_theme_changed`; `src/directx_renderer.rs` `DirectComposition`, `TopBorderVisual`,
  `draw`, `draw_top_border`, `set_top_border_visible` and `resize`; `src/window.rs`
  `WindowsWindowState::active`, `WindowsWindow::new` and `draw`. A window that hides its title bar
  gives the whole top edge to its client area, and Windows 10 (build < 22000) then draws no top
  border at all. The DWM frame is extended 1 px into the client area and the renderer clears that
  row, so DWM draws the active border there; while the window is inactive, a DirectComposition
  visual (one premultiplied pixel, `[43, 43, 43, 128]`, stretched to the window's width) draws it
  instead. These windows ask DWM for a dark frame in either theme, or the border is drawn white.
  None of it runs on Windows 11 except the root visual the scene now hangs off. Arke's own
  change to it: anchored popups (menus) are left out, since they have no frame and are never
  active. The composition target keeps upstream's `CreateTargetForHwnd(hwnd, false)` (0.3.14,
  zed#66368, so child windows such as a WebView2 show above the scene; the PR was written
  against `true`): it only orders the tree against child windows, which Arke's windows don't
  have, and the border visual is in the same tree as the scene. Re-apply on every GPUI upgrade
  until upstream has it, then take upstream's version. (#420)
- DirectX devices made ahead on another thread (`src/directx_devices.rs` `PendingDevices`;
  `src/platform.rs` `new`, `pending_devices`, `attach_pending`, `connect_initially`,
  `finish_attach`, `attach_gpu`, `detach_gpu`, `is_windowed`, `run` and `open_window`). Upstream
  makes the devices in `run` on the UI thread before the app's launch callback, and loading the
  driver and making the shaders took about 220 ms of a 370 ms cold start. `WindowsPlatform::new`
  now starts a `DirectXDevices` thread when the default windowed start can show windows (the
  check `connect_initially` makes). It makes the devices with the same `DirectXDevices::new` (same
  adapter loop from 0, same flags), hands them over, then makes the renderer's shaders while
  holding the device's shader cache. `run` no longer waits for them: the platform counts as
  windowed, and the first `open_window` (or the end of the launch callback, if it opened none)
  takes them and does the rest of `attach_gpu` (vsync) as before. Since 0.3.14 DirectWrite keeps
  no GPU state (color glyph layers are combined on the CPU), so it is no longer told about the
  devices, here or after a device lost. So the work overlaps DirectWrite, the platform window
  and the app's launch callback, and the first window waits only for what isn't ready yet. If
  the app starts headless after all, the devices are dropped unused; if the thread can't start or
  panics, they are made on the UI thread. A
  failure still panics with "failed to initialize DirectX", now at the first window instead of
  before the launch callback. Device lost is handled as before. The log says how long the devices
  took and how long the UI thread waited for them.
- Shaders shared per device (`src/directx_renderer.rs` `PipelineShader`, `PipelineShaders`,
  `ShaderCache`, `PipelineState::new`, `OpaqueQuadPipeline::new`, `DirectXRenderPipelines::new`,
  `DirectXRenderer::new`, `handle_device_lost_impl`; `src/directx_devices.rs`
  `DirectXDevices::shaders`). Upstream every window's renderer made the eight pipelines' sixteen
  shaders (0.3.14: shadow, quad, opaque quad, path tile, underline and the three sprite kinds)
  and their blend and depth-stencil states again, so each menu level (an `AnchoredPopup` window)
  did too, and debug builds compiled them from source each time. They are made once per device
  and shared; each window only makes its instance buffers (and the path curve and paint
  buffers). New devices after a device lost start with an empty cache, which the first window
  recovering onto them fills. `RUST_LOG=gpui_windows=debug` logs each window renderer's creation
  time.

  Both worth offering upstream.
- Text locale (`src/direct_write.rs` `DirectWriteState::layout_locale`, `set_locale`,
  `layout_line_without_separators`, and the user locale read in `DirectWriteTextSystem::new`):
  text formats take the locale given to `PlatformTextSystem::set_locale` (see gpui-pre below)
  instead of always the user's (`GetUserDefaultLocaleName`, which `None` restores). DirectWrite's
  system font fallback picks fonts for characters missing from the UI font by that locale, so Han
  characters shared by Chinese, Japanese and Korean get the shapes of the app's UI language
  rather than the system's. This replaced Arke's hard-coded fallback list (YaHei, JhengHei, Yu
  Gothic in an order per UI language), which covered no other language. Font names are still read in the user's locale, and no font cache depends on the layout
  locale. The user locale is kept without the buffer's trailing NULs, so it compares equal to the
  same name passed in. Worth offering upstream with the gpui-pre half.

- Touch screens (`src/touch.rs`, new; `src/events.rs` `handle_pointer_msg`,
  `handle_pointer_capture_changed_msg`, `touch_event` and the `WM_POINTER*` arms of `handle_msg`;
  `src/window.rs` `WindowsWindowState::touches`): contacts of `PT_TOUCH` pointers are reported as
  `PlatformInput::Touch` and not passed to `DefWindowProc`, so Windows makes no mouse messages for
  them. Upstream left them to `DefWindowProc`, which turns a finger into the mouse: a drag on the
  file list drew a marquee or dragged files instead of scrolling (#378). GPUI's own recognizer
  then turns taps into clicks and drags into scroll events (`ScrollSource::Touch`) that glide on
  after a flick, and offers long presses, which Arke claims (`crates/app/src/touch_hold.rs`). Pen
  and touchpad pointers, the mouse, and touches on the title bar or other non-client parts
  (`WM_NCPOINTER*`) are unchanged. Windows reuses pointer ids, so each contact gets a new
  `TouchId`, and updates of a finger held still are left out. A contact that starts while GPUI
  can't take input (an event handler runs a message loop) is left to `DefWindowProc` as before;
  one already reported that ends meanwhile is reported as cancelled before the next touch event,
  since the recognizer follows one touch at a time and would ignore the others while it waits.
  Touching an anchored popup doesn't activate it (`WM_POINTERACTIVATE`, as `WM_MOUSEACTIVATE`).
- Shared textures (`src/directx_renderer.rs` `draw_surfaces`, `SharedTextures`, `SharedRing`,
  `SharedFrame`, `open_shared_ring`, `SHARED_TEXTURE_WAIT_MS`, the `surface_sprites` pipeline and
  `render`'s `begin_frame`/`end_frame`; `src/directx_devices.rs` `ADAPTER_LUID`, `adapter_luid`;
  `src/gpui_windows.rs` export): draws gpui-pre's `SurfaceSource::SharedTexture` (see there), the
  Windows side of the `surface` element, which upstream leaves empty on Windows
  (`draw_surfaces` did nothing). A ring is opened on this window's device with
  `ID3D11Device1::OpenSharedResource1` the first frame that draws it (a shader resource view and
  the keyed mutex per texture) and dropped after the first frame that doesn't, so a window
  without one does nothing extra; a device lost drops them all. Each frame is drawn with the
  polychrome sprite shaders as a sprite covering the whole texture (the shader divides the tile
  by the texture's size), from an instance buffer of its own, with a sampler that clamps at the
  edges; the texture's keyed mutex is held (key 0) around the draw, and a texture the producer
  holds past 8 ms is left out of that frame. `AcquireSync` reports a timeout as a success code,
  so it is called through the vtable and its code compared. Which texture of the ring to draw is
  read when the scene is presented (`SharedTexture::current_index`), so a new frame needs only
  gpui-pre's `Window::request_present`. `adapter_luid` says which adapter the devices were made
  on, so the producer (Arke's video host) makes its textures there. Arke plays Quick Look's
  videos with it (#37).
- `src/window.rs` `toggle_fullscreen` and `WindowsWindowState::fullscreen_placement`: going
  fullscreen saves the window's whole placement (`GetWindowPlacement`: maximized or not, and the
  restored bounds) and leaving puts it back (`SetWindowPlacement`) after upstream's own restore
  of the style and rectangle. Upstream only put the rectangle back, so a maximized window came
  back maximized in size but with its restored bounds as the maximized ones. Quick Look's video
  fullscreen (#37).
- `src/window.rs` `set_background_appearance`: `WindowBackgroundAppearance::AcrylicBackdrop` (see
  gpui-pre below) sets `DWMWA_SYSTEMBACKDROP_TYPE` to `DWMSBT_TRANSIENTWINDOW` (3), through the
  same `dwm_set_window_composition_attribute` as Mica and Mica Alt, so it needs the same Windows 11
  build (22621) and does nothing before it. Arke's "Acrylic" background material.
- GPU memory after the last window (`src/platform.rs` `schedule_idle_gpu_release`,
  `release_idle_gpu`, `IDLE_GPU_TIMER_ID`, `IDLE_GPU_DELAY_MS`,
  `WindowsPlatformState::idle_gpu_release`, the `WM_TIMER` arm of `handle_msg`,
  `handle_gpui_events` and `open_window`;
  `src/directx_devices.rs` `DirectXDevices::release_idle_memory`). Direct3D 11 destroys released
  objects only when the immediate context is flushed, and with no window left nothing draws, so
  upstream kept the closed windows' swap chain buffers, atlas textures and instance buffers, plus
  the driver's internal buffers, until the next window drew (Arke stays running in the tray). Two
  seconds after the last window closes (counted from the last close; a window opened meanwhile
  cancels it before it is made), the platform window's timer calls `ClearState` and `Flush` on
  the shared immediate context and `IDXGIDevice3::Trim`. The device, the shaders and vsync stay:
  making the device again costs 0.2–0.6 s. `ClearState` is safe with no window: a new window's
  renderer sets its rasterizer state when it is made and binds everything else every frame. The
  log says how long it took (`GPU memory released`). Test:
  `releasing_idle_memory_keeps_the_device`. Worth offering upstream. (#658)

## gpui-pre 0.3.14

Zed's GPUI (Apache-2.0), unchanged except for:

- `src/text_system/line_layout.rs` `LineLayout::split_at` (and a test in `line.rs`): from
  zed-industries/zed#67281, with the right-to-left glyph runs in gpui-pre-windows. It assumed
  glyph byte indices ascend, but a right-to-left run is in visual order, so splitting such a
  line could overflow; it now tests each glyph's index. (#277)
- Wrapped right-to-left text (`src/text_system/line_layout.rs`
  `LineLayout::is_visually_reordered`, `wrap_reordered`, and
  `LineLayoutCache::layout_wrapped_line`): zed-industries/zed#67197, still
  open upstream. With the glyph runs above in visual order, `compute_wrap_boundaries` cut a
  right-to-left paragraph where its glyphs crossed the wrap width from the left, so a two-line
  name in the icons view had its end on the first line, fragments on the second and text out
  of its tile. A line whose glyphs shaping reordered is now broken in reading order (the same
  break opportunities, measured from the glyph advances), each line keeps the visual order its
  glyphs have in the whole line, and the lines are laid end to end so `paint_line` draws them
  unchanged; it doesn't shape again. Left-to-right text keeps the old path. Chosen over
  zed-industries/zed#67098, which does the same for every wrapped line (left-to-right too, with
  a sort and a new layout each time) and conflicts with upstream; #67197 applies on top of
  #67281 as is. Arke's additions: a line that fits is left alone before its glyphs are looked
  at, so text that doesn't wrap costs nothing more, and the whitespace a wrapped line ends with
  takes no room, since the fitting doesn't count it (otherwise a centered first line could
  overflow its tile by a space); the PR's tests, which come along, expect that. Hit testing of
  wrapped right-to-left rows (`index_for_position`, `position_for_index`) is unchanged, as in
  the PR; #67098 also covers it. Drop this once upstream has a fix. (#277)
- `src/text_system/line_wrapper.rs` `directional_affix` (used by `truncate_line` and
  `truncate_wrapped_line`): the truncation affix gets a right-to-left mark (U+200F, no width)
  on its far side when it cuts right-to-left text, so the `…` of a long Arabic, Hebrew or
  Persian name sits at the name's reading end (its left) instead of next to its first word
  (a neutral character at the end of a left-to-right line goes right). Only when the letter
  it follows (precedes, truncating from the start) is right to left and the removed text has
  no left-to-right letter next to it; left-to-right text gets the affix unchanged, and the
  check only runs on text that is being truncated. Right-to-left letters are found by their
  Unicode blocks (`letter_is_right_to_left`), close to the bidi classes R and AL. Tests:
  `the_affix_takes_the_direction_of_the_text_it_cuts`, and gpui-pre-windows
  `wrapped_rtl_names_fill_their_lines_and_end_with_the_ellipsis` (DirectWrite with Segoe UI: a
  long Arabic and a long Hebrew name in a medium icon's tile fill both lines, stay inside it,
  start on the first line and end with the ellipsis at the left). Worth offering upstream.
  (#277)
- `Cargo.toml` `image` features: only `bmp`, `gif`, `jpeg`, `png`, `rayon`, `tiff` and `webp`.
  Upstream also enables `dds`, `exr`, `ff`, `hdr`, `ico`, `pnm`, `qoi` and `tga`, which compiled
  decoders (`exr` and `qoi` with their own crates) that Arke never reaches: its thumbnails,
  previews and backdrop are offered for the extensions of the formats in the workspace `image`
  entry, and GPUI's Windows clipboard yields PNG, JPEG, GIF, SVG or BMP. `ico` is enabled by that workspace entry instead;
  the variants GPUI names (`image::ImageFormat::Pnm`, `Ico`) exist without their feature, a
  decode of a format left out just returns an error. The lock file still lists `exr` and `qoi`:
  the macOS crates ask for them, and the lock covers every target.
- `src/platform.rs` `Platform::drag_threshold` (default method, 2 px per axis), `src/app.rs`
  `App::drag_threshold`, `src/elements/div.rs` (the check that turns a press into a drag) and
  `src/platform/test/platform.rs`, `src/app/test_context.rs` (`TestAppContext::set_drag_threshold`):
  how far the pointer must move before `on_drag` starts is asked of the platform, per axis (a
  rectangle centered on the press, like Windows' `SM_CXDRAG`/`SM_CYDRAG`), instead of the fixed 2 px
  radius. Other platforms keep 2 px. Arke's own thresholds (marquee, right-button drag) use the same
  value. Worth offering upstream.
- `src/elements/div.rs` `InteractiveElement::on_focused_bounds` (`Interactivity::focused_bounds_listener`,
  called in `Interactivity::prepaint`): a listener given the element's bounds each time it is
  prepainted while it has the focus. Arke's Settings scroll the control Tab moved to into view with
  it (`crates/ui/src/keynav.rs`); upstream has no way to learn where an implicitly focusable element
  is. (#322)
- `src/elements/div.rs` `a11y_click_listeners` and the accessibility block of `Interactivity::paint`:
  an assistive technology's Click on an element with click listeners runs them, as Enter on the
  focused element does (`ClickEvent::Keyboard`). Upstream, Click falls back to a synthetic mouse
  click at the element's position: a button scrolled out of view (the sidebar's "Add network
  location…" in a short window, a Settings button below the fold) couldn't be pressed with a
  screen reader, and the click could land on whatever was drawn there instead. Elements that
  handle Click themselves (`on_a11y_action`) are left alone. (#322)
- `src/elements/div.rs` `StatefulInteractiveElement::a11y_key` and `a11y_parent` (applied in the
  accessibility block of `Interactivity::prepaint`) and `src/window/a11y.rs` `A11yNodeBuilder`
  `name_current`, `move_current_under` and `apply_moves` (run in `finalize`): an element's node
  can be put under a node named earlier in the frame instead of its nearest ancestor's, like
  `aria-owns`. Arke's sidebar draws its folder tree as a flat list of rows, so every row was a
  sibling of the others under the tree, and NVDA, which counts a tree item's level from the tree
  items above it rather than reading its level, read every folder as "level 1". Each row now goes
  under its parent folder's row (`crates/ui/src/a11y.rs` `a11y_tree_row`), with no change to
  layout. (#322)
- `src/platform.rs` `PlatformTextSystem::set_locale` (default: unsupported, returns `false`) and
  `src/text_system.rs` `TextSystem::set_locale`: the app sets the locale text is laid out in, which
  picks locale-specific glyphs and fallback fonts (Han characters in Traditional or Simplified
  Chinese, Japanese or Korean shapes). Upstream always uses the user's locale, so an app whose UI
  language differs from it can't get its language's glyphs without naming fallback fonts. On a
  change, cached line layouts are dropped (the font generation `add_fonts` also bumps) and the
  line wrappers' char width caches are emptied (the pool's entries stay, since handles out of it
  put their cache back under the same key). Arke calls it with `win::text_locale` when the UI
  language is applied (`crates/app/src/lib.rs` `apply_language`).
- `src/elements/surface.rs` `SurfaceSource::SharedTexture`, `SharedTexture` and `surface` (now
  also on Windows), `src/scene.rs` `PaintSurface::texture` and `src/window.rs`
  `Window::paint_shared_texture` (all Windows only): the `surface` element draws a frame of a
  ring of Direct3D 11 textures another process shares through NT handles (BGRA, keyed mutex),
  fitted like an image (`ObjectFit::Contain` letterboxes it). Upstream's surface takes only a
  CoreVideo buffer (macOS). The ring has an id of its own, so textures opened for one ring are
  never used for a later one that reuses a handle value. Which texture holds the frame is an
  atomic (`SharedTexture::current`) read when the scene is presented, not when it is painted, and
  `Window::request_present` (new) presents the last drawn scene again on the next frame without
  rendering any view (`needs_present`, as after a draw, and the platform's frame source woken as
  for a next-frame callback): a video's new frame costs a present, not a render of the window's
  views. gpui-pre-windows draws it (see there). Arke plays Quick Look's videos with it (#37).
- `src/app.rs` `App::hide_cursor_until_mouse_moves`: the platform's own call (GPUI uses it while
  typing), for the app. Quick Look's video in fullscreen hides the pointer with its controls
  (#37).
- `src/platform.rs` `WindowBackgroundAppearance::AcrylicBackdrop`: a third Windows 11 backdrop
  beside `MicaBackdrop` and `MicaAltBackdrop`, applied by gpui-pre-windows (see there). Other
  platforms compare against `Blurred` only, so they treat it like any other non-blurred
  appearance.

The test platform, which only builds with the `test-support` feature:

- `src/platform/test/window.rs`: `TestWindow` keeps the accessibility callbacks `a11y_init` is
  given (upstream it ignores them, so a test window never builds an accessibility tree), and adds
  `simulate_a11y_activation`, `simulate_a11y_deactivation` and `simulate_a11y_action`.
- `src/app/test_context.rs`: `TestAppContext::simulate_window_a11y_activation` and
  `simulate_window_a11y_action`, and `VisualTestContext::simulate_a11y_activation` and
  `simulate_a11y_action`, which run until parked.

- `src/platform/test/window.rs` and `src/app/test_context.rs`: `start_window_move` counts instead
  of panicking, and `TestWindow::window_moves`, `TestAppContext::window_moves` and
  `VisualTestContext::window_moves` read the count.

With them, tests read what a screen reader is given through `Window::debug_a11y_tree_json`
(`crates/app/src/tests/a11y_tree.rs`, #322).

- `src/gestures.rs` `advance_gesture_clock` (test support only) and `now`: the touch recognizer
  reads its own clock, which a test can hold still and move by hand, so a flick's release velocity
  and glide don't depend on how busy the machine is. Without a test moving it, it is the real time.

The `examples`, `tests` and `benches` folders and their
`Cargo.toml` entries are left out. Offered upstream; drop this copy once a gpui-pre has it.

## everything (`third_party/everything/Everything64.dll`)

- License: MIT (voidtools Everything SDK, Copyright (C) 2016 David Carpenter)
- Usage: Loaded dynamically at runtime via `LoadLibraryW` / `GetProcAddress` in
  `crates/platform/src/windows/everything.rs` for whole-PC and local subfolder file search.
- Build integration: `crates/app/build.rs` (`copy_everything_dll`) copies `Everything64.dll` next
  to `arke.exe` in `target/<profile>/` and into test output directories automatically.
