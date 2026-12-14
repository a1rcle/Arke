//! Arke: what a drag of files out of a window into other programs carries
//! (`PlatformWindow::start_file_drag_out`), the same on Wayland and X11.

use std::path::PathBuf;

/// `paths` as a `text/uri-list` (RFC 2483): `file://` URIs, percent-encoded, each ended by CRLF.
/// A path that makes no URI (not absolute) is left out.
pub(crate) fn uri_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .filter_map(|path| url::Url::from_file_path(path).ok())
        .fold(String::new(), |mut list, url| {
            list.push_str(url.as_str());
            list.push_str("\r\n");
            list
        })
}

/// `paths` as plain text, one a line, for programs that take only text.
pub(crate) fn text_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_list_encodes_and_ends_each_line() {
        let paths = [
            PathBuf::from("/home/me/a b.txt"),
            PathBuf::from("/tmp/100%#é"),
        ];
        assert_eq!(
            uri_list(&paths),
            "file:///home/me/a%20b.txt\r\nfile:///tmp/100%25%23%C3%A9\r\n"
        );
    }

    #[test]
    fn uri_list_leaves_out_relative_paths() {
        let paths = [PathBuf::from("relative"), PathBuf::from("/abs")];
        assert_eq!(uri_list(&paths), "file:///abs\r\n");
    }

    #[test]
    fn text_list_is_one_path_a_line() {
        let paths = [PathBuf::from("/a b"), PathBuf::from("/c")];
        assert_eq!(text_list(&paths), "/a b\n/c");
    }
}
