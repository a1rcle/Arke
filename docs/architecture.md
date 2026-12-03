# Architecture

How the workspace is split, which way the crates depend on each other, and the rules that keep
it that way. [CONTRIBUTING.md](../CONTRIBUTING.md) has the ground rules for the code itself, and
[design.md](design.md) the design rules: which token, component and motion goes with which role.

## Crates

| Crate | What it holds | Depends on |
| --- | --- | --- |
| `arke-formats` | File formats Arke reads: Office Open XML, Markdown, EXIF, text encodings, highlighting, design files' thumbnails | nothing of Arke |
| `arke-notes` | The changeset format and the changelogs (app and xtask) | nothing of Arke |
| `arke-core` | The directory model, sorting, filtering, the index, archives, `wide()` | formats |
| `arke-remote` | SFTP, WebDAV and phones behind the `Fs` trait | core |
| `arke-ui` | The design system and GPUI widgets: theme, icons, motion, text input, popups | core |
| `arke-platform` | What the app asks of the operating system, behind neutral types | core, remote |
| `arke-indexd` | The optional search service (NTFS MFT and USN journal) | core |
| `arke-app` | The app: windows, tabs, panes, settings, and the glue to the platform layer | all of the above |

`arke-app` is a library (`arke_app`); `arke.exe` is a `main.rs` that calls `arke_app::run`, so
tests and benchmarks use the same code.

Dependencies only point down the table. Nothing depends on `arke-app`, and only `arke-app` and
`arke-ui` depend on GPUI. Cargo enforces both: a crate can't name what it doesn't depend on.

GPUI and its Windows platform are patched copies of the crates.io packages in `third_party/`;
the changes are kept as patch files there, and `cargo xtask gpui-patches check` compares the
copies with them ([third_party/README.md](../third_party/README.md)).

## The platform layer

Everything that calls the operating system lives in `arke-platform`, one module per system
(`arke_platform::windows`; Linux and macOS get theirs beside it). Its root modules (`types`,
`error`, `paths`, `http`, `takeover`, `tray`, `menu_handler`) hold the neutral types every
system shares.

The app sees the platform through `crates/app/src/platform.rs`:

- `crate::shell::Shell`, the trait for everything tests replace with a fake (file operations,
  menus, places, icons...). `SystemShell` is the real one; its implementation is glue in
  `crates/app/src/platform/windows.rs`, because it combines the platform with app state.
- `platform::sys`, plain functions for system queries tests don't replace, with the same
  signatures on every system.
- Facades (`takeover`, `tray`, `http`, `context_menu`) for the larger pieces.

When the platform needs something of the app (a setting, translated words, the version), the app
passes it in. The text users see for a platform error is the app's: `PlatformError` converts to
`ShellError`, whose messages are in the app's locales.

Code that only exists on Windows by nature (the uninstaller, the legacy tools) is declared under
`#[cfg(windows)]` and may call `arke_platform::windows` directly. Everything else goes through the
facades, so a port adds modules instead of editing shared code.

## Shared helpers

Use these instead of writing another copy:

- `arke_core::wide(s)`: a NUL-terminated UTF-16 string for the Windows API.
- `arke_platform::spawn_thread(name, f)`: a named background thread whose spawn failure is logged.
- `arke_platform::paths`: Arke's folders under `%APPDATA%` and `%LOCALAPPDATA%`.

## Components

`arke_ui::components` holds the controls every page draws the same way: `Button` (outlined,
accent, quiet, subtle, danger; row and dialog sizes), `IconButton` (20, 24, 26 and 32 px),
`Toggle` (a toolbar button that stays pressed), `Switch`, `Checkbox`, `Link`, `Card` (a settings
or Properties card), `MenuRow`, `Dropdown` with its `DropdownOption`s (the list a select opens),
`Dialog` (the veil and the panel, with Tab kept inside and its fade in and out) and its
`DialogButtons`, `Segmented` (a segmented control's track, with `segment` for each choice) and
`Keycap`, plus the frames text boxes sit in (`field_frame`, `search_frame`). What each looks like
and when to use it is in [design.md](design.md). Each is a GPUI `RenderOnce` built from explicit inputs (its text, icon, state and
handlers): it reads no app state or settings, takes its sizes and colors from the theme, and
reports its role, name and state to screen readers. New UI uses them instead of writing a local
copy; when a control needs a look none of them has, add it as a variant there. `into_div()` hands
back the drawn `div` for what only the app adds (a tooltip below a toolbar button, the toolbar's
keys).

Their states come from the theme's state tokens, never from opacity: under Mica and Acrylic a
faded control lets the desktop show through. A filled control takes `accent_hover` and
`accent_pressed` (or the danger color's) and turns `fill_disabled` with `text_on_disabled` when
it can't be used; the others take `wash` under the pointer and `wash_strong` while pressed, and
`text_disabled` when they can't be used. A control with the keyboard focus shows `focus_ring`.

## Rendering

- `render` draws. It doesn't talk to the system, write files, or build a copy of the state only
  to compare it with the last frame's. To find out whether something changed, compare a revision
  counter (`Selection::revision`, the listing's generation and version) or the fields in place.
- State that a view shows is changed through methods that call `cx.notify()`.
- Lists that can be long are shared (`Arc<[T]>`, `Rc<[T]>`) or borrowed, not cloned per frame.

## What checks this

- **Cargo:** the dependency direction above.
- **Lints** (workspace `Cargo.toml`, `clippy.toml`): every `unsafe` block does one operation and
  has a `// SAFETY:` comment; modules are `foo.rs` beside `foo/` (no `mod.rs`); std's locks are
  disallowed in favor of `parking_lot`.
- **Source checks** (`crates/app/src/tests/source_checks.rs`): shared app code names neither the
  `windows` crate nor `platform::windows`; no `#[path]`; no other copy of `wide()`; nothing starts
  PowerShell but "Open in Terminal"; UI text comes from the locales; colors and sizes come from
  the theme; controls come from the components (a function named like a control draws one, or
  is on the list of those that stay local, with its reason); no source names one particular
  third-party program.
- **CI:** the portable crates (`arke-core`, `arke-formats`, `arke-notes`, `arke-remote`,
  `arke-platform`) are also checked on Linux, so Windows-only code can't slip into them unnoticed.
