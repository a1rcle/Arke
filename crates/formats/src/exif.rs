//! Photo EXIF: date taken, camera, lens, exposure. Reads only the fields the preview
//! shows; not a full EXIF parser.
//!
//! Input is raw TIFF-structured data (from `image`'s `exif_metadata()`; a JPEG
//! `Exif\0\0` prefix is stripped). GPS is skipped on purpose so the preview never shows
//! where a photo was taken. Corrupt fields are skipped, never a panic.
//!
//! The same reader finds what the photo wall needs (#289: [`summary`], the shape and the day a
//! picture was taken) and where a camera's raw file keeps its JPEG previews (#333,
//! [`jpeg_candidates`]). Camera raw files are TIFF files with their own signatures (Olympus `IIRO`,
//! Panasonic `IIU`), which are read the same way.

/// Formatted capture info for the preview.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhotoInfo {
    /// "2026-05-01 13:22"
    pub taken: Option<String>,
    /// "Apple iPhone 15 Pro"
    pub camera: Option<String>,
    /// Lens model, e.g. "iPhone 15 Pro back camera 6.86mm f/1.78".
    pub lens: Option<String>,
    /// "1/125 s · f/1.8 · ISO 100 · 26 mm"
    pub exposure: Option<String>,
}

impl PhotoInfo {
    /// No capture info at all (the preview hides the section).
    pub const fn is_empty(&self) -> bool {
        self.taken.is_none()
            && self.camera.is_none()
            && self.lens.is_none()
            && self.exposure.is_none()
    }
}

const MAKE: u16 = 0x010F;
const MODEL: u16 = 0x0110;
const EXIF_IFD: u16 = 0x8769;
const EXPOSURE_TIME: u16 = 0x829A;
const F_NUMBER: u16 = 0x829D;
const ISO: u16 = 0x8827;
const DATE_TAKEN: u16 = 0x9003;
const FOCAL_LENGTH: u16 = 0x920A;
const FOCAL_35MM: u16 = 0xA405;
const LENS_MODEL: u16 = 0xA434;
const IMAGE_WIDTH: u16 = 0x0100;
const IMAGE_LENGTH: u16 = 0x0101;
const COMPRESSION: u16 = 0x0103;
const STRIP_OFFSETS: u16 = 0x0111;
const ORIENTATION: u16 = 0x0112;
const STRIP_BYTE_COUNTS: u16 = 0x0117;
const SUB_IFDS: u16 = 0x014A;
const JPEG_OFFSET: u16 = 0x0201;
const JPEG_LENGTH: u16 = 0x0202;
const PIXEL_X: u16 = 0xA002;
const PIXEL_Y: u16 = 0xA003;
/// Panasonic's full-size preview in IFD0 of an `.rw2` file: a whole JPEG as the field's value.
const JPG_FROM_RAW: u16 = 0x002E;
/// How many directories a file's chain and sub-directories are followed through at most.
const MAX_IFDS: usize = 16;

/// The day a photo was taken, from EXIF's `DateTimeOriginal` (#289).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaptureDate {
    /// Year, as written (1800 to 9999).
    pub year: u16,
    /// Month, 1 to 12.
    pub month: u8,
    /// Day of the month, 1 to 31.
    pub day: u8,
}

impl CaptureDate {
    /// EXIF's `2026:05:01 13:22:10` (or with dashes); `None` for a blank date (`0000:00:00`, as
    /// cameras without a clock write) or one that can't be.
    pub fn parse(raw: &str) -> Option<Self> {
        let bytes = raw.as_bytes();
        if bytes.len() < 10 || !matches!(bytes[4], b':' | b'-') || !matches!(bytes[7], b':' | b'-')
        {
            return None;
        }
        let year: u16 = raw.get(0..4)?.parse().ok()?;
        let month: u8 = raw.get(5..7)?.parse().ok()?;
        let day: u8 = raw.get(8..10)?.parse().ok()?;
        ((1800..=9999).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day))
            .then_some(Self { year, month, day })
    }
}

/// What a TIFF or EXIF block says about a picture's shape and day (#289): enough to lay it out
/// before it is decoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// EXIF orientation, 1 to 8 (5 to 8 turn the picture sideways).
    pub orientation: Option<u16>,
    /// The day it was taken.
    pub taken: Option<CaptureDate>,
    /// Width and height as stored, before the orientation turns them: EXIF's pixel size, else
    /// the largest picture the directories describe.
    pub size: Option<(u32, u32)>,
}

impl Summary {
    /// The orientation swaps width and height.
    pub const fn turns_sideways(&self) -> bool {
        matches!(self.orientation, Some(5..=8))
    }

    /// The size as the picture is shown, the orientation applied.
    pub const fn upright_size(&self) -> Option<(u32, u32)> {
        match self.size {
            Some((w, h)) if self.turns_sideways() => Some((h, w)),
            other => other,
        }
    }
}

struct Tiff<'a> {
    data: &'a [u8],
    little: bool,
}

#[derive(Clone, Copy)]
struct Field {
    kind: u16,
    count: u32,
    /// The value itself (if it fits in 4 bytes) or its offset.
    value_at: usize,
}

impl<'a> Tiff<'a> {
    /// The TIFF structure in `raw` (a JPEG's `Exif\0\0` prefix skipped), with the signatures
    /// camera raw files use too: Olympus' `IIRO`/`IIRS`/`MMOR` and Panasonic's `IIU`.
    fn open(raw: &'a [u8]) -> Option<Self> {
        let data = raw.strip_prefix(b"Exif\0\0").unwrap_or(raw);
        let little = match data.get(..4)? {
            [b'I', b'I', 42 | 0x55, 0] | [b'I', b'I', b'R', b'O' | b'S'] => true,
            [b'M', b'M', 0, 42] | [b'M', b'M', b'O', b'R'] => false,
            _ => return None,
        };
        Some(Self { data, little })
    }

    /// Where IFD0 starts.
    fn first_ifd(&self) -> Option<usize> {
        usize::try_from(self.u32(4)?).ok()
    }

    /// Where the directory after the one at `at` starts (`None` at the end of the chain).
    fn next_ifd(&self, at: usize) -> Option<usize> {
        let count = usize::from(self.u16(at)?);
        let next = self.u32(at + 2 + count * 12)?;
        (next != 0).then(|| usize::try_from(next).ok()).flatten()
    }

    /// The directory a pointer field (`EXIF_IFD`) of `fields` names, or none.
    fn sub_ifd(&self, fields: &[(u16, Field)], tag: u16) -> Vec<(u16, Field)> {
        find(fields, tag)
            .and_then(|f| self.u32(f.value_at))
            .and_then(|at| usize::try_from(at).ok())
            .map_or_default(|at| self.ifd(at))
    }

    /// Where the SubIFDs of `fields` start (a raw file's full-size picture and previews).
    fn sub_ifds(&self, fields: &[(u16, Field)]) -> Vec<usize> {
        let Some(f) = find(fields, SUB_IFDS).filter(|f| matches!(f.kind, 4 | 13)) else {
            return Vec::new();
        };
        let count = usize::try_from(f.count).unwrap_or(0).min(MAX_IFDS);
        (0..count)
            .filter_map(|i| self.u32(f.value_at + i * 4))
            .filter_map(|at| usize::try_from(at).ok())
            .collect()
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let b: [u8; 2] = self.data.get(at..at + 2)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(at..at + 4)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }

    /// Fields of one IFD as (tag, field).
    fn ifd(&self, at: usize) -> Vec<(u16, Field)> {
        let Some(count) = self.u16(at) else {
            return Vec::new();
        };
        (0..usize::from(count))
            .filter_map(|i| {
                let entry = at + 2 + i * 12;
                let tag = self.u16(entry)?;
                let kind = self.u16(entry + 2)?;
                let count = self.u32(entry + 4)?;
                let unit = match kind {
                    1 | 2 | 7 => 1,
                    3 => 2,
                    // 13: a pointer to a directory, as SubIFDs are written by some cameras.
                    4 | 9 | 13 => 4,
                    5 | 10 => 8,
                    _ => return None,
                };
                let size = usize::try_from(count).ok()?.checked_mul(unit)?;
                let value_at = if size <= 4 {
                    entry + 8
                } else {
                    usize::try_from(self.u32(entry + 8)?).ok()?
                };
                Some((
                    tag,
                    Field {
                        kind,
                        count,
                        value_at,
                    },
                ))
            })
            .collect()
    }

    fn ascii(&self, f: Field) -> Option<String> {
        if f.kind != 2 {
            return None;
        }
        let bytes = self
            .data
            .get(f.value_at..f.value_at + usize::try_from(f.count).ok()?)?;
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn rational(&self, f: Field) -> Option<(u32, u32)> {
        if f.kind != 5 && f.kind != 10 {
            return None;
        }
        let (n, d) = (self.u32(f.value_at)?, self.u32(f.value_at + 4)?);
        (d != 0).then_some((n, d))
    }

    fn short(&self, f: Field) -> Option<u32> {
        match f.kind {
            3 => self.u16(f.value_at).map(u32::from),
            4 => self.u32(f.value_at),
            _ => None,
        }
    }
}

fn find(fields: &[(u16, Field)], tag: u16) -> Option<Field> {
    fields.iter().find(|(t, _)| *t == tag).map(|(_, f)| *f)
}

/// Parses EXIF; `None` if there is nothing to show.
pub fn parse(raw: &[u8]) -> Option<PhotoInfo> {
    let tiff = Tiff::open(raw)?;
    let ifd0 = tiff.ifd(tiff.first_ifd()?);
    // A block holding the Exif fields themselves in its first directory (a Canon CR3's `CMT2`)
    // has no pointer to them.
    let exif = if find(&ifd0, EXIF_IFD).is_some() {
        tiff.sub_ifd(&ifd0, EXIF_IFD)
    } else {
        ifd0.clone()
    };

    let make = find(&ifd0, MAKE).and_then(|f| tiff.ascii(f));
    let model = find(&ifd0, MODEL).and_then(|f| tiff.ascii(f));
    let camera = match (make, model) {
        // The model often includes the make already ("Canon EOS R6"); don't repeat it.
        (Some(make), Some(model)) if model.to_lowercase().starts_with(&make.to_lowercase()) => {
            Some(model)
        }
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (make, model) => make.or(model),
    };
    let taken = find(&exif, DATE_TAKEN)
        .and_then(|f| tiff.ascii(f))
        .map(|d| format_date(&d));
    let lens = find(&exif, LENS_MODEL).and_then(|f| tiff.ascii(f));

    let mut parts: Vec<String> = Vec::new();
    if let Some((n, d)) = find(&exif, EXPOSURE_TIME).and_then(|f| tiff.rational(f)) {
        parts.push(format_exposure(n, d));
    }
    if let Some((n, d)) = find(&exif, F_NUMBER).and_then(|f| tiff.rational(f)) {
        parts.push(format!("f/{}", trim_float(f64::from(n) / f64::from(d))));
    }
    if let Some(iso) = find(&exif, ISO).and_then(|f| tiff.short(f)) {
        parts.push(format!("ISO {iso}"));
    }
    // The 35mm-equivalent focal length reads better (a phone's 6.8 mm is really 24 mm).
    if let Some(mm) = find(&exif, FOCAL_35MM)
        .and_then(|f| tiff.short(f))
        .filter(|&mm| mm > 0)
    {
        parts.push(format!("{mm} mm"));
    } else if let Some((n, d)) = find(&exif, FOCAL_LENGTH).and_then(|f| tiff.rational(f)) {
        parts.push(format!("{} mm", trim_float(f64::from(n) / f64::from(d))));
    }
    let info = PhotoInfo {
        taken,
        camera,
        lens,
        exposure: (!parts.is_empty()).then(|| parts.join(" · ")),
    };
    (!info.is_empty()).then_some(info)
}

/// The picture's orientation, day taken and stored size from a TIFF or EXIF block (#289);
/// `None` when it isn't one. Fields that can't be read are left out.
pub fn summary(raw: &[u8]) -> Option<Summary> {
    let tiff = Tiff::open(raw)?;
    let ifd0 = tiff.ifd(tiff.first_ifd()?);
    let exif = tiff.sub_ifd(&ifd0, EXIF_IFD);
    let orientation = find(&ifd0, ORIENTATION)
        .and_then(|f| tiff.short(f))
        .and_then(|v| u16::try_from(v).ok())
        .filter(|v| (1..=8).contains(v));
    let taken = find(&exif, DATE_TAKEN)
        .or_else(|| find(&ifd0, DATE_TAKEN))
        .and_then(|f| tiff.ascii(f))
        .and_then(|text| CaptureDate::parse(&text));
    let pair = |fields: &[(u16, Field)], w: u16, h: u16| {
        let w = find(fields, w).and_then(|f| tiff.short(f))?;
        let h = find(fields, h).and_then(|f| tiff.short(f))?;
        (w > 0 && h > 0).then_some((w, h))
    };
    // The largest picture the directories describe: a raw file's IFD0 may be a small preview,
    // its full size in a SubIFD.
    let largest = || {
        std::iter::once(pair(&ifd0, IMAGE_WIDTH, IMAGE_LENGTH))
            .chain(
                tiff.sub_ifds(&ifd0)
                    .into_iter()
                    .map(|at| pair(&tiff.ifd(at), IMAGE_WIDTH, IMAGE_LENGTH)),
            )
            .flatten()
            .max_by_key(|(w, h)| u64::from(*w) * u64::from(*h))
    };
    let size = pair(&exif, PIXEL_X, PIXEL_Y)
        .or_else(|| pair(&ifd0, PIXEL_X, PIXEL_Y))
        .or_else(largest);
    Some(Summary {
        orientation,
        taken,
        size,
    })
}

/// Where a TIFF-structured file (a camera's raw file) keeps JPEG pictures, as (offset, length)
/// in the file (#333): the JPEG fields and single JPEG strips of IFD0, the directories chained
/// after it and their SubIFDs, and Panasonic's full-size preview. `head` is the file's start;
/// directories past it are not seen. Which of them is a viewable preview (not the raw data in a
/// lossless JPEG) is for the caller to check.
pub fn jpeg_candidates(head: &[u8]) -> Vec<(u64, u64)> {
    let Some(tiff) = Tiff::open(head) else {
        return Vec::new();
    };
    let mut queue: Vec<usize> = tiff.first_ifd().into_iter().collect();
    let mut seen: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    while let Some(at) = queue.pop() {
        if seen.contains(&at) || seen.len() >= MAX_IFDS {
            continue;
        }
        seen.push(at);
        let fields = tiff.ifd(at);
        let value = |tag: u16| {
            find(&fields, tag)
                .and_then(|f| tiff.short(f))
                .map(u64::from)
        };
        if let (Some(offset), Some(len)) = (value(JPEG_OFFSET), value(JPEG_LENGTH)) {
            out.push((offset, len));
        }
        let one_strip = find(&fields, STRIP_OFFSETS).is_some_and(|f| f.count == 1);
        if one_strip
            && matches!(value(COMPRESSION), Some(6 | 7))
            && let (Some(offset), Some(len)) = (value(STRIP_OFFSETS), value(STRIP_BYTE_COUNTS))
        {
            out.push((offset, len));
        }
        if let Some(f) = find(&fields, JPG_FROM_RAW).filter(|f| f.kind == 7 && f.count > 4) {
            out.push((f.value_at as u64, u64::from(f.count)));
        }
        queue.extend(tiff.sub_ifds(&fields));
        queue.extend(tiff.next_ifd(at));
    }
    out
}

/// The small JPEG a photo's EXIF block carries as its thumbnail (IFD1's `JPEGInterchangeFormat`
/// and its length, about 160 px on its long side from cameras and phones), as bytes of `raw` (the
/// block, its `Exif\0\0` prefix skipped or not). Only the directory after IFD0 is looked at, as
/// EXIF has it. `None` when there is none, or its place lies outside `raw` (a damaged block, or
/// one cut short) or doesn't start like a JPEG.
pub fn preview_jpeg(raw: &[u8]) -> Option<&[u8]> {
    let tiff = Tiff::open(raw)?;
    let ifd1 = tiff.next_ifd(tiff.first_ifd()?)?;
    let fields = tiff.ifd(ifd1);
    let value = |tag: u16| {
        find(&fields, tag)
            .and_then(|f| tiff.short(f))
            .and_then(|v| usize::try_from(v).ok())
    };
    let (at, len) = (value(JPEG_OFFSET)?, value(JPEG_LENGTH)?);
    let jpeg = tiff.data.get(at..at.checked_add(len)?)?;
    jpeg.starts_with(&[0xFF, 0xD8]).then_some(jpeg)
}

/// "2026:05:01 13:22:10" -> "2026-05-01 13:22"
fn format_date(raw: &str) -> String {
    let mut out = raw.to_owned();
    if raw.len() >= 10 && raw.as_bytes()[4] == b':' && raw.as_bytes()[7] == b':' {
        out.replace_range(4..5, "-");
        out.replace_range(7..8, "-");
    }
    if out.len() >= 16 && out.is_char_boundary(16) {
        out.truncate(16);
    }
    out
}

/// 1/125 s, 0.5 s, 2 s
fn format_exposure(n: u32, d: u32) -> String {
    if n == 0 {
        return "0 s".to_owned();
    }
    if n < d {
        let denominator = (f64::from(d) / f64::from(n)).round();
        format!("1/{denominator} s")
    } else {
        format!("{} s", trim_float(f64::from(n) / f64::from(d)))
    }
}

/// At most one decimal, trailing zeros dropped (1.8, 2, 5.6).
fn trim_float(v: f64) -> String {
    let mut s = format!("{v:.1}");
    if s.ends_with(".0") {
        s.truncate(s.len() - 2);
    }
    s
}

/// Test fixtures: EXIF blocks built in code, so no binary files are kept for them.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::{
        DATE_TAKEN, EXIF_IFD, EXPOSURE_TIME, F_NUMBER, FOCAL_35MM, ISO, LENS_MODEL, MAKE, MODEL,
    };

    /// Builds a minimal big-endian EXIF: IFD0 with make, model and the Exif IFD pointer;
    /// the Exif IFD with date, exposure etc.
    pub fn sample() -> Vec<u8> {
        struct W(Vec<u8>);
        impl W {
            fn u16(&mut self, v: u16) {
                self.0.extend_from_slice(&v.to_be_bytes());
            }
            fn u32(&mut self, v: u32) {
                self.0.extend_from_slice(&v.to_be_bytes());
            }
        }
        // Layout: header 8 | IFD0 (3 entries) | Exif IFD (6 entries) | data
        let ifd0_at = 8u32;
        let ifd0_len = 2 + 3 * 12 + 4;
        let exif_at = ifd0_at + ifd0_len;
        let exif_len = 2 + 6 * 12 + 4;
        let data_at = exif_at + exif_len;
        let make = b"Canon\0";
        let model = b"Canon EOS R6\0";
        let date = b"2026:05:01 13:22:10\0";
        let lens = b"RF24-105mm\0";
        let make_at = data_at;
        let model_at = make_at + make.len() as u32;
        let taken_at = model_at + model.len() as u32;
        let lens_at = taken_at + date.len() as u32;
        let exposure_at = lens_at + lens.len() as u32;
        let fnum_at = exposure_at + 8;

        let mut w = W(b"MM\0*".to_vec());
        w.u32(ifd0_at);
        w.u16(3);
        for (tag, kind, count, value) in [
            (MAKE, 2, make.len() as u32, make_at),
            (MODEL, 2, model.len() as u32, model_at),
            (EXIF_IFD, 4, 1, exif_at),
        ] {
            w.u16(tag);
            w.u16(kind);
            w.u32(count);
            w.u32(value);
        }
        w.u32(0);
        w.u16(6);
        for (tag, kind, count, value) in [
            (EXPOSURE_TIME, 5, 1, exposure_at),
            (F_NUMBER, 5, 1, fnum_at),
            // A SHORT sits in the first two bytes of the value field.
            (ISO, 3, 1, 400 << 16),
            (DATE_TAKEN, 2, date.len() as u32, taken_at),
            (FOCAL_35MM, 3, 1, 50 << 16),
            (LENS_MODEL, 2, lens.len() as u32, lens_at),
        ] {
            w.u16(tag);
            w.u16(kind);
            w.u32(count);
            w.u32(value);
        }
        w.u32(0);
        for s in [&make[..], &model[..], &date[..], &lens[..]] {
            w.0.extend_from_slice(s);
        }
        w.u32(1);
        w.u32(125);
        w.u32(28);
        w.u32(10);
        let mut out = b"Exif\0\0".to_vec();
        out.extend(w.0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::sample;
    use super::*;

    #[test]
    fn reads_the_fields_we_show() {
        let info = parse(&sample()).unwrap();
        assert_eq!(info.taken.as_deref(), Some("2026-05-01 13:22"));
        assert_eq!(info.camera.as_deref(), Some("Canon EOS R6"));
        assert_eq!(info.lens.as_deref(), Some("RF24-105mm"));
        assert_eq!(
            info.exposure.as_deref(),
            Some("1/125 s · f/2.8 · ISO 400 · 50 mm")
        );
    }

    #[test]
    fn capture_dates_are_read_and_blank_ones_left_out() {
        let day = |year, month, day| Some(CaptureDate { year, month, day });
        assert_eq!(CaptureDate::parse("2026:05:01 13:22:10"), day(2026, 5, 1));
        assert_eq!(CaptureDate::parse("2026-12-31"), day(2026, 12, 31));
        assert_eq!(CaptureDate::parse("0000:00:00 00:00:00"), None);
        assert_eq!(CaptureDate::parse("2026:13:01 00:00:00"), None);
        assert_eq!(CaptureDate::parse("garbage"), None);
        assert_eq!(CaptureDate::parse(""), None);
    }

    /// The photo wall's summary: the day from the Exif IFD; no orientation or size in the sample.
    #[test]
    fn the_summary_has_the_day_taken() {
        let s = summary(&sample()).unwrap();
        assert_eq!(s.taken, CaptureDate::parse("2026:05:01"));
        assert_eq!((s.orientation, s.size), (None, None));
        assert!(!s.turns_sideways());
        assert_eq!(summary(b"not a tiff"), None);
        // Olympus' and Panasonic's signatures read as TIFF too.
        assert!(Tiff::open(b"IIRO\x08\0\0\0").is_some());
        assert!(Tiff::open(b"IIU\0\x08\0\0\0").is_some());
        assert!(jpeg_candidates(b"nothing").is_empty());
    }

    /// A TIFF block (with the `Exif\0\0` prefix) whose IFD0 holds one orientation field and whose
    /// IFD1 says the preview is `len` bytes at `at`, followed by `preview`.
    fn with_preview(little: bool, at: u32, len: u32, preview: &[u8]) -> Vec<u8> {
        let u16b = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut w = b"Exif\0\0".to_vec();
        w.extend_from_slice(if little { b"II*\0" } else { b"MM\0*" });
        w.extend_from_slice(&u32b(8));
        // IFD0 at 8: one field, then IFD1 at 8 + 2 + 12 + 4 = 26.
        w.extend_from_slice(&u16b(1));
        w.extend_from_slice(&u16b(ORIENTATION));
        w.extend_from_slice(&u16b(3));
        w.extend_from_slice(&u32b(1));
        w.extend_from_slice(&u16b(6));
        w.extend_from_slice(&[0, 0]);
        w.extend_from_slice(&u32b(26));
        // IFD1: the JPEG's offset and length, as LONGs; the data follows at 26 + 2 + 24 + 4 = 56.
        w.extend_from_slice(&u16b(2));
        for (tag, value) in [(JPEG_OFFSET, at), (JPEG_LENGTH, len)] {
            w.extend_from_slice(&u16b(tag));
            w.extend_from_slice(&u16b(4));
            w.extend_from_slice(&u32b(1));
            w.extend_from_slice(&u32b(value));
        }
        w.extend_from_slice(&u32b(0));
        w.extend_from_slice(preview);
        w
    }

    /// IFD1's JPEG is found in either byte order, and nothing past the block is taken.
    #[test]
    fn the_preview_in_ifd1_is_found() {
        let preview = [0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9];
        for little in [true, false] {
            let block = with_preview(little, 56, 7, &preview);
            assert_eq!(preview_jpeg(&block), Some(&preview[..]), "little: {little}");
            assert_eq!(summary(&block).unwrap().orientation, Some(6));
            // Longer than the block, past its end, or not a JPEG: none.
            assert_eq!(preview_jpeg(&with_preview(little, 56, 8, &preview)), None);
            assert_eq!(
                preview_jpeg(&with_preview(little, u32::MAX, 7, &preview)),
                None
            );
            assert_eq!(preview_jpeg(&with_preview(little, 57, 6, &preview)), None);
            // Cut anywhere: none, and no panic.
            for end in 0..block.len() {
                assert_eq!(preview_jpeg(&block[..end]), None, "cut at {end}");
            }
        }
        // No IFD1 at all.
        assert_eq!(preview_jpeg(&sample()), None);
        assert_eq!(preview_jpeg(b"not a tiff"), None);
    }

    #[test]
    fn broken_data_is_ignored() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"II*\0\xff\xff\xff\xff"), None);
        let mut cut = sample();
        cut.truncate(40);
        // Readable fields are used, unreadable ones skipped, no panic.
        let _ = parse(&cut);
        assert_eq!(format_exposure(1, 2), "1/2 s");
        assert_eq!(format_exposure(2, 1), "2 s");
    }
}
