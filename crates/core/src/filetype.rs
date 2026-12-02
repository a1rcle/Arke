//! Classifies files by extension: which theme icon to use, whether to ask the system
//! for an icon, whether a thumbnail is possible.
//!
//! Third-party shell extensions are never loaded. Icons come from the built-in theme
//! (extension only); only `.exe`, `.lnk` and `.ico`, whose icon is their content, ask the system
//! about the file, and types the theme doesn't know ask it about the type ([`wants_type_icon`]).

use crate::entry::{Entry, EntryKind};

/// Coarse file category for icons, thumbnails and the type column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// Folder, or link to a folder.
    Folder,
    /// Raster or vector image, including camera RAW and PSD.
    Image,
    /// Video container.
    Video,
    /// Audio file.
    Audio,
    /// Compressed archive (not all are extractable; see [`crate::archive`]).
    Archive,
    /// Source code, markup or config file.
    Code,
    /// Plain or lightly formatted text.
    Text,
    /// PDF document.
    Pdf,
    /// Word processor document.
    Document,
    /// Spreadsheet.
    Spreadsheet,
    /// Slide deck.
    Presentation,
    /// Program, installer or library.
    Executable,
    /// `.lnk` or `.url` shortcut.
    Shortcut,
    /// Font file.
    Font,
    /// Disk or virtual drive image.
    DiskImage,
    /// Unknown extension.
    Other,
}

/// Category of an entry: [`FileKind::Folder`] for folder-like entries, else by extension.
pub fn file_kind(entry: &Entry) -> FileKind {
    if matches!(
        entry.kind,
        EntryKind::Dir | EntryKind::Link { is_dir: true }
    ) {
        return FileKind::Folder;
    }
    kind_for_extension(entry.extension())
}

/// Category for a lowercase extension without the dot.
pub fn kind_for_extension(ext: &str) -> FileKind {
    match ext {
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico"
        | "svg" | "heic" | "heif" | "avif" | "raw" | "cr2" | "nef" | "arw" | "dng" | "psd" => {
            FileKind::Image
        }
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg" => {
            FileKind::Video
        }
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" => FileKind::Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" => {
            FileKind::Archive
        }
        "rs" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "java" | "kt" | "go" | "py" | "rb"
        | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "vue" | "svelte" | "html" | "htm"
        | "css" | "scss" | "less" | "json" | "jsonc" | "toml" | "yaml" | "yml" | "xml" | "sql"
        | "sh" | "bash" | "ps1" | "psm1" | "bat" | "cmd" | "lua" | "php" | "swift" | "dart"
        | "zig" | "proto" | "graphql" | "ini" | "cfg" | "conf" | "lock" => FileKind::Code,
        "txt" | "log" | "md" | "markdown" | "rst" | "csv" | "tsv" | "rtf" | "nfo" => FileKind::Text,
        "pdf" => FileKind::Pdf,
        "doc" | "docx" | "odt" | "pages" => FileKind::Document,
        "xls" | "xlsx" | "xlsm" | "ods" | "numbers" => FileKind::Spreadsheet,
        "ppt" | "pptx" | "odp" | "key" => FileKind::Presentation,
        "exe" | "msi" | "dll" | "sys" | "com" | "appx" | "msix" => FileKind::Executable,
        "lnk" | "url" => FileKind::Shortcut,
        "ttf" | "otf" | "woff" | "woff2" | "ttc" => FileKind::Font,
        "iso" | "img" | "vhd" | "vhdx" | "dmg" => FileKind::DiskImage,
        _ => FileKind::Other,
    }
}

/// Longest extension [`ext_lowercase`] keeps. The ones [`kind_for_extension`] and
/// [`crate::dirsize::Category::of_extension`] know are at most 8 bytes.
pub(crate) const EXT_MAX: usize = 16;

/// `ext` in ASCII lowercase, written into `buf` instead of a new `String`: searches with a
/// `type:` filter and indexed size counts do this once per item. An extension longer than
/// [`EXT_MAX`] comes back empty, which is of no known kind either.
pub(crate) fn ext_lowercase<'a>(ext: &str, buf: &'a mut [u8; EXT_MAX]) -> &'a str {
    let Some(out) = buf.get_mut(..ext.len()) else {
        return "";
    };
    out.copy_from_slice(ext.as_bytes());
    out.make_ascii_lowercase();
    // Lowercasing ASCII bytes keeps UTF-8 valid, so this never falls back.
    std::str::from_utf8(out).unwrap_or("")
}

/// Only these ask the system for an icon (for apps, shortcuts and icon files the icon is the
/// content).
pub fn wants_system_icon(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && matches!(entry.extension(), "exe" | "lnk" | "ico")
}

/// Files of a type the theme has no icon for (CAD drawings, project files, anything not in
/// [`kind_for_extension`]) get the icon Windows has for the type, from the program registered
/// for it, as in File Explorer. Looked up by extension only, so it reads nothing (cloud
/// placeholders and network files included).
pub fn wants_type_icon(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.extension().is_empty()
        && !wants_system_icon(entry)
        && kind_for_extension(entry.extension()) == FileKind::Other
}

/// Whether a type's registered `DefaultIcon` is the file itself (`%1`, possibly quoted): every
/// file has its own icon, so the one Windows gives for the extension alone is the blank document
/// and the icon has to be asked for per file, as for `.ico`.
pub fn default_icon_is_the_file(default_icon: &str) -> bool {
    default_icon.trim().trim_matches('"') == "%1"
}

/// Size limit for thumbnail sources. Larger images take too long and too much memory to
/// decode, so they get the type icon.
pub const MAX_THUMBNAIL_SOURCE: u64 = 64 * 1024 * 1024;

/// Videos get Windows' thumbnail (a frame), asked for in a separate process. Not cloud
/// placeholders: making one reads the file, which would download it.
pub fn can_video_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && kind_for_extension(entry.extension()) == FileKind::Video
}

/// Audio files get the cover art they hold as their thumbnail, from Windows like a video's frame
/// (in the same separate process); one without cover art keeps its icon. Not cloud placeholders:
/// reading the cover would download the file.
pub fn can_audio_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && kind_for_extension(entry.extension()) == FileKind::Audio
}

/// A design file that carries a picture of itself (#365), read by `arke_core::design` without
/// asking Windows' thumbnail handlers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DesignFile {
    /// Photoshop (`.psd`, `.psb`): the thumbnail among its image resources.
    Photoshop,
    /// Illustrator (`.ai`): the thumbnail in its XMP metadata.
    Illustrator,
}

/// Which design file a lowercase extension is, if it is one that carries a thumbnail.
pub fn design_file(ext: &str) -> Option<DesignFile> {
    match ext {
        "psd" | "psb" => Some(DesignFile::Photoshop),
        "ai" => Some(DesignFile::Illustrator),
        _ => None,
    }
}

/// Design files get the thumbnail they carry: only the part of the file that holds it is read, so
/// there is no size limit. Not cloud placeholders: reading would download the file.
pub fn can_design_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && design_file(entry.extension()).is_some()
}

/// Largest PDF whose first page is rendered as a thumbnail. Windows' renderer reads the page tree
/// and the first page only, but a huge scan still takes long to open, so it keeps its type icon.
pub const MAX_PDF_THUMBNAIL_SOURCE: u64 = 256 * 1024 * 1024;

/// PDFs get their first page as the thumbnail, rendered by Windows. Not cloud placeholders:
/// rendering reads the file, which would download it.
pub fn can_pdf_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.size <= MAX_PDF_THUMBNAIL_SOURCE
        && entry.extension() == "pdf"
}

/// Formats we can decode in Rust for thumbnails (`.ico` uses the system icon).
pub fn can_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        // Thumbnailing cloud placeholders would download every photo in the folder.
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.size <= MAX_THUMBNAIL_SOURCE
        && matches!(
            entry.extension(),
            "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" | "tif" | "tiff"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `DefaultIcon` of `%1` (quoted or not) means the file holds its own icon.
    #[test]
    fn default_icon_of_the_file_itself() {
        assert!(default_icon_is_the_file("%1"));
        assert!(default_icon_is_the_file("\"%1\""));
        assert!(default_icon_is_the_file(" \"%1\" "));
        assert!(!default_icon_is_the_file(r"C:\cad\acad.exe,3"));
        assert!(!default_icon_is_the_file(r#""C:\cad\%1.exe""#));
        assert!(!default_icon_is_the_file(""));
    }

    #[test]
    fn lowercases_extensions_without_allocating() {
        let mut buf = [0; EXT_MAX];
        assert_eq!(ext_lowercase("JPG", &mut buf), "jpg");
        assert_eq!(ext_lowercase("Markdown", &mut buf), "markdown");
        assert_eq!(ext_lowercase("", &mut buf), "");
        assert_eq!(
            ext_lowercase("\u{c9}T\u{c9}", &mut buf),
            "\u{c9}t\u{c9}",
            "only ASCII changes"
        );
        assert_eq!(
            ext_lowercase(&"X".repeat(EXT_MAX), &mut buf),
            "x".repeat(EXT_MAX)
        );
        assert_eq!(ext_lowercase(&"x".repeat(EXT_MAX + 1), &mut buf), "");
    }

    fn file(name: &str, size: u64) -> Entry {
        Entry::new(name, EntryKind::File, size, None, 0)
    }

    /// OneDrive online-only files: no thumbnail and no system icon (both read the content,
    /// which triggers a download).
    #[test]
    fn cloud_placeholders_are_never_read() {
        let online_only = Entry::new("a.jpg", EntryKind::File, 1000, None, 0x40_0000);
        assert!(online_only.is_cloud_placeholder());
        assert!(!can_thumbnail(&online_only));
        let exe = Entry::new("setup.exe", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!wants_system_icon(&exe));
        // Once downloaded (no recall attribute) it is handled normally.
        let local = Entry::new("a.jpg", EntryKind::File, 1000, None, 0);
        assert!(can_thumbnail(&local));
    }

    /// Videos with content get a frame; not other files, empty ones or cloud placeholders (the
    /// frame would download the video).
    #[test]
    fn videos_get_a_frame_unless_online_only() {
        assert!(can_video_thumbnail(&file("Trip.MP4", 1000)));
        assert!(can_video_thumbnail(&file("clip.mkv", 1000)));
        assert!(!can_video_thumbnail(&file("clip.mkv", 0)));
        assert!(!can_video_thumbnail(&file("song.mp3", 1000)));
        assert!(
            !can_thumbnail(&file("clip.mp4", 1000)),
            "not decoded in Rust"
        );
        let online_only = Entry::new("clip.mp4", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_video_thumbnail(&online_only));
        let dir = Entry::new("clips.mp4", EntryKind::Dir, 0, None, 0);
        assert!(!can_video_thumbnail(&dir));
    }

    /// Audio files with content are asked for their cover art; design files for the thumbnail
    /// they carry, however large they are. Neither when online-only.
    #[test]
    fn audio_and_design_files_get_their_own_pictures() {
        assert!(can_audio_thumbnail(&file("Song.MP3", 1000)));
        assert!(can_audio_thumbnail(&file("album.flac", 1000)));
        assert!(!can_audio_thumbnail(&file("song.mp3", 0)));
        assert!(!can_audio_thumbnail(&file("clip.mp4", 1000)));
        assert!(can_design_thumbnail(&file("Poster.PSD", 1000)));
        assert!(can_design_thumbnail(&file("big.psb", 8 << 30)));
        assert!(can_design_thumbnail(&file("logo.ai", 1000)));
        assert!(!can_design_thumbnail(&file("logo.ai", 0)));
        assert!(!can_design_thumbnail(&file("logo.eps", 1000)));
        assert_eq!(design_file("psb"), Some(DesignFile::Photoshop));
        assert_eq!(design_file("ai"), Some(DesignFile::Illustrator));
        assert_eq!(design_file("png"), None);
        for name in ["song.mp3", "logo.ai"] {
            let online_only = Entry::new(name, EntryKind::File, 1000, None, 0x40_0000);
            assert!(!can_audio_thumbnail(&online_only));
            assert!(!can_design_thumbnail(&online_only));
        }
        let dir = Entry::new("covers.psd", EntryKind::Dir, 0, None, 0);
        assert!(!can_design_thumbnail(&dir));
    }

    /// PDFs with content get a first-page thumbnail, unless online-only or huge.
    #[test]
    fn pdfs_get_a_page_unless_online_only_or_huge() {
        assert!(can_pdf_thumbnail(&file("Report.PDF", 1000)));
        assert!(!can_pdf_thumbnail(&file("report.pdf", 0)));
        assert!(!can_pdf_thumbnail(&file(
            "report.pdf",
            MAX_PDF_THUMBNAIL_SOURCE + 1
        )));
        assert!(!can_pdf_thumbnail(&file("report.docx", 1000)));
        let online_only = Entry::new("report.pdf", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_pdf_thumbnail(&online_only));
        let dir = Entry::new("reports.pdf", EntryKind::Dir, 0, None, 0);
        assert!(!can_pdf_thumbnail(&dir));
    }

    #[test]
    fn classifies_by_extension_case_insensitively() {
        assert_eq!(file_kind(&file("Photo.JPG", 1)), FileKind::Image);
        assert_eq!(file_kind(&file("main.rs", 1)), FileKind::Code);
        assert_eq!(file_kind(&file("Report.docx", 1)), FileKind::Document);
        assert_eq!(file_kind(&file("README", 1)), FileKind::Other);
        assert_eq!(file_kind(&file(".gitignore", 1)), FileKind::Other);
        let dir = Entry::new("src.rs", EntryKind::Dir, 0, None, 0);
        assert_eq!(file_kind(&dir), FileKind::Folder);
    }

    #[test]
    fn system_icons_only_for_exe_lnk_ico() {
        assert!(wants_system_icon(&file("app.EXE", 1)));
        assert!(wants_system_icon(&file("Shortcut.lnk", 1)));
        assert!(wants_system_icon(&file("a.ico", 1)));
        assert!(!wants_system_icon(&file("a.dll", 1)));
        assert!(!wants_system_icon(&file("a.png", 1)));
        let dir = Entry::new("x.exe", EntryKind::Dir, 0, None, 0);
        assert!(!wants_system_icon(&dir));
    }

    #[test]
    fn thumbnails_have_size_limits() {
        assert!(can_thumbnail(&file("a.png", 10)));
        assert!(!can_thumbnail(&file("a.png", 0)));
        assert!(!can_thumbnail(&file("a.png", MAX_THUMBNAIL_SOURCE + 1)));
        assert!(!can_thumbnail(&file("a.svg", 10)));
        assert!(!can_thumbnail(&file("a.ico", 10)));
    }
}
