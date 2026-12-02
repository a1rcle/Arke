//! Paths past `MAX_PATH` (#645).
//!
//! The file system takes any path as a `\\?\` path ([`arke_core::path::verbatim`]), but the shell
//! doesn't. Measured in a process that isn't long-path aware, as Arke isn't:
//!
//! - On a drive the shell parses a long path by looking up the 8.3 short names itself, and then
//!   reports items by those (`C:\…\AAAAAA~1\ABCDEF~1.ZIP`): an undo that took them as recorded
//!   would put an item back under its 8.3 name.
//! - On a share it can't parse a long path at all, so the copy engine can't be handed the item,
//!   while the same path in 8.3 form parses.
//! - `ShellExecuteEx` cuts a long path at `MAX_PATH`: `…\abcdefg.zip` is opened as `…\ab`.
//!
//! So what goes to the shell goes in its [`shell_form`], renames and new items past the limit are
//! made here with `\\?\` paths ([`rename`]), and items the engine reports by their 8.3 names are
//! mapped back to the names asked for (`fileops.rs`). Where a volume keeps no 8.3 names (an
//! option of NTFS, often off on data drives and on network servers), a long path has no shorter
//! form and the shell can't be handed it: what fails is reported with the reason.

use std::borrow::Cow;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use arke_core::path::{over_max_path, unverbatim, verbatim};
use windows::Win32::Storage::FileSystem::{GetShortPathNameW, MOVE_FILE_FLAGS, MoveFileExW};
use windows::core::HSTRING;

/// The 8.3 short form of `path`, which must exist; `None` when it has none that differs (8.3
/// names are off on its volume) or can't be read.
pub fn short_form(path: &Path) -> Option<PathBuf> {
    let long = HSTRING::from(verbatim(path).as_os_str());
    let mut buf = vec![0u16; 32_768];
    // SAFETY: `long` is NUL-terminated and buf is writable for its whole length.
    let len = unsafe { GetShortPathNameW(&long, Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let short = unverbatim(&PathBuf::from(OsString::from_wide(&buf[..len])));
    (short.as_os_str().len() < path.as_os_str().len()).then_some(short)
}

/// `path` as the shell can take it: as it is while it fits `MAX_PATH`. Past that, its folder in
/// 8.3 form with the item's own name, so the copy engine and the program that opens it see the
/// real name and extension; when even that is too long, the whole path in 8.3 form. A path with no
/// short enough form comes back as it is. Only a path past the limit costs anything more than
/// counting its length.
pub fn shell_form(path: &Path) -> Cow<'_, Path> {
    if !over_max_path(path) {
        return Cow::Borrowed(path);
    }
    let named = path
        .parent()
        .zip(path.file_name())
        .and_then(|(folder, name)| Some(short_form(folder)?.join(name)))
        .filter(|joined| !over_max_path(joined));
    if let Some(named) = named {
        return Cow::Owned(named);
    }
    match short_form(path) {
        Some(short) if !over_max_path(&short) => Cow::Owned(short),
        _ => Cow::Borrowed(path),
    }
}

/// Renames or moves `from` to `to` on one volume, both taken as `\\?\` paths so neither length
/// nor a name the shell can't handle stops it. Fails rather than replaces, and never copies:
/// `ERROR_ALREADY_EXISTS` when `to` is taken, `ERROR_NOT_SAME_DEVICE` across volumes.
pub fn rename(from: &Path, to: &Path) -> windows::core::Result<()> {
    let (from_w, to_w) = (
        HSTRING::from(verbatim(from).as_os_str()),
        HSTRING::from(verbatim(to).as_os_str()),
    );
    // SAFETY: both strings are NUL-terminated and outlive the call; no flags means no replacing
    // and no copying.
    unsafe { MoveFileExW(&from_w, &to_w, MOVE_FILE_FLAGS(0)) }?;
    let is_dir = std::fs::symlink_metadata(verbatim(to)).is_ok_and(|m| m.is_dir());
    tell_shell(
        if is_dir {
            windows::Win32::UI::Shell::SHCNE_RENAMEFOLDER
        } else {
            windows::Win32::UI::Shell::SHCNE_RENAMEITEM
        },
        from,
        Some(to),
    );
    Ok(())
}

/// Makes the folder (or with `folder` false, the empty file) `path`, as a `\\?\` path. Fails if
/// the name is taken.
pub fn create(path: &Path, folder: bool) -> std::io::Result<()> {
    let at = verbatim(path);
    if folder {
        std::fs::create_dir(&at)?;
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&at)?;
    }
    tell_shell(
        if folder {
            windows::Win32::UI::Shell::SHCNE_MKDIR
        } else {
            windows::Win32::UI::Shell::SHCNE_CREATE
        },
        path,
        None,
    );
    Ok(())
}

/// Tells Explorer windows and the desktop about a change made without the shell, by the paths'
/// shell forms (it takes nothing longer).
fn tell_shell(event: windows::Win32::UI::Shell::SHCNE_ID, path: &Path, new: Option<&Path>) {
    use arke_core::wide;
    use windows::Win32::UI::Shell::{SHCNF_FLUSHNOWAIT, SHCNF_PATHW, SHChangeNotify};
    // After a rename the old path is gone, so only its folder has a short form.
    let first = wide(shell_form(path).as_os_str());
    let second = new.map(|p| wide(shell_form(p).as_os_str()));
    // SAFETY: NUL-terminated paths that outlive the call.
    unsafe {
        SHChangeNotify(
            event,
            SHCNF_PATHW | SHCNF_FLUSHNOWAIT,
            Some(first.as_ptr().cast()),
            second.as_ref().map(|p| p.as_ptr().cast()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A folder under %TEMP% whose path inside goes past `MAX_PATH`: `deep` is two levels of
    /// long names below it. Deleted afterwards; only it is ever touched.
    struct Deep {
        _root: tempfile::TempDir,
        deep: PathBuf,
    }

    impl Deep {
        fn new(tag: &str) -> Self {
            let root = crate::windows::long_tempdir(&format!("arke-longpath-{tag}-"));
            let deep = root
                .path()
                .join("a".repeat(arke_core::path::NAME_MAX))
                .join("b".repeat(100));
            fs::create_dir_all(verbatim(&deep)).unwrap();
            Self { _root: root, deep }
        }
    }

    impl Drop for Deep {
        fn drop(&mut self) {
            // TempDir's own removal doesn't take paths this long.
            if let Some(top) = self.deep.parent() {
                let _ = fs::remove_dir_all(verbatim(top));
            }
        }
    }

    /// A short path is handed over as it is; a long one in a form shorter than `MAX_PATH` that
    /// keeps the item's own name and reaches the same file, when its volume keeps 8.3 names.
    #[test]
    fn long_paths_get_a_form_the_shell_takes() {
        let short = Path::new(r"C:\Windows\notepad.exe");
        assert!(matches!(shell_form(short), Cow::Borrowed(_)));
        let deep = Deep::new("form");
        let file = deep.deep.join("abcdefg.zip");
        fs::write(verbatim(&file), "zip").unwrap();
        assert!(over_max_path(&file));
        let form = shell_form(&file);
        if short_form(&deep.deep).is_none() {
            // 8.3 names are off on this volume: nothing shorter to hand over.
            assert_eq!(&*form, file.as_path());
            return;
        }
        assert!(!over_max_path(&form), "{}", form.display());
        assert_eq!(form.file_name(), file.file_name(), "the real name stays");
        assert_eq!(fs::read_to_string(&*form).unwrap(), "zip");
        // A name too long to join the short folder: the whole path in 8.3 form.
        let long_name = deep.deep.join(format!("{}.docx", "n".repeat(240)));
        fs::write(verbatim(&long_name), "doc").unwrap();
        let form = shell_form(&long_name);
        assert!(!over_max_path(&form), "{}", form.display());
        assert_eq!(fs::read_to_string(&*form).unwrap(), "doc");
    }

    /// Renames and new items past `MAX_PATH` are made, nothing taken is replaced, and a name
    /// longer than any folder can hold fails as the file system refuses it.
    #[test]
    fn renames_and_new_items_past_the_limit() {
        let deep = Deep::new("rename");
        let file = deep.deep.join("abcdefg.zip");
        fs::write(verbatim(&file), "zip").unwrap();
        let renamed = deep.deep.join("a.zip");
        rename(&file, &renamed).unwrap();
        assert_eq!(fs::read_to_string(verbatim(&renamed)).unwrap(), "zip");
        assert!(fs::symlink_metadata(verbatim(&file)).is_err());
        // Taken: refused, and what is there stays.
        fs::write(verbatim(&file), "other").unwrap();
        let taken = rename(&renamed, &file).unwrap_err();
        assert_eq!(
            arke_core::failure::from_hresult(taken.code().0),
            arke_core::failure::FailReason::NameTaken
        );
        assert_eq!(fs::read_to_string(verbatim(&file)).unwrap(), "other");

        let folder = deep.deep.join("c".repeat(arke_core::path::NAME_MAX));
        create(&folder, true).unwrap();
        assert!(fs::metadata(verbatim(&folder)).unwrap().is_dir());
        let empty = folder.join("new.txt");
        create(&empty, false).unwrap();
        assert_eq!(fs::metadata(verbatim(&empty)).unwrap().len(), 0);
        assert!(create(&empty, false).is_err(), "never replaced");
        let too_long = deep.deep.join("d".repeat(arke_core::path::NAME_MAX + 1));
        assert!(create(&too_long, true).is_err());
        assert!(fs::symlink_metadata(verbatim(&too_long)).is_err());
    }
}
