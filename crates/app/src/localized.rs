//! Folders' localized names (#370) and custom icons (#274): what File Explorer shows for a folder
//! whose `desktop.ini` names it, such as the user folder's Desktop, Documents and Downloads in a
//! language other than English (`LocalizedResourceName=@%SystemRoot%\system32\shell32.dll,-21769`),
//! or gives it an icon (`IconResource=cover.ico,0`). Windows reads `desktop.ini` only for folders
//! with the read-only or system attribute, and so does Arke. Icons are only read: Arke never
//! writes a `desktop.ini` for one.

use std::path::{Path, PathBuf};

/// Windows `FILE_ATTRIBUTE_READONLY` and `FILE_ATTRIBUTE_SYSTEM`: a folder with either may have a
/// `desktop.ini` Windows reads.
const MARKED: u32 = 0x1 | 0x4;

/// Whether Windows would read the `desktop.ini` of a folder with these attributes.
pub(crate) const fn may_have_name(attributes: u32) -> bool {
    attributes & MARKED != 0
}

/// A `desktop.ini` is a few hundred bytes; anything far larger isn't one Windows wrote.
const MAX_INI: u64 = 64 * 1024;

/// The localized name of the folder `dir`, from its `desktop.ini`; `None` without one. Reads the
/// disk: background thread.
pub(crate) fn read(fs: &dyn arke_core::Fs, dir: &Path) -> Option<String> {
    let bytes = fs.read(&dir.join("desktop.ini"), MAX_INI).ok()?;
    let value = name_in(&decode(&bytes, ANSI).0)?;
    let name = resolve(&value);
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// A folder's custom icon as its `desktop.ini` names it: the file as written (relative to the
/// folder, environment variables unexpanded) and the index in it (negative: a resource id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IconSpec {
    pub(crate) file: String,
    pub(crate) index: i32,
}

/// The custom icon the `desktop.ini` of the folder `dir` names; `None` without one. Reads the
/// disk: background thread.
pub(crate) fn read_icon(fs: &dyn arke_core::Fs, dir: &Path) -> Option<IconSpec> {
    let bytes = fs.read(&dir.join("desktop.ini"), MAX_INI).ok()?;
    icon_in(&decode(&bytes, ANSI).0)
}

/// The icon file of `spec_file` for the folder `dir`: environment variables expanded by `expand`
/// (`%SystemRoot%`), and a relative name taken from the folder, as Windows does.
pub(crate) fn icon_file(dir: &Path, spec_file: &str, expand: impl Fn(&str) -> String) -> PathBuf {
    let expanded = expand(spec_file);
    let file = Path::new(expanded.trim());
    if file.is_absolute() {
        file.to_path_buf()
    } else {
        dir.join(file)
    }
}

/// Whether `file` and `index` are an icon Windows itself gives the folders it makes (Documents,
/// Downloads, Music...: a resource id, negative, in a library under the Windows folder `windows`).
/// Those keep Arke's own icons; an icon the user picked, even from a Windows library (a positive
/// index, as the Change Icon dialog writes it), is shown.
pub(crate) fn is_windows_default(file: &Path, index: i32, windows: &Path) -> bool {
    let windows = windows
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_lowercase();
    if index >= 0 || windows.is_empty() {
        return false;
    }
    let file = file.to_string_lossy().to_lowercase();
    file.strip_prefix(&windows)
        .is_some_and(|rest| rest.starts_with('\\'))
}

/// The icon named in the `[.ShellClassInfo]` section: `IconResource=file,index`, else the older
/// `IconFile=file` with `IconIndex=index`. The file may be quoted.
fn icon_in(ini: &str) -> Option<IconSpec> {
    let mut in_section = false;
    let (mut resource, mut file, mut index) = (None, None, None);
    for line in ini.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = section.trim().eq_ignore_ascii_case(".ShellClassInfo");
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| in_section) else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key.eq_ignore_ascii_case("IconResource") {
            resource.get_or_insert(value);
        } else if key.eq_ignore_ascii_case("IconFile") {
            file.get_or_insert(value);
        } else if key.eq_ignore_ascii_case("IconIndex") {
            index.get_or_insert(value);
        }
    }
    let unquote = |s: &str| s.trim().trim_matches('"').trim().to_owned();
    let spec = if let Some(resource) = resource {
        // The index follows the last comma, when what follows it is a number.
        let (name, index) = resource
            .rsplit_once(',')
            .and_then(|(name, n)| Some((name, n.trim().parse::<i32>().ok()?)))
            .unwrap_or((resource, 0));
        IconSpec {
            file: unquote(name),
            index,
        }
    } else {
        IconSpec {
            file: unquote(file?),
            index: index.and_then(|i| i.parse().ok()).unwrap_or(0),
        }
    };
    (!spec.file.is_empty()).then_some(spec)
}

/// Renames the folder `dir` as File Explorer does when its name comes from `desktop.ini`: the
/// folder keeps its own name (programs find Documents by it) and `LocalizedResourceName` becomes
/// `name`; the rest of the file stays, in the encoding it was in. Writes the disk: background
/// thread.
pub(crate) fn write_name(dir: &Path, name: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let path = dir.join("desktop.ini");
    let (text, encoding) = std::fs::read(&path)
        .map_or_else(|_| (String::new(), Encoding::Utf16), |b| decode(&b, ANSI));
    let bytes = encode(&with_name(&text, name), encoding);
    // Opened for writing, not created anew: Windows refuses to replace a hidden system file.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&path)?;
    file.write_all(&bytes)
}

/// `ini` with `LocalizedResourceName` in `[.ShellClassInfo]` set to `name` (the section added if
/// it isn't there).
fn with_name(ini: &str, name: &str) -> String {
    let line = format!("LocalizedResourceName={name}");
    let mut out: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut section_seen = false;
    let mut done = false;
    for raw in ini.lines() {
        let trimmed = raw.trim();
        if let Some(section) = trimmed.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if in_section && !done {
                out.push(line.clone());
                done = true;
            }
            in_section = section.trim().eq_ignore_ascii_case(".ShellClassInfo");
            section_seen |= in_section;
            out.push(raw.to_owned());
            continue;
        }
        if in_section
            && let Some((key, _)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("LocalizedResourceName")
        {
            if !done {
                out.push(line.clone());
                done = true;
            }
            continue;
        }
        out.push(raw.to_owned());
    }
    if !done {
        if !section_seen {
            out.push("[.ShellClassInfo]".to_owned());
        }
        out.push(line);
    }
    let mut text = out.join("\r\n");
    text.push_str("\r\n");
    text
}

/// The ANSI code page: the system's (`CP_ACP`), which is how Windows reads a `desktop.ini` with no
/// byte order mark. Tests pass a fixed one.
const ANSI: u32 = 0;

/// How a `desktop.ini` was written, so a rename writes it back the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// UTF-16 with a byte order mark: what Windows writes.
    Utf16,
    /// UTF-8 with a byte order mark.
    Utf8Bom,
    /// UTF-8 with no byte order mark (some tools write it).
    Utf8,
    /// No byte order mark and not UTF-8: an ANSI code page (older files, other programs': GBK,
    /// Big5, Shift-JIS). Plain ASCII is this too.
    Ansi(u32),
}

/// `desktop.ini` as text, and how it was encoded. With no byte order mark it is UTF-8 when the
/// bytes are valid UTF-8 (and not plain ASCII), otherwise code page `ansi`.
fn decode(bytes: &[u8], ansi: u32) -> (String, Encoding) {
    match bytes {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect();
            (String::from_utf16_lossy(&units), Encoding::Utf16)
        }
        [0xEF, 0xBB, 0xBF, rest @ ..] => (
            String::from_utf8_lossy(rest).into_owned(),
            Encoding::Utf8Bom,
        ),
        _ if !bytes.is_ascii() && std::str::from_utf8(bytes).is_ok() => {
            (String::from_utf8_lossy(bytes).into_owned(), Encoding::Utf8)
        }
        _ => (ansi::decode(bytes, ansi), Encoding::Ansi(ansi)),
    }
}

/// `text` written as `encoding`. A name the ANSI code page can't hold makes the file UTF-16 (what
/// Windows itself writes) rather than turning those characters into question marks.
fn encode(text: &str, encoding: Encoding) -> Vec<u8> {
    let utf16 = || {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    };
    match encoding {
        Encoding::Utf16 => utf16(),
        Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Ansi(page) => ansi::encode(text, page).unwrap_or_else(utf16),
    }
}

#[cfg(windows)]
mod ansi {
    // The system's own code page conversions.
    pub(super) use crate::platform::sys::{decode_code_page as decode, encode_code_page as encode};
}

#[cfg(not(windows))]
mod ansi {
    pub(super) fn decode(bytes: &[u8], _: u32) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    pub(super) fn encode(text: &str, _: u32) -> Option<Vec<u8>> {
        text.is_ascii().then(|| text.as_bytes().to_vec())
    }
}

/// `LocalizedResourceName` in the `[.ShellClassInfo]` section.
fn name_in(ini: &str) -> Option<String> {
    let mut in_section = false;
    for line in ini.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = section.trim().eq_ignore_ascii_case(".ShellClassInfo");
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("LocalizedResourceName")
        {
            let value = value.trim();
            return (!value.is_empty()).then(|| value.to_owned());
        }
    }
    None
}

/// `@file.dll,-123` read from the file's string table (environment variables expanded); any
/// other value is the name itself.
#[cfg(windows)]
fn resolve(value: &str) -> String {
    crate::platform::sys::resolve_indirect_string(value)
}

#[cfg(not(windows))]
fn resolve(value: &str) -> String {
    if value.starts_with('@') {
        String::new()
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_read_from_the_shell_class_info_section() {
        let ini = "[ViewState]\r\nLocalizedResourceName=no\r\n[.ShellClassInfo]\r\nIconResource=x\r\n localizedresourcename = 文件 \r\n";
        assert_eq!(name_in(ini).as_deref(), Some("文件"));
        assert_eq!(name_in("[.ShellClassInfo]\r\nIconResource=x\r\n"), None);
        assert_eq!(
            name_in("[.ShellClassInfo]\r\nLocalizedResourceName=\r\n"),
            None
        );
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with what parsing returns"
    )]
    fn spec(file: &str, index: i32) -> Option<IconSpec> {
        Some(IconSpec {
            file: file.to_owned(),
            index,
        })
    }

    /// `IconResource` (quoted or not, with or without an index) wins over the older
    /// `IconFile`/`IconIndex`; only the `[.ShellClassInfo]` section counts.
    #[test]
    fn the_icon_is_read_from_the_shell_class_info_section() {
        assert_eq!(
            icon_in("[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n"),
            spec("cover.ico", 0)
        );
        assert_eq!(
            icon_in(
                "[.ShellClassInfo]\r\niconresource = \"C:\\Icons\\a, b.ico\" , 2\r\nIconFile=x.ico\r\n"
            ),
            spec(r"C:\Icons\a, b.ico", 2)
        );
        assert_eq!(
            icon_in(
                "[.ShellClassInfo]\r\nIconResource=%SystemRoot%\\system32\\imageres.dll,-184\r\n"
            ),
            spec(r"%SystemRoot%\system32\imageres.dll", -184)
        );
        assert_eq!(
            icon_in("[.ShellClassInfo]\r\nIconResource=cover.ico\r\n"),
            spec("cover.ico", 0),
            "no index"
        );
        assert_eq!(
            icon_in("[.ShellClassInfo]\r\nIconIndex=3\r\nIconFile=app.exe\r\n"),
            spec("app.exe", 3)
        );
        assert_eq!(icon_in("[ViewState]\r\nIconResource=cover.ico,0\r\n"), None);
        assert_eq!(icon_in("[.ShellClassInfo]\r\nIconResource=\r\n"), None);
        assert_eq!(
            icon_in("[.ShellClassInfo]\r\nLocalizedResourceName=Docs\r\n"),
            None
        );
    }

    /// A relative icon file is the folder's; variables are expanded; an absolute one stays.
    #[cfg(windows)]
    #[test]
    fn icon_files_are_found_where_windows_looks() {
        let dir = Path::new(r"D:\Art\Covers");
        let expand = |s: &str| s.replace("%SystemRoot%", r"C:\Windows");
        assert_eq!(
            icon_file(dir, "cover.ico", expand),
            PathBuf::from(r"D:\Art\Covers\cover.ico")
        );
        assert_eq!(
            icon_file(dir, r"..\shared\a.ico", expand),
            PathBuf::from(r"D:\Art\Covers\..\shared\a.ico")
        );
        assert_eq!(
            icon_file(dir, r"%SystemRoot%\system32\shell32.dll", expand),
            PathBuf::from(r"C:\Windows\system32\shell32.dll")
        );
        assert_eq!(
            icon_file(dir, r"E:\icons\b.ico", expand),
            PathBuf::from(r"E:\icons\b.ico")
        );
    }

    /// The icons Windows gives its own folders (a resource id in a library of its own) are told
    /// apart from icons the user picked.
    #[test]
    fn windows_own_folder_icons_are_told_apart() {
        let windows = Path::new(r"C:\WINDOWS");
        let imageres = Path::new(r"C:\Windows\System32\imageres.dll");
        assert!(is_windows_default(imageres, -184, windows));
        assert!(
            !is_windows_default(imageres, 184, windows),
            "picked in Change Icon"
        );
        assert!(!is_windows_default(
            Path::new(r"D:\Art\cover.ico"),
            -1,
            windows
        ));
        assert!(!is_windows_default(
            Path::new(r"C:\WindowsApps\x.dll"),
            -1,
            windows
        ));
        assert!(!is_windows_default(imageres, -184, Path::new("")));
    }

    #[test]
    fn utf16_and_utf8_files_are_read() {
        let text = "[.ShellClassInfo]\r\nLocalizedResourceName=下载\r\n";
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(name_in(&decode(&utf16, ANSI).0).as_deref(), Some("下载"));
        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend(text.as_bytes());
        assert_eq!(name_in(&decode(&utf8, ANSI).0).as_deref(), Some("下载"));
        assert_eq!(
            decode(text.as_bytes(), ANSI),
            (text.to_owned(), Encoding::Utf8),
            "UTF-8 with no byte order mark"
        );
    }

    /// An older or another program's `desktop.ini` in an ANSI code page (GBK here, code page 936
    /// whatever the system's is) reads right, and a rename writes it back in that code page; a
    /// name the code page can't hold makes the file UTF-16 instead of question marks.
    #[cfg(windows)]
    #[test]
    fn ansi_files_are_read_and_written_in_their_code_page() {
        const GBK: u32 = 936;
        // 下载 in GBK.
        let ini = b"[.ShellClassInfo]\r\nLocalizedResourceName=\xCF\xC2\xD4\xD8\r\n";
        let (text, encoding) = decode(ini, GBK);
        assert_eq!(encoding, Encoding::Ansi(GBK));
        assert_eq!(name_in(&text).as_deref(), Some("下载"));
        // 文件 in GBK.
        assert_eq!(
            encode(&with_name(&text, "文件"), encoding),
            b"[.ShellClassInfo]\r\nLocalizedResourceName=\xCE\xC4\xBC\xFE\r\n"
        );
        let emoji = encode(&with_name(&text, "文件\u{1F642}"), encoding);
        assert_eq!(emoji[..2], [0xFF, 0xFE]);
        assert_eq!(
            name_in(&decode(&emoji, GBK).0).as_deref(),
            Some("文件\u{1F642}")
        );
        // Plain ASCII counts as ANSI: a rename keeps it a byte per character.
        let (ascii, encoding) = decode(b"[.ShellClassInfo]\r\n", GBK);
        assert_eq!(encoding, Encoding::Ansi(GBK));
        assert_eq!(
            encode(&with_name(&ascii, "Docs"), encoding),
            b"[.ShellClassInfo]\r\nLocalizedResourceName=Docs\r\n"
        );
    }

    #[test]
    fn a_new_name_replaces_the_old_one_and_keeps_the_rest() {
        let ini = "[.ShellClassInfo]\r\nLocalizedResourceName=@shell32.dll,-21770\r\nIconResource=x,1\r\n[ViewState]\r\nMode=\r\n";
        assert_eq!(
            with_name(ini, "報告"),
            "[.ShellClassInfo]\r\nLocalizedResourceName=報告\r\nIconResource=x,1\r\n[ViewState]\r\nMode=\r\n"
        );
        assert_eq!(
            with_name("[.ShellClassInfo]\r\nIconResource=x,1\r\n", "A"),
            "[.ShellClassInfo]\r\nIconResource=x,1\r\nLocalizedResourceName=A\r\n"
        );
        assert_eq!(
            with_name("", "A"),
            "[.ShellClassInfo]\r\nLocalizedResourceName=A\r\n"
        );
        assert_eq!(name_in(&with_name(ini, "報告")).as_deref(), Some("報告"));
    }

    #[test]
    fn only_marked_folders_are_read() {
        assert!(may_have_name(0x1 | 0x10));
        assert!(may_have_name(0x4 | 0x10));
        assert!(!may_have_name(0x10));
    }

    /// A real `desktop.ini` with a plain name and one with a resource string Windows has
    /// (shell32's "Documents"), both read from a temporary folder.
    #[cfg(windows)]
    #[test]
    fn a_folder_s_name_is_read_from_its_desktop_ini() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let root = tmp_dir.path().to_path_buf();
        let write = |name: &str, value: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let text = format!("[.ShellClassInfo]\r\nLocalizedResourceName={value}\r\n");
            let mut bytes = vec![0xFF, 0xFE];
            bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            std::fs::write(dir.join("desktop.ini"), bytes).unwrap();
            dir
        };
        let plain = write("Plain", "我的資料");
        let docs = write("Docs", r"@%SystemRoot%\system32\shell32.dll,-21770");
        let fs = arke_core::RealFs;
        assert_eq!(read(&fs, &plain).as_deref(), Some("我的資料"));
        let docs_name = read(&fs, &docs);
        assert!(
            docs_name.as_deref().is_some_and(|n| !n.starts_with('@')),
            "{docs_name:?}"
        );
        assert_eq!(read(&fs, &root), None, "no desktop.ini");
        // Renamed: hidden and system as Windows keeps it, rewritten in place.
        let ini = plain.join("desktop.ini");
        let hide = |on: bool| {
            let flag = if on { "+" } else { "-" };
            std::process::Command::new("attrib")
                .args([
                    format!("{flag}h"),
                    format!("{flag}s"),
                    ini.display().to_string(),
                ])
                .status()
                .unwrap();
        };
        hide(true);
        write_name(&plain, "新名字").unwrap();
        assert_eq!(read(&fs, &plain).as_deref(), Some("新名字"));
        assert!(plain.exists(), "the folder keeps its own name");
        hide(false);
    }
}
