//! Currently only support utf8 mode

#![no_std]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

#[cfg(feature = "std")]
use std::io::{self, Write};

const UTF8_START: &[u8] = &[0x1B, 0x25, 0x47];
const UTF8_END: &[u8] = &[0x1B, 0x25, 0x40];

/// Wrapper for reduce allocation
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct CText<'s> {
    utf8: &'s str,
}

impl<'s> fmt::Debug for CText<'s> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.utf8)
    }
}

impl<'s> fmt::Display for CText<'s> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.utf8)
    }
}

impl<'s> CText<'s> {
    pub const fn new(utf8: &'s str) -> Self {
        Self { utf8 }
    }

    pub const fn len(self) -> usize {
        self.utf8.len() + UTF8_START.len() + UTF8_END.len()
    }

    #[cfg(feature = "std")]
    pub fn write(self, mut out: impl Write) -> io::Result<usize> {
        let mut writed = 0;
        writed += out.write(UTF8_START)?;
        writed += out.write(self.utf8.as_bytes())?;
        writed += out.write(UTF8_END)?;
        Ok(writed)
    }
}

/// Encoding utf8 to COMPOUND_TEXT with utf8 escape
pub fn utf8_to_compound_text(text: &str) -> Vec<u8> {
    let mut ret = Vec::with_capacity(text.len() + 6);
    ret.extend_from_slice(UTF8_START);
    ret.extend_from_slice(text.as_bytes());
    ret.extend_from_slice(UTF8_END);
    ret
}

#[derive(Debug, Clone)]
pub enum DecodeError {
    InvalidEncoding,
    UnsupportedEncoding,
    Utf8Error(alloc::string::FromUtf8Error),
}

impl From<alloc::string::FromUtf8Error> for DecodeError {
    fn from(err: alloc::string::FromUtf8Error) -> Self {
        DecodeError::Utf8Error(err)
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEncoding => write!(f, "Invalid compound text"),
            Self::UnsupportedEncoding => write!(f, "This encoding is not supported yet"),
            Self::Utf8Error(e) => write!(f, "Not a valid utf8 {}", e),
        }
    }
}

// Arke: a whole decoder for COMPOUND_TEXT. The one this crate had read a single UTF-8 or
// JIS X 0208 segment and failed on anything else, and zed-xim panics when it fails: Xlib, and so
// ibus-x11, writes Chinese under zh_TW as an extended segment (`big5-0`), Latin-1 letters as
// bare bytes and Chinese under other locales as GB 2312 segments, so typing Chinese with ibus
// on X11 ended the program.

const ESC: u8 = 0x1B;
const CSI: u8 = 0x9B;
const STX: u8 = 0x02;

/// What a half of the code table (GL, 0x20-0x7F; GR, 0xA0-0xFF) holds.
#[derive(Clone, Copy)]
enum Set {
    /// ASCII, or JIS X 0201 Roman, read as ASCII.
    Ascii,
    /// JIS X 0201 Katakana.
    Katakana,
    /// The upper half of a single-byte encoding: a 96-character set of ISO 8859.
    Upper(&'static encoding_rs::Encoding),
    /// A 94×94-character set, read in its EUC form (both bytes with the high bit set).
    Double(&'static encoding_rs::Encoding),
    /// A 94×94-character set with no decoder here (CNS 11643): each character is U+FFFD.
    UnknownDouble,
    /// A set of one byte per character with no decoder here: each is U+FFFD.
    Unknown,
}

/// Decodes COMPOUND_TEXT (the X Consortium's Compound Text Encoding 1.1) to UTF-8: ASCII and
/// ISO 8859-1 by default, the 96-character sets of ISO 8859 (`ESC - F`), GB 2312, JIS X 0208
/// and KS C 5601 in either half (`ESC $ ( F`, `ESC $ ) F`), UTF-8 segments (`ESC % G`) and
/// extended segments in a named encoding (`ESC % / n`, as `big5-0`). A character it can't read
/// becomes U+FFFD, so it never fails. Text without escape sequences that is valid UTF-8 is taken
/// as UTF-8, as before, for input methods that send UTF-8 without the segment marks.
pub fn compound_text_to_utf8(bytes: &[u8]) -> Result<String, DecodeError> {
    if !bytes.iter().any(|&b| b == ESC || b == CSI) {
        if let Ok(text) = core::str::from_utf8(bytes) {
            return Ok(String::from(text));
        }
    }
    let mut out = String::with_capacity(bytes.len());
    let mut gl = Set::Ascii;
    // ISO 8859-1's upper half, which windows-1252 shares.
    let mut gr = Set::Upper(encoding_rs::WINDOWS_1252);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i = match b {
            ESC => escape(bytes, i, &mut gl, &mut gr, &mut out),
            CSI => {
                // A direction: parameters and intermediates (0x20-0x3F), then a final byte.
                let mut j = i + 1;
                while j < bytes.len() && (0x20..=0x3F).contains(&bytes[j]) {
                    j += 1;
                }
                j + 1
            }
            b'\t' | b'\n' => {
                out.push(char::from(b));
                i + 1
            }
            // Other controls have no place in compound text.
            0x00..=0x1F | 0x7F..=0x9F => i + 1,
            // In GL, 0x20 is always a space.
            b' ' => {
                out.push(' ');
                i + 1
            }
            0x21..=0x7E => character(bytes, i, gl, &mut out),
            _ => character(bytes, i, gr, &mut out),
        };
    }
    Ok(out)
}

/// Reads the escape sequence at `at`: designates a set to GL or GR, or decodes the segment it
/// opens. Returns where the text goes on.
fn escape(bytes: &[u8], at: usize, gl: &mut Set, gr: &mut Set, out: &mut String) -> usize {
    let mut i = at + 1;
    while i < bytes.len() && (0x20..=0x2F).contains(&bytes[i]) {
        i += 1;
    }
    let intermediates = &bytes[at + 1..i];
    let Some(&last) = bytes.get(i) else {
        return bytes.len();
    };
    i += 1;
    match intermediates {
        b"(" => *gl = single_94(last),
        b")" => *gr = single_94(last),
        b"-" => *gr = single_96(last),
        b"$(" => *gl = double_94(last),
        b"$)" => *gr = double_94(last),
        b"%" if last == b'G' => return utf8_segment(bytes, i, out),
        b"%/" if (b'0'..=b'4').contains(&last) => return extended_segment(bytes, i, out),
        // The end of a UTF-8 segment with none open, or a sequence compound text doesn't use.
        _ => {}
    }
    i
}

/// The 94-character set `ESC ( F` or `ESC ) F` names.
fn single_94(last: u8) -> Set {
    match last {
        b'B' | b'J' => Set::Ascii,
        b'I' => Set::Katakana,
        _ => Set::Unknown,
    }
}

/// The 96-character set `ESC - F` names: the upper half of an ISO 8859 part (the windows
/// encodings encoding_rs has for some share it).
fn single_96(last: u8) -> Set {
    let encoding = match last {
        b'A' => encoding_rs::WINDOWS_1252,
        b'B' => encoding_rs::ISO_8859_2,
        b'C' => encoding_rs::ISO_8859_3,
        b'D' => encoding_rs::ISO_8859_4,
        b'F' => encoding_rs::ISO_8859_7,
        b'G' => encoding_rs::ISO_8859_6,
        b'H' => encoding_rs::ISO_8859_8,
        b'L' => encoding_rs::ISO_8859_5,
        b'M' => encoding_rs::WINDOWS_1254,
        b'T' => encoding_rs::WINDOWS_874,
        b'V' => encoding_rs::ISO_8859_10,
        b'Y' => encoding_rs::ISO_8859_13,
        b'_' => encoding_rs::ISO_8859_14,
        b'b' => encoding_rs::ISO_8859_15,
        b'f' => encoding_rs::ISO_8859_16,
        _ => return Set::Unknown,
    };
    Set::Upper(encoding)
}

/// The 94×94-character set `ESC $ ( F` or `ESC $ ) F` names.
fn double_94(last: u8) -> Set {
    match last {
        b'A' => Set::Double(encoding_rs::GBK),
        b'@' | b'B' => Set::Double(encoding_rs::EUC_JP),
        b'C' => Set::Double(encoding_rs::EUC_KR),
        _ => Set::UnknownDouble,
    }
}

/// Decodes the character at `at` in `set`; returns where the next one starts.
fn character(bytes: &[u8], at: usize, set: Set, out: &mut String) -> usize {
    let b = bytes[at];
    match set {
        Set::Ascii => out.push(char::from(b & 0x7F)),
        Set::Katakana => match b & 0x7F {
            c @ 0x21..=0x5F => out.push(
                char::from_u32(0xFF61 + u32::from(c - 0x21)).unwrap_or(char::REPLACEMENT_CHARACTER),
            ),
            _ => out.push(char::REPLACEMENT_CHARACTER),
        },
        Set::Upper(encoding) => out.push_str(&encoding.decode_without_bom_handling(&[b | 0x80]).0),
        Set::Double(_) | Set::UnknownDouble => {
            // The second byte is in the same half, from 0x21 to 0x7E there.
            let second = match bytes.get(at + 1) {
                Some(&s) if (s ^ b) & 0x80 == 0 && (0x21..=0x7E).contains(&(s & 0x7F)) => s,
                _ => {
                    out.push(char::REPLACEMENT_CHARACTER);
                    return at + 1;
                }
            };
            match set {
                Set::Double(encoding) => out.push_str(
                    &encoding
                        .decode_without_bom_handling(&[b | 0x80, second | 0x80])
                        .0,
                ),
                _ => out.push(char::REPLACEMENT_CHARACTER),
            }
            return at + 2;
        }
        Set::Unknown => out.push(char::REPLACEMENT_CHARACTER),
    }
    at + 1
}

/// Decodes the UTF-8 segment from `from` to its `ESC % @` (or the end); returns where the text
/// goes on after it.
fn utf8_segment(bytes: &[u8], from: usize, out: &mut String) -> usize {
    let rest = &bytes[from..];
    let end = rest
        .windows(UTF8_END.len())
        .position(|w| w == UTF8_END)
        .unwrap_or(rest.len());
    out.push_str(&String::from_utf8_lossy(&rest[..end]));
    from + (end + UTF8_END.len()).min(rest.len())
}

/// Decodes the extended segment whose length bytes start at `from`: the encoding's name (an X
/// charset registry and encoding, as `big5-0`), STX, then the text in that encoding. Returns
/// where the text goes on after it.
fn extended_segment(bytes: &[u8], from: usize, out: &mut String) -> usize {
    let (m, l) = match (bytes.get(from), bytes.get(from + 1)) {
        (Some(&m), Some(&l)) if m >= 0x80 && l >= 0x80 => (m, l),
        _ => return from,
    };
    let len = usize::from(m - 0x80) * 128 + usize::from(l - 0x80);
    let start = from + 2;
    let end = start.saturating_add(len).min(bytes.len());
    let segment = &bytes[start..end];
    let Some(stx) = segment.iter().position(|&b| b == STX) else {
        out.push(char::REPLACEMENT_CHARACTER);
        return end;
    };
    let text = &segment[stx + 1..];
    match named_encoding(&segment[..stx]) {
        Some(encoding) => out.push_str(&encoding.decode_without_bom_handling(text).0),
        None if !text.is_empty() => out.push(char::REPLACEMENT_CHARACTER),
        None => {}
    }
    end
}

/// The encoding an extended segment names (`big5-0`, `gbk-0`, `iso8859-15`), if encoding_rs
/// has it.
fn named_encoding(name: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let name = core::str::from_utf8(name).ok()?;
    if let Some(encoding) = encoding_rs::Encoding::for_label(name.as_bytes()) {
        return Some(encoding);
    }
    // The charset registry without its encoding (`big5` of `big5-0`).
    let registry = name.rsplit_once('-').map_or(name, |(registry, _)| registry);
    if registry.eq_ignore_ascii_case("big5hkscs") {
        return Some(encoding_rs::BIG5);
    }
    encoding_rs::Encoding::for_label(registry.as_bytes())
}

#[cfg(test)]
mod tests {
    #[test]
    fn korean() {
        const UTF8: &str = "가나다";
        const COMP: &[u8] = &[
            27, 37, 71, 234, 176, 128, 235, 130, 152, 235, 139, 164, 27, 37, 64,
        ];
        assert_eq!(crate::utf8_to_compound_text(UTF8), COMP);
        assert_eq!(crate::compound_text_to_utf8(COMP).unwrap(), UTF8);
    }

    #[test]
    fn iso_2011_jp() {
        const UTF8: &str = "東京";
        const COMP: &[u8] = &[27, 36, 40, 66, 69, 108, 53, 126];
        assert_eq!(crate::compound_text_to_utf8(COMP).unwrap(), UTF8);
    }

    fn decoded(bytes: &[u8]) -> alloc::string::String {
        crate::compound_text_to_utf8(bytes).unwrap()
    }

    /// What Xlib's `Xutf8TextListToTextProperty` writes for ibus-x11, by locale.
    #[test]
    fn what_xlib_writes() {
        // zh_TW.UTF-8: Chinese in a `big5-0` extended segment, after plain ASCII.
        let big5 = [
            0x1b, 0x25, 0x2f, 0x32, 0x80, 0x8b, b'b', b'i', b'g', b'5', b'-', b'0', 0x02, 0xa7,
            0x41, 0xa6, 0x6e,
        ];
        assert_eq!(decoded(&big5), "你好");
        let mixed = [
            b'n', b' ', 0x1b, 0x25, 0x2f, 0x32, 0x80, 0x89, b'b', b'i', b'g', b'5', b'-', b'0',
            0x02, 0xa7, 0x41,
        ];
        assert_eq!(decoded(&mixed), "n 你");
        // C.UTF-8: GB 2312, then JIS X 0208, in GL.
        let gl = [
            0x1b, 0x24, 0x28, 0x41, 0x44, 0x63, 0x1b, 0x24, 0x28, 0x42, 0x39, 0x25,
        ];
        assert_eq!(decoded(&gl), "你好");
        // An ISO 8859-1 letter is a bare byte in GR.
        assert_eq!(decoded(&[b'a', 0xe9]), "aé");
        // Characters outside the locale's sets go in a UTF-8 segment.
        assert_eq!(
            decoded(&[b'x', 0x1b, 0x25, 0x47, 0xf0, 0x9f, 0x98, 0x80, 0x1b, 0x25, 0x40, b'y']),
            "x😀y"
        );
        assert_eq!(decoded(b"ni hao"), "ni hao");
    }

    #[test]
    fn sets_in_the_upper_half() {
        // GB 2312 designated to GR, after ASCII in GL.
        assert_eq!(
            decoded(&[b'a', 0x1b, 0x24, 0x29, 0x41, 0xc4, 0xe3, b'b']),
            "a你b"
        );
        // ISO 8859-5 (Cyrillic) in GR.
        assert_eq!(decoded(&[0x1b, 0x2d, 0x4c, 0xbf, 0xe0]), "Пр");
        // JIS X 0201 Katakana in GR.
        assert_eq!(decoded(&[0x1b, 0x29, 0x49, 0xb1]), "ｱ");
    }

    #[test]
    fn what_cannot_be_read_becomes_a_replacement() {
        const R: char = char::REPLACEMENT_CHARACTER;
        // CNS 11643, which encoding_rs doesn't have: one per character.
        assert_eq!(
            decoded(&[0x1b, 0x24, 0x29, 0x47, 0xc4, 0xa1, b'.']),
            alloc::format!("{R}.")
        );
        // An unknown extended segment, a broken one, a lone escape and a cut-off character.
        let unknown = [
            0x1b, 0x25, 0x2f, 0x31, 0x80, 0x85, b'x', b'-', b'0', 0x02, 0x41, b'k',
        ];
        assert_eq!(decoded(&unknown), alloc::format!("{R}k"));
        assert_eq!(decoded(&[0x1b, 0x25, 0x2f, 0x31, 0x80]), "");
        assert_eq!(decoded(&[b'a', 0x1b]), "a");
        assert_eq!(
            decoded(&[0x1b, 0x24, 0x28, 0x41, 0x44]),
            alloc::format!("{R}")
        );
        // A UTF-8 segment with no end, and broken UTF-8 in one.
        assert_eq!(decoded(&[0x1b, 0x25, 0x47, b'o', b'k']), "ok");
        assert_eq!(
            decoded(&[0x1b, 0x25, 0x47, 0xff, 0x1b, 0x25, 0x40]),
            alloc::format!("{R}")
        );
        // A direction sequence is left out.
        assert_eq!(decoded(&[b'a', 0x9b, b'2', b']', b'b', 0x9b, b']']), "ab");
    }
}
