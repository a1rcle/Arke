//! A picture's shape and the day it was taken, for the photo wall (#289): read from its header
//! ([`crate::photo_header`], a few small reads whatever the file's size) on a background thread,
//! and kept with the thumbnails' rules ([`crate::thumb_cache`]): in memory, and on disk in the
//! same files, under the same kind of key (the file, its modified time and size), so an edited file
//! is read again and a folder seen before lays out at once. What couldn't be read is kept too, so
//! a file isn't read again until it changes.

use std::path::Path;
use std::time::SystemTime;

pub use crate::exif::CaptureDate;
use crate::thumb_cache::{ThumbCache, ThumbKey};

/// The `px` these records are kept under in the thumbnail cache: no thumbnail is decoded at it.
pub const RECORD_PX: u32 = u32::MAX;
/// The record's format, its first byte.
const RECORD_VERSION: u8 = 1;
/// Bytes in a record: version, width, height, year, month, day.
const RECORD_LEN: usize = 1 + 4 + 4 + 2 + 1 + 1;

/// A picture's size as shown (its EXIF orientation applied) and the day it was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhotoMeta {
    /// Width in pixels; 0 when the header couldn't be read.
    pub width: u32,
    /// Height in pixels; 0 when the header couldn't be read.
    pub height: u32,
    /// The day it was taken (EXIF), if the picture says.
    pub taken: Option<CaptureDate>,
}

impl PhotoMeta {
    /// Read, but nothing found: not a picture this reads, or a damaged one.
    pub const UNKNOWN: Self = Self {
        width: 0,
        height: 0,
        taken: None,
    };

    /// Width over height, when the size is known.
    pub fn aspect(&self) -> Option<f32> {
        (self.width > 0 && self.height > 0).then(|| self.width as f32 / self.height as f32)
    }

    fn encode(self) -> Vec<u8> {
        let (year, month, day) = self.taken.map_or((0, 0, 0), |t| (t.year, t.month, t.day));
        let mut out = Vec::with_capacity(RECORD_LEN);
        out.push(RECORD_VERSION);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&year.to_le_bytes());
        out.push(month);
        out.push(day);
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != RECORD_LEN || bytes[0] != RECORD_VERSION {
            return None;
        }
        let u32_at = |at: usize| -> Option<u32> {
            Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
        };
        let year = u16::from_le_bytes([bytes[9], bytes[10]]);
        let (month, day) = (bytes[11], bytes[12]);
        Some(Self {
            width: u32_at(1)?,
            height: u32_at(5)?,
            taken: (year != 0).then_some(CaptureDate { year, month, day }),
        })
    }
}

/// The picture at `path` (listed with `modified` and `size`), from `cache` or its header.
/// Background thread: it may read the disk.
pub fn load(
    cache: &ThumbCache,
    fs: &dyn crate::Fs,
    path: &Path,
    modified: Option<SystemTime>,
    size: u64,
) -> PhotoMeta {
    let key = ThumbKey {
        path: path.to_path_buf(),
        modified,
        size,
        px: RECORD_PX,
    };
    cache
        .load_record(&key, || {
            Some(read(fs, path).unwrap_or(PhotoMeta::UNKNOWN).encode())
        })
        .and_then(|bytes| PhotoMeta::decode(&bytes))
        .unwrap_or(PhotoMeta::UNKNOWN)
}

/// The picture's header, read from the file; `None` when it can't be read. Background thread.
pub fn read(fs: &dyn crate::Fs, path: &Path) -> Option<PhotoMeta> {
    let mut file = fs.open(path).ok()?;
    let header = crate::photo_header::read(&mut *file)?;
    Some(PhotoMeta {
        width: header.width,
        height: header.height,
        taken: header.taken,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::photo_header::fixtures::{jpeg_head, tiff_block};

    #[test]
    fn records_round_trip_and_odd_ones_are_misses() {
        let meta = PhotoMeta {
            width: 4000,
            height: 3000,
            taken: Some(CaptureDate {
                year: 2026,
                month: 12,
                day: 6,
            }),
        };
        assert_eq!(PhotoMeta::decode(&meta.encode()), Some(meta));
        assert_eq!(
            PhotoMeta::decode(&PhotoMeta::UNKNOWN.encode()),
            Some(PhotoMeta::UNKNOWN)
        );
        assert_eq!(PhotoMeta::decode(&[]), None);
        assert_eq!(PhotoMeta::decode(&[9; RECORD_LEN]), None, "another version");
        assert_eq!(PhotoMeta::UNKNOWN.aspect(), None);
        assert_eq!(meta.aspect(), Some(4000. / 3000.));
    }

    /// Read once from the file, then from the cache: a second load doesn't read the file (it is
    /// gone), and an edited file (another size) is read again.
    #[test]
    fn a_header_is_read_once_and_kept() {
        let fs = crate::fake::FakeFs::new();
        let path = Path::new(r"C:\p\a.jpg");
        let tiff = tiff_block(4000, 3000, 6, "2026:12:24 10:00:00");
        fs.set_content(path, jpeg_head(4000, 3000, Some(&tiff)));
        let cache = ThumbCache::new(1 << 20, None);
        let first = load(&cache, fs.as_ref(), path, None, 100);
        assert_eq!((first.width, first.height), (3000, 4000));
        assert_eq!(first.taken.map(|t| t.day), Some(24));
        fs.set_content(path, Vec::new());
        assert_eq!(
            load(&cache, fs.as_ref(), path, None, 100),
            first,
            "from the cache"
        );
        assert_eq!(
            load(&cache, fs.as_ref(), path, None, 101),
            PhotoMeta::UNKNOWN,
            "changed: read again"
        );
    }
}
