//! GPUI tests: opening a multi-selection hands the files to the shell in one call (#747), and
//! the pure grouping behind it.

use super::*;
use crate::shell::{open_groups, runs_itself};

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

/// The file type's handler, by extension, as the stand-in for the Shell's program lookup.
fn by_extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_string_lossy().to_lowercase())
}

#[test]
fn files_with_one_program_in_one_folder_form_one_group() {
    let groups = open_groups(
        &paths(&[r"C:\v\a.mp4", r"C:\v\b.MP4", r"C:\v\c.mp4"]),
        by_extension,
    );
    assert_eq!(
        groups,
        [paths(&[r"C:\v\a.mp4", r"C:\v\b.MP4", r"C:\v\c.mp4"])]
    );
}

#[test]
fn different_programs_make_different_groups_in_first_seen_order() {
    let groups = open_groups(
        &paths(&[
            r"C:\v\a.mp4",
            r"C:\v\doc.pdf",
            r"C:\v\b.mp4",
            r"C:\v\other.pdf",
        ]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a.mp4", r"C:\v\b.mp4"]),
            paths(&[r"C:\v\doc.pdf", r"C:\v\other.pdf"]),
        ]
    );
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn files_in_different_folders_are_not_grouped() {
    let groups = open_groups(&paths(&[r"C:\v\a.mp4", r"C:\w\b.mp4"]), by_extension);
    assert_eq!(groups, [paths(&[r"C:\v\a.mp4"]), paths(&[r"C:\w\b.mp4"])]);
}

#[test]
fn files_without_a_program_open_alone() {
    let groups = open_groups(
        &paths(&[r"C:\v\a", r"C:\v\b", r"C:\v\c.mp4", r"C:\v\d.mp4"]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a"]),
            paths(&[r"C:\v\b"]),
            paths(&[r"C:\v\c.mp4", r"C:\v\d.mp4"]),
        ]
    );
}

#[test]
fn nothing_gives_no_groups() {
    assert!(open_groups(&[], by_extension).is_empty());
}

#[test]
fn programs_and_shortcuts_are_never_opened_together() {
    for name in [
        r"C:\a\x.exe",
        r"C:\a\x.BAT",
        r"C:\a\x.lnk",
        r"C:\a\x.msi",
        r"C:\a\x.ps1",
        r"C:\a\noextension",
    ] {
        assert!(runs_itself(Path::new(name)), "{name}");
    }
    for name in [r"C:\a\x.mp4", r"C:\a\x.pdf", r"C:\a\x.txt", r"C:\a\x.jpg"] {
        assert!(!runs_itself(Path::new(name)), "{name}");
    }
}

fn three_videos() -> (Arc<FakeFs>, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\v",
        vec![file("a.mp4", 1), file("b.mp4", 1), file("c.mp4", 1)],
    );
    (fs, Arc::new(FakeShell::default()))
}

fn select_three(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    view.update(cx, |v, cx| {
        v.selection
            .select_names(["a.mp4".into(), "b.mp4".into(), "c.mp4".into()]);
        cx.notify();
    });
}

fn the_one_call() -> Vec<PathBuf> {
    paths(&[r"C:\v\a.mp4", r"C:\v\b.mp4", r"C:\v\c.mp4"])
}

/// Menu > Open on three selected files: one call to the shell with all three.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn menu_open_hands_all_selected_files_over_at_once(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));
    select_three(&view, cx);

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::Open);
    wait_shell_in(cx, "opened", || !shell.opened_batches.lock().is_empty());
    assert_eq!(*shell.opened_batches.lock(), [the_one_call()]);
}

/// Enter on three selected files does the same.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_opens_all_selected_files_at_once(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));
    select_three(&view, cx);

    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "opened", || !shell.opened_batches.lock().is_empty());
    assert_eq!(*shell.opened_batches.lock(), [the_one_call()]);
}

/// One file keeps the way it always opened: `open`, with the view's order, no batch.
#[gpui::test]
fn one_file_still_opens_on_its_own(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));

    cx.simulate_keystrokes("down enter");
    wait_shell_in(cx, "opened", || !shell.opened.lock().is_empty());
    assert_eq!(shell.opened.lock().len(), 1);
    assert!(shell.opened_batches.lock().is_empty());
}
