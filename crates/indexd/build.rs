//! The search service reads the NTFS master file table and the USN journal on Windows and
//! follows file systems with fanotify on Linux: nothing else. On other targets, say so instead of
//! failing on a missing API (#57).

fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os != "windows" && os != "linux" {
        println!(
            "cargo::error=arke-indexd is for Windows (the NTFS master file table) and Linux \
             (fanotify) only: https://github.com/Koimsurai/Arke#faq"
        );
    }
}
