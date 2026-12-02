//! Global search index ("This PC"): like Everything, but **without admin rights and without
//! bundling third-party programs**.
//!
//! Everything reads the NTFS MFT directly, which needs the volume handle (`\\.\C:`) and admin
//! rights. Instead:
//! - **Build**: several background threads walk directories (`Fs::read_dir` returns name, size,
//!   mtime and attributes without opening files). Symlinks and junctions are not followed
//!   (cycles), and a few system folders are skipped.
//! - **Storage**: each node holds its parent with the flags in its top bits and a name offset in
//!   a string pool (8 bytes); size and mtime live in separate columns (8 bytes; the few sizes
//!   of 4 GiB and more in a small table of their own). The pool is one big string holding each
//!   distinct name once, with its char mask and length, and for a name with Han characters its
//!   pinyin spellings (#217, `crate::pinyin`), so `bg` finds 报告.docx without spelling names
//!   on every keystroke.
//! - **Query** (syntax in [`crate::index_query`]): a first pass goes over the distinct names
//!   (a name shared by many items is matched once), rejecting impossible ones with the char
//!   mask (a single AND) and handing the rest to nucleo. Then threads take small chunks of
//!   items (faster cores do more), apply filters and look each name up in the first pass;
//!   per-thread top results are merged. Full paths are built only for the winners. Can search
//!   only within the previous matches (narrowing while typing; item by item, no first pass). A
//!   query of short terms that most names have (`a`) also goes item by item: its matching is too
//!   cheap for the first pass to pay.
//! - **Updates**: changes after the build go into an [`Overlay`] (added/removed paths) that
//!   queries merge in; too many triggers a rebuild.
//! - **Folder sizes** ([`Index::child_dir_sizes`]): one pass over the nodes sums every file under
//!   each subfolder, with the overlay applied, instead of walking the disk. Same rules as
//!   [`crate::dirsize`]: links are not counted, every hard link name counts. Folders the rules
//!   skip (build folders, exclusions) are counted while the index is built from a whole-volume
//!   listing, which has their contents anyway ([`IndexedDirSize::skipped`]), so a whole drive
//!   is counted without walking them.
//!
//! Background threads only.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Matcher, Utf32Str};

use crate::entry::{Entry, EntryKind};
use crate::fs::Fs;
use crate::index_query::{NameMatch, Query, exact_text, fuzzy_text};
use crate::journal::{Cursor, LISTED_ROOT, ListSink, Listed};

/// No parent (root).
const NO_PARENT: u32 = u32::MAX;
const FLAG_DIR: u8 = 1;
const FLAG_HIDDEN: u8 = 2;
/// Symlink, junction or mount point (to a file or a folder).
const FLAG_LINK: u8 = 4;
/// A real folder whose contents are not in the index (build folders, exclusions, hidden system
/// folders, cloud placeholder folders).
const FLAG_PRUNED: u8 = 8;
/// On a file (never with [`FLAG_DIR`] or [`FLAG_LINK`]): a cloud placeholder whose contents aren't
/// on this device ([`Entry::is_cloud_placeholder`]). The bit is [`FLAG_PRUNED`]'s, which only
/// folders carry, so a node stays 8 bytes.
const FLAG_CLOUD: u8 = FLAG_PRUNED;
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`: what an item of a cloud placeholder carries, so
/// [`Entry::is_cloud_placeholder`] holds for it as for a listed one.
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// `FILE_ATTRIBUTE_DIRECTORY`.
const ATTR_DIRECTORY: u32 = 0x10;
/// The attributes of a cloud file whose contents aren't on this device, as
/// [`Entry::is_cloud_placeholder`] reads them (recall on data access, recall on open, offline).
const ATTR_NOT_HERE: u32 = ATTR_RECALL_ON_DATA_ACCESS | 0x4_0000 | 0x1000;

/// The cluster size skipped folders' space on disk is counted for ([`IndexedDirSize::skipped`]):
/// NTFS's default, which nearly every drive has. A count for another size walks those folders.
pub const SKIPPED_CLUSTER: u64 = 4096;
/// Words of one skipped folder's totals: bytes, space on disk, files, folders, then bytes per
/// [`crate::dirsize::Category`].
const SKIPPED_WORDS: usize = 4 + crate::dirsize::CATEGORY_COUNT;
/// In a skipped folder's bytes: its totals aren't known (a folder inside it the listing doesn't go
/// into, such as a hidden system one, which a walk would count).
const SKIPPED_UNKNOWN: u64 = u64::MAX;
/// What [`Index::add_entries`] gives for a folder the rules skip that a walk would go into (build
/// folders, exclusions): its id with this bit.
const RULE_SKIPPED: u32 = 1 << 30;
/// While a listing is added: what the items inside the `k`-th skipped folder map to (this plus
/// `k`; ids are below it).
const IN_SKIPPED: u32 = 1 << PARENT_BITS;

/// Whether node flags mark a cloud placeholder file ([`FLAG_CLOUD`]).
const fn is_cloud_file(flags: u8) -> bool {
    flags & (FLAG_DIR | FLAG_LINK | FLAG_CLOUD) == FLAG_CLOUD
}

/// Whether a listed entry is a cloud placeholder file, as the index records it ([`FLAG_CLOUD`]).
const fn cloud_file(entry: &Entry) -> bool {
    matches!(entry.kind, EntryKind::File) && entry.is_cloud_placeholder()
}

/// `FILE_ATTRIBUTE_READONLY`.
const ATTR_READONLY: u32 = 0x1;
/// `FILE_ATTRIBUTE_HIDDEN`.
const ATTR_HIDDEN: u32 = 0x2;
/// `FILE_ATTRIBUTE_SYSTEM`.
const ATTR_SYSTEM: u32 = 0x4;
/// `FILE_ATTRIBUTE_ARCHIVE`.
const ATTR_ARCHIVE: u32 = 0x20;
/// The attributes an index keeps per item, a bit each in its attribute byte: the ones the
/// Attributes column shows ([`crate::entry::attribute_letters`]).
const KEPT_ATTRS: [u32; 4] = [ATTR_READONLY, ATTR_HIDDEN, ATTR_SYSTEM, ATTR_ARCHIVE];

/// The attribute byte an index keeps for `attributes` (see [`KEPT_ATTRS`]).
const fn attr_byte(attributes: u32) -> u8 {
    let mut byte = 0;
    let mut bit = 0;
    while bit < KEPT_ATTRS.len() {
        if attributes & KEPT_ATTRS[bit] != 0 {
            byte |= 1 << bit;
        }
        bit += 1;
    }
    byte
}

/// The attributes an attribute byte stands for ([`attr_byte`] back).
const fn attrs_of(byte: u8) -> u32 {
    let mut attributes = 0;
    let mut bit = 0;
    while bit < KEPT_ATTRS.len() {
        if byte & (1 << bit) != 0 {
            attributes |= KEPT_ATTRS[bit];
        }
        bit += 1;
    }
    attributes
}

/// Each folder's children, so a search visits just a folder's subtree instead of going over the
/// whole index (#563). Kept beside an installed index ([`Index::index_children`]), never saved:
/// a `u32` per item, a `u32` per folder that has children, and a bit and a half per item for
/// finding a folder's place.
#[derive(Debug, Default)]
struct Children {
    /// A bit per node id: the node has children.
    parents: Vec<u64>,
    /// Folders with children among the ids before each 64 (where `parents` ranks them).
    rank: Vec<u32>,
    /// Where each folder with children has them in `kids`, in id order; one more at the end.
    starts: Vec<u32>,
    /// Every child, folder by folder, each folder's in id order (the order they were listed).
    kids: Vec<u32>,
    /// The roots' nodes.
    roots: Vec<u32>,
}

impl Children {
    /// The table for `nodes` (parents before children): three passes over them.
    fn of(nodes: &[Node]) -> Self {
        let words = nodes.len().div_ceil(64);
        let mut parents = vec![0u64; words];
        let mut roots = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let parent = node.parent() as usize;
            if node.parent() == NO_PARENT {
                roots.push(u32::try_from(i).unwrap_or(NO_PARENT));
            } else if let Some(word) = parents.get_mut(parent / 64) {
                *word |= 1 << (parent % 64);
            }
        }
        let mut rank = Vec::with_capacity(words);
        let mut total = 0u32;
        for word in &parents {
            rank.push(total);
            total += word.count_ones();
        }
        let mut table = Self {
            parents,
            rank,
            starts: Vec::new(),
            kids: Vec::new(),
            roots,
        };
        let folders = total as usize;
        let mut starts = vec![0u32; folders + 1];
        for node in nodes {
            if let Some(slot) = table.slot(node.parent()) {
                starts[slot + 1] += 1;
            }
        }
        for slot in 0..folders {
            starts[slot + 1] += starts[slot];
        }
        let mut next = starts.clone();
        let mut kids = vec![0u32; starts[folders] as usize];
        for (i, node) in nodes.iter().enumerate() {
            if let Some(slot) = table.slot(node.parent()) {
                kids[next[slot] as usize] = u32::try_from(i).unwrap_or(NO_PARENT);
                next[slot] += 1;
            }
        }
        table.starts = starts;
        table.kids = kids;
        table
    }

    /// Where folder `id` is among the folders with children, if it has any.
    fn slot(&self, id: u32) -> Option<usize> {
        let id = id as usize;
        let word = *self.parents.get(id / 64)?;
        let bit = 1u64 << (id % 64);
        (word & bit != 0)
            .then(|| self.rank[id / 64] as usize + (word & (bit - 1)).count_ones() as usize)
    }

    /// The children of node `id` (none for a file or an empty folder).
    fn of_folder(&self, id: u32) -> &[u32] {
        let Some(slot) = self.slot(id) else {
            return &[];
        };
        &self.kids[self.starts[slot] as usize..self.starts[slot + 1] as usize]
    }
}
/// Folders never entered: the system recycle bin, restore data and Windows Update staging, and on
/// NAS shares their snapshots (each a full copy of the share), recycle bins and thumbnail caches
/// (Synology, QNAP, NetApp, ZFS, snapper and others).
const SKIP_DIRS: [&str; 14] = [
    "$recycle.bin",
    "system volume information",
    "$windows.~bt",
    "$windows.~ws",
    "#snapshot",
    "#recycle",
    "@eadir",
    "@recycle",
    "@recently-snapshot",
    ".@__thumb",
    ".snapshot",
    ".snapshots",
    "~snapshot",
    ".zfs",
];

/// Whether a folder (lowercase name) is never entered: one of [`SKIP_DIRS`], or a single
/// snapshot of a share by its time stamp (`GMT+08-2026.10.13-08.00.02` on Synology,
/// `@GMT-2026.10.13-00.00.00` from Samba and Windows previous versions). Those also show up
/// outside a snapshot folder, through a link on the server or a share of the snapshot folder,
/// and each is a whole copy of the share.
pub fn is_skipped_dir(name_lower: &str) -> bool {
    SKIP_DIRS.contains(&name_lower) || is_snapshot_name(name_lower)
}

/// `[@]gmt[±hh[:mm]]-yyyy.mm.dd-hh.mm.ss` (lowercase).
fn is_snapshot_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('@').unwrap_or(name).strip_prefix("gmt") else {
        return false;
    };
    // `yyyy.mm.dd-hh.mm.ss`: digits with dots, one dash in the middle.
    let stamp = |s: &str| {
        s.len() == 19
            && s.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 | 13 | 16 => b == b'.',
                10 => b == b'-',
                _ => b.is_ascii_digit(),
            })
    };
    if rest.strip_prefix('-').is_some_and(stamp) {
        return true;
    }
    // With a zone offset: `+08`, `-0530`, `+05:30`.
    let Some(zone) = rest.strip_prefix(['+', '-']) else {
        return false;
    };
    let digits = zone
        .find(|c: char| !c.is_ascii_digit() && c != ':')
        .unwrap_or(zone.len());
    digits > 0 && zone[digits..].strip_prefix('-').is_some_and(stamp)
}
/// Build output and package cache folders (not entered with "skip build folders", but the folder
/// itself stays findable): often hundreds of thousands of churning files nobody searches for.
pub const BUILD_DIRS: [&str; 12] = [
    "node_modules",
    ".git",
    "__pycache__",
    ".venv",
    ".gradle",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".pnpm-store",
    ".yarn",
];

/// Whether a folder is build output or a package cache. `siblings` are the other names in the
/// same folder (lowercase), used to recognize projects: `target` next to `Cargo.toml`,
/// `bin`/`obj` next to a `.csproj` and the like.
pub fn is_build_dir<'a>(name_lower: &str, siblings: &mut impl Iterator<Item = &'a str>) -> bool {
    if is_named_build_dir(name_lower) {
        return true;
    }
    match name_lower {
        "target" => siblings.any(|s| s == "cargo.toml"),
        "bin" | "obj" => siblings
            .any(|s| s.ends_with(".csproj") || s.ends_with(".fsproj") || s.ends_with(".vbproj")),
        _ => false,
    }
}

/// Build or package cache folder by name alone (`node_modules`, `.git`...; not ones like
/// `target` that need their siblings).
pub fn is_named_build_dir(name_lower: &str) -> bool {
    BUILD_DIRS.contains(&name_lower)
}

// The saved file is used directly as memory, so little-endian only (x64 and ARM64 Windows both
// are).
#[cfg(target_endian = "big")]
compile_error!("index files are little-endian");
const _: () = assert!(size_of::<Node>() == 8 && align_of::<Node>() == 4);

/// Name hash (FNV-1a; only finds candidate duplicates, contents are compared afterwards).
fn name_hash(name: &str) -> u64 {
    crate::hash::fnv1a(name.as_bytes())
}

/// File format magic (a version mismatch fails to load and we just rebuild). 7 (0.10): 8-byte
/// nodes with the flags in the parent's top bits, each distinct name once with its char mask and
/// length, 4-byte sizes with the few of 4 GiB - 1 and more in a table of their own (see
/// [`Index::write_to`]).
/// 8 (0.11): the pruned bit on a file marks a cloud placeholder ([`FLAG_CLOUD`]); an index of 7
/// doesn't know them, so it is rebuilt. Names with Han characters carry their pinyin spellings
/// in the pool (#217, [`SPELLED`]), and the folders the rules skip have their totals when the
/// index was built from a listing (`skipped_ids`).
const MAGIC: &[u8; 8] = b"ARKEIDX8";
/// Items taken per chunk when querying.
const CHUNK: usize = 16 * 1024;
/// Bits of a node's parent id; the flags take the 4 above.
const PARENT_BITS: u32 = 28;
/// A stored parent of all ones is a root ([`NO_PARENT`]).
const PARENT_MASK: u32 = (1 << PARENT_BITS) - 1;
/// Most items an index holds (ids below [`PARENT_MASK`]; about 268 million).
const MAX_ITEMS: usize = PARENT_MASK as usize;
/// Longest name the pool stores, in bytes (a file name is at most 765). A longer one is skipped.
const NAME_MAX: usize = 0x3FFF;
/// First prefix byte of a name of 127 bytes or more: two bytes of 7 bits each follow with its
/// length. Shorter names take one byte, their length. Every prefix byte is ASCII, so the pool
/// stays valid UTF-8.
const LONG_NAME: u8 = 0x7F;

/// Nodes on disk match the in-memory layout (8 bytes, little-endian), so the file can be mapped
/// directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
struct Node {
    /// Parent id in the low [`PARENT_BITS`] ([`PARENT_MASK`] for a root), flags above.
    up: u32,
    /// Where the name's entry starts in the pool ([`name_entry`]); identical names share one.
    name: u32,
}

impl Node {
    /// `parent` is below [`PARENT_MASK`] or [`NO_PARENT`]; `flags` fit in 4 bits.
    fn new(parent: u32, name: u32, flags: u8) -> Self {
        let parent = if parent == NO_PARENT {
            PARENT_MASK
        } else {
            parent & PARENT_MASK
        };
        Self {
            up: parent | (u32::from(flags) << PARENT_BITS),
            name,
        }
    }

    /// Parent id, [`NO_PARENT`] for a root.
    const fn parent(self) -> u32 {
        match self.up & PARENT_MASK {
            PARENT_MASK => NO_PARENT,
            parent => parent,
        }
    }

    const fn flags(self) -> u8 {
        (self.up >> PARENT_BITS) as u8
    }

    fn add_flags(&mut self, flags: u8) {
        self.up |= u32::from(flags) << PARENT_BITS;
    }
}

/// Marks a size of 4 GiB - 1 or more in [`Index`]'s 4-byte size column; the real one is in its
/// big sizes.
const SIZE_BIG: u32 = u32::MAX;

/// An index's sizes: 4 bytes per item, the few of 4 GiB - 1 and more looked up by id.
#[derive(Clone, Copy)]
struct Sizes<'a> {
    small: &'a [u32],
    /// Ids whose size is [`SIZE_BIG`], ascending.
    big_ids: &'a [u32],
    big: &'a [u64],
}

impl Sizes<'_> {
    /// Size of item `i` (0 past the end; a big one missing from the table, only in a corrupt
    /// file, reads as [`SIZE_BIG`]).
    fn get(self, i: usize) -> u64 {
        match self.small.get(i) {
            Some(&SIZE_BIG) => u32::try_from(i)
                .ok()
                .and_then(|id| self.big_ids.binary_search(&id).ok())
                .and_then(|k| self.big.get(k).copied())
                .unwrap_or_else(|| u64::from(SIZE_BIG)),
            Some(&small) => u64::from(small),
            None => 0,
        }
    }
}

/// One entry of the name pool ([`pool_entry`]).
struct PoolEntry<'a> {
    /// Char mask of the name ([`char_mask`]).
    mask: u32,
    name: &'a str,
    /// The name's pinyin spellings (#217), none for most names.
    spelled: Spelled<'a>,
    /// Where the next entry starts.
    next: usize,
}

/// A name's pinyin spellings as its pool entry keeps them ([`push_entry`]): full pinyin and
/// initials of each way of reading its Han characters ([`crate::pinyin`]).
#[derive(Clone, Copy, Default)]
struct Spelled<'a> {
    /// Char mask of all the spellings together, so a query whose letters they don't have skips
    /// them with one AND, as names are skipped.
    mask: u32,
    count: u8,
    /// The spellings, each after a length prefix like a name's.
    texts: &'a str,
}

impl<'a> Spelled<'a> {
    fn texts(self) -> impl Iterator<Item = &'a str> {
        let mut at = 0;
        (0..self.count).map_while(move |_| {
            let (len, skip) = len_prefix(self.texts.as_bytes(), at)?;
            let text = self.texts.get(at + skip..at + skip + len)?;
            at += skip + len;
            Some(text)
        })
    }

    /// Whether a query needing `needle`'s letters may match a spelling (none: never).
    fn may_match(self, needle: Option<Needle>) -> bool {
        self.count > 0 && needle.is_none_or(|n| n.may_match(self.mask))
    }
}

/// Set in the last byte of a pool entry's char mask (above its 32 bits) when the name's pinyin
/// spellings follow it ([`push_entry`]).
const SPELLED: u8 = 0x10;

/// A char mask stored in [`MASK_BYTES`] bytes of 7 bits from `at` (bits above 32 dropped).
fn mask_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(
        bytes
            .get(at..at + MASK_BYTES)?
            .iter()
            .rev()
            .fold(0u32, |mask, &b| (mask << 7) | u32::from(b)),
    )
}

/// `mask` in [`MASK_BYTES`] bytes of 7 bits each (all ASCII).
fn put_mask(out: &mut [u8], mask: u32) {
    for (k, b) in out.iter_mut().take(MASK_BYTES).enumerate() {
        *b = ((mask >> (7 * k)) & 0x7F) as u8;
    }
}

/// The length prefix at `at` ([`LONG_NAME`]): the length, and the prefix's bytes.
fn len_prefix(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
    match *bytes.get(at)? {
        n if n < LONG_NAME => Some((usize::from(n), 1)),
        LONG_NAME => {
            let (low, high) = (*bytes.get(at + 1)?, *bytes.get(at + 2)?);
            if low >= 0x80 || high >= 0x80 {
                return None;
            }
            Some((usize::from(low) | (usize::from(high) << 7), 3))
        }
        _ => None,
    }
}

/// Writes the length prefix of `len` bytes ([`LONG_NAME`]) to `out` (3 bytes of room) and
/// returns its bytes.
fn put_len(out: &mut [u8; 3], len: usize) -> usize {
    if len < usize::from(LONG_NAME) {
        out[0] = len as u8;
        1
    } else {
        *out = [LONG_NAME, (len & 0x7F) as u8, ((len >> 7) & 0x7F) as u8];
        3
    }
}

/// The pool entry starting at byte `at`, a multiple of 4: the name's char mask (all 32 bits) in
/// [`MASK_BYTES`] bytes of 7 bits, its length prefix (see [`LONG_NAME`]), the name, its pinyin
/// spellings when the mask says so ([`SPELLED`]: their count, their char mask, then each after a
/// length prefix), then zeros to the next multiple of 4. Every byte but the names' is ASCII, so
/// the pool stays valid UTF-8. `None` when the entry isn't well formed (only in a corrupt file,
/// which [`validate`] rejects). Mask, prefix and name sit together, so this reads no other
/// memory than the name itself (and its spellings, which only names with Han characters have).
fn pool_entry(pool: &str, at: usize) -> Option<PoolEntry<'_>> {
    let (name, spelled, next) = entry_parts(pool, at)?;
    let mask = mask_at(pool.as_bytes(), at)?;
    Some(PoolEntry {
        mask,
        name,
        spelled,
        next,
    })
}

/// The name of the pool entry at `at` and where the next entry starts, without reading the
/// mask ([`pool_entry`]).
fn entry_name(pool: &str, at: usize) -> Option<(&str, usize)> {
    entry_parts(pool, at).map(|(name, _, next)| (name, next))
}

/// The name of the pool entry at `at`, its spellings and where the next entry starts.
fn entry_parts(pool: &str, at: usize) -> Option<(&str, Spelled<'_>, usize)> {
    let bytes = pool.as_bytes();
    let has_spellings = *bytes.get(at + MASK_BYTES - 1)? & SPELLED != 0;
    let at = at + MASK_BYTES;
    let (len, skip) = len_prefix(bytes, at)?;
    let start = at + skip;
    let name = pool.get(start..start + len)?;
    let mut end = start + len;
    let mut spelled = Spelled::default();
    if has_spellings {
        let count = *bytes.get(end)?;
        if count >= 0x80 {
            return None;
        }
        let mask = mask_at(bytes, end + 1)?;
        let first = end + 1 + MASK_BYTES;
        let mut at = first;
        for _ in 0..count {
            let (len, skip) = len_prefix(bytes, at)?;
            pool.get(at + skip..at + skip + len)?;
            at += skip + len;
        }
        spelled = Spelled {
            mask,
            count,
            texts: pool.get(first..at)?,
        };
        end = at;
    }
    Some((name, spelled, end.div_ceil(4) * 4))
}

/// The pool entry a node points to (`at`, a multiple of 4; [`pool_entry`]).
fn node_entry(pool: &str, at: u32) -> Option<PoolEntry<'_>> {
    if !at.is_multiple_of(4) {
        return None;
    }
    pool_entry(pool, at as usize)
}

/// The name whose pool entry starts at `at`, a multiple of 4 ([`entry_name`]).
fn name_entry(pool: &str, at: u32) -> Option<&str> {
    if !at.is_multiple_of(4) {
        return None;
    }
    entry_name(pool, at as usize).map(|(name, _)| name)
}

/// Appends `name`'s pool entry ([`pool_entry`]), with its pinyin spellings when it has Han
/// characters (only names whose mask has non-ASCII are looked at). The caller checked it is at
/// most [`NAME_MAX`] bytes; the pool's length is a multiple of 4 before and after.
fn push_entry(names: &mut Names, name: &str) {
    let mask = char_mask(name);
    let spellings: Vec<String> = if mask & MASK_NON_ASCII == 0 {
        Vec::new()
    } else {
        let mut all = crate::pinyin::spellings(name);
        all.retain(|s| s.len() <= NAME_MAX);
        all
    };
    // All below 0x80 (ASCII), so this never fails.
    let push_ascii = |names: &mut Names, bytes: &[u8]| {
        if let Ok(text) = std::str::from_utf8(bytes) {
            names.push_str(text);
        }
    };
    let mut head = [0u8; MASK_BYTES];
    put_mask(&mut head, mask);
    if !spellings.is_empty() {
        head[MASK_BYTES - 1] |= SPELLED;
    }
    let mut prefix = [0u8; 3];
    let used = put_len(&mut prefix, name.len());
    push_ascii(names, &head);
    push_ascii(names, &prefix[..used]);
    names.push_str(name);
    let mut written = MASK_BYTES + used + name.len();
    if !spellings.is_empty() {
        let mut section = [0u8; 1 + MASK_BYTES];
        // At most `pinyin::MAX_SPELLINGS`, far below 0x80.
        section[0] = spellings.len().min(0x7F) as u8;
        put_mask(
            &mut section[1..],
            spellings.iter().fold(0, |m, s| m | char_mask(s)),
        );
        push_ascii(names, &section);
        written += section.len();
        for text in spellings.iter().take(0x7F) {
            let used = put_len(&mut prefix, text.len());
            push_ascii(names, &prefix[..used]);
            names.push_str(text);
            written += used + text.len();
        }
    }
    let pad = (4 - written % 4) % 4;
    push_ascii(names, &[0u8; 3][..pad]);
}

/// Appends `name`'s entry to an index's pool, marking every [`NAME_CHUNK`]-th one in `marks`
/// (`count` entries so far).
fn push_name(names: &mut Names, marks: &mut Column<u32>, count: &mut usize, name: &str) {
    if count.is_multiple_of(NAME_CHUNK)
        && let Ok(at) = u32::try_from(names.len())
    {
        marks.push(at);
    }
    *count += 1;
    push_entry(names, name);
}

/// Distinct names per piece of a query's first pass ([`Index::match_names`]).
const NAME_CHUNK: usize = 4096;

/// Terms of at most this many chars are matched as substrings ([`fuzzy_text`]), the cheapest
/// match there is: for a query of only such terms the first pass may not pay
/// ([`Index::first_pass_pays`]).
const SHORT_TERM: usize = 2;
/// Distinct names the char mask is tried on to tell how broad a query of short terms is, spread
/// over the whole pool ([`Index::mask_share`]).
const SAMPLE_NAMES: usize = 4096;
/// The share of sampled names (out of [`BROAD_OF`]) the char mask lets through from which a query
/// of short terms is matched item by item ([`Index::first_pass_pays`]).
const BROAD_SHARE: usize = 8;
const BROAD_OF: usize = 16;

/// Bytes of a pool entry's char mask: 7 bits each (ASCII, so the pool stays valid UTF-8), enough
/// for all 32 bits of [`char_mask`].
const MASK_BYTES: usize = 5;
const _: () = assert!(MASK_BYTES * 7 >= u32::BITS as usize);

/// One search hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexHit {
    /// Absolute path of the match.
    pub path: PathBuf,
    /// Folder (or link to a folder).
    pub is_dir: bool,
    /// File size (0 for folders).
    pub size: u64,
    /// Last write time; `None` if unknown.
    pub modified: Option<SystemTime>,
    /// Matched byte ranges in the name, for highlighting.
    pub highlights: Vec<std::ops::Range<usize>>,
    score: u32,
    /// A cloud placeholder file whose contents aren't on this device.
    cloud: bool,
    /// The attributes the Attributes column shows ([`attr_byte`]).
    attrs: u8,
}

impl IndexHit {
    /// Match score (higher is better), used to sort when merging results from several indexes.
    pub const fn score(&self) -> u32 {
        self.score
    }

    /// The attributes the index knows for an entry of this hit: the ones the Attributes column
    /// shows, and whether it's a cloud placeholder file ([`Entry::is_cloud_placeholder`]), so
    /// nothing reads it by accident.
    pub const fn attributes(&self) -> u32 {
        let attributes = attrs_of(self.attrs);
        if self.cloud {
            attributes | ATTR_RECALL_ON_DATA_ACCESS
        } else {
            attributes
        }
    }

    /// A hit for an item found outside the index (see [`crate::rank::frecent_hits`]).
    pub(crate) const fn new(
        path: PathBuf,
        is_dir: bool,
        size: u64,
        modified: Option<SystemTime>,
        highlights: Vec<std::ops::Range<usize>>,
        score: u32,
    ) -> Self {
        Self {
            path,
            is_dir,
            size,
            modified,
            highlights,
            score,
            cloud: false,
            attrs: 0,
        }
    }

    /// Construct a hit produced by an external search engine (such as Everything), ready to be
    /// ranked alongside visit history via [`crate::rank::merge`].
    pub const fn from_external(
        path: PathBuf,
        is_dir: bool,
        size: u64,
        modified: Option<SystemTime>,
        score: u32,
        attributes: u32,
    ) -> Self {
        Self {
            path,
            is_dir,
            size,
            modified,
            highlights: Vec::new(),
            score,
            cloud: !is_dir && (attributes & ATTR_NOT_HERE) != 0,
            attrs: attr_byte(attributes),
        }
    }
}

/// Matches paths against the name part (and folder part, `docs\report`) of a query the way the
/// index does. Built once per query and reused: a matcher is too costly to create per path.
pub(crate) struct PathMatcher {
    name: Pattern,
    dir: Option<Pattern>,
    /// Left out ([`NameMatch::Similar`]).
    exact: Option<ExactMatch>,
    matcher: Matcher,
    buf: Vec<char>,
    indices: Vec<u32>,
}

impl PathMatcher {
    /// `None` when the query has no name part.
    pub(crate) fn new(query: &Query) -> Option<Self> {
        let (dir_part, name_part) = split_query(query.text.trim());
        if name_part.is_empty() {
            return None;
        }
        Some(Self {
            name: name_pattern(name_part, query.names),
            dir: dir_part.map(|d| dir_pattern(d, query.names)),
            exact: ExactMatch::of(dir_part, name_part, query.names),
            matcher: Matcher::new(nucleo::Config::DEFAULT.match_paths()),
            buf: Vec::new(),
            indices: Vec::new(),
        })
    }

    /// The score and the highlighted byte ranges in the name; `None` when it doesn't match.
    pub(crate) fn matches(&mut self, path: &Path) -> Option<(u32, Vec<std::ops::Range<usize>>)> {
        let name = path.file_name()?.to_string_lossy();
        self.indices.clear();
        let score = crate::pinyin::name_indices(
            &self.name,
            &name,
            &mut self.matcher,
            &mut self.buf,
            &mut self.indices,
        )?;
        if let Some(dir) = &self.dir {
            let parent = path.parent()?.to_string_lossy();
            dir.score(Utf32Str::new(&parent, &mut self.buf), &mut self.matcher)?;
        }
        if let Some(exact) = &self.exact
            && exact.matches(
                &name,
                || {
                    path.parent()
                        .map_or_default(|p| p.to_string_lossy().into_owned())
                },
                &mut self.matcher,
                &mut self.buf,
            )
        {
            return None;
        }
        Some((
            score,
            crate::filter::char_ranges_to_bytes(&name, &mut self.indices),
        ))
    }
}

/// What to skip while building.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildRules {
    /// Don't enter build output and package cache folders (see [`is_build_dir`]).
    pub skip_build_dirs: bool,
    /// User-excluded folders: the folder itself is findable, its contents are not indexed.
    pub excluded: Vec<PathBuf>,
    /// Stop entering folders once the index holds this many items (network shares, which can be
    /// far larger than anyone searches); `None` for no limit.
    pub max_items: Option<usize>,
}

/// Path comparison key: lowercase, no trailing `\`.
pub(crate) fn path_key(path: &Path) -> String {
    let mut s = path.to_string_lossy().to_lowercase();
    while s.len() > 3 && (s.ends_with('\\') || s.ends_with('/')) {
        s.pop();
    }
    s
}

impl BuildRules {
    /// Fingerprint of the exclusion list, stored in the saved index so changing the list
    /// invalidates it. 0 when nothing is excluded (also what older saves have).
    pub fn fingerprint(&self) -> u32 {
        if self.excluded.is_empty() {
            return 0;
        }
        let mut keys: Vec<String> = self.excluded.iter().map(|p| path_key(p)).collect();
        keys.sort();
        keys.dedup();
        // Each key with a NUL after it, so `ab`,`c` and `a`,`bc` differ.
        let hash = keys.iter().fold(crate::hash::FNV1A_START, |h, k| {
            crate::hash::fnv1a_more(crate::hash::fnv1a_more(h, k.as_bytes()), &[0])
        });
        // 31 bits (the lowest bit of the saved options field is "skip build folders"); never 0.
        ((hash ^ (hash >> 31) ^ (hash >> 62)) as u32 & 0x7FFF_FFFF).max(1)
    }

    /// Whether this folder is one the user excluded (not entered).
    fn excludes(&self, dir: &Path) -> bool {
        !self.excluded.is_empty() && {
            let key = path_key(dir);
            self.excluded.iter().any(|e| path_key(e) == key)
        }
    }

    /// Whether the path is inside an excluded folder (the folder itself doesn't count); decides
    /// whether watch or journal changes are recorded.
    pub fn is_inside_excluded(&self, path: &Path) -> bool {
        self.excluded_folder_of(path).is_some()
    }

    /// The excluded folder the path is inside ([`Self::is_inside_excluded`]).
    pub fn excluded_folder_of(&self, path: &Path) -> Option<&Path> {
        if self.excluded.is_empty() {
            return None;
        }
        let key = path_key(path);
        self.excluded
            .iter()
            .find(|e| {
                let e = path_key(e);
                key.len() > e.len()
                    && key.starts_with(&e)
                    && (e.ends_with('\\') || key.as_bytes()[e.len()] == b'\\')
            })
            .map(PathBuf::as_path)
    }
}

/// Lists a whole root in one go (see [`crate::journal::Journal::list`]).
pub type Lister<'a> = &'a (dyn Fn(&Path, ListSink) -> io::Result<()> + Sync);

/// A built index. Immutable once built; changes go into the [`Overlay`].
#[derive(Default, Debug)]
pub struct Index {
    roots: Vec<PathBuf>,
    nodes: Column<Node>,
    /// Size in bytes, or [`SIZE_BIG`] for 4 GiB - 1 and more: those are in `big_ids` and
    /// `big_sizes` (see [`Sizes`]). Few files are that large, so this halves the column.
    sizes: Column<u32>,
    /// Ids whose size is [`SIZE_BIG`], ascending.
    big_ids: Column<u32>,
    /// Their sizes, in the same order.
    big_sizes: Column<u64>,
    /// Modified time in Unix seconds, 0 if unknown.
    mtimes: Column<u32>,
    /// The attributes the Attributes column shows, a bit each ([`attr_byte`]).
    attrs: Column<u8>,
    /// Folders the rules skip (build folders, exclusions) whose contents a whole-volume listing
    /// had, by id, ascending: a count of a drive takes their totals instead of walking them
    /// ([`IndexedDirSize::skipped`]). Only from listings; a walk never goes into them.
    skipped_ids: Column<u32>,
    /// What each holds, [`SKIPPED_WORDS`] words per folder in the same order (space on disk for
    /// [`SKIPPED_CLUSTER`]-byte clusters).
    skipped: Column<u64>,
    names: Names,
    /// Where every [`NAME_CHUNK`]-th entry of `names` starts: a query's first pass splits the
    /// pool there ([`Index::match_names`]).
    name_marks: Column<u32>,
    /// Entries in `names`.
    name_count: usize,
    /// Build start time (Unix seconds).
    built_at: u64,
    /// Journal position per root before walking (only with the background service); the next
    /// start replays changes from here.
    cursors: Vec<Option<Cursor>>,
    /// Whether build folders were skipped (a settings change invalidates the save).
    skipped_build_dirs: bool,
    /// Exclusions used for the build ([`BuildRules::fingerprint`]; 0 for none).
    excluded_hash: u32,
    /// Build-time only: one node per distinct name, found by [`name_hash`], so each name is
    /// stored once in the pool. Holds just the node id (4 bytes a name; a map keyed by the hash
    /// would take 16). Dropped after the build.
    dedup: Option<hashbrown::HashTable<u32>>,
    /// Each folder's children, once the index is installed ([`Index::index_children`]).
    children: Option<Children>,
}

/// Build progress: items listed so far.
#[derive(Default, Debug)]
pub struct BuildProgress {
    /// Items listed so far; updated from the walker threads.
    pub scanned: AtomicUsize,
    /// Items and name bytes of the index this build replaces (0 for a first build). Memory for
    /// about that much is set aside up front instead of growing into it.
    pub expected: (AtomicUsize, AtomicUsize),
    /// Folders a refresh took over from the old index without listing them (see
    /// [`Index::refresh`]).
    pub reused: AtomicUsize,
    /// Roots that couldn't be listed (see [`Index::roots_failed`]).
    pub failed_roots: AtomicUsize,
    /// Set by the caller when there's no index to search yet: the walk then puts a copy of what
    /// it has so far in `partial` every few seconds.
    pub want_partial: AtomicBool,
    /// What the walk has so far (see `want_partial`); emptied when it ends.
    pub partial: parking_lot::Mutex<Option<Arc<Index>>>,
}

/// Receives the items of [`Index::items_under`] one at a time: the path relative to the folder
/// asked about (`sub\file.txt`) and the item as a listing gives it (of the attributes only Hidden
/// is known). [`ControlFlow::Break`] stops the pass.
pub type ItemSink<'a> = dyn FnMut(&str, Entry) -> std::ops::ControlFlow<()> + 'a;

/// What [`Index::items_under`] has below a folder besides the items it handed over.
#[derive(Clone, Debug, Default)]
pub struct IndexedTree {
    /// Folders there whose contents the index doesn't have (build folders with "skip build
    /// folders", exclusions, hidden system folders), relative like the items: a search walks
    /// these itself. Snapshots and recycle bins aren't among them.
    pub unindexed: Vec<String>,
}

/// An item of [`Index::items_under`] as a listing gives it: the attributes the Attributes column
/// shows (`attrs`, with Hidden as `hidden` says) and, for a file, whether it's a cloud placeholder.
fn indexed_entry(
    name: &str,
    kind: EntryKind,
    size: u64,
    mtime: u32,
    hidden: bool,
    cloud: bool,
    attrs: u8,
) -> Entry {
    let mut attributes = attrs_of(attrs) & !ATTR_HIDDEN;
    if hidden {
        attributes |= ATTR_HIDDEN;
    }
    if cloud && kind == EntryKind::File {
        attributes |= ATTR_RECALL_ON_DATA_ACCESS;
    }
    Entry::new(name, kind, size, to_system_time(mtime), attributes)
}

/// What [`Index::items_under`] keeps while it goes over the nodes below a folder.
struct Below {
    /// Changes since the build below the folder, by relative path (lowercase).
    added: HashMap<String, (String, Seen)>,
    removed: HashSet<String>,
    /// Hidden folders left out (lowercase relative paths), so changes recorded inside them are
    /// left out too.
    hidden_folders: HashSet<String>,
    show_hidden: bool,
    track_hidden: bool,
    tree: IndexedTree,
}

/// What [`Below::visit`] made of a node.
enum Visited {
    /// Handed over, or left out.
    Item,
    /// Handed over, and a folder the index has the contents of: its contents come next.
    Folder,
    /// `found` broke.
    Stop,
}

impl Below {
    fn new(dir: &Path, overlay: &Overlay, show_hidden: bool) -> Self {
        let mut added: HashMap<String, (String, Seen)> = HashMap::new();
        let mut removed: HashSet<String> = HashSet::new();
        for (path, (seen, _)) in &overlay.added {
            if let Some(rel) = rel_components(path, dir).filter(|r| !r.is_empty()) {
                let rel = rel.join("\\");
                added.insert(rel.to_lowercase(), (rel, *seen));
            }
        }
        for path in overlay.removed.keys() {
            if let Some(rel) = rel_components(path, dir) {
                removed.insert(rel.join("\\").to_lowercase());
            }
        }
        let track_hidden = !show_hidden && !added.is_empty();
        Self {
            added,
            removed,
            hidden_folders: HashSet::new(),
            show_hidden,
            track_hidden,
            tree: IndexedTree::default(),
        }
    }

    /// Hands node `i` of `index`, inside the folder at `parent_rel`, to `found` with the changes
    /// since the build applied (or leaves it out: removed, or hidden). Leaves its relative path in
    /// `rel`.
    fn visit(
        &mut self,
        index: &Index,
        i: usize,
        parent_rel: &str,
        rel: &mut String,
        found: &mut ItemSink<'_>,
    ) -> Visited {
        let node = index.nodes[i];
        let name = index.name(&node);
        rel.clear();
        if !parent_rel.is_empty() {
            rel.push_str(parent_rel);
            rel.push('\\');
        }
        rel.push_str(name);
        // Lowercase only when there are changes to look up (a path per item otherwise).
        let lower = if self.added.is_empty() && self.removed.is_empty() {
            String::new()
        } else {
            rel.to_lowercase()
        };
        if self.removed.contains(&lower) {
            return Visited::Item;
        }
        let indexed_dir = node.flags() & FLAG_DIR != 0;
        let mut kind = if node.flags() & FLAG_LINK != 0 {
            EntryKind::Link {
                is_dir: indexed_dir,
            }
        } else if indexed_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        let changed = if self.added.is_empty() {
            None
        } else {
            self.added.remove(&lower)
        };
        let (size, mtime, hidden, cloud, attrs) = match changed {
            Some((_, seen)) => {
                // A file replaced by a folder of the same name, or the other way round.
                if seen.is_dir != indexed_dir {
                    kind = if seen.is_dir {
                        EntryKind::Dir
                    } else {
                        EntryKind::File
                    };
                }
                (
                    seen.size,
                    u32::try_from(seen.modified).unwrap_or(u32::MAX),
                    seen.hidden,
                    seen.cloud,
                    seen.attrs,
                )
            }
            None => (
                index.size(i),
                index.mtimes[i],
                node.flags() & FLAG_HIDDEN != 0,
                is_cloud_file(node.flags()),
                index.attrs[i],
            ),
        };
        if hidden && !self.show_hidden {
            if self.track_hidden && kind != EntryKind::File {
                self.hidden_folders.insert(rel.to_lowercase());
            }
            return Visited::Item;
        }
        let mut folder = false;
        if kind == EntryKind::Dir {
            if node.flags() & (FLAG_DIR | FLAG_LINK | FLAG_PRUNED) == FLAG_DIR {
                folder = true;
            } else if node.flags() & FLAG_PRUNED != 0 && !is_skipped_dir(&name.to_lowercase()) {
                // Not entered by the index (build folders, exclusions, hidden system folders),
                // but a walk would find what's inside.
                self.tree.unindexed.push(rel.clone());
            }
        }
        let entry = indexed_entry(name, kind, size, mtime, hidden, cloud, attrs);
        if found(rel.as_str(), entry).is_break() {
            Visited::Stop
        } else if folder {
            Visited::Folder
        } else {
            Visited::Item
        }
    }

    /// Hands over what was recorded since the build and isn't in the index (new items), and
    /// returns the folders the index doesn't enter.
    fn fresh(mut self, cancel: &AtomicBool, found: &mut ItemSink<'_>) -> Option<IndexedTree> {
        let key = |rel: &str| rel.to_lowercase();
        let mut fresh: Vec<(String, Seen)> =
            std::mem::take(&mut self.added).into_values().collect();
        fresh.sort_by(|a, b| a.0.cmp(&b.0));
        for (rel, seen) in fresh {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let gone_or_hidden = Path::new(&rel).ancestors().skip(1).any(|a| {
                let a = key(&a.to_string_lossy());
                self.removed.contains(&a) || self.hidden_folders.contains(&a)
            });
            if (seen.hidden && !self.show_hidden) || gone_or_hidden {
                if seen.is_dir && seen.hidden && self.track_hidden {
                    self.hidden_folders.insert(key(&rel));
                }
                continue;
            }
            let name = Path::new(&rel)
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned());
            let kind = if seen.is_dir {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            let mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
            let entry = indexed_entry(
                &name,
                kind,
                seen.size,
                mtime,
                seen.hidden,
                seen.cloud,
                seen.attrs,
            );
            if found(&rel, entry).is_break() {
                return None;
            }
        }
        Some(self.tree)
    }
}

/// One folder's listing during a walk.
enum Listing {
    Complete(Vec<Entry>),
    /// The listing ended with an error partway (the connection dropped): what came before.
    Incomplete(Vec<Entry>),
    /// The folder couldn't be listed at all.
    Failed,
}

impl Listing {
    fn of(listed: io::Result<crate::fs::DirIter>) -> Self {
        let Ok(iter) = listed else {
            return Self::Failed;
        };
        let mut entries = Vec::new();
        let mut complete = true;
        for item in iter {
            match item {
                Ok(entry) => entries.push(entry),
                Err(_) => complete = false,
            }
        }
        if complete {
            Self::Complete(entries)
        } else {
            Self::Incomplete(entries)
        }
    }
}

/// The previous index during [`Index::refresh`]: which of its folders each new folder is, and
/// what they held.
struct Reuse<'a> {
    old: &'a Index,
    /// Children of old node `p`: `kids[offsets[p]..offsets[p + 1]]` (a merged index appends
    /// changed items at the end, so children aren't always next to each other).
    offsets: Vec<u32>,
    kids: Vec<u32>,
    /// New folder id -> the same folder in `old`.
    old_of: HashMap<u32, u32>,
    /// Folder times (Unix seconds) from this on aren't trusted: the folder may have changed in
    /// the same second `old` listed it, by the server's clock, which may be off from this one
    /// (see [`CLOCK_MARGIN`]).
    trusted_before: u32,
    /// Folders (lowercase full paths) listed again whatever their time says: changes were seen
    /// in them since `old` was built.
    relist: HashSet<String>,
}

/// How far a file server's clock may be off from this one: folders changed this close to the
/// last walk are listed again.
const CLOCK_MARGIN: u64 = 60 * 60;
/// `FILE_ATTRIBUTE_REPARSE_POINT`: such a folder (a DFS link, a mount point) may show another
/// folder's contents without its own time ever changing.
const ATTR_REPARSE_POINT: u32 = 0x400;

impl<'a> Reuse<'a> {
    fn new(old: &'a Index, relist: &[PathBuf]) -> Self {
        let n = old.nodes.len();
        let mut offsets = vec![0u32; n + 1];
        for node in old.nodes.iter() {
            if let Some(slot) = offsets.get_mut(node.parent() as usize + 1) {
                *slot += 1;
            }
        }
        for i in 1..=n {
            offsets[i] += offsets[i - 1];
        }
        let mut fill = offsets.clone();
        let mut kids = vec![0u32; offsets[n] as usize];
        for (i, node) in old.nodes.iter().enumerate() {
            if let Some(at) = fill.get_mut(node.parent() as usize) {
                kids[*at as usize] = u32::try_from(i).unwrap_or(NO_PARENT);
                *at += 1;
            }
        }
        Self {
            old,
            offsets,
            kids,
            old_of: HashMap::new(),
            trusted_before: u32::try_from(old.built_at.saturating_sub(CLOCK_MARGIN))
                .unwrap_or(u32::MAX),
            relist: relist.iter().map(|p| path_key(p)).collect(),
        }
    }

    fn children(&self, old: u32) -> &[u32] {
        let i = old as usize;
        &self.kids[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    /// New root `id` is `old`'s root of the same name.
    fn add_root(&mut self, id: u32, name: &str) {
        let old = self.old;
        if let Some(was) = old
            .nodes
            .iter()
            .position(|n| n.parent() == NO_PARENT && old.name(n) == name)
        {
            self.old_of
                .insert(id, u32::try_from(was).unwrap_or(NO_PARENT));
        }
    }

    /// What the old copy of new folder `parent` held, by name (empty if it had none).
    fn children_by_name(&self, parent: u32) -> HashMap<&'a str, u32> {
        let old = self.old;
        self.old_of.get(&parent).map_or_default(|&was| {
            self.children(was)
                .iter()
                .map(|&c| (old.name(&old.nodes[c as usize]), c))
                .collect()
        })
    }

    /// New folders (id, old id) that are being listed again.
    fn listing(&mut self, listed: &[(u32, u32)]) {
        self.old_of.extend(listed.iter().copied());
    }

    /// Whether folder `entry`, just listed in its parent, still holds what old node `was` holds:
    /// a plain folder there too, its time unchanged (and from before `old` was walked), with no
    /// subfolders that were walked into, and not empty (a folder that couldn't be listed looks
    /// empty, so empty ones are always listed again).
    fn unchanged_leaf(&self, was: u32, entry: &Entry, path: &Path) -> bool {
        let old = self.old;
        let i = was as usize;
        let mtime = entry
            .modified
            .map_or(0, |t| u32::try_from(unix_secs(t)).unwrap_or(u32::MAX));
        let walked = |n: &Node| n.flags() & (FLAG_DIR | FLAG_LINK | FLAG_PRUNED) == FLAG_DIR;
        let kids = self.children(was);
        entry.kind == EntryKind::Dir
            && entry.attributes & ATTR_REPARSE_POINT == 0
            && walked(&old.nodes[i])
            && mtime != 0
            && mtime < self.trusted_before
            && old.mtimes[i] == mtime
            && !kids.is_empty()
            && !kids.iter().any(|&c| walked(&old.nodes[c as usize]))
            && (self.relist.is_empty() || !self.relist.contains(&path_key(path)))
    }

    /// The old copy of new folder `id`, if there is one.
    fn old_of(&self, id: u32) -> Option<u32> {
        self.old_of.get(&id).copied()
    }

    /// Copies everything below old folder `was` (any depth) under new folder `id`, for a folder
    /// that couldn't be listed this time; returns how many.
    fn copy_subtree(&self, was: u32, id: u32, index: &mut Index) -> usize {
        let old = self.old;
        let mut queue = std::collections::VecDeque::from([(was, id)]);
        let mut copied = 0;
        while let Some((was, id)) = queue.pop_front() {
            for &c in self.children(was) {
                let node = old.nodes[c as usize];
                let i = c as usize;
                let Some(new) = index.push_item(
                    id,
                    old.name(&node),
                    node.flags(),
                    old.size(i),
                    old.mtimes[i],
                    old.attrs[i],
                ) else {
                    continue;
                };
                copied += 1;
                if node.flags() & (FLAG_DIR | FLAG_LINK | FLAG_PRUNED) == FLAG_DIR {
                    queue.push_back((c, new));
                }
            }
        }
        copied
    }

    /// Copies old folder `was`'s contents under new folder `id`; returns how many.
    fn copy_children(&self, was: u32, id: u32, index: &mut Index) -> usize {
        let old = self.old;
        let kids = self.children(was);
        for &c in kids {
            let c = c as usize;
            let node = old.nodes[c];
            index.push_item(
                id,
                old.name(&node),
                node.flags(),
                old.size(c),
                old.mtimes[c],
                old.attrs[c],
            );
        }
        kids.len()
    }
}

/// One query.
pub struct Search<'a> {
    /// Parsed query.
    pub query: &'a Query,
    /// Maximum number of hits returned (best scores first).
    pub limit: usize,
    /// Include hidden items.
    pub show_hidden: bool,
    /// Maximum scanning threads (at least one is used).
    pub threads: usize,
    /// Search only these items (the previous matches, see [`SearchResult::matched`]).
    pub within: Option<&'a [u32]>,
    /// Return every match (for narrowing the next query).
    pub collect_matched: bool,
    /// Set by the caller to give up (a newer query replaced this one); checked between chunks.
    pub cancel: Option<&'a AtomicBool>,
}

/// Output of [`Index::search`].
pub struct SearchResult {
    /// Best hits, highest score first, at most `limit`.
    pub hits: Vec<IndexHit>,
    /// All matching ids, ascending; only with `collect_matched`.
    pub matched: Option<Vec<u32>>,
    /// Stopped early through [`Search::cancel`]: `hits` and `matched` are incomplete.
    pub cancelled: bool,
}

/// Threads that scan the index for queries, started on the first query and kept: starting a
/// thread per core for every keystroke cost more than scanning millions of names.
fn scan_pool() -> Option<&'static rayon_core::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon_core::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        rayon_core::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("index-scan-{i}"))
            .build()
            .inspect_err(|err| log::warn!("no search thread pool, scanning on one thread: {err}"))
            .ok()
    })
    .as_ref()
}

thread_local! {
    /// Scan scratch kept per pool thread (the matcher allocates on creation).
    static WORK: std::cell::RefCell<Option<Work>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Tests and benchmarks force the first pass on (`Some(true)`) or off instead of letting
    /// [`Index::first_pass_pays`] decide; set on the thread that calls [`Index::search`].
    static FORCE_FIRST_PASS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn to_system_time(secs: u32) -> Option<SystemTime> {
    (secs != 0).then(|| UNIX_EPOCH + Duration::from_secs(u64::from(secs)))
}

impl Index {
    /// Number of indexed items (files and folders).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// No items at all.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Bytes of the name pool (each distinct name once).
    pub fn name_bytes(&self) -> usize {
        self.names.len()
    }

    /// Root paths this index covers, in build order.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// When building this index started.
    pub fn built_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.built_at)
    }

    /// Whether build folders were skipped.
    pub const fn skipped_build_dirs(&self) -> bool {
        self.skipped_build_dirs
    }

    /// Exclusion list fingerprint at build time (see [`BuildRules::fingerprint`]).
    pub const fn excluded_hash(&self) -> u32 {
        self.excluded_hash
    }

    /// Journal position of root `i` before the build.
    pub fn cursor(&self, i: usize) -> Option<Cursor> {
        self.cursors.get(i).copied().flatten()
    }

    /// Records each root's journal position before the build (same order as `roots`).
    #[must_use]
    pub fn with_cursors(mut self, cursors: Vec<Option<Cursor>>) -> Self {
        self.cursors = cursors;
        self
    }

    /// Approximate heap usage in bytes (mapped parts not counted).
    pub const fn heap_bytes(&self) -> usize {
        self.names.heap_capacity()
            + self.nodes.heap_capacity() * size_of::<Node>()
            + self.sizes.heap_capacity() * 4
            + self.big_ids.heap_capacity() * 4
            + self.big_sizes.heap_capacity() * 8
            + self.mtimes.heap_capacity() * 4
            + self.attrs.heap_capacity()
            + self.name_marks.heap_capacity() * 4
            + self.skipped_ids.heap_capacity() * 4
            + self.skipped.heap_capacity() * 8
    }

    fn name(&self, node: &Node) -> &str {
        name_entry(&self.names, node.name).unwrap_or("")
    }

    /// Size in bytes of item `i`.
    fn size(&self, i: usize) -> u64 {
        self.sizes().get(i)
    }

    /// The size columns as plain slices (resolve once, then look up many).
    fn sizes(&self) -> Sizes<'_> {
        Sizes {
            small: &self.sizes,
            big_ids: &self.big_ids,
            big: &self.big_sizes,
        }
    }

    /// Appends item `id`'s size (ids come in ascending order, so `big_ids` stays sorted).
    fn push_size(&mut self, id: u32, size: u64) {
        match u32::try_from(size) {
            Ok(small) if small != SIZE_BIG => self.sizes.push(small),
            _ => {
                self.sizes.push(SIZE_BIG);
                self.big_ids.push(id);
                self.big_sizes.push(size);
            }
        }
    }

    /// [`Self::push_item`] with no attributes but Hidden (from `flags`).
    fn push(&mut self, parent: u32, name: &str, flags: u8, size: u64, mtime: u32) -> Option<u32> {
        let attrs = if flags & FLAG_HIDDEN != 0 {
            attr_byte(ATTR_HIDDEN)
        } else {
            0
        };
        self.push_item(parent, name, flags, size, mtime, attrs)
    }

    /// Adds an item: its node, size, time and attribute byte ([`attr_byte`]).
    fn push_item(
        &mut self,
        parent: u32,
        name: &str,
        flags: u8,
        size: u64,
        mtime: u32,
        attrs: u8,
    ) -> Option<u32> {
        if self.nodes.len() >= MAX_ITEMS || name.len() > NAME_MAX {
            return None;
        }
        let id = u32::try_from(self.nodes.len()).ok()?;
        // Repeated names (`index.js`, `package.json`, `mod.rs`...) are stored once in the pool,
        // which saves more than half on a developer's disk.
        let name_start = if let Some(dedup) = self.dedup.as_mut() {
            let (nodes, names) = (&*self.nodes, &*self.names);
            let name_of = |id: u32| name_entry(names, nodes[id as usize].name).unwrap_or("");
            match dedup.entry(
                name_hash(name),
                |&id| name_of(id) == name,
                |&id| name_hash(name_of(id)),
            ) {
                hashbrown::hash_table::Entry::Occupied(known) => nodes[*known.get() as usize].name,
                hashbrown::hash_table::Entry::Vacant(slot) => {
                    let start = u32::try_from(names.len()).ok()?;
                    slot.insert(id);
                    push_name(
                        &mut self.names,
                        &mut self.name_marks,
                        &mut self.name_count,
                        name,
                    );
                    start
                }
            }
        } else {
            let start = u32::try_from(self.names.len()).ok()?;
            push_name(
                &mut self.names,
                &mut self.name_marks,
                &mut self.name_count,
                name,
            );
            start
        };
        self.nodes.push(Node::new(parent, name_start, flags));
        self.push_size(id, size);
        self.mtimes.push(mtime);
        self.attrs.push(attrs);
        Some(id)
    }

    /// Full path of item `id`.
    pub fn path_of(&self, id: u32) -> PathBuf {
        let mut parts = Vec::new();
        let mut cur = id;
        while let Some(node) = self.nodes.get(cur as usize) {
            parts.push(self.name(node));
            if node.parent() == NO_PARENT {
                break;
            }
            cur = node.parent();
        }
        parts.iter().rev().collect()
    }

    /// Walks `roots` to build the index with `threads` listing in parallel. Setting `cancel` stops
    /// early and returns what was gathered. `thread_init` runs at the start of each walker thread
    /// (the app lowers I/O priority there).
    pub fn build(
        fs: &dyn Fs,
        roots: &[PathBuf],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        skip_build_dirs: bool,
    ) -> Self {
        Self::build_listed(
            fs,
            roots,
            threads,
            cancel,
            progress,
            thread_init,
            &BuildRules {
                skip_build_dirs,
                ..BuildRules::default()
            },
            &|_, _| Err(io::ErrorKind::Unsupported.into()),
        )
    }

    /// Like [`Index::build`], but each root is first offered to `list` (the background service
    /// reads the MFT and lists a whole drive in seconds). Roots it can't list (no service, not
    /// NTFS, failure midway) are walked.
    pub fn build_listed(
        fs: &dyn Fs,
        roots: &[PathBuf],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        rules: &BuildRules,
        list: Lister,
    ) -> Self {
        Self::walk(
            fs,
            roots,
            threads,
            cancel,
            progress,
            thread_init,
            rules,
            list,
            None,
        )
    }

    /// Whether the walk behind `progress` couldn't list one of its roots (an offline share):
    /// what it built is empty there and must not replace a good index.
    pub fn roots_failed(progress: &BuildProgress) -> bool {
        progress.failed_roots.load(Ordering::Relaxed) > 0
    }

    /// Walks `old`'s roots again, but takes a folder's contents from `old` instead of listing it
    /// when they can't have changed: a folder without subfolders whose modified time is the same
    /// as when `old` listed it (adding, removing or renaming an item inside a folder changes its
    /// time; that is all a folder's time says). Every other folder is listed: a change deep
    /// inside a folder doesn't change the folder's own time, so only the bottom level can be
    /// trusted. Taken over as they were, in folders not listed again: sizes and times of files
    /// changed in place, and changed attributes. Folders reused are counted in
    /// [`BuildProgress::reused`]. Folders in `relist` (changes were seen there) are listed again
    /// whatever their time; a folder that can't be listed keeps what `old` had below it.
    pub fn refresh(
        fs: &dyn Fs,
        old: &Self,
        relist: &[PathBuf],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        rules: &BuildRules,
    ) -> Self {
        Self::walk(
            fs,
            &old.roots,
            threads,
            cancel,
            progress,
            thread_init,
            rules,
            &|_, _| Err(io::ErrorKind::Unsupported.into()),
            Some((old, relist)),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "one entry point for every build input; the walk reads best in one place"
    )]
    fn walk(
        fs: &dyn Fs,
        roots: &[PathBuf],
        threads: usize,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        thread_init: &(dyn Fn() + Sync),
        rules: &BuildRules,
        list: Lister,
        old: Option<(&Self, &[PathBuf])>,
    ) -> Self {
        let mut reuse = old.map(|(old, relist)| Reuse::new(old, relist));
        let mut index = Self {
            roots: roots.to_vec(),
            built_at: unix_secs(SystemTime::now()),
            skipped_build_dirs: rules.skip_build_dirs,
            excluded_hash: rules.fingerprint(),
            ..Self::default()
        };
        index.reserve(
            progress.expected.0.load(Ordering::Relaxed),
            progress.expected.1.load(Ordering::Relaxed),
        );
        // Work: folders to list (node id, path). Results: their contents.
        let (work_tx, work_rx) = flume::unbounded::<(u32, PathBuf)>();
        let (done_tx, done_rx) = flume::unbounded::<(u32, Listing)>();
        let mut pending = 0usize;
        for root in roots {
            let name = root.to_string_lossy();
            let Some(id) = index.push(NO_PARENT, &name, FLAG_DIR, 0, 0) else {
                continue;
            };
            if let Some(reuse) = reuse.as_mut() {
                reuse.add_root(id, &name);
            }
            if cancel.load(Ordering::Relaxed) {
                continue;
            }
            match index.add_listing(id, root, list, cancel, progress, rules) {
                Ok(n) => log::info!("global search: {} MFT listing, {n} items", root.display()),
                Err(err) => {
                    if err.kind() != io::ErrorKind::Unsupported {
                        log::warn!(
                            "global search: MFT listing failed for {}, walking instead: {err}",
                            root.display()
                        );
                    }
                    pending += 1;
                    let _ = work_tx.send((id, root.clone()));
                }
            }
        }
        // Set once the index reaches `rules.max_items`: queued folders are no longer listed.
        let full = AtomicBool::new(false);
        let mut published: Option<(std::time::Instant, usize)> = None;
        std::thread::scope(|scope| {
            for _ in 0..threads.max(1) {
                let work_rx = work_rx.clone();
                let done_tx = done_tx.clone();
                let full = &full;
                scope.spawn(move || {
                    thread_init();
                    while let Ok((id, path)) = work_rx.recv() {
                        let listed =
                            if cancel.load(Ordering::Relaxed) || full.load(Ordering::Relaxed) {
                                Listing::Complete(Vec::new())
                            } else {
                                Listing::of(fs.read_dir(&path))
                            };
                        if done_tx.send((id, listed)).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(done_tx);
            // Collector: this thread owns the index, assigns ids to subfolders and sends them back
            // to be listed.
            while pending > 0 {
                let Ok((parent, listed)) = done_rx.recv() else {
                    break;
                };
                pending -= 1;
                let entries = match listed {
                    Listing::Complete(entries) => entries,
                    Listing::Incomplete(entries) => {
                        // Not all of it: never trust this folder's time to skip it next time.
                        index.mtimes.owned()[parent as usize] = 0;
                        entries
                    }
                    Listing::Failed => {
                        if index.nodes[parent as usize].parent() == NO_PARENT {
                            progress.failed_roots.fetch_add(1, Ordering::Relaxed);
                        } else if let Some(reuse) = reuse.as_ref()
                            && let Some(was) = reuse.old_of(parent)
                        {
                            // Unreadable now (the share dropped, access changed): keep what the
                            // last walk found there rather than nothing.
                            let kept = reuse.copy_subtree(was, parent, &mut index);
                            progress.scanned.fetch_add(kept, Ordering::Relaxed);
                        }
                        continue;
                    }
                };
                if full.load(Ordering::Relaxed) {
                    // Past the limit: only drain what was already queued.
                    continue;
                }
                if rules.max_items.is_some_and(|max| index.len() >= max) {
                    full.store(true, Ordering::Relaxed);
                    log::warn!(
                        "global search: {} has more than {} items, indexing stops there",
                        roots_label(roots),
                        index.len()
                    );
                    continue;
                }
                progress.scanned.fetch_add(entries.len(), Ordering::Relaxed);
                let parent_path = index.path_of(parent);
                // With an old index: what its copy of this folder held, by name.
                let before = reuse.as_mut().map(|r| r.children_by_name(parent));
                let mut unchanged: Vec<(u32, u32)> = Vec::new();
                let mut listed: Vec<(u32, u32)> = Vec::new();
                index.add_entries(parent, Some(&parent_path), &entries, rules, |id, entry| {
                    if cancel.load(Ordering::Relaxed) {
                        return false;
                    }
                    if let (Some(reuse), Some(before)) = (reuse.as_ref(), before.as_ref())
                        && let Some(&was) = before.get(&*entry.name)
                    {
                        if reuse.unchanged_leaf(was, entry, &parent_path.join(&*entry.name)) {
                            unchanged.push((id, was));
                            return true;
                        }
                        listed.push((id, was));
                    }
                    pending += 1;
                    let _ = work_tx.send((id, parent_path.join(&*entry.name)));
                    true
                });
                if let Some(reuse) = reuse.as_mut() {
                    reuse.listing(&listed);
                    for (id, was) in unchanged {
                        let copied = reuse.copy_children(was, id, &mut index);
                        progress.scanned.fetch_add(copied, Ordering::Relaxed);
                        progress.reused.fetch_add(1, Ordering::Relaxed);
                    }
                }
                index.publish_partial(progress, &mut published);
            }
            drop(work_tx);
        });
        progress.partial.lock().take();
        index.dedup = None;
        // Not shrunk here: it's usually saved and mapped right away, and shrinking copies every
        // column while the old one is still allocated (see [`Index::shrink_to_fit`]).
        index
    }

    /// While a first build runs (`progress.want_partial`), hands a copy of what's walked so far to
    /// `progress.partial` now and then, so searches find something before the walk ends. Spaced
    /// out by how long a copy takes, so copying never costs the walk more than a few percent, and
    /// by size: a new copy only once the walk has a quarter more than the last one, so the copies
    /// add up to a few times the final index at most. The previous copy is let go first.
    fn publish_partial(
        &self,
        progress: &BuildProgress,
        last: &mut Option<(std::time::Instant, usize)>,
    ) {
        const EVERY: Duration = if cfg!(test) {
            Duration::from_millis(10)
        } else {
            Duration::from_secs(2)
        };
        if !progress.want_partial.load(Ordering::Relaxed)
            || last.is_some_and(|(at, len)| at.elapsed() < EVERY || self.len() < len + len / 4)
        {
            return;
        }
        let started = std::time::Instant::now();
        progress.partial.lock().take();
        let copy = Arc::new(self.snapshot());
        *progress.partial.lock() = Some(copy);
        // The next copy waits at least 20 times as long as this one took.
        *last = Some((
            std::time::Instant::now() + started.elapsed() * 20,
            self.len(),
        ));
    }

    /// An owned copy of the walk so far (see [`Self::publish_partial`]).
    fn snapshot(&self) -> Self {
        Self {
            roots: self.roots.clone(),
            nodes: Column::Owned(self.nodes.to_vec()),
            sizes: Column::Owned(self.sizes.to_vec()),
            big_ids: Column::Owned(self.big_ids.to_vec()),
            big_sizes: Column::Owned(self.big_sizes.to_vec()),
            mtimes: Column::Owned(self.mtimes.to_vec()),
            attrs: Column::Owned(self.attrs.to_vec()),
            skipped_ids: Column::Owned(self.skipped_ids.to_vec()),
            skipped: Column::Owned(self.skipped.to_vec()),
            name_marks: Column::Owned(self.name_marks.to_vec()),
            name_count: self.name_count,
            names: Names::Owned(self.names.to_string()),
            built_at: self.built_at,
            cursors: Vec::new(),
            skipped_build_dirs: self.skipped_build_dirs,
            excluded_hash: self.excluded_hash,
            dedup: None,
            children: None,
        }
    }

    /// Builds the table of each folder's children, so [`Self::items_under`] visits just a folder's
    /// subtree and finds the folder without a pass over the whole index. Call it once the index is
    /// complete and before sharing it, on a background thread (the index service does when it
    /// installs one): three passes over the nodes.
    pub fn index_children(&mut self) {
        self.children = Some(Children::of(&self.nodes));
    }

    /// Whether [`Self::index_children`] ran.
    pub const fn has_children(&self) -> bool {
        self.children.is_some()
    }

    /// Everything the index has below `dir`, at any depth, with `overlay`'s changes applied, handed
    /// to `found` one item at a time as they are found (nothing is collected first): each item's
    /// path relative to `dir` and an entry like a listing gives (attributes: the ones the
    /// Attributes column shows, and whether a file is a cloud placeholder). Without
    /// `show_hidden`, hidden items and everything inside hidden folders are left out, as a walk
    /// leaves them. Folders below that the index doesn't enter are listed in
    /// [`IndexedTree::unindexed`]. `None` when the index doesn't have `dir`'s contents (not under
    /// a root, a folder it doesn't enter, gone since the build), before anything is handed over;
    /// also when cancelled or when `found` breaks.
    ///
    /// With the children table ([`Self::index_children`]) only `dir`'s subtree is visited, folder
    /// by folder; without it, one pass goes over every node after `dir`'s.
    pub fn items_under(
        &self,
        dir: &Path,
        overlay: &Overlay,
        show_hidden: bool,
        cancel: &AtomicBool,
        found: &mut ItemSink<'_>,
    ) -> Option<IndexedTree> {
        // The folder itself (or one above it) is gone since the build.
        if overlay.is_removed(dir) {
            return None;
        }
        let top = self.resolve(dir, cancel)?;
        let mut below = Below::new(dir, overlay, show_hidden);
        // The current item's relative path, reused so an item costs no allocation of its own.
        let mut rel = String::new();
        if let Some(children) = &self.children {
            // Folders still to go into, with their relative path.
            let mut folders = vec![(top, String::new())];
            let mut visited = 0usize;
            while let Some((folder, folder_rel)) = folders.pop() {
                for &child in children.of_folder(folder) {
                    visited += 1;
                    if visited.is_multiple_of(64 * 1024) && cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    match below.visit(self, child as usize, &folder_rel, &mut rel, found) {
                        Visited::Stop => return None,
                        Visited::Folder => folders.push((child, rel.clone())),
                        Visited::Item => {}
                    }
                }
            }
        } else {
            // Folders inside `dir` that are gone into, with their relative path, and a bit per
            // node id for the cheap "not one of them" (almost every node when `dir` is small).
            let mut folders: HashMap<u32, String> = HashMap::from([(top, String::new())]);
            let mut entered = vec![0u64; self.nodes.len().div_ceil(64)];
            let enter = |entered: &mut [u64], id: u32| {
                let id = id as usize;
                if let Some(word) = entered.get_mut(id / 64) {
                    *word |= 1 << (id % 64);
                }
            };
            enter(&mut entered, top);
            for (i, node) in self.nodes.iter().enumerate().skip(top as usize + 1) {
                if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let parent = node.parent() as usize;
                if entered
                    .get(parent / 64)
                    .is_none_or(|word| word & (1 << (parent % 64)) == 0)
                {
                    continue;
                }
                let Some(parent_rel) = folders.get(&node.parent()) else {
                    continue;
                };
                match below.visit(self, i, parent_rel, &mut rel, found) {
                    Visited::Stop => return None,
                    Visited::Folder => {
                        let id = u32::try_from(i).ok()?;
                        folders.insert(id, rel.clone());
                        enter(&mut entered, id);
                    }
                    Visited::Item => {}
                }
            }
        }
        below.fresh(cancel, found)
    }

    /// Sets aside memory for `items` items with `name_bytes` of names (a little over, so a
    /// rebuild that found a few more doesn't double everything), and starts the name dedup.
    fn reserve(&mut self, items: usize, name_bytes: usize) {
        let (items, name_bytes) = (items + items / 16, name_bytes + name_bytes / 16);
        self.nodes.owned().reserve_exact(items);
        self.sizes.owned().reserve_exact(items);
        self.mtimes.owned().reserve_exact(items);
        self.attrs.owned().reserve_exact(items);
        self.names.reserve_exact(name_bytes);
        // About a third of the names on a disk are distinct.
        self.dedup = Some(hashbrown::HashTable::with_capacity(items / 3));
    }

    /// Gives back the memory a build or merge set aside beyond what it used. Only for an index
    /// kept in memory (not saved): copying every column briefly needs both copies.
    pub fn shrink_to_fit(&mut self) {
        self.names.shrink_to_fit();
        self.nodes.shrink_to_fit();
        self.sizes.shrink_to_fit();
        self.big_ids.shrink_to_fit();
        self.big_sizes.shrink_to_fit();
        self.mtimes.shrink_to_fit();
        self.attrs.shrink_to_fit();
        self.name_marks.shrink_to_fit();
        self.skipped_ids.shrink_to_fit();
        self.skipped.shrink_to_fit();
    }

    /// Adds one folder's contents. Subfolders go through `descend` (true means it will be entered).
    /// Returns each entry's id; ones not entered (files, links, skipped folders, failures) get
    /// [`NO_PARENT`], except folders the rules skip that a walk would go into (build folders,
    /// exclusions): their id with [`RULE_SKIPPED`]. `parent_path` is only needed when there are
    /// excluded folders.
    fn add_entries(
        &mut self,
        parent: u32,
        parent_path: Option<&Path>,
        entries: &[Entry],
        rules: &BuildRules,
        mut descend: impl FnMut(u32, &Entry) -> bool,
    ) -> Vec<u32> {
        let skip_build_dirs = rules.skip_build_dirs;
        let siblings: Vec<&str> = if skip_build_dirs {
            entries.iter().map(|e| e.sort_key.as_ref()).collect()
        } else {
            Vec::new()
        };
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let build_dir = entry.kind == EntryKind::Dir
                && ((skip_build_dirs
                    && is_build_dir(&entry.sort_key, &mut siblings.iter().copied()))
                    || parent_path.is_some_and(|p| rules.excludes(&p.join(&*entry.name))));
            let mut flags = 0;
            if entry.is_dir_like() {
                flags |= FLAG_DIR;
            }
            if entry.is_hidden() {
                flags |= FLAG_HIDDEN;
            }
            if matches!(entry.kind, EntryKind::Link { .. }) {
                flags |= FLAG_LINK;
            }
            if cloud_file(entry) {
                flags |= FLAG_CLOUD;
            }
            let size = if flags & FLAG_DIR == 0 { entry.size } else { 0 };
            let mtime = entry
                .modified
                .map_or(0, |t| u32::try_from(unix_secs(t)).unwrap_or(u32::MAX));
            let attrs = attr_byte(entry.attributes);
            let id = match self.push_item(parent, &entry.name, flags, size, mtime, attrs) {
                Some(id) if descends_into(entry) && !build_dir && descend(id, entry) => id,
                Some(id) => {
                    if entry.kind == EntryKind::Dir {
                        self.nodes.owned()[id as usize].add_flags(FLAG_PRUNED);
                    }
                    if build_dir && descends_into(entry) {
                        id | RULE_SKIPPED
                    } else {
                        NO_PARENT
                    }
                }
                None => NO_PARENT,
            };
            out.push(id);
        }
        out
    }

    /// Adds a whole-root listing from `list` under node `root_id` and returns how many were added.
    /// On failure (unsupported, disconnect, cancel) the partial additions are removed, leaving the
    /// index as before.
    fn add_listing(
        &mut self,
        root_id: u32,
        root: &Path,
        list: Lister,
        cancel: &AtomicBool,
        progress: &BuildProgress,
        rules: &BuildRules,
    ) -> io::Result<usize> {
        let (nodes_before, names_before) = (self.nodes.len(), self.names.len());
        // Listing position -> index id (NO_PARENT for folders not entered and files: nothing below
        // is added; IN_SKIPPED + k inside the k-th skipped folder, which is counted instead).
        let mut ids: Vec<u32> = Vec::new();
        // Collect a folder's children (contiguous in the listing) before adding: build folder
        // detection needs siblings.
        let mut group: Vec<Listed> = Vec::new();
        let flush = |index: &mut Self, group: &mut Vec<Listed>, ids: &mut Vec<u32>| {
            let Some(first) = group.first() else {
                return;
            };
            let parent = match first.parent {
                LISTED_ROOT => root_id,
                p => ids.get(p as usize).copied().unwrap_or(NO_PARENT),
            };
            if parent == NO_PARENT {
                ids.extend(std::iter::repeat_n(NO_PARENT, group.len()));
            } else if parent >= IN_SKIPPED {
                // Inside a folder the rules skip: only its totals, a few additions per item.
                let k = (parent - IN_SKIPPED) as usize;
                for item in &*group {
                    let inside = if index.count_skipped(k, item) {
                        parent
                    } else {
                        NO_PARENT
                    };
                    ids.push(inside);
                }
            } else {
                let entries: Vec<Entry> = group.iter().map(Listed::to_entry).collect();
                // The parent path is only needed with exclusions (computed once per folder).
                let parent_path = (!rules.excluded.is_empty()).then(|| index.path_of(parent));
                let added =
                    index.add_entries(parent, parent_path.as_deref(), &entries, rules, |_, _| true);
                for id in added {
                    let id = if id != NO_PARENT && id & RULE_SKIPPED != 0 {
                        index.start_skipped(id & !RULE_SKIPPED)
                    } else {
                        id
                    };
                    ids.push(id);
                }
            }
            group.clear();
        };
        let result = list(root, &mut |batch: Vec<Listed>| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            progress.scanned.fetch_add(batch.len(), Ordering::Relaxed);
            for item in batch {
                if group.last().is_some_and(|g| g.parent != item.parent) {
                    flush(self, &mut group, &mut ids);
                }
                group.push(item);
            }
            true
        });
        flush(self, &mut group, &mut ids);
        if let Err(err) = result {
            self.truncate(nodes_before, names_before);
            return Err(err);
        }
        Ok(self.nodes.len() - nodes_before)
    }

    /// Starts the totals of folder `id`, which the rules skip, while a listing is added, and
    /// returns what the items inside it map to ([`IN_SKIPPED`]).
    fn start_skipped(&mut self, id: u32) -> u32 {
        let Some(k) = u32::try_from(self.skipped_ids.len())
            .ok()
            .filter(|&k| k < NO_PARENT - IN_SKIPPED)
        else {
            return NO_PARENT;
        };
        self.skipped_ids.push(id);
        for _ in 0..SKIPPED_WORDS {
            self.skipped.push(0);
        }
        IN_SKIPPED + k
    }

    /// Counts a listed item inside the `k`-th skipped folder ([`Self::start_skipped`]) as
    /// [`crate::dirsize::usage`] counts what it walks: a link not at all, a folder in the
    /// folders, a file in the bytes, space on disk (none for a cloud file not on this device),
    /// files and its category. Returns whether the item is a folder whose contents follow in the
    /// listing; one the listing doesn't go into makes the totals unknown, since a walk would
    /// count what is in it.
    fn count_skipped(&mut self, k: usize, item: &Listed) -> bool {
        if item.link {
            return false;
        }
        let Some(words) = self
            .skipped
            .owned()
            .get_mut(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)
        else {
            return false;
        };
        if item.attributes & ATTR_DIRECTORY != 0 {
            let entered = listed_descends(item);
            if !entered {
                words[0] = SKIPPED_UNKNOWN;
            }
            if words[0] != SKIPPED_UNKNOWN {
                words[3] += 1;
            }
            return entered;
        }
        if words[0] == SKIPPED_UNKNOWN {
            return false;
        }
        let ext = item.name.rsplit_once('.').map_or_default(|(_, e)| e);
        let mut buf = [0; crate::filetype::EXT_MAX];
        let ext = crate::filetype::ext_lowercase(ext, &mut buf);
        words[0] += item.size;
        if item.attributes & ATTR_NOT_HERE == 0 {
            words[1] += crate::dirsize::round_to_clusters(item.size, SKIPPED_CLUSTER);
        }
        words[2] += 1;
        words[4 + crate::dirsize::Category::of_extension(ext).index()] += item.size;
        false
    }

    /// The totals of skipped folder `id` (`skipped`), if the index has them.
    fn skipped_usage(&self, id: u32) -> Option<crate::dirsize::Usage> {
        let k = self.skipped_ids.binary_search(&id).ok()?;
        let words = self
            .skipped
            .get(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)?;
        if words[0] == SKIPPED_UNKNOWN {
            return None;
        }
        let mut usage = crate::dirsize::Usage {
            bytes: words[0],
            on_disk: words[1],
            files: words[2],
            folders: words[3],
            ..crate::dirsize::Usage::default()
        };
        usage.categories.copy_from_slice(&words[4..]);
        Some(usage)
    }

    /// Removes everything added after node `nodes` (and shrinks the name pool back to `names`
    /// bytes).
    fn truncate(&mut self, nodes: usize, names: usize) {
        self.nodes.owned().truncate(nodes);
        self.sizes.owned().truncate(nodes);
        let keep = self.big_ids.partition_point(|&id| (id as usize) < nodes);
        self.big_ids.owned().truncate(keep);
        self.big_sizes.owned().truncate(keep);
        let keep = self
            .skipped_ids
            .partition_point(|&id| (id as usize) < nodes);
        self.skipped_ids.owned().truncate(keep);
        self.skipped.owned().truncate(keep * SKIPPED_WORDS);
        self.mtimes.owned().truncate(nodes);
        self.attrs.owned().truncate(nodes);
        self.names.truncate(names);
        self.recount_names();
        // Dedup entries for the removed nodes are no longer valid.
        if let Some(dedup) = self.dedup.as_mut() {
            dedup.retain(|id| (*id as usize) < nodes);
        }
    }

    /// After the pool was cut back: drops the marks past its end and counts its entries again
    /// (from the last mark left, at most [`NAME_CHUNK`] entries).
    fn recount_names(&mut self) {
        let len = self.names.len();
        let keep = self.name_marks.partition_point(|&at| (at as usize) < len);
        self.name_marks.owned().truncate(keep);
        let Some(&from) = self.name_marks.last() else {
            self.name_count = 0;
            return;
        };
        let mut count = (keep - 1) * NAME_CHUNK;
        let mut at = from as usize;
        while at < len {
            let Some((_, next)) = entry_name(&self.names, at) else {
                break;
            };
            count += 1;
            at = next;
        }
        self.name_count = count;
    }

    /// Node of `dir` (any letter case), if the index has its contents. With the children table it
    /// goes down from the root by name; without, one pass over the nodes up to `dir`'s.
    fn resolve(&self, dir: &Path, cancel: &AtomicBool) -> Option<u32> {
        let (root, rel) = self
            .roots
            .iter()
            .find_map(|r| rel_components(dir, r).map(|rel| (r, rel)))?;
        let root_name = root.to_string_lossy();
        let entered = |node: &Node| node.flags() & (FLAG_PRUNED | FLAG_LINK) == 0;
        if let Some(children) = &self.children {
            let name_of = |id: u32| self.name(&self.nodes[id as usize]);
            let mut cur = *children
                .roots
                .iter()
                .find(|&&id| name_of(id) == root_name)?;
            for part in &rel {
                // The first of that name, as the pass below finds it.
                cur = *children
                    .of_folder(cur)
                    .iter()
                    .find(|&&id| eq_ignore_case(name_of(id), part))?;
            }
            return entered(&self.nodes[cur as usize]).then_some(cur);
        }
        let mut cur = NO_PARENT;
        let mut depth = 0;
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let hit = if cur == NO_PARENT {
                node.parent() == NO_PARENT && self.name(node) == root_name
            } else {
                node.parent() == cur
                    && depth < rel.len()
                    && eq_ignore_case(self.name(node), &rel[depth])
            };
            if hit {
                if cur != NO_PARENT {
                    depth += 1;
                }
                cur = u32::try_from(i).ok()?;
                if depth == rel.len() {
                    break;
                }
            }
        }
        let node = self.nodes.get(cur as usize)?;
        (depth == rel.len() && entered(node)).then_some(cur)
    }

    /// What the index holds directly inside each folder of `dirs`: (name, is a folder) per entry,
    /// for the folders the index has with their contents (others are left out). One pass over the
    /// index for all of them, so a batch of changed folders costs one pass.
    ///
    /// Relies on parents being added before their children, which both build paths do.
    pub fn children_of(
        &self,
        dirs: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Vec<(PathBuf, Vec<(String, bool)>)> {
        #[derive(Default)]
        struct Step {
            next: HashMap<String, usize>,
            /// Index into `dirs` when this step is one of them.
            target: Option<usize>,
        }
        // The folders as paths of lowercase names under their root's step.
        let mut steps: Vec<Step> = Vec::new();
        let mut root_steps: Vec<(String, usize)> = Vec::new();
        for (target, dir) in dirs.iter().enumerate() {
            let Some((root, rel)) = self
                .roots
                .iter()
                .find_map(|r| rel_components(dir, r).map(|rel| (r, rel)))
            else {
                continue;
            };
            let root_name = root.to_string_lossy().into_owned();
            let mut cur = if let Some(&(_, step)) = root_steps.iter().find(|(n, _)| *n == root_name)
            {
                step
            } else {
                steps.push(Step::default());
                root_steps.push((root_name, steps.len() - 1));
                steps.len() - 1
            };
            for part in rel {
                let key = part.to_lowercase();
                cur = if let Some(&next) = steps[cur].next.get(&key) {
                    next
                } else {
                    steps.push(Step::default());
                    let next = steps.len() - 1;
                    steps[cur].next.insert(key, next);
                    next
                };
            }
            steps[cur].target = Some(target);
        }
        if steps.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<Option<Vec<(String, bool)>>> = vec![None; dirs.len()];
        // Nodes on the way to a folder: a bit per node id for the cheap "no" (almost every node),
        // their steps in id order for the rest.
        let mut on_bits = vec![0u64; self.nodes.len().div_ceil(64)];
        let mut on: Vec<(u32, usize)> = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let name = self.name(node);
            let step = if node.parent() == NO_PARENT {
                root_steps.iter().find(|(n, _)| n == name).map(|&(_, s)| s)
            } else {
                let p = node.parent() as usize;
                if on_bits.get(p / 64).is_none_or(|w| w & (1 << (p % 64)) == 0) {
                    continue;
                }
                let Ok(at) = on.binary_search_by_key(&node.parent(), |&(id, _)| id) else {
                    continue;
                };
                let parent_step = on[at].1;
                if let Some(target) = steps[parent_step].target
                    && let Some(list) = found[target].as_mut()
                {
                    list.push((name.to_owned(), node.flags() & FLAG_DIR != 0));
                }
                steps[parent_step].next.get(&name.to_lowercase()).copied()
            };
            let Some(step) = step else {
                continue;
            };
            if let Some(target) = steps[step].target
                && node.flags() & FLAG_DIR != 0
                && node.flags() & (FLAG_PRUNED | FLAG_LINK) == 0
            {
                found[target] = Some(Vec::new());
            }
            on_bits[i / 64] |= 1 << (i % 64);
            on.push((u32::try_from(i).unwrap_or(u32::MAX), step));
        }
        dirs.iter()
            .cloned()
            .zip(found)
            .filter_map(|(dir, children)| children.map(|c| (dir, c)))
            .collect()
    }

    /// Sizes of the subfolders of `dir`, summed from the index with `overlay` applied (see the
    /// module docs). Folders inside that the index has no contents for come back in
    /// [`IndexedDirSize::unindexed`]: walk those and add them for the same total as a full walk.
    /// The ones it counted from a listing come back in [`IndexedDirSize::skipped`] instead.
    /// `None` if the index doesn't have `dir`'s contents or `cancel` was set.
    ///
    /// Relies on parents being added before their children, which both build paths do.
    pub fn child_dir_sizes(
        &self,
        dir: &Path,
        overlay: &Overlay,
        cancel: &AtomicBool,
    ) -> Option<Vec<IndexedDirSize>> {
        self.sum_below(dir, overlay, None, cancel)
            .map(|(_, children)| children)
    }

    /// Everything below `dir` counted as [`crate::dirsize::usage`] counts a walk: the files
    /// directly in it and the folder count in the first value, each subfolder's
    /// [`IndexedDirSize::usage`] (categories, and space on disk for clusters of `cluster` bytes)
    /// in the second. Index entries carry no cloud state, so a cloud file that isn't on this
    /// device counts its rounded size on disk. Same `None` and unindexed folders as
    /// [`Self::child_dir_sizes`].
    pub fn usage_below(
        &self,
        dir: &Path,
        overlay: &Overlay,
        cluster: u64,
        cancel: &AtomicBool,
    ) -> Option<(crate::dirsize::Usage, Vec<IndexedDirSize>)> {
        self.sum_below(dir, overlay, Some(cluster), cancel)
    }

    /// One pass for [`Self::child_dir_sizes`] (`detail` `None`: sizes and counts only, as fast as
    /// before) and [`Self::usage_below`] (`detail`: the cluster size; categories and space on
    /// disk too, and the files directly in `dir`).
    fn sum_below(
        &self,
        dir: &Path,
        overlay: &Overlay,
        detail: Option<u64>,
        cancel: &AtomicBool,
    ) -> Option<(crate::dirsize::Usage, Vec<IndexedDirSize>)> {
        const NONE: u32 = u32::MAX;
        let mut direct = crate::dirsize::Usage::default();
        if overlay.is_removed(dir) {
            return None;
        }
        let target = self.resolve(dir, cancel)?;
        let trie = OverlayTrie::new(dir, overlay);
        let first = target as usize + 1;
        // Per node after `target`: which child of `target` it is under (NONE: not under one).
        let mut slots = vec![NONE; self.nodes.len().saturating_sub(first)];
        // Nodes matching an overlay path, by id (`target` itself is the trie root).
        let mut matched: HashMap<u32, usize> = HashMap::new();
        let mut out: Vec<IndexedDirSize> = Vec::new();
        for (i, node) in self.nodes.iter().enumerate().skip(first) {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let p = node.parent();
            let (mut slot, trie_parent) = if p == target {
                (NONE, Some(0))
            } else if p != NO_PARENT && p > target {
                let slot = slots[p as usize - first];
                if slot == NONE {
                    continue;
                }
                (slot, matched.get(&p).copied())
            } else {
                continue;
            };
            let id = u32::try_from(i).ok()?;
            let mut replaced = false;
            if let Some(t) = trie_parent
                && let Some(c) = trie.child(t, self.name(node))
            {
                if trie.nodes[c].removed {
                    // Deleted since the build: nothing below counts.
                    continue;
                }
                replaced = trie.nodes[c].added;
                matched.insert(id, c);
            }
            let flags = node.flags();
            let is_dir = flags & FLAG_DIR != 0;
            if flags & FLAG_LINK != 0 {
                continue;
            }
            if p == target {
                if !is_dir {
                    if let Some(cluster) = detail
                        && !replaced
                    {
                        count_indexed(&mut direct, self.name(node), self.size(i), cluster);
                    }
                    continue;
                }
                direct.folders += u64::from(detail.is_some());
                slot = u32::try_from(out.len()).ok()?;
                out.push(IndexedDirSize {
                    name: self.name(node).to_string(),
                    ..IndexedDirSize::default()
                });
            }
            let child = &mut out[slot as usize];
            if is_dir {
                if p != target {
                    child.usage.folders += u64::from(detail.is_some());
                }
                if flags & FLAG_PRUNED != 0 {
                    // Counted while building from a listing (a skipped build folder), or walked.
                    let path = self.path_of(id);
                    match self.skipped_usage(id) {
                        Some(usage) => child.skipped.push((path, usage)),
                        None => child.unindexed.push(path),
                    }
                } else {
                    slots[i - first] = slot;
                }
            } else if !replaced {
                child.size.bytes += self.size(i);
                child.size.files += 1;
                if let Some(cluster) = detail {
                    count_indexed(&mut child.usage, self.name(node), self.size(i), cluster);
                }
            }
        }
        overlay.add_files_under(dir, detail, &mut direct, &mut out);
        Some((direct, out))
    }

    /// A new index with `overlay` folded in, without walking or reading the MFT again: removed
    /// paths are dropped with everything below them, changed ones get their new size and time,
    /// and added ones are appended under their folder (parents stay before children). Paths
    /// whose folder isn't in the index come back in [`Merged::unplaced`] (keep them in the
    /// overlay). `None` if cancelled.
    ///
    /// The result keeps the walk time plus one second: it stays as stale as the walk for volumes
    /// that miss changes while Arke is closed, yet sorts after the index it came from, so the
    /// newer file is loaded and old checkpoints don't apply to it.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the index, then one over the adds"
    )]
    pub fn merged(
        &self,
        overlay: &Overlay,
        rules: &BuildRules,
        cancel: &AtomicBool,
    ) -> Option<Merged> {
        let tries: Vec<MergeTrie> = self
            .roots
            .iter()
            .map(|r| MergeTrie::new(r, overlay))
            .collect();
        let added = overlay.added.len();
        let mut out = Self {
            roots: self.roots.clone(),
            built_at: self.built_at + 1,
            cursors: self.cursors.clone(),
            skipped_build_dirs: self.skipped_build_dirs,
            excluded_hash: self.excluded_hash,
            names: Names::Owned(String::with_capacity(self.names.len() + added * 16)),
            ..Self::default()
        };
        out.names.push_str(&self.names);
        out.name_marks = Column::Owned(self.name_marks.to_vec());
        out.name_count = self.name_count;
        out.nodes.owned().reserve(self.nodes.len() + added);
        out.sizes.owned().reserve(self.nodes.len() + added);
        out.mtimes.owned().reserve(self.nodes.len() + added);
        out.attrs.owned().reserve(self.nodes.len() + added);
        // Old id -> new id (NO_PARENT: dropped).
        let mut new_id = vec![NO_PARENT; self.nodes.len()];
        // Old ids on an overlay path -> (root, trie node).
        let mut on_trie: HashMap<u32, (usize, usize)> = HashMap::new();
        // Per root and trie node: the new id it got.
        let mut placed: Vec<Vec<u32>> = tries
            .iter()
            .map(|t| vec![NO_PARENT; t.nodes.len()])
            .collect();
        // Kept items whose contents go (a folder replaced by a file).
        let mut barren: HashSet<u32> = HashSet::new();
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let id = u32::try_from(i).ok()?;
            let name = self.name(node);
            let (parent, here) = if node.parent() == NO_PARENT {
                let root = self
                    .roots
                    .iter()
                    .position(|r| *r.to_string_lossy() == *name);
                (NO_PARENT, root.map(|r| (r, 0)))
            } else {
                let parent = new_id[node.parent() as usize];
                if parent == NO_PARENT || (!barren.is_empty() && barren.contains(&node.parent())) {
                    continue;
                }
                let here = on_trie
                    .get(&node.parent())
                    .and_then(|&(r, t)| tries[r].child(t, name).map(|c| (r, c)));
                (parent, here)
            };
            let (mut flags, mut size, mut mtime) = (node.flags(), self.size(i), self.mtimes[i]);
            let mut attrs = self.attrs[i];
            let mut name_start = node.name;
            let mut drop_children = false;
            if let Some((r, c)) = here.filter(|&(_, c)| c != 0) {
                let t = &tries[r].nodes[c];
                match &t.seen {
                    None if t.removed => continue,
                    None => {}
                    Some(seen) => {
                        let was_dir = flags & FLAG_DIR != 0;
                        flags = seen_flags(seen, flags);
                        size = seen.size;
                        mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
                        attrs = seen.attrs;
                        drop_children = was_dir && !seen.is_dir;
                        if t.name != name {
                            // Renamed in letter case only.
                            if t.name.len() > NAME_MAX {
                                return None;
                            }
                            name_start = u32::try_from(out.names.len()).ok()?;
                            push_name(
                                &mut out.names,
                                &mut out.name_marks,
                                &mut out.name_count,
                                &t.name,
                            );
                        }
                    }
                }
            }
            let new = u32::try_from(out.nodes.len()).ok()?;
            out.nodes.push(Node::new(parent, name_start, flags));
            out.push_size(new, size);
            out.mtimes.push(mtime);
            out.attrs.push(attrs);
            new_id[i] = new;
            if drop_children {
                barren.insert(id);
            }
            if let Some((r, c)) = here {
                on_trie.insert(id, (r, c));
                placed[r][c] = new;
            }
        }
        // Skipped folders still there, and still folders, keep their totals (what changed inside
        // them since is the index service's to follow).
        for (k, &id) in self.skipped_ids.iter().enumerate() {
            let new = new_id.get(id as usize).copied().unwrap_or(NO_PARENT);
            let still = out.nodes.get(new as usize).is_some_and(|n| {
                n.flags() & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR | FLAG_PRUNED
            });
            if still
                && let Some(words) = self.skipped.get(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)
            {
                out.skipped_ids.push(new);
                for &word in words {
                    out.skipped.push(word);
                }
            }
        }
        // Added paths not in the index yet, in trie order (a folder before its contents).
        let mut unplaced = Vec::new();
        for (r, trie) in tries.iter().enumerate() {
            for (c, t) in trie.nodes.iter().enumerate().skip(1) {
                if c % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let Some(seen) = &t.seen else { continue };
                if placed[r][c] != NO_PARENT {
                    continue;
                }
                let parent = placed[r][t.parent];
                let parent_ok = parent != NO_PARENT
                    && out.nodes[parent as usize].flags() & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK)
                        == FLAG_DIR;
                if !parent_ok {
                    // Under a folder that's gone: gone too. Otherwise its folder isn't indexed
                    // (yet); it stays an overlay record.
                    if !trie.under_removed(c) {
                        unplaced.push(t.path.clone());
                    }
                    continue;
                }
                let mut flags = seen_flags(seen, 0);
                let lower = t.name.to_lowercase();
                if seen.is_dir
                    && (is_skipped_dir(&lower)
                        || (rules.skip_build_dirs && is_named_build_dir(&lower))
                        || rules.excludes(&t.path))
                {
                    flags |= FLAG_PRUNED;
                }
                let mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
                let Some(new) = out.push_item(parent, &t.name, flags, seen.size, mtime, seen.attrs)
                else {
                    unplaced.push(t.path.clone());
                    continue;
                };
                placed[r][c] = new;
            }
        }
        Some(Merged {
            index: out,
            unplaced,
        })
    }

    /// Convenience query (no narrowing).
    pub fn find(
        &self,
        query: &Query,
        limit: usize,
        show_hidden: bool,
        threads: usize,
    ) -> Vec<IndexHit> {
        self.search(&Search {
            query,
            limit,
            show_hidden,
            threads,
            within: None,
            collect_matched: false,
            cancel: None,
        })
        .hits
    }

    /// Query: apply filters, fuzzy-match names, return the top `limit` by score. With `\` in the
    /// name, the last segment matches the name and the rest the containing folder. Filters only,
    /// no name: newest first.
    pub fn search(&self, s: &Search) -> SearchResult {
        let empty = SearchResult {
            hits: Vec::new(),
            matched: None,
            cancelled: false,
        };
        let query = s.query;
        if query.is_empty() || self.nodes.is_empty() {
            return empty;
        }
        let (dir_part, name_part) = split_query(query.text.trim());
        if name_part.is_empty() && (!query.has_filters() || query.names == NameMatch::Similar) {
            return empty;
        }
        let pattern = (!name_part.is_empty()).then(|| name_pattern(name_part, query.names));
        let exact = ExactMatch::of(dir_part, name_part, query.names);
        // With a folder condition, keep more candidates and filter by path afterwards.
        let keep = if dir_part.is_some() {
            s.limit * 20
        } else {
            s.limit
        };
        let total = s.within.map_or(self.nodes.len(), <[u32]>::len);
        let threads = s.threads.max(1).min(total.div_ceil(CHUNK).max(1));
        let matching = Matching {
            pattern: pattern.as_ref(),
            // Exact names are left out while scanning, so they don't take the places of similar
            // ones; with a folder part that waits for the folder's path (`finish`).
            exclude: exact.as_ref().filter(|e| e.dir.is_none()).map(|e| &e.name),
            needle: (!name_part.is_empty()).then(|| Needle::new(name_part)),
            keep,
            names: None,
        };
        let cancelled = || s.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        // First pass over the distinct names; not when narrowing (`within` holds far fewer), nor
        // for a query so broad that it doesn't pay.
        let first = match (matching.pattern, s.within) {
            (Some(_), None) if self.first_pass_pays(name_part, matching.needle) => {
                match self.match_names(&matching, s.threads.max(1), &cancelled) {
                    Some(first) => Some(first),
                    None => {
                        return SearchResult {
                            cancelled: true,
                            ..empty
                        };
                    }
                }
            }
            _ => None,
        };
        let matching = Matching {
            names: first.as_ref(),
            ..matching
        };
        let results = self.scan_nodes(s, &matching, total, threads, &cancelled);
        if cancelled() {
            return SearchResult {
                cancelled: true,
                ..empty
            };
        }
        let mut candidates = Vec::new();
        let mut matched = s.collect_matched.then(Vec::new);
        for chunk in results {
            candidates.extend(chunk.top);
            if let Some(m) = matched.as_mut() {
                m.extend(chunk.ids);
            }
        }
        if let Some(m) = matched.as_mut() {
            // Threads finish chunks in any order; sort back to ascending.
            m.sort_unstable();
        }
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        let hits = self.finish(
            candidates,
            pattern.as_ref(),
            dir_part.map(|d| (d, query.names)),
            exact.as_ref().filter(|e| e.dir.is_some()),
            s.limit,
        );
        SearchResult {
            hits,
            matched,
            cancelled: false,
        }
    }

    /// The pass over the nodes (`total` ids, or positions in `within`), split over `threads`:
    /// each thread's best ranks, and its matched ids when collected.
    fn scan_nodes(
        &self,
        s: &Search,
        m: &Matching,
        total: usize,
        threads: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<Chunk> {
        // Small chunks: faster (performance) cores naturally do more, nobody waits on the slowest
        // thread.
        let next = AtomicUsize::new(0);
        let worker = || {
            WORK.with_borrow_mut(|slot| {
                let work = slot.get_or_insert_with(Work::new);
                work.top.clear();
                let mut out = Chunk::default();
                loop {
                    let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                    if start >= total || cancelled() {
                        break;
                    }
                    let range = start..(start + CHUNK).min(total);
                    self.scan(s, range, m, work, &mut out);
                }
                out.top = work.top.drain().map(|Reverse(x)| x).collect();
                out
            })
        };
        let results: parking_lot::Mutex<Vec<Chunk>> = parking_lot::Mutex::new(Vec::new());
        match scan_pool() {
            Some(pool) => pool.scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|_| {
                        let chunk = worker();
                        results.lock().push(chunk);
                    });
                }
            }),
            None => results.lock().push(worker()),
        }
        results.into_inner()
    }

    /// Scans one chunk: `range` is a span of ids (positions in `within` when set). With the first
    /// pass done ([`Matching::names`]) a node's name is only looked up there.
    fn scan(
        &self,
        s: &Search,
        range: std::ops::Range<usize>,
        m: &Matching,
        work: &mut Work,
        out: &mut Chunk,
    ) {
        let query = s.query;
        // Each column (owned or mapped) resolved to a plain slice once per chunk, not per item.
        let (nodes, mtimes, sizes) = (&*self.nodes, &*self.mtimes, self.sizes());
        let names: &str = &self.names;
        for k in range {
            let id = match s.within {
                Some(within) => within[k],
                None => match u32::try_from(k) {
                    Ok(id) => id,
                    Err(_) => break,
                },
            };
            let Some(node) = nodes.get(id as usize) else {
                continue;
            };
            if !s.show_hidden && node.flags() & FLAG_HIDDEN != 0 {
                continue;
            }
            let mtime = mtimes[id as usize];
            let is_dir = node.flags() & FLAG_DIR != 0;
            let accepts = |name: &str| {
                !query.has_filters()
                    || query.accepts(name, is_dir, sizes.get(id as usize), i64::from(mtime))
            };
            let (score, len, excluded) = if let Some(first) = m.names {
                let Some(hit) = first.get(node.name) else {
                    continue;
                };
                if query.has_filters() && !accepts(name_entry(names, node.name).unwrap_or("")) {
                    continue;
                }
                (hit.score, hit.len, hit.excluded)
            } else {
                let Some(entry) = node_entry(names, node.name) else {
                    continue;
                };
                // Char mask: a name (and its spellings) missing a letter the query needs can't
                // match.
                if m.needle.is_some_and(|needle| {
                    !needle.may_match(entry.mask) && !entry.spelled.may_match(Some(needle))
                }) || !accepts(entry.name)
                {
                    continue;
                }
                let score = match m.pattern {
                    Some(pattern) => {
                        let Some(score) = entry_score(m.needle, pattern, &entry, work) else {
                            continue;
                        };
                        score
                    }
                    // Filters only: newest first.
                    None => mtime,
                };
                let excluded = m
                    .exclude
                    .is_some_and(|exact| entry_score(m.needle, exact, &entry, work).is_some());
                // Names are at most NAME_MAX bytes, so this fits.
                (score, entry.name.len() as u16, excluded)
            };
            // Before leaving exact names out: narrowing needs every fuzzy match.
            if s.collect_matched {
                out.ids.push(id);
            }
            if excluded {
                continue;
            }
            let rank = Rank::new(score, len, id);
            // Heap full and worse than the last: leave the heap alone (most matches stop here).
            if work.top.len() >= m.keep {
                match work.top.peek() {
                    Some(Reverse(last)) if rank > *last => {
                        work.top.pop();
                    }
                    _ => continue,
                }
            }
            work.top.push(Reverse(rank));
        }
    }

    /// Whether a query's first pass over the distinct names pays off. It matches each name once
    /// instead of once per item, but then every item looks its name up again, and the matches are
    /// gathered on one thread. When most names match a query of short terms (`a`), the matching
    /// saved is cheap (a substring) and that extra work is not: matching item by item is faster.
    /// Only such a query costs anything here: [`SAMPLE_NAMES`] masks read, about 20 µs.
    fn first_pass_pays(&self, name_part: &str, needle: Option<Needle>) -> bool {
        #[cfg(test)]
        if let Some(forced) = FORCE_FIRST_PASS.get() {
            return forced;
        }
        let short = name_part.split_whitespace().all(|term| {
            term.trim_start_matches(['!', '^', '\''])
                .trim_end_matches('$')
                .chars()
                .count()
                <= SHORT_TERM
        });
        let Some(needle) = needle.filter(|_| short) else {
            return true;
        };
        let (passed, sampled) = self.mask_share(needle);
        passed * BROAD_OF < sampled * BROAD_SHARE
    }

    /// Of a sample of the distinct names (a few from each piece of the pool, so not only the
    /// first folders walked), how many the char mask lets through for `needle`, and how many were
    /// looked at.
    fn mask_share(&self, needle: Needle) -> (usize, usize) {
        let pool: &str = &self.names;
        let marks: &[u32] = &self.name_marks;
        let per_piece = (SAMPLE_NAMES / marks.len().max(1)).clamp(1, NAME_CHUNK);
        let (mut passed, mut sampled) = (0, 0);
        for (k, &from) in marks.iter().enumerate() {
            let end = marks.get(k + 1).map_or(pool.len(), |&at| at as usize);
            let mut at = from as usize;
            for _ in 0..per_piece {
                if at >= end {
                    break;
                }
                let Some(entry) = pool_entry(pool, at) else {
                    break;
                };
                sampled += 1;
                if needle.may_match(entry.mask) || entry.spelled.may_match(Some(needle)) {
                    passed += 1;
                }
                at = entry.next;
            }
        }
        (passed, sampled)
    }

    /// A query's first pass: matches every distinct name once, in pool order, split at the
    /// name marks over `threads` (identical names on many items are matched once, not once
    /// per item). `None` if cancelled. Only for a name pattern over the whole index.
    fn match_names(
        &self,
        m: &Matching,
        threads: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Option<NameMatches> {
        let pattern = m.pattern?;
        let pool: &str = &self.names;
        let pool_len = pool.len();
        let marks: &[u32] = &self.name_marks;
        // A bit per 4-byte slot of the pool, set by the threads as they go (a word at a time).
        let bits: Vec<AtomicU64> = (0..(pool_len / 4 + 1).div_ceil(64))
            .map(|_| AtomicU64::new(0))
            .collect();
        let next = AtomicUsize::new(0);
        let found: parking_lot::Mutex<Vec<(usize, Vec<NameHit>)>> =
            parking_lot::Mutex::new(Vec::new());
        let worker = || {
            WORK.with_borrow_mut(|slot| {
                let work = slot.get_or_insert_with(Work::new);
                let mut mine = Vec::new();
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= marks.len() || cancelled() {
                        break;
                    }
                    let end = marks.get(k + 1).map_or(pool_len, |&at| at as usize);
                    let piece = Piece {
                        pool,
                        from: marks[k] as usize,
                        end,
                    };
                    mine.push((k, piece.matches(m, pattern, work, &bits)));
                }
                found.lock().extend(mine);
            });
        };
        match scan_pool() {
            Some(scan) => scan.scope(|scope| {
                for _ in 0..threads.clamp(1, marks.len().max(1)) {
                    scope.spawn(|_| worker());
                }
            }),
            None => worker(),
        }
        if cancelled() {
            return None;
        }
        let mut found = found.into_inner();
        found.sort_unstable_by_key(|(k, _)| *k);
        let bits = bits.into_iter().map(AtomicU64::into_inner).collect();
        Some(NameMatches::new(bits, found))
    }

    /// Builds paths for the selected candidates, applies the folder condition (`dir`: the folder
    /// part and how it matches), leaves out `exact` matches, computes highlights.
    fn finish(
        &self,
        candidates: Vec<Rank>,
        pattern: Option<&Pattern>,
        dir: Option<(&str, NameMatch)>,
        exact: Option<&ExactMatch>,
        limit: usize,
    ) -> Vec<IndexHit> {
        let dir_pattern = dir.map(|(d, names)| dir_pattern(d, names));
        let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut indices = Vec::new();
        let mut hits = Vec::new();
        // Check each folder once (candidates often cluster in one folder).
        let mut dir_ok: HashMap<u32, bool> = HashMap::new();
        let mut dir_exact: HashMap<u32, bool> = HashMap::new();
        for rank in candidates {
            let (score, id) = (rank.0, rank.id());
            if hits.len() >= limit {
                break;
            }
            let node = &self.nodes[id as usize];
            if let Some(dp) = &dir_pattern {
                let parent = node.parent();
                let ok = *dir_ok.entry(parent).or_insert_with(|| {
                    parent != NO_PARENT && {
                        let dir = self.path_of(parent).to_string_lossy().into_owned();
                        dp.score(Utf32Str::new(&dir, &mut buf), &mut matcher)
                            .is_some()
                    }
                });
                if !ok {
                    continue;
                }
            }
            if let Some(exact) = exact {
                let parent = node.parent();
                let is_exact = exact.name_matches(self.name(node), &mut matcher, &mut buf)
                    && *dir_exact.entry(parent).or_insert_with(|| {
                        parent != NO_PARENT && {
                            let dir = self.path_of(parent).to_string_lossy().into_owned();
                            exact.dir_matches(&dir, &mut matcher, &mut buf)
                        }
                    });
                if is_exact {
                    continue;
                }
            }
            let path = self.path_of(id);
            let name = self.name(node);
            indices.clear();
            if let Some(pattern) = pattern {
                // A name that matched by its pinyin highlights the characters spelled.
                crate::pinyin::name_indices(pattern, name, &mut matcher, &mut buf, &mut indices);
            }
            hits.push(IndexHit {
                highlights: crate::filter::char_ranges_to_bytes(name, &mut indices),
                is_dir: node.flags() & FLAG_DIR != 0,
                size: self.size(id as usize),
                modified: to_system_time(self.mtimes[id as usize]),
                path,
                score,
                cloud: is_cloud_file(node.flags()),
                attrs: self.attrs[id as usize],
            });
        }
        hits
    }

    // ───────────────────────── Persistence ─────────────────────────

    /// Writes to `w`. Format (little-endian): header (version, build time, roots, journal
    /// positions, name pool length, item count, big size count, name count, name mark count,
    /// skipped folder count), then each column contiguous and 8-aligned: the name pool (each
    /// distinct name once, with its char mask and length, see [`pool_entry`]), nodes (8 bytes,
    /// same as in-memory `Node`), sizes (4 bytes), mtimes, the ids and 8-byte sizes of the items
    /// of 4 GiB - 1 and more, the name marks, the attribute bytes, and the ids and totals of the
    /// skipped folders ([`SKIPPED_WORDS`] 8-byte words each). That lets [`Index::open`] map the
    /// file without copying.
    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        let mut w = Counting { w, pos: 0 };
        w.put(MAGIC)?;
        w.put(&self.built_at.to_le_bytes())?;
        // Options: lowest bit is skip-build-folders, the rest is the exclusion fingerprint.
        w.put(&(u32::from(self.skipped_build_dirs) | (self.excluded_hash << 1)).to_le_bytes())?;
        w.put(
            &u32::try_from(self.roots.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for root in &self.roots {
            let s = root.to_string_lossy();
            w.put(
                &u32::try_from(s.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            w.put(s.as_bytes())?;
        }
        for i in 0..self.roots.len() {
            match self.cursor(i) {
                Some(c) => {
                    w.put(&[1])?;
                    w.put(&c.journal.to_le_bytes())?;
                    w.put(&c.usn.to_le_bytes())?;
                }
                None => w.put(&[0; 17])?,
            }
        }
        w.put(&(self.names.len() as u64).to_le_bytes())?;
        w.put(&(self.nodes.len() as u64).to_le_bytes())?;
        w.put(&(self.big_ids.len() as u64).to_le_bytes())?;
        w.put(&(self.name_count as u64).to_le_bytes())?;
        w.put(&(self.name_marks.len() as u64).to_le_bytes())?;
        w.put(&(self.skipped_ids.len() as u64).to_le_bytes())?;
        w.align()?;
        w.put(self.names.as_bytes())?;
        w.align()?;
        // Write in pieces instead of allocating hundreds of MB at once.
        let mut buf = Vec::with_capacity(64 * 1024 * 8);
        let flush = |buf: &mut Vec<u8>, w: &mut Counting<_>, force: bool| -> io::Result<()> {
            if force || buf.len() >= 64 * 1024 * 8 {
                w.put(buf)?;
                buf.clear();
            }
            Ok(())
        };
        for n in self.nodes.iter() {
            buf.extend_from_slice(&n.up.to_le_bytes());
            buf.extend_from_slice(&n.name.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.sizes.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.mtimes.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.big_ids.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.big_sizes.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.name_marks.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        w.put(&self.attrs)?;
        w.align()?;
        for v in self.skipped_ids.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.skipped.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)
    }

    /// Reads from `r` into memory (a copy; used by tests and when mapping fails).
    pub fn read_from(r: &mut impl Read) -> io::Result<Self> {
        let mut bytes = Vec::new();
        r.read_to_end(&mut bytes)?;
        let layout = Layout::parse(&bytes)?;
        let le32 = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let le64 = |at: usize| {
            let mut b = [0u8; 8];
            b.copy_from_slice(&bytes[at..at + 8]);
            u64::from_le_bytes(b)
        };
        let names = std::str::from_utf8(&bytes[layout.names..layout.names + layout.names_len])
            .map_err(|_not_utf8| bad_format())?
            .to_string();
        let count = layout.count;
        let mut nodes = Vec::with_capacity(count);
        let mut sizes = Vec::with_capacity(count);
        let mut mtimes = Vec::with_capacity(count);
        let attrs = bytes[layout.attrs..layout.attrs + count].to_vec();
        for i in 0..count {
            let at = layout.nodes + i * 8;
            nodes.push(Node {
                up: le32(at),
                name: le32(at + 4),
            });
            sizes.push(le32(layout.sizes + i * 4));
            mtimes.push(le32(layout.mtimes + i * 4));
        }
        let big_ids: Vec<u32> = (0..layout.big_count)
            .map(|k| le32(layout.big_ids + k * 4))
            .collect();
        let big_sizes: Vec<u64> = (0..layout.big_count)
            .map(|k| le64(layout.big_sizes + k * 8))
            .collect();
        let name_marks: Vec<u32> = (0..layout.mark_count)
            .map(|k| le32(layout.name_marks + k * 4))
            .collect();
        let skipped_ids: Vec<u32> = (0..layout.skipped_count)
            .map(|k| le32(layout.skipped_ids + k * 4))
            .collect();
        let skipped: Vec<u64> = (0..layout.skipped_count * SKIPPED_WORDS)
            .map(|k| le64(layout.skipped + k * 8))
            .collect();
        validate(&nodes, names.as_bytes(), &name_marks, layout.name_count)?;
        validate_big(&big_ids, count)?;
        validate_big(&skipped_ids, count)?;
        Ok(Self {
            roots: layout.roots,
            nodes: Column::Owned(nodes),
            sizes: Column::Owned(sizes),
            big_ids: Column::Owned(big_ids),
            big_sizes: Column::Owned(big_sizes),
            mtimes: Column::Owned(mtimes),
            attrs: Column::Owned(attrs),
            skipped_ids: Column::Owned(skipped_ids),
            skipped: Column::Owned(skipped),
            names: Names::Owned(names),
            name_marks: Column::Owned(name_marks),
            name_count: layout.name_count,
            built_at: layout.built_at,
            cursors: layout.cursors,
            skipped_build_dirs: layout.skipped_build_dirs,
            excluded_hash: layout.excluded_hash,
            dedup: None,
            children: None,
        })
    }

    /// Maps the saved file read-only instead of copying it. Under memory pressure the OS can drop
    /// these pages and reread them from the file, with nothing going to the page file. The whole
    /// file is validated on open (ranges, encoding), so later reads stay in checked bounds.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with(path, |_| {})
    }

    /// [`Index::open`] that first hands `ahead` the mapping, before validating it, so a thread
    /// started there can read the file in with a few large reads ([`Readahead::run`]) while
    /// validation and the first search would otherwise wait on it page by page.
    pub fn open_with(path: &Path, ahead: impl FnOnce(Readahead)) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        // SAFETY: Read-only mapping. Only Arke writes this file, and a new index is always written
        // to the other file (see index_service), so the mapped one never changes underneath us.
        let map = Arc::new(unsafe { memmap2::Mmap::map(&file)? });
        let layout = Layout::parse(&map)?;
        ahead(Readahead(Arc::clone(&map)));
        // The mapping starts on a page boundary and columns are 8-aligned, so typed slices are
        // aligned.
        let names = Names::Mapped {
            map: Arc::clone(&map),
            offset: layout.names,
            len: layout.names_len,
        };
        let column = |offset: usize| (Arc::clone(&map), offset, layout.count);
        let (m, o, n) = column(layout.nodes);
        let nodes: Column<Node> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let (m, o, n) = column(layout.sizes);
        let sizes: Column<u32> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let big_ids: Column<u32> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.big_ids,
            len: layout.big_count,
        };
        let big_sizes: Column<u64> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.big_sizes,
            len: layout.big_count,
        };
        let (m, o, n) = column(layout.mtimes);
        let mtimes: Column<u32> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let (m, o, n) = column(layout.attrs);
        let attrs: Column<u8> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let name_marks: Column<u32> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.name_marks,
            len: layout.mark_count,
        };
        let skipped_ids: Column<u32> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.skipped_ids,
            len: layout.skipped_count,
        };
        let skipped: Column<u64> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.skipped,
            len: layout.skipped_count * SKIPPED_WORDS,
        };
        // The pool's bytes: `names` can't be read as text before this checked them.
        let pool = &map[layout.names..layout.names + layout.names_len];
        validate(&nodes, pool, &name_marks, layout.name_count)?;
        validate_big(&big_ids, layout.count)?;
        validate_big(&skipped_ids, layout.count)?;
        Ok(Self {
            roots: layout.roots,
            nodes,
            sizes,
            big_ids,
            big_sizes,
            mtimes,
            attrs,
            skipped_ids,
            skipped,
            names,
            name_marks,
            name_count: layout.name_count,
            built_at: layout.built_at,
            cursors: layout.cursors,
            skipped_build_dirs: layout.skipped_build_dirs,
            excluded_hash: layout.excluded_hash,
            dedup: None,
            children: None,
        })
    }

    /// Reads just the header of the saved file at `path` (its first page or so, whatever the
    /// file's size): enough to tell whether it fits the current settings and which of two files is
    /// newer. Checks the columns it announces fit in the file, but not their contents: that is
    /// [`Index::open`]'s job, for the one file actually used.
    pub fn read_header(path: &Path) -> io::Result<IndexHeader> {
        let file = std::fs::File::open(path)?;
        // SAFETY: Read-only mapping, as in `open`; only the header is read, and the mapping is gone
        // before this returns.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        let layout = Layout::parse(&map)?;
        Ok(IndexHeader {
            roots: layout.roots,
            built_at: UNIX_EPOCH + Duration::from_secs(layout.built_at),
            skipped_build_dirs: layout.skipped_build_dirs,
            excluded_hash: layout.excluded_hash,
        })
    }
}

/// What a saved index file's header says ([`Index::read_header`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexHeader {
    /// Root paths the index covers, in build order.
    pub roots: Vec<PathBuf>,
    /// When building it started.
    pub built_at: SystemTime,
    /// Whether build folders were skipped.
    pub skipped_build_dirs: bool,
    /// Exclusion list fingerprint ([`BuildRules::fingerprint`]).
    pub excluded_hash: u32,
}

/// A mapped index file that can be read into memory ahead of use ([`Index::open_with`]). Keeps
/// the mapping alive while it exists.
pub struct Readahead(Arc<memmap2::Mmap>);

impl Readahead {
    /// Asks Windows to read the whole file into memory with a few large reads
    /// (`PrefetchVirtualMemory`; the pages go to the file cache, not the working set), so the first
    /// search doesn't wait on the disk one page at a time. Skipped when the file would take more
    /// than a quarter of the free physical memory, where it would push out other programs' pages.
    /// Returns whether it was done. Can take as long as reading the file: call it on a background
    /// thread.
    pub fn run(&self) -> bool {
        read_ahead(&self.0)
    }
}

/// Whether reading `len` bytes ahead is worth it with `available` bytes of physical memory free:
/// only when that takes at most a quarter of it.
const fn worth_reading_ahead(len: u64, available: u64) -> bool {
    len <= available / 4
}

#[cfg(windows)]
fn read_ahead(bytes: &[u8]) -> bool {
    use windows::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    if bytes.is_empty() {
        return false;
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: `status` is a MEMORYSTATUSEX with its size set, as the call requires.
    if unsafe { GlobalMemoryStatusEx(&raw mut status) }.is_err()
        || !worth_reading_ahead(bytes.len() as u64, status.ullAvailPhys)
    {
        return false;
    }
    let range = WIN32_MEMORY_RANGE_ENTRY {
        VirtualAddress: bytes.as_ptr().cast_mut().cast(),
        NumberOfBytes: bytes.len(),
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: The range is exactly the live, read-only mapping `bytes` borrows; prefetching only
    // reads its pages in and never writes them.
    unsafe { PrefetchVirtualMemory(process, &[range], 0) }.is_ok()
}

#[cfg(not(windows))]
const fn read_ahead(_bytes: &[u8]) -> bool {
    false
}

fn bad_format() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "index format")
}

/// Checks the name pool is a run of well-formed UTF-8 entries (`name_count` of them, `marks` at
/// every [`NAME_CHUNK`]-th) and every node's parent and name are in bounds, so a corrupt file
/// can't make queries go out of range or misread names. A big index is checked by a few threads
/// at once (the work splits at the marks and into runs of nodes).
fn validate(nodes: &[Node], pool: &[u8], marks: &[u32], name_count: usize) -> io::Result<()> {
    // Below a few MB, starting threads costs more than they save.
    let threads = if pool.len() + size_of_val(nodes) < 4 * 1024 * 1024 {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(VALIDATE_THREADS)
    };
    validate_on(threads, nodes, pool, marks, name_count)
}

/// Most threads that validate an index on load.
const VALIDATE_THREADS: usize = 4;
/// Nodes a validating thread takes at a time.
const VALIDATE_NODES: usize = 64 * 1024;

/// [`validate`] on `threads` threads (this one included).
fn validate_on(
    threads: usize,
    nodes: &[Node],
    pool: &[u8],
    marks: &[u32],
    name_count: usize,
) -> io::Result<()> {
    let count = nodes.len();
    let marks_ok = marks.len() == name_count.div_ceil(NAME_CHUNK)
        && pool.is_empty() == marks.is_empty()
        && marks.first().is_none_or(|&at| at == 0)
        && marks.windows(2).all(|w| w[0] < w[1])
        && marks
            .iter()
            .all(|&at| at.is_multiple_of(4) && (at as usize) < pool.len());
    if count > MAX_ITEMS || !marks_ok {
        return Err(bad_format());
    }
    let bad = AtomicBool::new(false);
    // Where entries start: a bit per 4-byte slot of the pool.
    let starts: Vec<AtomicU64> = (0..=(pool.len() / 4).div_ceil(64))
        .map(|_| AtomicU64::new(0))
        .collect();
    let next = AtomicUsize::new(0);
    run_on(threads, || {
        while !bad.load(Ordering::Relaxed) {
            let k = next.fetch_add(1, Ordering::Relaxed);
            let Some(&from) = marks.get(k) else {
                break;
            };
            let end = marks.get(k + 1).map_or(pool.len(), |&at| at as usize);
            let want = if k + 1 < marks.len() {
                NAME_CHUNK
            } else {
                name_count - k * NAME_CHUNK
            };
            if !pool_piece_ok(pool, from as usize, end, want, &starts) {
                bad.store(true, Ordering::Relaxed);
            }
        }
    });
    if bad.load(Ordering::Relaxed) {
        return Err(bad_format());
    }
    let starts: Vec<u64> = starts.into_iter().map(AtomicU64::into_inner).collect();
    let node_ok = |node: &Node| {
        let parent = node.parent();
        let at = node.name as usize;
        (parent == NO_PARENT || (parent as usize) < count)
            && at.is_multiple_of(4)
            && starts
                .get(at / 256)
                .is_some_and(|w| w & (1 << ((at / 4) % 64)) != 0)
    };
    let next = AtomicUsize::new(0);
    run_on(threads, || {
        while !bad.load(Ordering::Relaxed) {
            let first = next.fetch_add(VALIDATE_NODES, Ordering::Relaxed);
            let Some(run) = nodes.get(first..(first + VALIDATE_NODES).min(count)) else {
                break;
            };
            if run.is_empty() {
                break;
            }
            if !run.iter().all(&node_ok) {
                bad.store(true, Ordering::Relaxed);
            }
        }
    });
    if bad.load(Ordering::Relaxed) {
        return Err(bad_format());
    }
    Ok(())
}

/// One piece of the name pool (`from..end`, from a mark to the next): valid UTF-8, checked here
/// while it's in cache rather than the whole pool in a pass of its own, and exactly `want`
/// well-formed entries filling it. Notes where each entry starts in `starts`.
fn pool_piece_ok(pool: &[u8], from: usize, end: usize, want: usize, starts: &[AtomicU64]) -> bool {
    let Some(piece) = pool
        .get(from..end)
        .and_then(|b| std::str::from_utf8(b).ok())
    else {
        return false;
    };
    let flush = |(index, set): (usize, u64)| {
        if set != 0
            && let Some(cell) = starts.get(index)
        {
            cell.fetch_or(set, Ordering::Relaxed);
        }
    };
    // The word of `starts` being filled and its bits so far.
    let mut pending = (usize::MAX, 0u64);
    let (mut at, mut entries) = (0usize, 0usize);
    while at < piece.len() {
        // `from` is a multiple of 4, so alignment within the piece is alignment in the pool.
        let Some((_, next)) = entry_name(piece, at) else {
            return false;
        };
        let slot = (from + at) / 4;
        if slot / 64 != pending.0 {
            flush(pending);
            pending = (slot / 64, 0);
        }
        pending.1 |= 1 << (slot % 64);
        at = next;
        entries += 1;
    }
    flush(pending);
    at == piece.len() && entries == want
}

/// Runs `work` on `threads` threads, this one included, and waits for them. Threads that can't
/// be started leave their share to the others (`work` takes its pieces from a shared counter).
fn run_on(threads: usize, work: impl Fn() + Sync) {
    std::thread::scope(|scope| {
        for _ in 1..threads {
            let started = std::thread::Builder::new()
                .name("index-validate".into())
                .spawn_scoped(scope, &work);
            if started.is_err() {
                break;
            }
        }
        work();
    });
}

/// Checks the ids of big sizes are ascending and in range (so the lookup's binary search holds).
fn validate_big(ids: &[u32], count: usize) -> io::Result<()> {
    let ascending = ids.windows(2).all(|w| w[0] < w[1]);
    if !ascending || ids.last().is_some_and(|&id| id as usize >= count) {
        return Err(bad_format());
    }
    Ok(())
}

/// Counts bytes written (for alignment).
struct Counting<'a, W: Write> {
    w: &'a mut W,
    pos: usize,
}

impl<W: Write> Counting<'_, W> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.w.write_all(bytes)?;
        self.pos += bytes.len();
        Ok(())
    }

    /// Pads with zeros to a multiple of 8.
    fn align(&mut self) -> io::Result<()> {
        let pad = (8 - self.pos % 8) % 8;
        self.put(&[0; 8][..pad])
    }
}

/// Header and column offsets of a saved file (all checked to be within the file).
struct Layout {
    roots: Vec<PathBuf>,
    cursors: Vec<Option<Cursor>>,
    built_at: u64,
    skipped_build_dirs: bool,
    excluded_hash: u32,
    count: usize,
    /// Items of 4 GiB - 1 and more.
    big_count: usize,
    /// Entries in the name pool.
    name_count: usize,
    /// Name marks.
    mark_count: usize,
    names: usize,
    names_len: usize,
    nodes: usize,
    sizes: usize,
    mtimes: usize,
    big_ids: usize,
    big_sizes: usize,
    name_marks: usize,
    attrs: usize,
    /// Skipped folders with totals (`Index::skipped_ids`).
    skipped_count: usize,
    skipped_ids: usize,
    skipped: usize,
}

impl Layout {
    fn parse(b: &[u8]) -> io::Result<Self> {
        let mut pos = 0usize;
        let mut take = |len: usize| -> io::Result<&[u8]> {
            let end = pos
                .checked_add(len)
                .filter(|&e| e <= b.len())
                .ok_or_else(bad_format)?;
            let out = &b[pos..end];
            pos = end;
            Ok(out)
        };
        if take(8)? != MAGIC {
            return Err(bad_format());
        }
        let u64_at = |s: &[u8]| {
            let mut a = [0u8; 8];
            a.copy_from_slice(s);
            u64::from_le_bytes(a)
        };
        let u32_at = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize;
        let built_at = u64_at(take(8)?);
        let options = u32_at(take(4)?);
        let root_count = u32_at(take(4)?);
        let mut roots = Vec::new();
        for _ in 0..root_count {
            let len = u32_at(take(4)?);
            let s = std::str::from_utf8(take(len)?).map_err(|_not_utf8| bad_format())?;
            roots.push(PathBuf::from(s));
        }
        let mut cursors = Vec::with_capacity(roots.len());
        for _ in 0..roots.len() {
            let c = take(17)?;
            cursors.push((c[0] == 1).then(|| Cursor {
                journal: u64_at(&c[1..9]),
                usn: u64_at(&c[9..17]).cast_signed(),
            }));
        }
        let names_len = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let big_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let name_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let mark_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let skipped_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let align = |pos: &mut usize| *pos = pos.div_ceil(8) * 8;
        let mut sections = [0usize; 10];
        let sizes_of = [
            Some(names_len),
            count.checked_mul(8),
            count.checked_mul(4),
            count.checked_mul(4),
            big_count.checked_mul(4),
            big_count.checked_mul(8),
            mark_count.checked_mul(4),
            Some(count),
            skipped_count.checked_mul(4),
            skipped_count.checked_mul(SKIPPED_WORDS * 8),
        ];
        let mut cur = pos;
        for (slot, len) in sections.iter_mut().zip(sizes_of) {
            align(&mut cur);
            *slot = cur;
            cur = cur
                .checked_add(len.ok_or_else(bad_format)?)
                .filter(|&e| e <= b.len())
                .ok_or_else(bad_format)?;
        }
        // Nothing after the last column: a file of another layout doesn't pass for this one.
        if cur != b.len() {
            return Err(bad_format());
        }
        Ok(Self {
            roots,
            cursors,
            built_at,
            skipped_build_dirs: options & 1 != 0,
            excluded_hash: u32::try_from(options >> 1).unwrap_or(0),
            count,
            big_count,
            name_count,
            mark_count,
            names: sections[0],
            names_len,
            nodes: sections[1],
            sizes: sections[2],
            mtimes: sections[3],
            big_ids: sections[4],
            big_sizes: sections[5],
            name_marks: sections[6],
            attrs: sections[7],
            skipped_count,
            skipped_ids: sections[8],
            skipped: sections[9],
        })
    }
}

/// How much a full column (or name pool) of `capacity` grows to fit `needed` more: half again,
/// not the standard doubling. A build of millions of items would otherwise end up to twice the
/// size it needs (a third more on average), on top of the old allocation while it's copied.
fn grow_by(capacity: usize, needed: usize) -> usize {
    (capacity / 2).max(needed).max(4096)
}

/// One index column: on the heap when built, mapped from the file when loaded ([`Index::open`]).
enum Column<T: Copy + 'static> {
    Owned(Vec<T>),
    /// A span of the saved file. `offset` is a multiple of 8 and the mapping starts on a page
    /// boundary, so it is aligned.
    Mapped {
        map: Arc<memmap2::Mmap>,
        offset: usize,
        len: usize,
    },
}

impl<T: Copy> Default for Column<T> {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

impl<T: Copy> std::fmt::Debug for Column<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Column({})", self.len())
    }
}

impl<T: Copy> std::ops::Deref for Column<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Self::Owned(v) => v,
            Self::Mapped { map, offset, len } => {
                // SAFETY: Layout::parse checked that offset is within the file.
                let start = unsafe { map.as_ptr().add(*offset) };
                // SAFETY: Layout::parse checked that offset + len * size_of::<T>() is within the
                // file and offset is 8-aligned. T is only u32, u64 or Node (repr(C) integers),
                // valid for any bytes. The mapping lives as long as the Arc.
                unsafe { std::slice::from_raw_parts(start.cast::<T>(), *len) }
            }
        }
    }
}

impl<T: Copy> Column<T> {
    fn owned(&mut self) -> &mut Vec<T> {
        if let Self::Mapped { .. } = self {
            *self = Self::Owned(self.to_vec());
        }
        match self {
            Self::Owned(v) => v,
            Self::Mapped { .. } => unreachable!("replaced above"),
        }
    }

    fn push(&mut self, value: T) {
        let v = self.owned();
        if v.len() == v.capacity() {
            v.reserve_exact(grow_by(v.capacity(), 1));
        }
        v.push(value);
    }

    fn shrink_to_fit(&mut self) {
        if let Self::Owned(v) = self {
            v.shrink_to_fit();
        }
    }

    /// Elements allocated on the heap (mapped data not counted).
    const fn heap_capacity(&self) -> usize {
        match self {
            Self::Owned(v) => v.capacity(),
            Self::Mapped { .. } => 0,
        }
    }
}

/// The name pool: each distinct name once, after its length ([`push_entry`]); owned or mapped,
/// like [`Column`].
enum Names {
    Owned(String),
    Mapped {
        map: Arc<memmap2::Mmap>,
        offset: usize,
        len: usize,
    },
}

impl Default for Names {
    fn default() -> Self {
        Self::Owned(String::new())
    }
}

impl std::fmt::Debug for Names {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Names({} bytes)", self.len())
    }
}

impl std::ops::Deref for Names {
    type Target = str;
    fn deref(&self) -> &str {
        match self {
            Self::Owned(s) => s,
            // SAFETY: Index::open checked this span is within the file and valid UTF-8; the mapping
            // lives as long as the Arc.
            Self::Mapped { map, offset, len } => unsafe {
                std::str::from_utf8_unchecked(&map[*offset..*offset + *len])
            },
        }
    }
}

impl Names {
    fn push_str(&mut self, s: &str) {
        if let Self::Mapped { .. } = self {
            *self = Self::Owned(self.to_string());
        }
        if let Self::Owned(owned) = self {
            if owned.capacity() - owned.len() < s.len() {
                owned.reserve_exact(grow_by(owned.capacity(), s.len()));
            }
            owned.push_str(s);
        }
    }

    fn reserve_exact(&mut self, additional: usize) {
        if let Self::Owned(owned) = self {
            owned.reserve_exact(additional);
        }
    }

    fn shrink_to_fit(&mut self) {
        if let Self::Owned(s) = self {
            s.shrink_to_fit();
        }
    }

    /// Shrinks to `len` bytes (build time only; `len` is always on a name boundary).
    fn truncate(&mut self, len: usize) {
        if let Self::Owned(s) = self {
            s.truncate(len);
        }
    }

    const fn heap_capacity(&self) -> usize {
        match self {
            Self::Owned(s) => s.capacity(),
            Self::Mapped { .. } => 0,
        }
    }
}

/// Matching state shared by a query.
#[derive(Clone, Copy)]
struct Matching<'a> {
    pattern: Option<&'a Pattern>,
    /// Names that match this are left out ([`NameMatch::Similar`] without a folder part).
    exclude: Option<&'a Pattern>,
    needle: Option<Needle>,
    /// Results kept per thread.
    keep: usize,
    /// The first pass's result, when there was one ([`Index::match_names`]).
    names: Option<&'a NameMatches>,
}

/// How a distinct name matched in a query's first pass.
#[derive(Clone, Copy)]
struct NameHit {
    score: u32,
    /// Bytes in the name.
    len: u16,
    /// Left out as an exact match ([`Matching::exclude`]).
    excluded: bool,
}

/// `pattern`'s score on a pooled name or, when the name doesn't match, on its pinyin spellings
/// (lower, [`crate::pinyin::spelled_score`]). The char masks skip what can't match first: a
/// name without Han characters costs what it did before.
fn entry_score(
    needle: Option<Needle>,
    pattern: &Pattern,
    entry: &PoolEntry,
    work: &mut Work,
) -> Option<u32> {
    if needle.is_none_or(|n| n.may_match(entry.mask))
        && let Some(score) =
            pattern.score(Utf32Str::new(entry.name, &mut work.buf), &mut work.matcher)
    {
        return Some(score);
    }
    if !entry.spelled.may_match(needle) {
        return None;
    }
    crate::pinyin::best_spelled(
        pattern,
        entry.spelled.texts(),
        &mut work.matcher,
        &mut work.buf,
    )
}

/// One piece of the name pool for a query's first pass: entries from `from` up to `end`.
struct Piece<'a> {
    pool: &'a str,
    from: usize,
    end: usize,
}

impl Piece<'_> {
    /// The piece's matching names, in pool order, each with its bit set in `seen` (OR-ed in
    /// once per 64 slots: pieces next to each other can share a word).
    fn matches(
        &self,
        m: &Matching,
        pattern: &Pattern,
        work: &mut Work,
        seen: &[AtomicU64],
    ) -> Vec<NameHit> {
        let flush = |(index, set): (usize, u64)| {
            if set != 0
                && let Some(cell) = seen.get(index)
            {
                cell.fetch_or(set, Ordering::Relaxed);
            }
        };
        let mut out = Vec::new();
        // The word of `seen` being filled and its bits so far.
        let mut pending = (usize::MAX, 0u64);
        let mut at = self.from;
        while at < self.end {
            let Some(entry) = pool_entry(self.pool, at) else {
                break;
            };
            if let Some(score) = entry_score(m.needle, pattern, &entry, work) {
                let excluded = m
                    .exclude
                    .is_some_and(|exact| entry_score(m.needle, exact, &entry, work).is_some());
                let slot = at / 4;
                if slot / 64 != pending.0 {
                    flush(pending);
                    pending = (slot / 64, 0);
                }
                pending.1 |= 1 << (slot % 64);
                // Names are at most NAME_MAX bytes, so this fits.
                let len = entry.name.len() as u16;
                out.push(NameHit {
                    score,
                    len,
                    excluded,
                });
            }
            at = entry.next;
        }
        flush(pending);
        out
    }
}

/// The names that matched in a query's first pass, found by where their pool entry starts.
struct NameMatches {
    /// A bit per 4-byte slot of the pool, set where a matching name's entry starts.
    bits: Vec<u64>,
    /// Set bits before each word of `bits`.
    before: Vec<u32>,
    /// One per set bit, in pool order.
    hits: Vec<NameHit>,
}

impl NameMatches {
    /// From the first pass's bits and its pieces' hits (by piece number, so in pool order).
    fn new(bits: Vec<u64>, pieces: Vec<(usize, Vec<NameHit>)>) -> Self {
        let mut all = Vec::with_capacity(pieces.iter().map(|(_, h)| h.len()).sum());
        for (_, piece) in &pieces {
            all.extend_from_slice(piece);
        }
        let mut before = Vec::with_capacity(bits.len());
        let mut set = 0u32;
        for word in &bits {
            before.push(set);
            set += word.count_ones();
        }
        Self {
            bits,
            before,
            hits: all,
        }
    }

    /// How the name whose entry starts at byte `at` matched, if it did.
    fn get(&self, at: u32) -> Option<NameHit> {
        let slot = (at / 4) as usize;
        let word = *self.bits.get(slot / 64)?;
        let bit = 1u64 << (slot % 64);
        if word & bit == 0 {
            return None;
        }
        let k = self.before[slot / 64] as usize + (word & (bit - 1)).count_ones() as usize;
        self.hits.get(k).copied()
    }
}

/// Ranking: higher score first; ties prefer shorter names (more likely the one wanted), then
/// walk order (shallower folders). Independent of how threads split work, so results are stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Rank(u32, u16, u32);

impl Rank {
    const fn new(score: u32, name_len: u16, id: u32) -> Self {
        Self(score, u16::MAX - name_len, u32::MAX - id)
    }

    const fn id(self) -> u32 {
        u32::MAX - self.2
    }
}

/// Per-thread scratch.
struct Work {
    matcher: Matcher,
    buf: Vec<char>,
    top: BinaryHeap<Reverse<Rank>>,
}

/// Scratch spaces created so far (tests check they are reused across queries).
#[cfg(test)]
static WORK_CREATED: AtomicUsize = AtomicUsize::new(0);

impl Work {
    fn new() -> Self {
        #[cfg(test)]
        WORK_CREATED.fetch_add(1, Ordering::Relaxed);
        Self {
            matcher: Matcher::new(nucleo::Config::DEFAULT.match_paths()),
            buf: Vec::new(),
            top: BinaryHeap::new(),
        }
    }
}

/// One thread's result: top (score, id) pairs and all matching ids.
#[derive(Default)]
struct Chunk {
    top: Vec<Rank>,
    ids: Vec<u32>,
}

const MASK_DIGIT: u32 = 1 << 26;
const MASK_NON_ASCII: u32 = 1 << 27;

const fn char_bit(b: u8) -> u32 {
    match b.to_ascii_lowercase() {
        c @ b'a'..=b'z' => 1 << (c - b'a'),
        b'0'..=b'9' => MASK_DIGIT,
        b'.' => 1 << 28,
        b'_' => 1 << 29,
        b'-' => 1 << 30,
        b' ' => 1 << 31,
        0x80..=0xFF => MASK_NON_ASCII,
        _ => 0,
    }
}

/// Char mask of a name: one bit each for a-z (case-insensitive), digits, `.` `_` `-` space, and
/// non-ASCII.
fn char_mask(name: &str) -> u32 {
    name.bytes().fold(0, |m, b| m | char_bit(b))
}

/// Chars the query requires. May let extra names through, never rejects a real match:
/// - Names with non-ASCII chars always pass (nucleo folds é to e, so a letter may come from there).
/// - Non-ASCII query chars with case (Greek, Cyrillic...) aren't checked; caseless ones (CJK) only
///   require the name to have non-ASCII.
/// - `!` exclusion terms aren't checked.
#[derive(Clone, Copy)]
struct Needle {
    need: u32,
    non_ascii: bool,
}

impl Needle {
    fn new(name_part: &str) -> Self {
        let mut need = 0;
        let mut non_ascii = false;
        for atom in name_part.split_whitespace().filter(|a| !a.starts_with('!')) {
            let atom = atom.trim_start_matches(['^', '\'']).trim_end_matches('$');
            for c in atom.chars() {
                if c.is_ascii() {
                    need |= char_bit(c as u8);
                } else if !c.is_lowercase() && !c.is_uppercase() {
                    non_ascii = true;
                }
            }
        }
        Self { need, non_ascii }
    }

    const fn may_match(self, mask: u32) -> bool {
        if mask & MASK_NON_ASCII != 0 {
            return true;
        }
        !self.non_ascii && mask & self.need == self.need
    }
}

/// Name pattern. As typed for [`NameMatch::Exact`]; otherwise fuzzy from 3 chars, with shorter
/// terms as substrings ([`crate::index_query::fuzzy_text`]).
fn name_pattern(name_part: &str, names: NameMatch) -> Pattern {
    let text = match names {
        NameMatch::Exact => exact_text(name_part),
        NameMatch::Any | NameMatch::Similar => fuzzy_text(name_part),
    };
    Pattern::parse(&text, CaseMatching::Smart, Normalization::Smart)
}

/// Pattern for the folder part of a query (`docs` in `docs\report`), matched against the full
/// path of the containing folder: as typed for [`NameMatch::Exact`], fuzzy otherwise.
fn dir_pattern(dir_part: &str, names: NameMatch) -> Pattern {
    match names {
        NameMatch::Exact => Pattern::parse(
            &exact_text(dir_part),
            CaseMatching::Smart,
            Normalization::Smart,
        ),
        NameMatch::Any | NameMatch::Similar => {
            Pattern::parse(dir_part, CaseMatching::Smart, Normalization::Smart)
        }
    }
}

/// What [`NameMatch::Similar`] leaves out: the paths an exact search finds (name and folder part
/// both as typed), which are listed above the similar ones.
struct ExactMatch {
    name: Pattern,
    dir: Option<Pattern>,
}

impl ExactMatch {
    /// `None` unless the query asks for similar matches of a name.
    fn of(dir_part: Option<&str>, name_part: &str, names: NameMatch) -> Option<Self> {
        (names == NameMatch::Similar && !name_part.is_empty()).then(|| Self {
            name: name_pattern(name_part, NameMatch::Exact),
            dir: dir_part.map(|d| dir_pattern(d, NameMatch::Exact)),
        })
    }

    /// Whether the name has every term as typed, itself or in its pinyin.
    fn name_matches(&self, name: &str, matcher: &mut Matcher, buf: &mut Vec<char>) -> bool {
        crate::pinyin::name_score(&self.name, name, matcher, buf).is_some()
    }

    /// Whether the containing folder's path has the folder part as typed (always, without one).
    fn dir_matches(&self, dir: &str, matcher: &mut Matcher, buf: &mut Vec<char>) -> bool {
        self.dir
            .as_ref()
            .is_none_or(|d| d.score(Utf32Str::new(dir, buf), matcher).is_some())
    }

    /// Whether `name` in the folder `dir` (built only when the query has a folder part) is an
    /// exact match.
    fn matches(
        &self,
        name: &str,
        dir: impl FnOnce() -> String,
        matcher: &mut Matcher,
        buf: &mut Vec<char>,
    ) -> bool {
        self.name_matches(name, matcher, buf)
            && (self.dir.is_none() || self.dir_matches(&dir(), matcher, buf))
    }
}

/// `docs\report` -> (Some("docs"), "report"); without a separator the whole string is the name.
pub(crate) fn split_query(query: &str) -> (Option<&str>, &str) {
    match query.rfind(['\\', '/']) {
        Some(at) => {
            let dir = query[..at].trim();
            ((!dir.is_empty()).then_some(dir), query[at + 1..].trim())
        }
        None => (None, query),
    }
}

/// A watched change after the background stat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Folder (or link to a folder).
    pub is_dir: bool,
    /// Has the Hidden attribute.
    pub hidden: bool,
    /// A cloud placeholder file whose contents aren't on this device.
    pub cloud: bool,
    /// The attributes the Attributes column shows, as the index keeps them ([`attr_byte`]).
    pub attrs: u8,
    /// Size in bytes (0 for folders).
    pub size: u64,
    /// Unix seconds, 0 if unknown.
    pub modified: u64,
}

impl Seen {
    /// Captures the fields the index needs from a stat result.
    pub fn of(entry: &Entry) -> Self {
        let is_dir = entry.is_dir_like();
        Self {
            is_dir,
            hidden: entry.is_hidden(),
            cloud: cloud_file(entry),
            attrs: attr_byte(entry.attributes),
            size: if is_dir { 0 } else { entry.size },
            modified: entry.modified.map_or(0, unix_secs),
        }
    }
}

/// Changes since the index was built: added and removed paths. Merged into queries; a rebuild
/// happens when it grows too large.
///
/// Records carry a sequence number; once a rebuild finishes, records older than its start are
/// already in the new index and can be dropped.
#[derive(Clone, Default, Debug)]
pub struct Overlay {
    /// Paths that exist (added or modified).
    added: HashMap<PathBuf, (Seen, u64)>,
    /// Paths that are gone (a removed folder removes everything under it).
    removed: HashMap<PathBuf, u64>,
    seq: u64,
}

impl Overlay {
    /// Number of recorded paths (added plus removed).
    pub fn len(&self) -> usize {
        self.added.len() + self.removed.len()
    }

    /// No changes recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Current sequence number (taken when a rebuild starts, then passed to
    /// [`Overlay::prune_before`]).
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Reports the result of a background stat: still there (`Some`) or gone (`None`).
    pub fn record(&mut self, path: PathBuf, seen: Option<Seen>) {
        self.seq += 1;
        if let Some(seen) = seen {
            self.removed.remove(&path);
            self.added.insert(path, (seen, self.seq));
        } else {
            self.added.remove(&path);
            self.removed.insert(path, self.seq);
        }
    }

    /// Folders changes were recorded in, and recorded folders themselves: an incremental rewalk
    /// lists these again whatever their times say (the times came from separate looks at the
    /// server and may not match a listing's).
    pub fn folders_touched(&self) -> Vec<PathBuf> {
        let mut out: HashSet<&Path> = HashSet::new();
        for (path, (seen, _)) in &self.added {
            out.extend(path.parent());
            if seen.is_dir {
                out.insert(path);
            }
        }
        for path in self.removed.keys() {
            out.extend(path.parent());
        }
        out.into_iter().map(Path::to_path_buf).collect()
    }

    /// Names recorded as added directly inside each of `dirs`. One pass over the records
    /// whatever the number of folders: after a large install both run in the tens of thousands.
    #[must_use]
    pub fn added_names_in<'a>(&self, dirs: &'a [PathBuf]) -> HashMap<&'a Path, Vec<String>> {
        let wanted: HashSet<&'a Path> = dirs.iter().map(PathBuf::as_path).collect();
        let mut out: HashMap<&'a Path, Vec<String>> = HashMap::new();
        for path in self.added.keys() {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            if let Some(&dir) = wanted.get(parent) {
                out.entry(dir)
                    .or_default()
                    .push(name.to_string_lossy().into_owned());
            }
        }
        out
    }

    /// Drops records before `seq` (the new index includes them).
    pub fn prune_before(&mut self, seq: u64) {
        self.added.retain(|_, (_, s)| *s > seq);
        self.removed.retain(|_, s| *s > seq);
        self.shrink();
    }

    /// Paths recorded as gone.
    pub fn removed_count(&self) -> usize {
        self.removed.len()
    }

    /// Removal records that change nothing if the index doesn't have their path: all but those
    /// of folders that hold an added path (a folder made after the index and removed again
    /// still hides what was recorded inside it).
    pub fn removed_hiding_nothing_added(&self) -> Vec<PathBuf> {
        let mut holding: HashSet<String> = HashSet::new();
        for path in self.added.keys() {
            let mut up = path.parent();
            while let Some(dir) = up {
                if !holding.insert(dir.to_string_lossy().to_lowercase()) {
                    break;
                }
                up = dir.parent();
            }
        }
        self.removed
            .keys()
            .filter(|p| !holding.contains(&p.to_string_lossy().to_lowercase()))
            .cloned()
            .collect()
    }

    /// Drops the removal records of `paths`, which the index doesn't have.
    pub fn forget_removed(&mut self, paths: &[PathBuf]) {
        for path in paths {
            self.removed.remove(path);
        }
        self.removed.shrink_to_fit();
    }

    /// Gives back the room of pruned records: up to 100,000 of them pile up between merges,
    /// and a map keeps its size when emptied.
    fn shrink(&mut self) {
        self.added.shrink_to_fit();
        self.removed.shrink_to_fit();
    }

    /// After [`Index::merged`]: drops records up to `seq` except `keep` (the ones it couldn't
    /// place).
    pub fn prune_merged(&mut self, seq: u64, keep: &[PathBuf]) {
        let keep: HashSet<&PathBuf> = keep.iter().collect();
        self.added.retain(|p, (_, s)| *s > seq || keep.contains(p));
        self.removed.retain(|_, s| *s > seq);
        self.shrink();
    }

    /// Saves to a small file (for journal checkpoints, see index_service): added paths with their
    /// info, and removed paths.
    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        let path_bytes = |p: &Path| p.to_string_lossy().into_owned().into_bytes();
        w.write_all(
            &u32::try_from(self.added.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for (path, (seen, _)) in &self.added {
            let bytes = path_bytes(path);
            w.write_all(
                &u32::try_from(bytes.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            w.write_all(&bytes)?;
            // Hidden in the low bit, cloud placeholder in the next, the attribute byte above.
            let attrs = u8::from(seen.hidden) | (u8::from(seen.cloud) << 1) | (seen.attrs << 2);
            w.write_all(&[u8::from(seen.is_dir), attrs])?;
            w.write_all(&seen.size.to_le_bytes())?;
            w.write_all(&seen.modified.to_le_bytes())?;
        }
        w.write_all(
            &u32::try_from(self.removed.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for path in self.removed.keys() {
            let bytes = path_bytes(path);
            w.write_all(
                &u32::try_from(bytes.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            w.write_all(&bytes)?;
        }
        Ok(())
    }

    /// Reads what [`Overlay::write_to`] saved (sequence numbers are reassigned).
    pub fn read_from(r: &mut impl Read) -> io::Result<Self> {
        fn u32_of(r: &mut impl Read) -> io::Result<usize> {
            let mut b = [0u8; 4];
            r.read_exact(&mut b)?;
            Ok(u32::from_le_bytes(b) as usize)
        }
        fn u64_of(r: &mut impl Read) -> io::Result<u64> {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            Ok(u64::from_le_bytes(b))
        }
        fn path_of(r: &mut impl Read) -> io::Result<PathBuf> {
            let len = u32_of(r)?;
            if len > 64 * 1024 {
                return Err(bad_format());
            }
            let mut b = vec![0u8; len];
            r.read_exact(&mut b)?;
            Ok(PathBuf::from(
                String::from_utf8(b).map_err(|_not_utf8| bad_format())?,
            ))
        }
        let mut overlay = Self::default();
        for _ in 0..u32_of(r)? {
            let path = path_of(r)?;
            let mut flags = [0u8; 2];
            r.read_exact(&mut flags)?;
            let seen = Seen {
                is_dir: flags[0] != 0,
                hidden: flags[1] & 1 != 0,
                cloud: flags[1] & 2 != 0,
                attrs: flags[1] >> 2,
                size: u64_of(r)?,
                modified: u64_of(r)?,
            };
            overlay.record(path, Some(seen));
        }
        for _ in 0..u32_of(r)? {
            let path = path_of(r)?;
            overlay.record(path, None);
        }
        Ok(overlay)
    }

    fn is_removed(&self, path: &Path) -> bool {
        !self.removed.is_empty() && path.ancestors().any(|p| self.removed.contains_key(p))
    }

    /// The records at or below `dir` (copied, so a long size pass doesn't hold the overlay's
    /// lock).
    #[must_use]
    pub fn under(&self, dir: &Path) -> Self {
        let removed_above = dir
            .ancestors()
            .filter_map(|p| self.removed.get_key_value(p))
            .map(|(p, s)| (p.clone(), *s));
        Self {
            added: self
                .added
                .iter()
                .filter(|(p, _)| rel_components(p, dir).is_some())
                .map(|(p, v)| (p.clone(), *v))
                .collect(),
            removed: self
                .removed
                .iter()
                .filter(|(p, _)| rel_components(p, dir).is_some())
                .map(|(p, s)| (p.clone(), *s))
                .chain(removed_above)
                .collect(),
            seq: self.seq,
        }
    }

    /// Adds files recorded since the build (new or changed) to the subfolders of `dir` they are
    /// in (new subfolders get an entry), and with `detail` those right in `dir` to `direct`.
    /// Files in folders the caller walks anyway are skipped.
    fn add_files_under(
        &self,
        dir: &Path,
        detail: Option<u64>,
        direct: &mut crate::dirsize::Usage,
        out: &mut Vec<IndexedDirSize>,
    ) {
        for (path, (seen, _)) in &self.added {
            if seen.is_dir {
                continue;
            }
            let Some(rel) = rel_components(path, dir).filter(|r| !r.is_empty()) else {
                continue;
            };
            if self.is_removed(path) {
                continue;
            }
            if rel.len() == 1 {
                // Right in `dir`: the index's own copy (if any) was left out as replaced.
                if let Some(cluster) = detail {
                    count_indexed(direct, &rel[0], seen.size, cluster);
                }
                continue;
            }
            let slot = if let Some(slot) = out.iter().position(|c| eq_ignore_case(&c.name, &rel[0]))
            {
                slot
            } else {
                out.push(IndexedDirSize {
                    name: rel[0].clone(),
                    ..IndexedDirSize::default()
                });
                out.len() - 1
            };
            let child = &mut out[slot];
            if child.unindexed.iter().any(|u| path.starts_with(u))
                || child.skipped.iter().any(|(u, _)| path.starts_with(u))
            {
                continue;
            }
            child.size.bytes += seen.size;
            child.size.files += 1;
            if let Some(cluster) = detail {
                let name = path.file_name().map_or_default(|n| n.to_string_lossy());
                count_indexed(&mut child.usage, &name, seen.size, cluster);
            }
        }
    }

    /// Merges index results with added paths, dropping removed and duplicate ones. Modified
    /// items get the new size and time.
    pub fn apply(
        &self,
        hits: Vec<IndexHit>,
        query: &Query,
        limit: usize,
        show_hidden: bool,
    ) -> Vec<IndexHit> {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut out: Vec<IndexHit> = hits
            .into_iter()
            .filter(|h| {
                !self.is_removed(&h.path)
                    && !self.added.contains_key(&h.path)
                    && seen.insert(h.path.clone())
            })
            .collect();
        let (dir_part, name_part) = split_query(query.text.trim());
        if self.added.is_empty()
            || (name_part.is_empty() && (!query.has_filters() || query.names == NameMatch::Similar))
        {
            out.truncate(limit);
            return out;
        }
        let pattern = (!name_part.is_empty()).then(|| name_pattern(name_part, query.names));
        let dir_pattern = dir_part.map(|d| dir_pattern(d, query.names));
        let exact = ExactMatch::of(dir_part, name_part, query.names);
        let needle = (!name_part.is_empty()).then(|| Needle::new(name_part));
        let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut indices = Vec::new();
        let mut fresh = Vec::new();
        // This runs under the overlay lock on every keystroke, over up to 100,000 records: the
        // cheap checks reject first, and match positions are found only for names that pass.
        for (path, (info, _)) in &self.added {
            if (!show_hidden && info.hidden) || seen.contains(path) {
                continue;
            }
            // Borrowed unless the name isn't valid Unicode.
            let name = path.file_name().map_or_default(|n| n.to_string_lossy());
            // Char mask, as in the index's scan: a name missing a letter the query needs can't
            // match.
            if needle.is_some_and(|needle| !needle.may_match(char_mask(&name))) {
                continue;
            }
            let modified = i64::try_from(info.modified).unwrap_or(i64::MAX);
            if !query.accepts(&name, info.is_dir, info.size, modified) {
                continue;
            }
            // `score` gives the same score as `indices`; the positions are only needed for the
            // names that pass every check below.
            let score = match &pattern {
                Some(p) => match crate::pinyin::name_score(p, &name, &mut matcher, &mut buf) {
                    Some(score) => score,
                    None => continue,
                },
                None => u32::try_from(info.modified).unwrap_or(u32::MAX),
            };
            if let Some(dp) = &dir_pattern {
                let parent = path
                    .parent()
                    .map_or_default(|p| p.to_string_lossy().into_owned());
                if dp
                    .score(Utf32Str::new(&parent, &mut buf), &mut matcher)
                    .is_none()
                {
                    continue;
                }
            }
            if let Some(exact) = &exact
                && exact.matches(
                    &name,
                    || {
                        path.parent()
                            .map_or_default(|p| p.to_string_lossy().into_owned())
                    },
                    &mut matcher,
                    &mut buf,
                )
            {
                continue;
            }
            // Inside a folder removed since (a folder made after the build, removed with what
            // it held).
            if self.is_removed(path) {
                continue;
            }
            indices.clear();
            if let Some(p) = &pattern {
                crate::pinyin::name_indices(p, &name, &mut matcher, &mut buf, &mut indices);
            }
            fresh.push((
                name.len(),
                IndexHit {
                    highlights: crate::filter::char_ranges_to_bytes(&name, &mut indices),
                    path: path.clone(),
                    is_dir: info.is_dir,
                    size: info.size,
                    modified: (info.modified != 0)
                        .then(|| UNIX_EPOCH + Duration::from_secs(info.modified)),
                    score,
                    cloud: info.cloud,
                    attrs: info.attrs,
                },
            ));
        }
        // `added` iterates in no fixed order. Break ties the way the index does (shorter name
        // first), then by path, so equal scores keep one order and the same ones survive the limit.
        fresh.sort_unstable_by(|(a_len, a), (b_len, b)| {
            b.score
                .cmp(&a.score)
                .then(a_len.cmp(b_len))
                .then_with(|| a.path.cmp(&b.path))
        });
        out.extend(fresh.into_iter().map(|(_, hit)| hit));
        // Stable: at equal scores, index hits keep their order ahead of the added ones.
        out.sort_by_key(|h| Reverse(h.score));
        out.truncate(limit);
        out
    }
}

/// Counts a file the index knows of (`name`, `size` bytes) into `usage`, as
/// [`crate::dirsize::count_file`] counts a listed one.
fn count_indexed(usage: &mut crate::dirsize::Usage, name: &str, size: u64, cluster: u64) {
    let ext = name.rsplit_once('.').map_or_default(|(_, e)| e);
    let mut buf = [0; crate::filetype::EXT_MAX];
    let ext = crate::filetype::ext_lowercase(ext, &mut buf);
    usage.bytes += size;
    usage.on_disk += crate::dirsize::round_to_clusters(size, cluster);
    usage.files += 1;
    usage.categories[crate::dirsize::Category::of_extension(ext).index()] += size;
}

/// One subfolder's size from [`Index::child_dir_sizes`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedDirSize {
    /// Folder name as indexed.
    pub name: String,
    /// Files below it that the index knows of (changes since the build applied).
    pub size: crate::dirsize::DirSize,
    /// The same with categories, space on disk and folders, from [`Index::usage_below`] only.
    pub usage: crate::dirsize::Usage,
    /// Folders below it whose contents aren't indexed; walk them and add.
    pub unindexed: Vec<PathBuf>,
    /// Folders below it whose contents the index skips (build folders, exclusions) but counted
    /// when it was built from a whole-volume listing, with what they held then (space on disk for
    /// [`SKIPPED_CLUSTER`]-byte clusters). Not in `size` or `usage`: add them, or walk the ones
    /// changed since ([`crate::index_service::IndexService::usage_below`] does).
    pub skipped: Vec<(PathBuf, crate::dirsize::Usage)>,
}

/// Letter-case-insensitive name comparison (NTFS names are case-insensitive).
fn eq_ignore_case(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || (!a.is_ascii() && a.to_lowercase() == b.to_lowercase())
}

/// Components of `path` below `base` (any letter case), `None` if it isn't below it.
fn rel_components(path: &Path, base: &Path) -> Option<Vec<String>> {
    let mut path = path.components();
    for part in base.components() {
        let other = path.next()?;
        if !eq_ignore_case(
            &part.as_os_str().to_string_lossy(),
            &other.as_os_str().to_string_lossy(),
        ) {
            return None;
        }
    }
    Some(
        path.map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect(),
    )
}

/// Overlay paths below one folder as a tree of lowercase names, to match index nodes while
/// walking the node list.
struct OverlayTrie {
    nodes: Vec<TrieNode>,
}

#[derive(Default)]
struct TrieNode {
    children: HashMap<String, usize>,
    /// Added or modified since the build (the indexed size is stale).
    added: bool,
    /// Removed since the build.
    removed: bool,
}

impl OverlayTrie {
    fn new(dir: &Path, overlay: &Overlay) -> Self {
        let mut trie = Self {
            nodes: vec![TrieNode::default()],
        };
        let added = overlay.added.keys().map(|p| (p, true));
        let removed = overlay.removed.keys().map(|p| (p, false));
        for (path, is_added) in added.chain(removed) {
            let Some(rel) = rel_components(path, dir).filter(|r| !r.is_empty()) else {
                continue;
            };
            let mut cur = 0;
            for part in rel {
                let key = part.to_lowercase();
                cur = if let Some(&next) = trie.nodes[cur].children.get(&key) {
                    next
                } else {
                    let next = trie.nodes.len();
                    trie.nodes.push(TrieNode::default());
                    trie.nodes[cur].children.insert(key, next);
                    next
                };
            }
            let node = &mut trie.nodes[cur];
            if is_added {
                node.added = true;
            } else {
                node.removed = true;
            }
        }
        trie
    }

    fn child(&self, parent: usize, name: &str) -> Option<usize> {
        let children = &self.nodes.get(parent)?.children;
        if children.is_empty() {
            return None;
        }
        children.get(&name.to_lowercase()).copied()
    }
}

/// Output of [`Index::merged`].
pub struct Merged {
    /// The index with the changes folded in.
    pub index: Index,
    /// Recorded paths whose folder isn't in the index; they stay overlay records.
    pub unplaced: Vec<PathBuf>,
}

/// Index flags for a stat result; the link mark carries over from `old`, and so does the pruned
/// mark of a folder that stays one. A file's cloud mark comes from the stat.
const fn seen_flags(seen: &Seen, old: u8) -> u8 {
    let mut flags = old & FLAG_LINK;
    if seen.is_dir {
        flags |= FLAG_DIR;
        if old & FLAG_DIR != 0 {
            flags |= old & FLAG_PRUNED;
        }
    } else if seen.cloud && old & FLAG_LINK == 0 {
        flags |= FLAG_CLOUD;
    }
    if seen.hidden {
        flags |= FLAG_HIDDEN;
    }
    flags
}

/// Overlay paths below one root as a tree, for [`Index::merged`].
struct MergeTrie {
    nodes: Vec<MergeNode>,
}

#[derive(Default)]
struct MergeNode {
    /// Children by lowercase name.
    children: HashMap<String, usize>,
    parent: usize,
    /// Name as recorded (the added path's letter case when there is one).
    name: String,
    /// Full path, for added records.
    path: PathBuf,
    /// Added or changed since the build.
    seen: Option<Seen>,
    /// Removed since the build.
    removed: bool,
}

impl MergeTrie {
    fn new(root: &Path, overlay: &Overlay) -> Self {
        let mut trie = Self {
            nodes: vec![MergeNode::default()],
        };
        let added = overlay.added.iter().map(|(p, (seen, _))| (p, Some(*seen)));
        let removed = overlay.removed.keys().map(|p| (p, None));
        for (path, seen) in added.chain(removed) {
            let Some(rel) = rel_components(path, root).filter(|r| !r.is_empty()) else {
                continue;
            };
            let mut cur = 0;
            for part in rel {
                let key = part.to_lowercase();
                cur = if let Some(&next) = trie.nodes[cur].children.get(&key) {
                    next
                } else {
                    let next = trie.nodes.len();
                    trie.nodes.push(MergeNode {
                        parent: cur,
                        name: part,
                        ..MergeNode::default()
                    });
                    trie.nodes[cur].children.insert(key, next);
                    next
                };
            }
            let node = &mut trie.nodes[cur];
            match seen {
                Some(seen) => {
                    node.seen = Some(seen);
                    node.path.clone_from(path);
                    if let Some(name) = path.file_name() {
                        node.name = name.to_string_lossy().into_owned();
                    }
                }
                None => node.removed = true,
            }
        }
        trie
    }

    fn child(&self, parent: usize, name: &str) -> Option<usize> {
        let children = &self.nodes.get(parent)?.children;
        if children.is_empty() {
            return None;
        }
        children.get(&name.to_lowercase()).copied()
    }

    /// Whether a folder above node `c` was removed (and not added back).
    fn under_removed(&self, mut c: usize) -> bool {
        while c != 0 {
            c = self.nodes[c].parent;
            let node = &self.nodes[c];
            if node.removed && node.seen.is_none() {
                return true;
            }
        }
        false
    }
}

/// Roots for log lines (`C:\, D:\`).
pub fn roots_label(roots: &[PathBuf]) -> String {
    roots
        .iter()
        .map(|r| r.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the walk enters this folder: only plain folders. Not symlinks/junctions (cycles or
/// duplicates), not cloud placeholder folders (listing recalls from the cloud), not
/// hidden+system folders or the recycle bin.
pub fn descends_into(entry: &Entry) -> bool {
    entry.kind == EntryKind::Dir
        && !is_skipped_dir(&entry.sort_key)
        && !entry.is_cloud_placeholder()
        && (!entry.is_hidden() || !entry.is_system())
}

/// [`descends_into`] for a listed folder (the listing goes into the same ones), without making an
/// [`Entry`] of it: an item inside a skipped folder is only counted.
fn listed_descends(item: &Listed) -> bool {
    let hidden_system = ATTR_HIDDEN | ATTR_SYSTEM;
    !item.link
        && item.attributes & ATTR_DIRECTORY != 0
        && item.attributes & ATTR_NOT_HERE == 0
        && item.attributes & hidden_system != hidden_system
        && !is_skipped_dir(&item.name.to_ascii_lowercase())
}

/// Whether a watched path is recorded: inside the indexed roots and not in a skipped system
/// folder (e.g. a file moved to the recycle bin).
pub fn is_indexable(roots: &[PathBuf], path: &Path) -> bool {
    roots.iter().any(|r| path.starts_with(r))
        && !path.components().any(|c| {
            let c = c.as_os_str().to_string_lossy().to_lowercase();
            is_skipped_dir(&c)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeFs;
    use crate::index_query::Clock;
    use crate::journal::Journal;

    fn q(text: &str) -> Query {
        Query::parse(text, Clock::default())
    }

    /// Bytes `name` takes in the pool: char mask, length prefix, name, its pinyin spellings (count,
    /// char mask, each with a length prefix) when it has Han characters, padding to 4.
    fn entry_bytes(name: &str) -> usize {
        let prefixed = |s: &str| (if s.len() < 127 { 1 } else { 3 }) + s.len();
        let spellings = crate::pinyin::spellings(name);
        let spelled = if spellings.is_empty() {
            0
        } else {
            1 + MASK_BYTES + spellings.iter().map(|s| prefixed(s)).sum::<usize>()
        };
        (MASK_BYTES + prefixed(name) + spelled).div_ceil(4) * 4
    }

    /// Test helper: parse the query, then search.
    fn find(index: &Index, text: &str, limit: usize, show_hidden: bool) -> Vec<IndexHit> {
        index.find(&q(text), limit, show_hidden, 3)
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, None, 0)
    }

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 1, None, 0)
    }

    fn sample() -> Index {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\",
            vec![dir("Users"), dir("$Recycle.Bin"), file("pagefile.sys")],
        );
        fs.insert_dir(r"C:\Users", vec![dir("me")]);
        fs.insert_dir(
            r"C:\Users\me",
            vec![
                dir("Documents"),
                dir("Pictures"),
                file("notes.txt"),
                Entry::new("secret.txt", EntryKind::File, 1, None, 0x2),
                Entry::new("link", EntryKind::Link { is_dir: true }, 0, None, 0),
            ],
        );
        fs.insert_dir(
            r"C:\Users\me\Documents",
            vec![file("季報告.pdf"), file("report.docx")],
        );
        fs.insert_dir(r"C:\Users\me\Pictures", vec![file("report-cover.png")]);
        fs.insert_dir(r"C:\$Recycle.Bin", vec![file("deleted-report.txt")]);
        fs.insert_dir(r"C:\Users\me\link", vec![file("inside-link.txt")]);
        let progress = BuildProgress::default();
        Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            4,
            &AtomicBool::new(false),
            &progress,
            &|| {},
            false,
        )
    }

    fn paths(hits: &[IndexHit]) -> Vec<String> {
        hits.iter().map(|h| h.path.display().to_string()).collect()
    }

    fn all_paths(index: &Index) -> Vec<String> {
        let mut out: Vec<String> = (0..index.len())
            .map(|i| index.path_of(i as u32).display().to_string())
            .collect();
        out.sort();
        out
    }

    /// One listing item (`parent` is a position in the listing).
    fn listed(parent: u32, name: &str, attributes: u32, size: u64) -> Listed {
        Listed {
            parent,
            name: name.into(),
            attributes,
            size,
            mtime: 1_700_000_000,
            link: false,
        }
    }

    #[test]
    fn builds_from_a_listing_with_the_same_rules_and_walks_the_rest() {
        const DIR: u32 = 0x10;
        let listing = vec![
            listed(LISTED_ROOT, "Users", DIR, 0),              // 0
            listed(LISTED_ROOT, "$Recycle.Bin", DIR | 0x6, 0), // 1
            listed(LISTED_ROOT, "pagefile.sys", 0x26, 4096),   // 2
            listed(0, "me", DIR, 0),                           // 3
            listed(1, "deleted.txt", 0x20, 1),                 // 4: in recycle bin, skipped
            listed(3, "proj", DIR, 0),                         // 5
            Listed {
                link: true,
                ..listed(3, "link", DIR | 0x400, 0) // 6
            },
            listed(3, "OneDrive-placeholder", DIR | 0x0040_0000, 0), // 7: cloud, not entered
            // proj's children span several batches (3 per batch): recognizing target as a build
            // folder needs Cargo.toml.
            listed(5, "src", DIR, 0),              // 8
            listed(5, "target", DIR, 0),           // 9
            listed(5, "README.md", 0x20, 10),      // 10
            listed(5, "Cargo.toml", 0x20, 20),     // 11
            listed(6, "inside-link.txt", 0x20, 1), // 12
            listed(7, "cloud.txt", 0x20, 1),       // 13
            listed(8, "main.rs", 0x20, 30),        // 14
            listed(9, "debug", DIR, 0),            // 15
            listed(15, "arke.exe", 0x20, 1),       // 16
        ];
        let journal = crate::journal::FakeJournal::new(1);
        journal.set_listing(r"C:\", listing);
        let fs = FakeFs::new();
        // Only D:\ is walked; FakeFs has nothing for C:\, so anything there came from the listing.
        fs.insert_dir(r"D:\", vec![file("walked.txt")]);
        let build = |list: Lister| {
            Index::build_listed(
                fs.as_ref(),
                &[PathBuf::from(r"C:\"), PathBuf::from(r"D:\")],
                2,
                &AtomicBool::new(false),
                &BuildProgress::default(),
                &|| {},
                // Excluded folders are skipped in the listing too.
                &BuildRules {
                    skip_build_dirs: true,
                    excluded: vec![PathBuf::from(r"c:\users\me\proj\SRC")],
                    max_items: None,
                },
                list,
            )
        };
        let j = Arc::clone(&journal);
        let index = build(&move |root, sink| j.list(root, sink));
        assert_eq!(
            all_paths(&index),
            [
                r"C:\",
                r"C:\$Recycle.Bin",
                r"C:\Users",
                r"C:\Users\me",
                r"C:\Users\me\OneDrive-placeholder",
                r"C:\Users\me\link",
                r"C:\Users\me\proj",
                r"C:\Users\me\proj\Cargo.toml",
                r"C:\Users\me\proj\README.md",
                r"C:\Users\me\proj\src",
                r"C:\Users\me\proj\target",
                r"C:\pagefile.sys",
                r"D:\",
                r"D:\walked.txt",
            ]
        );
        let hits = find(&index, "README", 1, true);
        assert_eq!((hits[0].size, hits[0].is_dir), (10, false));
        assert!(hits[0].modified.is_some());
        // System+hidden files are still marked hidden.
        assert!(find(&index, "pagefile", 1, false).is_empty());

        // Failure midway: partial additions removed and the root is walked instead (nothing to
        // walk for C:\ here, so only the root remains).
        let j = journal;
        let index = build(&move |root, sink| {
            let mut n = 0;
            j.list(root, &mut |batch| {
                n += 1;
                n < 3 && sink(batch)
            })
        });
        assert_eq!(all_paths(&index), [r"C:\", r"D:\", r"D:\walked.txt"]);
        // The name pool shrank too, so dedup never points into the removed span.
        let mut pool = Names::default();
        for name in [r"C:\", r"D:\", "walked.txt"] {
            push_entry(&mut pool, name);
        }
        assert_eq!(&*index.names, &*pool);
    }

    /// A NAS share's snapshots are each a full copy of the share: walking them never ends on a
    /// share with many snapshots. They, the NAS recycle bin and thumbnail folders aren't entered.
    #[test]
    fn skips_nas_snapshots_recycle_bins_and_thumbnails() {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"\\nas\share",
            vec![
                dir("docs"),
                dir("#snapshot"),
                dir("#recycle"),
                dir("@eaDir"),
            ],
        );
        fs.insert_dir(r"\\nas\share\docs", vec![file("plan.xlsx")]);
        fs.insert_dir(r"\\nas\share\#snapshot", vec![dir("GMT+08-2026.11.16")]);
        fs.insert_dir(
            r"\\nas\share\#snapshot\GMT+08-2026.11.16",
            vec![file("plan.xlsx")],
        );
        fs.insert_dir(r"\\nas\share\#recycle", vec![file("old-plan.xlsx")]);
        fs.insert_dir(r"\\nas\share\@eaDir", vec![file("plan.xlsx@SynoEAStream")]);
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"\\nas\share")],
            1,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        assert_eq!(
            all_paths(&index),
            [
                r"\\nas\share",
                r"\\nas\share\#recycle",
                r"\\nas\share\#snapshot",
                r"\\nas\share\@eaDir",
                r"\\nas\share\docs",
                r"\\nas\share\docs\plan.xlsx",
            ]
        );
    }

    /// Records which folders are listed.
    struct Listings {
        fs: Arc<FakeFs>,
        listed: parking_lot::Mutex<Vec<String>>,
        /// Folders that can't be listed.
        failing: Vec<String>,
        /// Folders whose listing breaks off with an error after what it has.
        broken: Vec<String>,
    }

    impl Listings {
        fn new(fs: Arc<FakeFs>) -> Self {
            Self {
                fs,
                listed: parking_lot::Mutex::new(Vec::new()),
                failing: Vec::new(),
                broken: Vec::new(),
            }
        }
    }

    impl Fs for Listings {
        fn read_dir(&self, path: &Path) -> io::Result<crate::fs::DirIter> {
            let shown = path.display().to_string();
            self.listed.lock().push(shown.clone());
            if self.failing.contains(&shown) {
                return Err(io::ErrorKind::NotConnected.into());
            }
            let iter = self.fs.read_dir(path)?;
            if self.broken.contains(&shown) {
                let cut = std::iter::once(Err(io::Error::from(io::ErrorKind::ConnectionReset)));
                return Ok(Box::new(iter.chain(cut)));
            }
            Ok(iter)
        }
        fn stat(&self, path: &Path) -> io::Result<Entry> {
            self.fs.stat(path)
        }
        fn watch(
            &self,
            path: &Path,
            on_event: crate::fs::WatchCallback,
        ) -> io::Result<Box<dyn Send>> {
            self.fs.watch(path, on_event)
        }
        fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
            self.fs.read(path, max_len)
        }
        fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
            self.fs.read_head(path, len)
        }
    }

    /// A folder last changed at Unix second `secs`.
    fn dir_at(name: &str, secs: u64) -> Entry {
        Entry::new(
            name,
            EntryKind::Dir,
            0,
            Some(UNIX_EPOCH + Duration::from_secs(secs)),
            0,
        )
    }

    /// The share used by the refresh tests. `later`: a file added to `changed` and to
    /// `parent\deep` (their times move; `parent`'s own time doesn't), and a file in `same` grown
    /// in place, which no folder time shows.
    fn refresh_share(later: bool) -> Arc<FakeFs> {
        let share = REFRESH_SHARE;
        let fs = FakeFs::new();
        let moved = if later { 2_000 } else { 1_000 };
        fs.insert_dir(
            share,
            vec![
                dir_at("same", 1_000),
                dir_at("changed", moved),
                dir_at("parent", 1_000),
                dir_at("empty", 1_000),
            ],
        );
        fs.insert_dir(format!(r"{share}\parent"), vec![dir_at("deep", moved)]);
        let mut a = file("a.txt");
        a.size = if later { 99 } else { 1 };
        fs.insert_dir(format!(r"{share}\same"), vec![a]);
        let added = |name: &str| later.then(|| file(name));
        fs.insert_dir(
            format!(r"{share}\changed"),
            [Some(file("b.txt")), added("b2.txt")]
                .into_iter()
                .flatten()
                .collect(),
        );
        fs.insert_dir(
            format!(r"{share}\parent\deep"),
            [Some(file("d.txt")), added("d2.txt")]
                .into_iter()
                .flatten()
                .collect(),
        );
        fs.insert_dir(format!(r"{share}\empty"), vec![]);
        fs
    }

    const REFRESH_SHARE: &str = r"\\nas\s";

    /// Builds (or with `old`, refreshes) through `fs`: the index, the folders listed (sorted)
    /// and the progress.
    fn walk_recorded(
        fs: &Listings,
        old: Option<(&Index, &[PathBuf])>,
    ) -> (Index, Vec<String>, BuildProgress) {
        let progress = BuildProgress::default();
        let cancel = AtomicBool::new(false);
        let rules = BuildRules::default();
        let index = match old {
            Some((old, relist)) => {
                Index::refresh(fs, old, relist, 2, &cancel, &progress, &|| {}, &rules)
            }
            None => Index::build(
                fs,
                &[PathBuf::from(REFRESH_SHARE)],
                2,
                &cancel,
                &progress,
                &|| {},
                false,
            ),
        };
        let mut listed = std::mem::take(&mut *fs.listed.lock());
        listed.sort();
        (index, listed, progress)
    }

    fn at(rel: &str) -> String {
        format!(r"{REFRESH_SHARE}{rel}")
    }

    /// A rewalk lists again only what may have changed: every folder with subfolders, folders
    /// whose time changed, and empty ones (a folder that couldn't be listed looks empty). A
    /// bottom-level folder with the same time keeps what the last walk found.
    #[test]
    fn refresh_lists_only_folders_that_may_have_changed() {
        let (old, listed, _) = walk_recorded(&Listings::new(refresh_share(false)), None);
        assert_eq!(listed.len(), 6);
        let (new, listed, progress) =
            walk_recorded(&Listings::new(refresh_share(true)), Some((&old, &[])));
        assert_eq!(
            listed,
            [
                at(""),
                at(r"\changed"),
                at(r"\empty"),
                at(r"\parent"),
                at(r"\parent\deep"),
            ]
        );
        assert_eq!(progress.reused.load(Ordering::Relaxed), 1);
        let (fresh, _, _) = walk_recorded(&Listings::new(refresh_share(true)), None);
        assert_eq!(all_paths(&new), all_paths(&fresh));
        let size_of =
            |index: &Index, name: &str| find(index, name, 1, true).first().map(|hit| hit.size);
        assert_eq!(size_of(&new, "a.txt"), Some(1), "taken over as it was");
        assert_eq!(size_of(&fresh, "a.txt"), Some(99));
    }

    /// A folder whose listing broke off partway isn't trusted to be skipped next time; neither
    /// are folders changes were seen in, folders that are reparse points (DFS links, which may
    /// never change their time) or folders changed close to the last walk (the server's clock
    /// may be off).
    #[test]
    fn refresh_lists_again_what_it_cannot_trust() {
        let mut first = Listings::new(refresh_share(false));
        first.broken = vec![at(r"\same")];
        let (old, _, _) = walk_recorded(&first, None);
        let (_, listed, _) = walk_recorded(&Listings::new(refresh_share(false)), Some((&old, &[])));
        assert!(
            listed.contains(&at(r"\same")),
            "listing broke off last time"
        );

        let (old, _, _) = walk_recorded(&Listings::new(refresh_share(false)), None);
        let touched = [PathBuf::from(at(r"\same"))];
        let (_, listed, _) =
            walk_recorded(&Listings::new(refresh_share(false)), Some((&old, &touched)));
        assert!(listed.contains(&at(r"\same")), "changes were seen there");

        let one_folder = |attributes: u32| {
            let fs = FakeFs::new();
            let same = Entry {
                attributes,
                ..dir_at("same", 1_000)
            };
            fs.insert_dir(REFRESH_SHARE, vec![same]);
            fs.insert_dir(at(r"\same"), vec![file("a.txt")]);
            fs
        };
        let (old, _, _) = walk_recorded(&Listings::new(one_folder(0)), None);
        let (_, listed, _) = walk_recorded(&Listings::new(one_folder(0)), Some((&old, &[])));
        assert!(
            !listed.contains(&at(r"\same")),
            "a plain folder is taken over"
        );
        let (_, listed, _) = walk_recorded(&Listings::new(one_folder(0x400)), Some((&old, &[])));
        assert!(listed.contains(&at(r"\same")), "a reparse point");

        let recent = UNIX_EPOCH.elapsed().unwrap().as_secs() - 60;
        let near = FakeFs::new();
        near.insert_dir(REFRESH_SHARE, vec![dir_at("same", recent)]);
        near.insert_dir(at(r"\same"), vec![file("a.txt")]);
        let (old, _, _) = walk_recorded(&Listings::new(Arc::clone(&near)), None);
        let (_, listed, _) = walk_recorded(&Listings::new(near), Some((&old, &[])));
        assert!(
            listed.contains(&at(r"\same")),
            "changed just before the walk"
        );
    }

    /// A folder that can't be listed during a refresh keeps what the last walk found below it;
    /// a root that can't be listed (the share is offline) is reported, so the caller keeps the
    /// index it has.
    #[test]
    fn refresh_keeps_what_it_cannot_list() {
        let (old, _, _) = walk_recorded(&Listings::new(refresh_share(false)), None);
        let mut offline = Listings::new(refresh_share(true));
        offline.failing = vec![at(r"\parent")];
        let (new, _, progress) = walk_recorded(&offline, Some((&old, &[])));
        assert!(!Index::roots_failed(&progress));
        assert!(all_paths(&new).contains(&at(r"\parent\deep\d.txt")));

        let mut down = Listings::new(refresh_share(true));
        down.failing = vec![at("")];
        let (_, _, progress) = walk_recorded(&down, Some((&old, &[])));
        assert!(Index::roots_failed(&progress));
    }

    /// While a first build runs, a copy of it is published only once it has grown by a quarter,
    /// so copies don't pile up.
    #[test]
    fn partial_copies_wait_for_the_walk_to_grow() {
        let progress = BuildProgress::default();
        progress.want_partial.store(true, Ordering::Relaxed);
        let mut index = Index::default();
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        for i in 0..100 {
            index.push(root, &format!("f{i}"), 0, 1, 0);
        }
        let mut last = None;
        index.publish_partial(&progress, &mut last);
        assert_eq!(progress.partial.lock().as_ref().map(|p| p.len()), Some(101));
        for i in 0..10 {
            index.push(root, &format!("g{i}"), 0, 1, 0);
        }
        std::thread::sleep(Duration::from_millis(30));
        index.publish_partial(&progress, &mut last);
        assert_eq!(progress.partial.lock().as_ref().map(|p| p.len()), Some(101));
        for i in 0..20 {
            index.push(root, &format!("h{i}"), 0, 1, 0);
        }
        std::thread::sleep(Duration::from_millis(30));
        index.publish_partial(&progress, &mut last);
        assert_eq!(progress.partial.lock().as_ref().map(|p| p.len()), Some(131));
    }

    /// The items below a folder come with the changes seen since the build, and without hidden
    /// ones (or what's inside hidden folders) unless asked for.
    #[test]
    fn items_under_a_folder_include_changes_and_leave_out_hidden_ones() {
        let fs = FakeFs::new();
        let hidden = |e: Entry| Entry {
            attributes: 0x2,
            ..e
        };
        fs.insert_dir(r"\\nas\s", vec![dir("docs"), dir("other")]);
        fs.insert_dir(
            r"\\nas\s\docs",
            vec![file("a.txt"), file("gone.txt"), hidden(dir(".cache"))],
        );
        fs.insert_dir(r"\\nas\s\docs\.cache", vec![file("c.bin")]);
        fs.insert_dir(r"\\nas\s\other", vec![file("x.txt")]);
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"\\nas\s")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let mut overlay = Overlay::default();
        overlay.record(PathBuf::from(r"\\nas\s\docs\gone.txt"), None);
        let seen = Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 7,
            modified: 0,
        };
        overlay.record(PathBuf::from(r"\\nas\s\docs\new.txt"), Some(seen));
        overlay.record(PathBuf::from(r"\\nas\s\docs\a.txt"), Some(seen));
        let cancel = AtomicBool::new(false);
        let items = |show_hidden: bool| {
            let mut items: Vec<(String, u64)> = collect_under(
                &index,
                Path::new(r"\\nas\s\docs"),
                &overlay,
                show_hidden,
                &cancel,
            )
            .unwrap()
            .0
            .into_iter()
            .map(|(rel, entry)| (rel, entry.size))
            .collect();
            items.sort();
            items
        };
        let own = |list: &[(&str, u64)]| -> Vec<(String, u64)> {
            list.iter().map(|(p, s)| ((*p).to_owned(), *s)).collect()
        };
        assert_eq!(items(false), own(&[("a.txt", 7), ("new.txt", 7)]));
        assert_eq!(
            items(true),
            own(&[
                (".cache", 0),
                (r".cache\c.bin", 1),
                ("a.txt", 7),
                ("new.txt", 7)
            ])
        );
        assert!(
            collect_under(
                &index,
                Path::new(r"\\nas\elsewhere"),
                &overlay,
                true,
                &cancel
            )
            .is_none()
        );
    }

    /// What a subfolder holds per the index: its items by relative path, and the folders the
    /// index doesn't enter.
    type Under<T> = (Vec<(String, T)>, Vec<String>);

    /// [`Index::items_under`] collected: each item's relative path and entry, and the folders it
    /// doesn't have.
    fn collect_under(
        index: &Index,
        dir: &Path,
        overlay: &Overlay,
        show_hidden: bool,
        cancel: &AtomicBool,
    ) -> Option<Under<Entry>> {
        let mut items = Vec::new();
        let tree = index.items_under(dir, overlay, show_hidden, cancel, &mut |rel, entry| {
            items.push((rel.to_owned(), entry));
            std::ops::ControlFlow::Continue(())
        })?;
        Some((items, tree.unindexed))
    }

    /// Items come one at a time: the consumer can stop the pass, and a cancelled pass hands over
    /// nothing more. A small folder in a large index only gets its own items.
    #[test]
    fn items_under_stream_and_stop_when_asked() {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        let big = index.push(root, "big", FLAG_DIR, 0, 0).unwrap();
        let small = index.push(root, "small", FLAG_DIR, 0, 0).unwrap();
        for i in 0..1000 {
            index.push(big, &format!("f{i}.txt"), 0, 1, 0);
        }
        index.push(small, "one.txt", 0, 1, 0);
        let sub = index.push(small, "sub", FLAG_DIR, 0, 0).unwrap();
        for i in 0..1000 {
            index.push(big, &format!("g{i}.txt"), 0, 1, 0);
        }
        index.push(sub, "two.txt", 0, 1, 0);
        let overlay = Overlay::default();
        let cancel = AtomicBool::new(false);
        let (mut items, unindexed) =
            collect_under(&index, Path::new(r"C:\small"), &overlay, false, &cancel).unwrap();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        let rels: Vec<&str> = items.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(rels, ["one.txt", "sub", r"sub\two.txt"]);
        assert!(unindexed.is_empty());

        let mut seen = 0;
        let stopped =
            index.items_under(Path::new(r"C:\"), &overlay, false, &cancel, &mut |_, _| {
                seen += 1;
                if seen == 10 {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            });
        assert!(stopped.is_none());
        assert_eq!(seen, 10, "nothing after the break");

        cancel.store(true, Ordering::Relaxed);
        assert!(collect_under(&index, Path::new(r"C:\"), &overlay, false, &cancel).is_none());
    }

    /// A cloud placeholder file is marked in the index (the pruned bit, which otherwise only
    /// folders carry) and stays marked through a save and load, a refresh (a folder taken over and
    /// one listed again) and a merge of changes; a change seen since says what it is now, also
    /// through a saved overlay.
    #[test]
    fn cloud_placeholders_survive_save_refresh_and_merge() {
        const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
        let fs = FakeFs::new();
        let then = Some(UNIX_EPOCH + Duration::from_secs(1_000));
        let cloud = |name: &str| Entry {
            attributes: RECALL_ON_DATA_ACCESS,
            ..file(name)
        };
        fs.insert_dir(
            r"C:\",
            vec![
                Entry {
                    modified: then,
                    ..dir("kept")
                },
                dir("listed"),
                file("plain.txt"),
            ],
        );
        fs.insert_dir(r"C:\kept", vec![cloud("a.txt"), file("b.txt")]);
        fs.insert_dir(r"C:\listed", vec![cloud("c.txt")]);
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let cancel = AtomicBool::new(false);
        let clouds = |index: &Index, overlay: &Overlay| -> Vec<String> {
            let (items, unindexed) =
                collect_under(index, Path::new(r"C:\"), overlay, false, &cancel).unwrap();
            assert!(unindexed.is_empty(), "a placeholder isn't a pruned folder");
            let mut out: Vec<String> = items
                .into_iter()
                .filter(|(_, entry)| entry.is_cloud_placeholder())
                .map(|(rel, _)| rel)
                .collect();
            out.sort();
            out
        };
        let none = Overlay::default();
        let before = [r"kept\a.txt", r"listed\c.txt"];
        assert_eq!(clouds(&index, &none), before);

        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        let loaded = Index::read_from(&mut bytes.as_slice()).unwrap();
        assert_eq!(clouds(&loaded, &none), before, "saved and loaded");

        let progress = BuildProgress::default();
        let refreshed = Index::refresh(
            fs.as_ref(),
            &loaded,
            &[],
            2,
            &cancel,
            &progress,
            &|| {},
            &BuildRules::default(),
        );
        assert_eq!(
            progress.reused.load(Ordering::Relaxed),
            1,
            "kept was taken over"
        );
        assert_eq!(clouds(&refreshed, &none), before, "refreshed");

        // Downloaded since, and another one freed up.
        let mut overlay = Overlay::default();
        overlay.record(
            PathBuf::from(r"C:\kept\a.txt"),
            Some(Seen::of(&file("a.txt"))),
        );
        overlay.record(
            PathBuf::from(r"C:\kept\b.txt"),
            Some(Seen::of(&cloud("b.txt"))),
        );
        let mut saved = Vec::new();
        overlay.write_to(&mut saved).unwrap();
        let overlay = Overlay::read_from(&mut saved.as_slice()).unwrap();
        let after = [r"kept\b.txt", r"listed\c.txt"];
        assert_eq!(clouds(&refreshed, &overlay), after, "with the changes");
        let merged = refreshed
            .merged(&overlay, &BuildRules::default(), &cancel)
            .unwrap()
            .index;
        assert_eq!(clouds(&merged, &none), after, "changes merged");
    }

    /// What [`Index::items_under`] hands over below `dir`, sorted: each item's relative path with
    /// what its entry says, and the folders the index doesn't enter.
    fn under_sorted(
        index: &Index,
        dir: &str,
        overlay: &Overlay,
        show_hidden: bool,
    ) -> Option<Under<String>> {
        let mut items = Vec::new();
        let tree = index.items_under(
            Path::new(dir),
            overlay,
            show_hidden,
            &AtomicBool::new(false),
            &mut |rel, e| {
                let shown = format!(
                    "{} {:?} {} {:?} {:#x}",
                    e.name, e.kind, e.size, e.modified, e.attributes
                );
                items.push((rel.to_owned(), shown));
                std::ops::ControlFlow::Continue(())
            },
        )?;
        items.sort();
        let mut unindexed = tree.unindexed;
        unindexed.sort();
        Some((items, unindexed))
    }

    /// Two copies of `index` (through a save), the second with its children table.
    fn with_and_without_table(index: &Index) -> (Index, Index) {
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        let plain = Index::read_from(&mut bytes.as_slice()).unwrap();
        let mut table = Index::read_from(&mut bytes.as_slice()).unwrap();
        table.index_children();
        assert!(table.has_children() && !plain.has_children());
        (plain, table)
    }

    /// The children table changes the cost, nothing else: below every folder of generated trees
    /// (deep and shallow, hidden folders, links, build folders, snapshots), with and without
    /// changes since the build, in any letter case, and after the changes are merged in, the
    /// items and the folders not entered are the same through the table as through the full
    /// pass.
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "generates the trees and the changes, then compares every folder"
    )]
    fn items_under_through_the_table_equals_the_full_pass() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % u64::try_from(n).unwrap()).unwrap()
        };
        let hidden = |e: Entry| Entry {
            attributes: e.attributes | 0x2,
            ..e
        };
        for round in 0..12 {
            let fs = FakeFs::new();
            let root = format!(r"C:\r{round}");
            let mut queue = vec![root.clone()];
            let mut dirs = vec![root.clone()];
            let mut files = Vec::new();
            while let Some(folder) = queue.pop() {
                let depth = folder.matches('\\').count();
                let mut entries = Vec::new();
                for k in 0..next(7) {
                    let entry = match next(9) {
                        0..=2 if depth < 6 => dir(&format!("d{k}")),
                        3 if depth < 6 => hidden(dir(&format!("h{k}"))),
                        4 => Entry::new(
                            &*format!("l{k}"),
                            EntryKind::Link { is_dir: true },
                            0,
                            None,
                            0,
                        ),
                        5 if k == 0 => dir("node_modules"),
                        5 if k == 1 => dir("#snapshot"),
                        6 => hidden(file(&format!("f{k}.txt"))),
                        _ => Entry {
                            size: u64::try_from(next(1000)).unwrap(),
                            attributes: [0, 0x1, 0x20, 0x4 | 0x20][next(4)],
                            ..file(&format!("F{k}.Txt"))
                        },
                    };
                    let path = format!(r"{folder}\{}", entry.name);
                    if entry.kind == EntryKind::Dir {
                        queue.push(path.clone());
                        dirs.push(path);
                    } else {
                        files.push(path);
                    }
                    entries.push(entry);
                }
                fs.insert_dir(&folder, entries);
            }
            let built = Index::build(
                fs.as_ref(),
                &[PathBuf::from(&root)],
                2,
                &AtomicBool::new(false),
                &BuildProgress::default(),
                &|| {},
                true,
            );
            let (plain, table) = with_and_without_table(&built);
            // Changes since: new items (some in new folders, some hidden), changed and removed ones.
            let mut overlay = Overlay::default();
            let seen_as = |is_dir: bool, hidden: bool, size: u64| Seen {
                is_dir,
                hidden,
                cloud: false,
                attrs: if hidden { 2 } else { 8 },
                size,
                modified: 7,
            };
            for k in 0..next(8) {
                let d = &dirs[next(dirs.len())];
                match next(5) {
                    0 => overlay.record(
                        PathBuf::from(format!(r"{d}\new{k}.txt")),
                        Some(seen_as(false, false, 3)),
                    ),
                    1 => {
                        overlay.record(
                            PathBuf::from(format!(r"{d}\nd{k}")),
                            Some(seen_as(true, k % 2 == 0, 0)),
                        );
                        overlay.record(
                            PathBuf::from(format!(r"{d}\nd{k}\in.txt")),
                            Some(seen_as(false, false, 1)),
                        );
                    }
                    2 if !files.is_empty() => {
                        let f = &files[next(files.len())];
                        overlay.record(PathBuf::from(f), Some(seen_as(false, false, 99)));
                    }
                    3 if !files.is_empty() => {
                        let f = &files[next(files.len())];
                        overlay.record(PathBuf::from(f), None);
                    }
                    _ if dirs.len() > 1 => {
                        let gone = &dirs[1 + next(dirs.len() - 1)];
                        overlay.record(PathBuf::from(gone), None);
                    }
                    _ => {}
                }
            }
            let none = Overlay::default();
            let mut asked = dirs.clone();
            asked.extend(dirs.iter().map(|d| d.to_uppercase()));
            asked.push(format!(r"{root}\missing"));
            asked.push(format!(r"{root}\node_modules"));
            for d in &asked {
                for show_hidden in [false, true] {
                    for changes in [&none, &overlay] {
                        assert_eq!(
                            under_sorted(&table, d, changes, show_hidden),
                            under_sorted(&plain, d, changes, show_hidden),
                            "round {round}, {d}, hidden shown: {show_hidden}"
                        );
                    }
                }
            }
            // Built again after merging the changes in.
            let rules = BuildRules {
                skip_build_dirs: true,
                ..BuildRules::default()
            };
            let cancel = AtomicBool::new(false);
            let merged = plain.merged(&overlay, &rules, &cancel).unwrap().index;
            let (merged_plain, merged_table) = with_and_without_table(&merged);
            for d in &dirs {
                for show_hidden in [false, true] {
                    assert_eq!(
                        under_sorted(&merged_table, d, &none, show_hidden),
                        under_sorted(&merged_plain, d, &none, show_hidden),
                        "merged, round {round}, {d}"
                    );
                }
            }
        }
    }

    /// Through the table a folder is found by going down from its root by name, under any of the
    /// index's roots, and only its subtree is visited: the full pass would stop at its first
    /// check of a cancel set before it starts, the table never gets that far for a small folder.
    #[test]
    fn a_folder_is_found_through_the_table() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\a", vec![dir("deep"), file("top.txt")]);
        fs.insert_dir(r"C:\a\deep", vec![dir("deeper")]);
        fs.insert_dir(r"C:\a\deep\deeper", vec![file("x.txt"), file("y.txt")]);
        fs.insert_dir(r"D:\b", vec![dir("Shallow")]);
        fs.insert_dir(r"D:\b\Shallow", vec![file("z.txt")]);
        let built = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\a"), PathBuf::from(r"D:\b")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let (plain, table) = with_and_without_table(&built);
        let cancelled = AtomicBool::new(true);
        let names = |index: &Index, dir: &str| {
            let mut rels = Vec::new();
            index
                .items_under(
                    Path::new(dir),
                    &Overlay::default(),
                    false,
                    &cancelled,
                    &mut |rel, _| {
                        rels.push(rel.to_owned());
                        std::ops::ControlFlow::Continue(())
                    },
                )
                .map(|_| {
                    rels.sort();
                    rels
                })
        };
        assert_eq!(
            names(&table, r"C:\A\DEEP"),
            Some(vec![
                "deeper".to_owned(),
                r"deeper\x.txt".to_owned(),
                r"deeper\y.txt".to_owned()
            ])
        );
        assert_eq!(
            names(&table, r"d:\b\shallow"),
            Some(vec!["z.txt".to_owned()])
        );
        assert_eq!(
            names(&table, r"C:\a\top.txt"),
            Some(Vec::new()),
            "a file has no children"
        );
        assert_eq!(names(&table, r"C:\a\gone"), None);
        assert_eq!(
            names(&plain, r"C:\a\deep"),
            None,
            "the pass checks the cancel first"
        );
    }

    /// Changes go where they belong: an item inside a hidden folder stays hidden with it, a file
    /// replaced by a folder is a folder, and a folder gone since the build has nothing to list.
    /// Folders the index doesn't enter (build folders here) are handed back to be walked;
    /// snapshots aren't.
    #[test]
    fn items_under_follow_changes_and_name_what_is_not_indexed() {
        let fs = FakeFs::new();
        let hidden = Entry {
            attributes: 0x2,
            ..dir(".cache")
        };
        fs.insert_dir(
            r"\\nas\s",
            vec![
                dir("docs"),
                hidden,
                file("swap"),
                dir("node_modules"),
                dir("#snapshot"),
            ],
        );
        fs.insert_dir(r"\\nas\s\docs", vec![file("a.txt")]);
        fs.insert_dir(r"\\nas\s\.cache", vec![]);
        fs.insert_dir(r"\\nas\s\node_modules", vec![file("lib.js")]);
        fs.insert_dir(r"\\nas\s\#snapshot", vec![file("old.txt")]);
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"\\nas\s")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        );
        let seen = |is_dir: bool| Seen {
            is_dir,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 0,
            modified: 0,
        };
        let mut overlay = Overlay::default();
        overlay.record(PathBuf::from(r"\\nas\s\.cache\new.bin"), Some(seen(false)));
        overlay.record(PathBuf::from(r"\\nas\s\swap"), Some(seen(true)));
        let cancel = AtomicBool::new(false);
        let (items, unindexed) =
            collect_under(&index, Path::new(r"\\nas\s"), &overlay, false, &cancel).unwrap();
        let mut names: Vec<(String, EntryKind)> = items
            .iter()
            .map(|(rel, entry)| (rel.clone(), entry.kind))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                ("#snapshot".to_owned(), EntryKind::Dir),
                ("docs".to_owned(), EntryKind::Dir),
                (r"docs\a.txt".to_owned(), EntryKind::File),
                ("node_modules".to_owned(), EntryKind::Dir),
                ("swap".to_owned(), EntryKind::Dir),
            ]
        );
        assert_eq!(unindexed, ["node_modules"]);
        overlay.record(PathBuf::from(r"\\nas\s\docs"), None);
        assert!(
            collect_under(&index, Path::new(r"\\nas\s\docs"), &overlay, false, &cancel).is_none()
        );
    }

    /// A single snapshot can show up outside the snapshot folder (a link on the server, which a
    /// share shows as a plain folder, or Windows previous versions), and ZFS and snapper keep
    /// theirs in folders of their own: none of them are entered. Folders that only look a bit like
    /// one still are.
    #[test]
    fn snapshots_are_skipped_wherever_they_appear() {
        let fs = FakeFs::new();
        let snapshots = [
            "GMT+08-2026.10.13-08.00.02",
            "@GMT-2026.10.13-00.00.00",
            "gmt+05:30-2026.10.13-08.00.02",
            ".zfs",
            ".snapshots",
            "#Snapshot",
        ];
        let lookalikes = ["GMT+0", "GMT-2026", "gmt+08-2026.10.13", "snapshot"];
        fs.insert_dir(
            r"\\nas\share",
            snapshots
                .iter()
                .chain(&lookalikes)
                .map(|name| dir(name))
                .collect(),
        );
        for name in snapshots.iter().chain(&lookalikes) {
            fs.insert_dir(format!(r"\\nas\share\{name}"), vec![file("plan.xlsx")]);
        }
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"\\nas\share")],
            4,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let walked: Vec<String> = all_paths(&index)
            .into_iter()
            .filter_map(|p| p.strip_suffix(r"\plan.xlsx").map(str::to_owned))
            .collect();
        let mut expected: Vec<String> = lookalikes
            .iter()
            .map(|name| format!(r"\\nas\share\{name}"))
            .collect();
        expected.sort();
        assert_eq!(walked, expected);
        for name in snapshots {
            assert!(is_skipped_dir(&name.to_lowercase()), "{name}");
        }
    }

    /// With a limit, the walk stops entering folders once the index is that big, so a huge share
    /// can't keep growing the index for hours.
    #[test]
    fn stops_walking_at_the_item_limit() {
        let fs = FakeFs::new();
        let folders: Vec<Entry> = (0..20).map(|i| dir(&format!("d{i:02}"))).collect();
        fs.insert_dir(r"\\nas\big", folders);
        for i in 0..20 {
            fs.insert_dir(
                format!(r"\\nas\big\d{i:02}"),
                (0..10).map(|j| file(&format!("f{j}.txt"))).collect(),
            );
        }
        let build = |max_items| {
            Index::build_listed(
                fs.as_ref(),
                &[PathBuf::from(r"\\nas\big")],
                1,
                &AtomicBool::new(false),
                &BuildProgress::default(),
                &|| {},
                &BuildRules {
                    max_items,
                    ..BuildRules::default()
                },
                &|_, _| Err(io::ErrorKind::Unsupported.into()),
            )
        };
        assert_eq!(build(None).len(), 1 + 20 + 200);
        let capped = build(Some(50)).len();
        // One folder's contents may land after the limit is reached, nothing more.
        assert!((50..=50 + 10).contains(&capped), "{capped} items");
    }

    #[test]
    fn builds_without_entering_links_or_recycle_bin() {
        let index = sample();
        let all = find(&index, "report", 50, true);
        let found = paths(&all);
        assert!(
            found.contains(&r"C:\Users\me\Documents\report.docx".to_string()),
            "{found:?}"
        );
        assert!(found.contains(&r"C:\Users\me\Pictures\report-cover.png".to_string()));
        // Neither the recycle bin nor links are entered.
        assert!(!found.iter().any(|p| p.contains("deleted-report")));
        assert!(find(&index, "inside-link", 10, true).is_empty());
        // But the recycle bin and links are still items themselves.
        assert_eq!(
            paths(&find(&index, "link", 10, true)),
            [r"C:\Users\me\link"]
        );
    }

    #[test]
    fn ranks_highlights_hidden_and_folder_queries() {
        let index = sample();
        let hits = find(&index, "report", 10, false);
        // Shorter names first on equal score.
        assert_eq!(
            hits[0].path,
            PathBuf::from(r"C:\Users\me\Documents\report.docx")
        );
        let name = hits[0]
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let marked: String = hits[0]
            .highlights
            .iter()
            .map(|r| &name[r.clone()])
            .collect();
        assert_eq!(marked, "report");
        // Hidden files are excluded by default.
        assert!(find(&index, "secret", 10, false).is_empty());
        assert_eq!(find(&index, "secret", 10, true).len(), 1);
        // CJK: multi-byte names go through the same char mask and fuzzy match.
        assert_eq!(
            paths(&find(&index, "季告", 10, false)),
            [r"C:\Users\me\Documents\季報告.pdf"],
            "two CJK chars still match fuzzily"
        );
        assert_eq!(
            paths(&find(&index, "季報告", 10, false)),
            [r"C:\Users\me\Documents\季報告.pdf"]
        );
        // "folder\name": the last segment matches the name, the rest the containing folder.
        assert_eq!(
            paths(&find(&index, r"pict\report", 10, false)),
            [r"C:\Users\me\Pictures\report-cover.png"]
        );
        assert!(find(&index, "", 10, false).is_empty());
        // 1-2 chars must be contiguous ("co" matches only report-cover, not the spread-out c...o in
        // Documents).
        assert_eq!(
            paths(&find(&index, "co", 10, false)),
            [r"C:\Users\me\Pictures\report-cover.png"]
        );
    }

    /// Mapping the saved file: same results as reading it into memory, no heap use; a corrupt file
    /// fails to open.
    #[test]
    fn opens_the_saved_file_without_copying_it() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("index.bin");
        let cursor = Cursor {
            journal: 7,
            usn: -3,
        };
        let index = sample().with_cursors(vec![Some(cursor)]);
        let mut file = std::fs::File::create(&path).unwrap();
        index.write_to(&mut file).unwrap();
        drop(file);
        {
            let mapped = Index::open(&path).unwrap();
            assert_eq!(mapped.len(), index.len());
            assert_eq!(mapped.cursor(0), Some(cursor));
            assert_eq!(mapped.heap_bytes(), 0, "not copied into memory");
            for query in ["report", "季報告", "ext:pdf", r"me\documents\"] {
                assert_eq!(
                    paths(&find(&mapped, query, 10, false)),
                    paths(&find(&index, query, 10, false)),
                    "{query}"
                );
            }
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 5);
        std::fs::write(&path, &bytes).unwrap();
        assert!(Index::open(&path).is_err(), "truncated");
    }

    /// Identical names are stored once in the pool and paths stay correct.
    #[test]
    fn identical_names_are_stored_once() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\", vec![dir("a"), dir("b")]);
        fs.insert_dir(r"C:\a", vec![file("index.js"), file("package.json")]);
        fs.insert_dir(
            r"C:\b",
            vec![file("index.js"), file("package.json"), file("other.txt")],
        );
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let unique = [r"C:\", "a", "b", "index.js", "package.json", "other.txt"];
        // Each one once, after its one-byte length.
        assert_eq!(
            index.names.len(),
            unique.iter().map(|s| entry_bytes(s)).sum::<usize>()
        );
        let mut hits = paths(&find(&index, "index.js", 10, false));
        hits.sort();
        assert_eq!(hits, [r"C:\a\index.js", r"C:\b\index.js"]);
    }

    /// #217: "This PC" finds Chinese names by full pinyin and by initials, Simplified and
    /// Traditional, a character read two ways either way; names that match as typed come first,
    /// the characters spelled are highlighted, and exact and similar searches split the matches
    /// as they split names. The same from the saved file, item by item, and for changes since.
    #[test]
    fn chinese_names_are_found_by_pinyin() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\", vec![dir("docs")]);
        fs.insert_dir(
            r"C:\docs",
            vec![
                file("报告.docx"),
                file("2026季度報告.xlsx"),
                file("bg.png"),
                file("银行流水.pdf"),
                file("report.txt"),
            ],
        );
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
        let sorted = |hits: &[IndexHit]| {
            let mut found = paths(hits);
            found.sort();
            found
        };
        for ix in [&index, &copied] {
            let hits = find(ix, "bg", 10, false);
            assert_eq!(
                sorted(&hits),
                [
                    r"C:\docs\2026季度報告.xlsx",
                    r"C:\docs\bg.png",
                    r"C:\docs\报告.docx"
                ]
            );
            assert_eq!(
                paths(&hits)[0],
                r"C:\docs\bg.png",
                "the name as typed first"
            );
            let report = hits.iter().find(|h| h.path.ends_with("报告.docx")).unwrap();
            assert_eq!(report.highlights, vec![0..6], "报告 highlighted");
            assert_eq!(
                sorted(&find(ix, "baogao", 10, false)),
                [r"C:\docs\2026季度報告.xlsx", r"C:\docs\报告.docx"]
            );
            assert_eq!(
                paths(&find(ix, "yhls", 10, false)),
                [r"C:\docs\银行流水.pdf"],
                "行 read hang"
            );
            assert!(find(ix, "xyz", 10, false).is_empty());
            for text in ["bg", "baogao", "bgao", "yinhang"] {
                for names in [NameMatch::Any, NameMatch::Exact, NameMatch::Similar] {
                    let mut query = q(text);
                    query.names = names;
                    same_both_ways(ix, &query, false);
                }
            }
            let with = |text: &str, names: NameMatch| {
                let mut query = q(text);
                query.names = names;
                sorted(&ix.find(&query, 10, false, 2))
            };
            // `bgao` isn't in a spelling as typed, but its letters are in order.
            assert!(with("bgao", NameMatch::Exact).is_empty());
            assert_eq!(
                with("bgao", NameMatch::Similar),
                [r"C:\docs\2026季度報告.xlsx", r"C:\docs\报告.docx"]
            );
            assert_eq!(with("bg", NameMatch::Exact).len(), 3);
            assert!(with("bg", NameMatch::Similar).is_empty());
        }
        // Added since the build.
        let mut overlay = Overlay::default();
        let seen = Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 1,
            modified: 0,
        };
        overlay.record(PathBuf::from(r"C:\docs\新建报告.txt"), Some(seen));
        let query = q("xjbg");
        let hits = overlay.apply(index.find(&query, 10, false, 2), &query, 10, false);
        assert_eq!(paths(&hits), [r"C:\docs\新建报告.txt"]);
        assert_eq!(hits[0].highlights, vec![0..12]);
    }

    /// Records folded into the index are dropped with the room they took.
    #[test]
    fn a_pruned_overlay_gives_its_room_back() {
        let mut overlay = Overlay::default();
        let seen = Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 1,
            modified: 0,
        };
        for i in 0..20_000 {
            overlay.record(PathBuf::from(format!(r"C:\build\out{i}.o")), Some(seen));
            overlay.record(PathBuf::from(format!(r"C:\old\gone{i}.o")), None);
        }
        let seq = overlay.seq();
        overlay.record(PathBuf::from(r"C:\later.txt"), Some(seen));
        overlay.prune_merged(seq, &[]);
        assert_eq!(overlay.len(), 1);
        assert!(
            overlay.added.capacity() < 100 && overlay.removed.capacity() < 100,
            "{} / {}",
            overlay.added.capacity(),
            overlay.removed.capacity()
        );
    }

    /// A build grows its columns by half, not double; a rebuild sets aside about what the index
    /// it replaces used and never grows. Only an index kept in memory is shrunk.
    #[test]
    fn builds_set_aside_little_more_than_they_use() {
        let fs = FakeFs::new();
        let folders: Vec<_> = (0..40).map(|i| dir(&format!("folder {i}"))).collect();
        fs.insert_dir(r"C:\", folders);
        for i in 0..40 {
            let files: Vec<_> = (0..500).map(|j| file(&format!("f{i}-{j}.txt"))).collect();
            fs.insert_dir(format!(r"C:\folder {i}"), files);
        }
        let build = |progress: &BuildProgress| {
            Index::build(
                fs.as_ref(),
                &[PathBuf::from(r"C:\")],
                2,
                &AtomicBool::new(false),
                progress,
                &|| {},
                false,
            )
        };
        let first = build(&BuildProgress::default());
        let items = first.len();
        assert_eq!(items, 1 + 40 + 40 * 500);
        let capacity = first.nodes.heap_capacity();
        assert!(
            capacity >= items && capacity <= items + items / 2 + 4096,
            "{capacity} for {items}"
        );

        let progress = BuildProgress::default();
        progress.expected.0.store(items, Ordering::Relaxed);
        progress
            .expected
            .1
            .store(first.name_bytes(), Ordering::Relaxed);
        let mut again = build(&progress);
        assert_eq!(again.len(), items);
        assert_eq!(again.nodes.heap_capacity(), items + items / 16);
        let names = first.name_bytes();
        assert_eq!(again.names.heap_capacity(), names + names / 16);

        again.shrink_to_fit();
        assert_eq!(again.nodes.heap_capacity(), items);
        assert_eq!(again.names.heap_capacity(), names);
        assert_eq!(
            paths(&find(&again, "f39-499", 10, false)),
            [r"C:\folder 39\f39-499.txt"]
        );
    }

    #[test]
    fn nodes_pack_the_parent_and_flags_into_eight_bytes() {
        let all = FLAG_DIR | FLAG_HIDDEN | FLAG_LINK | FLAG_PRUNED;
        let root = Node::new(NO_PARENT, 3, FLAG_DIR | FLAG_PRUNED);
        assert_eq!(
            (root.parent(), root.flags(), root.name),
            (NO_PARENT, FLAG_DIR | FLAG_PRUNED, 3)
        );
        let mut last = Node::new(PARENT_MASK - 1, u32::MAX, 0);
        assert_eq!((last.parent(), last.flags()), (PARENT_MASK - 1, 0));
        last.add_flags(FLAG_HIDDEN | FLAG_LINK);
        assert_eq!(
            (last.parent(), last.flags(), last.name),
            (PARENT_MASK - 1, FLAG_HIDDEN | FLAG_LINK, u32::MAX)
        );
        let first = Node::new(0, 0, all);
        assert_eq!((first.parent(), first.flags()), (0, all));
        assert_eq!(
            MAX_ITEMS, PARENT_MASK as usize,
            "ids stay below the root mark"
        );
    }

    /// Names go into the pool with their char mask and length (one byte up to 126 bytes, three
    /// above), each entry starting on a multiple of 4.
    #[test]
    fn names_round_trip_through_the_pool() {
        let one_byte = "a".repeat(126);
        let three_bytes = "b".repeat(127);
        let longest_windows_name = "報".repeat(255);
        let longest = "c".repeat(NAME_MAX);
        let names = [
            "",
            "x",
            "季報告.pdf",
            one_byte.as_str(),
            three_bytes.as_str(),
            longest_windows_name.as_str(),
            longest.as_str(),
            "\u{1F600} emoji.txt",
            // Every bit of the mask, the top four (`.` `_` `-` space) included.
            "abcdefghijklmnopqrstuvwxyz 0._-é",
        ];
        let mut pool = Names::default();
        let mut starts = Vec::new();
        for name in names {
            starts.push(u32::try_from(pool.len()).unwrap());
            push_entry(&mut pool, name);
        }
        for (name, &at) in names.iter().zip(&starts) {
            assert_eq!(name_entry(&pool, at), Some(*name), "{}", name.len());
        }
        assert_eq!(
            pool.len(),
            names.iter().map(|n| entry_bytes(n)).sum::<usize>()
        );
        for (name, &at) in names.iter().zip(&starts) {
            let entry = pool_entry(&pool, at as usize).unwrap();
            assert_eq!(entry.mask, char_mask(name), "{name}");
            assert_eq!(entry.next % 4, 0);
        }
        assert_eq!(
            char_mask(names[8]),
            u32::MAX,
            "the last name sets every bit"
        );
        // Malformed entries are refused rather than misread.
        assert_eq!(name_entry(&pool, u32::try_from(pool.len()).unwrap()), None);
        assert_eq!(name_entry(&pool, starts[2] + 2), None, "inside a character");
        let mut cut = Names::default();
        push_entry(&mut cut, "abc");
        cut.truncate(3);
        assert_eq!(name_entry(&cut, 0), None, "cut short");

        // Too long for the pool: skipped, nothing stored.
        let mut index = flat(1);
        let before = (index.len(), index.name_bytes());
        assert_eq!(index.push(0, &"x".repeat(NAME_MAX + 1), 0, 0, 0), None);
        assert_eq!((index.len(), index.name_bytes()), before);
        assert!(index.push(0, &longest, 0, 0, 0).is_some());
    }

    /// One item of [`generated`]: path, name, hidden, folder, size.
    type Truth = (String, String, bool, bool, u64);

    /// An index with repeated names, names of both prefix lengths, non-ASCII and hidden ones,
    /// and what it should hold.
    fn generated() -> (Index, Vec<Truth>) {
        let fs = FakeFs::new();
        let mut truth: Vec<Truth> = vec![(r"C:\".into(), r"C:\".into(), false, true, 0)];
        let long = "long".repeat(40);
        // `insert_dir` adds each folder to its parent's listing itself (adding it again would list
        // it twice).
        for i in 0..20u64 {
            let folder = format!("proj{i}");
            truth.push((format!(r"C:\{folder}"), folder.clone(), false, true, 0));
            let mut entries = vec![dir("sub")];
            truth.push((format!(r"C:\{folder}\sub"), "sub".into(), false, true, 0));
            let mut add = |name: String, size: u64, hidden: bool| {
                let attributes = if hidden { 0x2 } else { 0 };
                entries.push(Entry::new(
                    name.as_str(),
                    EntryKind::File,
                    size,
                    None,
                    attributes,
                ));
                truth.push((format!(r"C:\{folder}\{name}"), name, hidden, false, size));
            };
            add("index.js".into(), 10 + i, false);
            add("package.json".into(), 20 + i, false);
            add(format!("季報告-{i}.pdf"), 30 + i, false);
            add(format!("secret-{i}.txt"), 40 + i, true);
            add(format!("{long}-{i}.log"), 50 + i, false);
            // Over 4 GiB: kept in the big size table.
            add(format!("disk-{i}.vhdx"), (5 << 32) + i, false);
            for j in 0..30 {
                add(format!("report-{i}-{j}.txt"), 1000 * i + j, false);
            }
            fs.insert_dir(format!(r"C:\{folder}"), entries);
            let name = format!("report {i}.docx");
            fs.insert_dir(
                format!(r"C:\{folder}\sub"),
                vec![Entry::new(name.as_str(), EntryKind::File, 7, None, 0)],
            );
            truth.push((format!(r"C:\{folder}\sub\{name}"), name, false, false, 7));
        }
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        (index, truth)
    }

    /// What a search must find: every name the pattern matches, with its score (computed here
    /// straight from the names, without the index).
    fn expected(truth: &[Truth], text: &str, show_hidden: bool) -> Vec<(u32, String, u64)> {
        let pattern = name_pattern(text, NameMatch::Any);
        let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut out: Vec<(u32, String, u64)> = truth
            .iter()
            .filter(|t| show_hidden || !t.2)
            .filter_map(|(path, name, _, _, size)| {
                crate::pinyin::name_score(&pattern, name, &mut matcher, &mut buf)
                    .map(|score| (score, path.clone(), *size))
            })
            .collect();
        out.sort();
        out
    }

    /// Searches find exactly what the names say, whether the index was just built, read back or
    /// mapped from its file, and every path, size and flag comes back as stored.
    #[test]
    fn queries_find_the_same_on_a_generated_index() {
        let (built, truth) = generated();
        assert_eq!(built.len(), truth.len());
        let mut want_paths: Vec<String> = truth.iter().map(|t| t.0.clone()).collect();
        want_paths.sort();
        assert_eq!(all_paths(&built), want_paths);
        // index.js, package.json and sub are stored once each.
        let distinct: HashSet<&str> = truth.iter().map(|t| t.1.as_str()).collect();
        let pool: usize = distinct.iter().map(|n| entry_bytes(n)).sum();
        assert_eq!(built.name_bytes(), pool);

        let dir = std::env::temp_dir().join(format!("arke-index-generated-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        let mut bytes = Vec::new();
        built.write_to(&mut bytes).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
        let mapped = Index::open(&path).unwrap();
        assert_eq!(all_paths(&mapped), want_paths);
        let queries = [
            "report",
            "index.js",
            "季報告",
            "longlong",
            "secret",
            "sub",
            "docx",
            "vhdx",
            "pkg",
            "zzzz",
            "jbg",
            "jibaogao",
        ];
        for text in queries {
            for show_hidden in [false, true] {
                let hits = find(&built, text, 10_000, show_hidden);
                let mut got: Vec<(u32, String, u64)> = hits
                    .iter()
                    .map(|h| (h.score, h.path.display().to_string(), h.size))
                    .collect();
                assert!(hits.windows(2).all(|w| w[0].score >= w[1].score), "{text}");
                got.sort();
                assert_eq!(
                    got,
                    expected(&truth, text, show_hidden),
                    "{text} {show_hidden}"
                );
                for hit in &hits {
                    let path = hit.path.display().to_string();
                    let is_dir = truth.iter().any(|t| t.0 == path && t.3);
                    assert_eq!(hit.is_dir, is_dir, "{path}");
                }
                assert_eq!(find(&copied, text, 10_000, show_hidden), hits, "{text}");
                assert_eq!(find(&mapped, text, 10_000, show_hidden), hits, "{text}");
                // A smaller limit keeps the best ones, in the same order.
                let top = find(&mapped, text, 5, show_hidden);
                assert_eq!(top[..], hits[..hits.len().min(5)], "{text}");
            }
        }
        drop(mapped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The file format version changed (8: cloud placeholders marked): a file of the previous one
    /// is refused, so the service rebuilds it.
    #[test]
    fn files_of_the_previous_format_are_refused() {
        let mut bytes = Vec::new();
        sample().write_to(&mut bytes).unwrap();
        assert_eq!(&bytes[..8], MAGIC);
        bytes[..8].copy_from_slice(b"ARKEIDX7");
        let err = Index::read_from(&mut bytes.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let dir = std::env::temp_dir().join(format!("arke-index-v7-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            Index::read_header(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            Index::open(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Black-tech #6: choosing between the two saved files reads only their headers; the columns
    /// are validated when the chosen one is opened.
    #[test]
    fn the_header_is_read_without_the_columns() {
        let dir = std::env::temp_dir().join(format!("arke-index-header-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        let index = sample();
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let header = Index::read_header(&path).unwrap();
        assert_eq!(
            header,
            IndexHeader {
                roots: index.roots().to_vec(),
                built_at: index.built_at(),
                skipped_build_dirs: false,
                excluded_hash: 0,
            }
        );
        // A damaged name pool: the header still reads, opening refuses the file.
        let names = Layout::parse(&bytes).unwrap().names;
        bytes[names] = 0xFF;
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(Index::read_header(&path).unwrap(), header);
        assert!(Index::open(&path).is_err());
        // Cut short: the columns it announces don't fit, refused from the header alone.
        bytes.truncate(bytes.len() - 5);
        std::fs::write(&path, &bytes).unwrap();
        assert!(Index::read_header(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reading ahead only with memory to spare, and the mapping stays usable after it.
    #[test]
    fn reads_ahead_only_with_memory_to_spare() {
        assert!(worth_reading_ahead(100, 400));
        assert!(!worth_reading_ahead(101, 400));
        assert!(!worth_reading_ahead(1, 0));

        let dir = std::env::temp_dir().join(format!("arke-index-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        let index = sample();
        let mut file = std::fs::File::create(&path).unwrap();
        index.write_to(&mut file).unwrap();
        drop(file);
        let mut ahead = None;
        let mapped = Index::open_with(&path, |r| ahead = Some(r)).unwrap();
        let ahead = ahead.unwrap();
        // Done or skipped depending on this machine's free memory; either way harmless.
        let _ = ahead.run();
        drop(ahead);
        for query in ["report", "季報告", "ext:pdf"] {
            assert_eq!(
                find(&mapped, query, 10, false),
                find(&index, query, 10, false),
                "{query}"
            );
        }
        drop(mapped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sizes take 4 bytes; 4 GiB - 1 and more go to a table of their own and come back exact,
    /// in memory, read back and mapped, for searches and size filters alike.
    #[test]
    fn big_sizes_round_trip() {
        const GIB4: u64 = 1 << 32;
        let edge = [0, 1, GIB4 - 2, GIB4 - 1, GIB4, GIB4 + 1, 5 << 40, u64::MAX];
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        // Mixed: a small one after every one of them.
        let mut want = vec![0u64];
        for (i, &size) in edge.iter().enumerate() {
            index
                .push(root, &format!("big{i}.bin"), 0, size, 0)
                .unwrap();
            index
                .push(root, &format!("small{i}.txt"), 0, i as u64, 0)
                .unwrap();
            want.extend([size, i as u64]);
        }
        let sizes = |index: &Index| (0..index.len()).map(|i| index.size(i)).collect::<Vec<_>>();
        assert_eq!(sizes(&index), want);
        assert_eq!(index.big_ids.len(), 5, "from 4 GiB - 1 up");

        let dir = std::env::temp_dir().join(format!("arke-index-big-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
        let mapped = Index::open(&path).unwrap();
        assert_eq!(sizes(&copied), want);
        assert_eq!(sizes(&mapped), want);

        let by_size = |index: &Index, query: &str| {
            let mut found: Vec<(String, u64)> = find(index, query, 50, false)
                .iter()
                .map(|h| (h.path.display().to_string(), h.size))
                .collect();
            found.sort();
            found
        };
        let named = |i: usize| (format!(r"C:\big{i}.bin"), edge[i]);
        for query in ["big", "size:>=4gb", "big size:4294967295", "size:4gb..5tb"] {
            let expected = match query {
                "big" => (0..edge.len()).map(named).collect::<Vec<_>>(),
                "size:>=4gb" => vec![named(4), named(5), named(6), named(7)],
                "big size:4294967295" => vec![named(3)],
                _ => vec![named(4), named(5), named(6)],
            };
            assert_eq!(by_size(&index, query), expected, "{query}");
            assert_eq!(by_size(&copied, query), expected, "{query} read back");
            assert_eq!(by_size(&mapped, query), expected, "{query} mapped");
        }

        // A failed listing takes its big sizes back out with its items.
        let mut index = flat(2);
        let (before, pool_len) = (index.len(), index.name_bytes());
        index.push(0, "huge.iso", 0, 6 << 40, 0).unwrap();
        index.truncate(before, pool_len);
        assert_eq!((index.len(), index.big_ids.len()), (before, 0));
        index.push(0, "next.txt", 0, 3, 0).unwrap();
        assert_eq!(index.size(before), 3);

        // Big sizes out of order or past the items: refused.
        assert!(validate_big(&[1, 1], 5).is_err());
        assert!(validate_big(&[5], 5).is_err());
        assert!(validate_big(&[0, 4], 5).is_ok());
        drop(mapped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Runs `f` with the first pass forced on or off ([`Index::first_pass_pays`] not asked).
    fn forced_first_pass<T>(on: bool, f: impl FnOnce() -> T) -> T {
        FORCE_FIRST_PASS.set(Some(on));
        let out = f();
        FORCE_FIRST_PASS.set(None);
        out
    }

    /// Searches `index` twice: with the first pass over the distinct names, and item by item (the
    /// narrowing path, given every id), and checks both give the same hits and matched ids.
    fn same_both_ways(index: &Index, query: &Query, show_hidden: bool) -> Vec<IndexHit> {
        let all: Vec<u32> = (0..u32::try_from(index.len()).unwrap()).collect();
        let search = |within: Option<&[u32]>| {
            index.search(&Search {
                query,
                limit: 10_000,
                show_hidden,
                threads: 3,
                within,
                collect_matched: true,
                cancel: None,
            })
        };
        // The first pass even where it doesn't pay (a broad query), so it is checked everywhere.
        let two_pass = forced_first_pass(true, || search(None));
        let per_item = search(Some(&all));
        assert_eq!(two_pass.hits, per_item.hits, "{:?}", query.text);
        assert_eq!(two_pass.matched, per_item.matched, "{:?}", query.text);
        // A small limit keeps the best ones, in the same order (with a folder part a small limit
        // keeps fewer candidates, so it may differ: that's not about the passes).
        if !query.text.contains('\\') {
            let top = index.find(query, 5, show_hidden, 3);
            assert_eq!(top[..], two_pass.hits[..two_pass.hits.len().min(5)]);
        }
        two_pass.hits
    }

    /// The first pass over the distinct names finds exactly what matching item by item does,
    /// for every kind of query, after live changes, and saved and loaded again.
    #[test]
    fn the_first_pass_over_names_finds_the_same() {
        let (index, _) = generated();
        let queries = [
            "report",
            "REPORT",
            "Report",
            "季報告",
            "longlong",
            "index.js",
            r"proj3\report",
            r"sub\docx",
            "report ext:txt",
            "ext:vhdx",
            "report size:>1010",
            "rep !docx",
            "zzzz",
            // Pinyin (#217): initials, full, and with a filter.
            "jbg",
            "jibaogao",
            "bg ext:pdf",
        ];
        let check = |index: &Index| {
            for text in queries {
                for names in [NameMatch::Any, NameMatch::Exact, NameMatch::Similar] {
                    let mut query = q(text);
                    query.names = names;
                    for show_hidden in [false, true] {
                        same_both_ways(index, &query, show_hidden);
                    }
                }
            }
        };
        check(&index);

        // Live changes folded in: added, renamed in case, removed.
        let mut overlay = Overlay::default();
        let seen = |size| Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size,
            modified: 0,
        };
        overlay.record(PathBuf::from(r"C:\proj1\new-report.md"), Some(seen(5)));
        overlay.record(PathBuf::from(r"C:\proj2\Index.js"), Some(seen(6)));
        overlay.record(PathBuf::from(r"C:\proj4\report-4-7.txt"), None);
        let merged = index
            .merged(&overlay, &BuildRules::default(), &AtomicBool::new(false))
            .unwrap()
            .index;
        check(&merged);
        let found = |index: &Index, text: &str| paths(&same_both_ways(index, &q(text), false));
        assert!(found(&merged, "new-report").contains(&r"C:\proj1\new-report.md".to_owned()));
        assert!(found(&merged, "Index.js").contains(&r"C:\proj2\Index.js".to_owned()));
        assert!(!found(&merged, "report-4-7").contains(&r"C:\proj4\report-4-7.txt".to_owned()));

        // Saved, then read back and mapped.
        let dir = std::env::temp_dir().join(format!("arke-index-passes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        let mut bytes = Vec::new();
        merged.write_to(&mut bytes).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
        let mapped = Index::open(&path).unwrap();
        check(&copied);
        check(&mapped);
        for text in queries {
            assert_eq!(
                find(&mapped, text, 10_000, true),
                find(&merged, text, 10_000, true),
                "{text}"
            );
        }
        drop(mapped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A query of short terms that most names have skips the first pass and finds what it finds;
    /// a rare letter, a longer term or a filter-only query keep their way.
    #[test]
    fn broad_short_queries_match_item_by_item() {
        let (index, _) = generated();
        let pays = |text: &str| {
            let (_, name) = split_query(text);
            index.first_pass_pays(name, Some(Needle::new(name)))
        };
        // Nearly every generated name has an `e` (report-…, index.js, package.json, secret-…).
        assert!(!pays("e"));
        assert!(!pays("re"));
        assert!(!pays(r"proj\e"));
        // Rare letters, and terms long enough to match fuzzily.
        assert!(pays("z"));
        assert!(pays("vh"));
        assert!(pays("report"));
        assert!(pays("e report"));
        // The sample spreads over every piece of a pool of several.
        let big = flat(3 * NAME_CHUNK as u32 + 5);
        assert_eq!(big.name_marks.len(), 4);
        let (passed, sampled) = big.mask_share(Needle::new("r"));
        assert!(sampled > SAMPLE_NAMES / 2, "{sampled}");
        // `C:\` has no `r`; every report_… does.
        assert_eq!(passed, sampled - 1);
        assert_eq!(big.mask_share(Needle::new("z")).0, 0);

        for text in ["e", "re", "E", "e ext:txt", "e !txt", "z", r"proj3\e", "季"] {
            for names in [NameMatch::Any, NameMatch::Exact, NameMatch::Similar] {
                let mut query = q(text);
                query.names = names;
                for show_hidden in [false, true] {
                    let search = || {
                        index.search(&Search {
                            query: &query,
                            limit: 10_000,
                            show_hidden,
                            threads: 3,
                            within: None,
                            collect_matched: true,
                            cancel: None,
                        })
                    };
                    let (two_pass, per_item) = (
                        forced_first_pass(true, search),
                        forced_first_pass(false, search),
                    );
                    assert_eq!(two_pass.hits, per_item.hits, "{text:?}");
                    assert_eq!(two_pass.matched, per_item.matched, "{text:?}");
                    assert_eq!(search().hits, two_pass.hits, "{text:?}");
                }
            }
        }
    }

    /// The pool is split into pieces of NAME_CHUNK names; a failed listing that cuts the pool
    /// back counts its names again, so later names still land in the right piece.
    #[test]
    fn name_marks_follow_the_pool() {
        let mut index = flat(3 * NAME_CHUNK as u32 + 5);
        assert_eq!(index.name_count, 3 * NAME_CHUNK + 6, "root and files");
        assert_eq!(index.name_marks.len(), 4);
        assert_eq!(index.name_marks[0], 0);
        let check = |index: &Index, marks: &[u32], count: usize| {
            validate_on(3, &index.nodes, index.names.as_bytes(), marks, count)
        };
        check(&index, &index.name_marks, index.name_count).unwrap();
        same_both_ways(&index, &q("report_0004"), false);

        // Cut back into the second piece.
        let cut = NAME_CHUNK + 10;
        let names_at_cut = index.nodes[cut].name as usize;
        index.truncate(cut, names_at_cut);
        assert_eq!((index.name_count, index.name_marks.len()), (cut, 2));
        for i in 0..NAME_CHUNK as u32 {
            index.push(0, &format!("again_{i:07}.txt"), 0, 1, 0);
        }
        assert_eq!(index.name_count, cut + NAME_CHUNK);
        assert_eq!(index.name_marks.len(), 3);
        check(&index, &index.name_marks, index.name_count).unwrap();
        for text in ["again_0001", "report_00041", "report", "zz"] {
            same_both_ways(&index, &q(text), false);
        }
        let hits = find(&index, "again_0004095", 5, false);
        assert_eq!(
            paths(&hits).first().map(String::as_str),
            Some(r"C:\again_0004095.txt")
        );

        // A mark off its entry, one missing or extra, or a wrong name count: refused.
        let marks = index.name_marks.to_vec();
        let mut moved = marks.clone();
        moved[1] += 4;
        assert!(check(&index, &moved, index.name_count).is_err(), "moved");
        assert!(
            check(&index, &marks[..2], index.name_count).is_err(),
            "missing"
        );
        let mut extra = marks.clone();
        extra.push(u32::try_from(index.names.len()).unwrap());
        assert!(check(&index, &extra, index.name_count).is_err(), "extra");
        assert!(
            check(&index, &marks, index.name_count + 1).is_err(),
            "count"
        );
        // A node pointing inside an entry: refused.
        let mut nodes = index.nodes.to_vec();
        nodes[1].name += 4;
        assert!(validate_on(3, &nodes, index.names.as_bytes(), &marks, index.name_count).is_err());
        assert!(validate(&[], b"", &[], 0).is_ok());
        // Not UTF-8 in a name: refused, whatever the threads.
        let mut pool = index.names.as_bytes().to_vec();
        pool[MASK_BYTES + 1] = 0xFF;
        for threads in [1, 3] {
            assert!(validate_on(threads, &index.nodes, &pool, &marks, index.name_count).is_err());
        }
    }

    #[test]
    fn round_trips_through_bytes_and_rejects_garbage() {
        let cursor = Cursor {
            journal: 0xABCD_0123_4567_89EF,
            usn: 1_234_567_890_123,
        };
        let index = sample().with_cursors(vec![Some(cursor)]);
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        let back = Index::read_from(&mut bytes.as_slice()).unwrap();
        assert_eq!(back.len(), index.len());
        assert_eq!(back.roots(), index.roots());
        assert_eq!(back.cursor(0), Some(cursor), "journal position is saved");
        assert_eq!(back.cursor(1), None);
        assert_eq!(
            paths(&find(&back, "report", 10, false)),
            paths(&find(&index, "report", 10, false))
        );
        assert!(Index::read_from(&mut &b"garbage!"[..]).is_err());
        bytes.truncate(bytes.len() - 3);
        assert!(Index::read_from(&mut bytes.as_slice()).is_err());
    }

    /// #396: an exact search lists the names that have the text as typed, a similar one the
    /// other fuzzy matches only; together they are what a fuzzy search finds. A folder part
    /// counts too: a name as typed in a folder that only matches fuzzily is a similar match.
    #[test]
    fn exact_and_similar_searches_split_the_fuzzy_matches() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\", vec![dir("tools"), dir("misc")]);
        fs.insert_dir(
            r"C:\tools",
            vec![file("validrive.exe"), file("ValiDrive-manual.pdf")],
        );
        fs.insert_dir(
            r"C:\misc",
            vec![
                file("vacation_list_drive.txt"),
                file("validrive.exe"),
                file("other.txt"),
            ],
        );
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let with = |text: &str, names: NameMatch| {
            let mut found = paths(&index.find(&Query { names, ..q(text) }, 50, false, 2));
            found.sort();
            found
        };
        let exact = [
            r"C:\misc\validrive.exe",
            r"C:\tools\ValiDrive-manual.pdf",
            r"C:\tools\validrive.exe",
        ];
        assert_eq!(with("validrive", NameMatch::Exact), exact);
        assert_eq!(
            with("validrive", NameMatch::Similar),
            [r"C:\misc\vacation_list_drive.txt"]
        );
        assert_eq!(with("validrive", NameMatch::Any).len(), 4);
        // Short terms are substrings in every mode: nothing similar to add.
        assert!(with("va", NameMatch::Similar).is_empty());
        // The folder part as typed for exact matches, fuzzily for similar ones.
        assert_eq!(
            with(r"tools\validrive", NameMatch::Exact),
            [r"C:\tools\ValiDrive-manual.pdf", r"C:\tools\validrive.exe"]
        );
        assert!(with(r"tls\validrive", NameMatch::Exact).is_empty());
        assert_eq!(
            with(r"tls\validrive", NameMatch::Similar),
            [r"C:\tools\ValiDrive-manual.pdf", r"C:\tools\validrive.exe"]
        );
        assert!(with(r"tools\validrive", NameMatch::Similar).is_empty());
        // Filters alone have no similar matches.
        assert!(with("ext:exe", NameMatch::Similar).is_empty());
        assert_eq!(with("ext:exe", NameMatch::Exact).len(), 2);

        // Files added since the build split the same way.
        let mut overlay = Overlay::default();
        let seen = Some(Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 1,
            modified: 0,
        });
        overlay.record(PathBuf::from(r"C:\new\validrive-old.exe"), seen);
        overlay.record(PathBuf::from(r"C:\new\vxalidrive.zip"), seen);
        let added = |names: NameMatch| {
            let query = Query {
                names,
                ..q("validrive")
            };
            paths(&overlay.apply(Vec::new(), &query, 10, false))
        };
        assert_eq!(added(NameMatch::Exact), [r"C:\new\validrive-old.exe"]);
        assert_eq!(added(NameMatch::Similar), [r"C:\new\vxalidrive.zip"]);
    }

    /// Exact names are left out while scanning, not afterwards: many exact matches scoring
    /// better than the similar one don't take all the places kept.
    #[test]
    fn similar_matches_leave_exact_names_out_while_scanning() {
        let fs = FakeFs::new();
        let mut files: Vec<Entry> = (0..30).map(|i| file(&format!("report{i}.txt"))).collect();
        files.push(file("r_e_p_o_r_t.txt"));
        fs.insert_dir(r"C:\", files);
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let query = Query {
            names: NameMatch::Similar,
            ..q("report")
        };
        assert_eq!(
            paths(&index.find(&query, 5, false, 2)),
            [r"C:\r_e_p_o_r_t.txt"]
        );
    }

    /// Files added after the build that score the same come back in the same order every time,
    /// and the same ones survive the limit: shorter names first, then by path, like the index.
    #[test]
    fn overlay_ties_keep_a_fixed_order() {
        let file = Some(Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 5,
            modified: 0,
        });
        let names: Vec<String> = (0..40)
            .map(|i| format!(r"C:\new\report-{i:02}.md"))
            .chain([r"C:\new\z\report.md".to_owned()])
            .collect();
        let build = |order: &mut dyn Iterator<Item = &String>| {
            let mut overlay = Overlay::default();
            for name in order {
                overlay.record(PathBuf::from(name), file);
            }
            paths(&overlay.apply(Vec::new(), &q("report"), 10, false))
        };
        let forward = build(&mut names.iter());
        let backward = build(&mut names.iter().rev());
        assert_eq!(forward, backward);
        // The shortest name wins the tie; the rest follow by path.
        assert_eq!(forward[0], r"C:\new\z\report.md");
        let mut expected = names[..9].to_vec();
        expected.sort();
        assert_eq!(forward[1..], expected[..]);
    }

    #[test]
    fn overlay_adds_and_removes_after_the_build() {
        let index = sample();
        let file = Some(Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 5,
            modified: 0,
        });
        let mut overlay = Overlay::default();
        overlay.record(PathBuf::from(r"C:\Users\me\new-report.md"), file);
        overlay.record(PathBuf::from(r"C:\Users\me\Documents\report.docx"), None);
        let found =
            paths(&overlay.apply(find(&index, "report", 50, false), &q("report"), 50, false));
        assert!(found.contains(&r"C:\Users\me\new-report.md".to_string()));
        assert!(!found.contains(&r"C:\Users\me\Documents\report.docx".to_string()));
        // Back again: no longer removed, and not duplicated.
        overlay.record(PathBuf::from(r"C:\Users\me\Documents\report.docx"), file);
        let found =
            paths(&overlay.apply(find(&index, "report", 50, false), &q("report"), 50, false));
        assert_eq!(
            found
                .iter()
                .filter(|p| p.ends_with(r"Documents\report.docx"))
                .count(),
            1
        );
        // Folder gone: everything under it is gone.
        overlay.record(PathBuf::from(r"C:\Users\me\Pictures"), None);
        let found = paths(&overlay.apply(find(&index, "cover", 50, false), &q("cover"), 50, false));
        assert!(found.is_empty(), "{found:?}");
        // The folder condition applies to added items too.
        let found = paths(&overlay.apply(Vec::new(), &q(r"me\new"), 50, false));
        assert_eq!(found, [r"C:\Users\me\new-report.md"]);
        assert!(
            overlay
                .apply(Vec::new(), &q(r"docs\new"), 50, false)
                .is_empty()
        );
        // Rebuild finished: records from before it started are dropped.
        let at = overlay.seq();
        overlay.record(PathBuf::from(r"C:\later.txt"), file);
        overlay.prune_before(at);
        assert_eq!(overlay.len(), 1);
    }

    #[test]
    fn skips_watch_events_outside_or_in_system_folders() {
        let roots = [PathBuf::from(r"C:\")];
        assert!(is_indexable(&roots, Path::new(r"C:\Users\me\a.txt")));
        assert!(!is_indexable(
            &roots,
            Path::new(r"C:\$Recycle.Bin\S-1\$R1.txt")
        ));
        assert!(!is_indexable(&roots, Path::new(r"D:\a.txt")));
    }

    #[test]
    fn filters_by_extension_size_date_and_kind() {
        let fs = FakeFs::new();
        let day = |d: u64| Some(UNIX_EPOCH + Duration::from_secs(1_790_000_000 + d * 86_400));
        fs.insert_dir(
            r"C:\docs",
            vec![
                Entry::new("big.pdf", EntryKind::File, 20 << 20, day(10), 0),
                Entry::new("small.pdf", EntryKind::File, 100, day(1), 0),
                Entry::new("notes.txt", EntryKind::File, 5, day(12), 0),
                Entry::new("pdfs", EntryKind::Dir, 0, day(3), 0),
            ],
        );
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let names = |text: &str| -> Vec<String> {
            find(&index, text, 10, false)
                .iter()
                .map(|h| h.path.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        // Filters only: newest first.
        assert_eq!(names("ext:pdf"), ["big.pdf", "small.pdf"]);
        assert_eq!(names("*.pdf size:>1mb"), ["big.pdf"]);
        assert_eq!(names("pdf folder:"), ["pdfs"]);
        assert_eq!(names("pdf file:"), ["big.pdf", "small.pdf"]);
        assert_eq!(names("size:<1kb"), ["notes.txt", "small.pdf"]);
        let hit = &find(&index, "big", 1, false)[0];
        assert_eq!(hit.size, 20 << 20);
        assert_eq!(hit.modified, day(10));
        // Size and time survive a save and reload.
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        let back = Index::read_from(&mut bytes.as_slice()).unwrap();
        assert_eq!(find(&back, "*.pdf size:>1mb", 5, false)[0].size, 20 << 20);
        assert_eq!(back.built_at(), index.built_at());
    }

    /// The char mask may let extra names through but must never reject a name nucleo accepts.
    #[test]
    fn char_mask_never_rejects_a_real_match() {
        let names = [
            "Report-2026.PDF",
            "café menu.txt",
            "Ünïcödé.md",
            "季報告-第3季.xlsx",
            "ΑΒΓ notes",
            "main_test.rs",
            "a b c",
            "日本語のファイル.txt",
        ];
        let queries = [
            "rep",
            "REP",
            "r26",
            "cafe",
            "café",
            "unicode",
            "季報",
            "報3",
            "αβγ",
            "ΑΒΓ",
            "mts",
            "main test",
            "^main",
            "'test",
            "rs$",
            "!foo",
            "abc",
            "日本ファ",
            "zzz",
            "c m",
        ];
        let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        for query in queries {
            let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
            let needle = Needle::new(query);
            for name in names {
                let real = pattern
                    .score(Utf32Str::new(name, &mut buf), &mut matcher)
                    .is_some();
                if real {
                    assert!(
                        needle.may_match(char_mask(name)),
                        "{query:?} wrongly rejected {name:?}"
                    );
                }
            }
        }
        // And it does reject things.
        assert!(!Needle::new("zzz").may_match(char_mask("main_test.rs")));
        assert!(!Needle::new("季報").may_match(char_mask("report.pdf")));
        assert!(Needle::new("report").may_match(char_mask("Report-2026.PDF")));
    }

    /// Searching only within the previous matches gives the same results as a full search.
    #[test]
    fn narrowing_gives_the_same_results() {
        let index = sample();
        let search = |text: &str, within: Option<&[u32]>| {
            let query = q(text);
            index.search(&Search {
                query: &query,
                limit: 50,
                show_hidden: true,
                threads: 2,
                within,
                collect_matched: true,
                cancel: None,
            })
        };
        let first = search("rep", None);
        let matched = first.matched.unwrap();
        assert!(matched.windows(2).all(|w| w[0] < w[1]), "ascending");
        let narrowed = search("repo", Some(&matched));
        let fresh = search("repo", None);
        assert_eq!(paths(&narrowed.hits), paths(&fresh.hits));
        assert_eq!(narrowed.matched, fresh.matched);
        assert!(!narrowed.hits.is_empty());
    }

    #[test]
    fn cancel_stops_early() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\", vec![dir("a")]);
        fs.insert_dir(r"C:\a", vec![file("x")]);
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(true),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        // Only the root itself.
        assert_eq!(index.len(), 1);
    }

    /// Folding the overlay into the index gives what a fresh walk would: new files and moved-in
    /// folders appear, deleted files and folders (and everything below) go, changed files get
    /// their new size, a case-only rename takes the new name. Records whose folder isn't indexed
    /// stay in the overlay.
    #[test]
    fn merging_the_overlay_matches_a_fresh_walk() {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\docs",
            vec![file("a.txt"), file("b.txt"), file("Case.md")],
        );
        fs.insert_dir(r"C:\old\deep", vec![file("y.txt")]);
        fs.add_file(Path::new(r"C:\old"), "x.txt", 1);
        fs.insert_dir(r"C:\proj\node_modules", vec![file("lib.js")]);
        let walk = |fs: &FakeFs| {
            Index::build(
                fs,
                &[PathBuf::from(r"C:\")],
                2,
                &AtomicBool::new(false),
                &BuildProgress::default(),
                &|| {},
                true,
            )
        };
        let base = walk(&fs);
        let mut overlay = Overlay::default();
        // As the index service records a change: an item found under another spelling (the
        // case changed) leaves the old one and goes in under its own.
        let mut record = |path: &str, fs: &FakeFs| {
            let mut path = PathBuf::from(path);
            if let Some(listed) = fs.listed_name(&path) {
                overlay.record(path.clone(), None);
                path.set_file_name(listed);
            }
            let seen = fs.stat(&path).ok().map(|e| Seen::of(&e));
            overlay.record(path, seen);
        };
        // A file inside a folder recorded before the folder was deleted: gone with it.
        record(r"C:\old\deep\y.txt", &fs);
        fs.remove(Path::new(r"C:\"), "old");
        record(r"C:\old", &fs);
        fs.add_file(Path::new(r"C:\docs"), "c.txt", 7);
        record(r"C:\docs\c.txt", &fs);
        fs.remove(Path::new(r"C:\docs"), "a.txt");
        record(r"C:\docs\a.txt", &fs);
        fs.add_file(Path::new(r"C:\docs"), "b.txt", 99);
        record(r"C:\docs\b.txt", &fs);
        fs.remove(Path::new(r"C:\docs"), "Case.md");
        fs.add_file(Path::new(r"C:\docs"), "case.md", 1);
        record(r"C:\docs\Case.md", &fs);
        record(r"C:\docs\case.md", &fs);
        // Moved in: the folder and its contents (as record_tree does), deepest last.
        fs.insert_dir(r"C:\moved\sub", vec![file("deep-report.txt")]);
        fs.add_file(Path::new(r"C:\moved"), "report.txt", 3);
        for p in [
            r"C:\moved",
            r"C:\moved\report.txt",
            r"C:\moved\sub",
            r"C:\moved\sub\deep-report.txt",
        ] {
            record(p, &fs);
        }
        // Inside a folder the index skips: can't be placed.
        fs.add_file(Path::new(r"C:\proj\node_modules"), "new.js", 1);
        record(r"C:\proj\node_modules\new.js", &fs);

        let merged = base
            .merged(
                &overlay,
                &BuildRules {
                    skip_build_dirs: true,
                    ..BuildRules::default()
                },
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(
            merged.unplaced,
            [PathBuf::from(r"C:\proj\node_modules\new.js")]
        );
        let fresh = walk(&fs);
        assert_eq!(all_paths(&merged.index), all_paths(&fresh));
        let sizes = |index: &Index| {
            let mut v: Vec<(String, u64)> = (0..index.len())
                .map(|i| (index.path_of(i as u32).display().to_string(), index.size(i)))
                .collect();
            v.sort();
            v
        };
        assert_eq!(sizes(&merged.index), sizes(&fresh));
        assert!(merged.index.built_at > base.built_at, "sorts as newer");
        // Still searchable, and parents still come before children (folder sizes rely on it).
        assert_eq!(
            paths(&find(&merged.index, "deep-report", 5, false)),
            [r"C:\moved\sub\deep-report.txt"]
        );
        for (i, node) in merged.index.nodes.iter().enumerate() {
            assert!(node.parent() == NO_PARENT || (node.parent() as usize) < i);
        }
        // Round trip through the saved format.
        let mut bytes = Vec::new();
        merged.index.write_to(&mut bytes).unwrap();
        let back = Index::read_from(&mut bytes.as_slice()).unwrap();
        assert_eq!(all_paths(&back), all_paths(&fresh));
        // Records it couldn't place stay; the rest go.
        overlay.prune_merged(overlay.seq(), &merged.unplaced);
        assert_eq!(overlay.len(), 1);
    }

    /// An index of `n` files under one folder.
    fn flat(n: u32) -> Index {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        for i in 0..n {
            index.push(root, &format!("report_{i:07}.txt"), 0, 1, 0);
        }
        index
    }

    /// Typing on: the caller cancels the previous query, which stops scanning and reports so
    /// (no partial results that look complete, nothing kept for narrowing).
    #[test]
    fn cancelled_queries_stop_scanning() {
        let index = flat(200_000);
        let query = q("rprt");
        let search = |cancel: &AtomicBool| {
            index.search(&Search {
                query: &query,
                limit: 50,
                show_hidden: false,
                threads: 4,
                within: None,
                collect_matched: true,
                cancel: Some(cancel),
            })
        };
        let done = search(&AtomicBool::new(false));
        assert!(!done.cancelled);
        assert_eq!(done.hits.len(), 50);
        assert_eq!(done.matched.map(|m| m.len()), Some(200_000));
        let gave_up = search(&AtomicBool::new(true));
        assert!(gave_up.cancelled);
        assert!(gave_up.hits.is_empty() && gave_up.matched.is_none());
    }

    /// Queries run on threads kept between them, each reusing its scratch space, instead of a
    /// fresh thread (and matcher) per core for every keystroke.
    #[test]
    fn queries_reuse_scan_threads() {
        let index = flat(100_000);
        let cpus = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        for text in ["r", "re", "rep", "repo", "repor", "report"].repeat(5) {
            assert!(!index.find(&q(text), 10, false, cpus).is_empty(), "{text}");
        }
        let created = WORK_CREATED.load(Ordering::Relaxed);
        assert!(
            created <= cpus,
            "30 queries on {cpus} threads made {created} scratch spaces"
        );
    }

    fn sized(name: &str, size: u64) -> Entry {
        Entry::new(name, EntryKind::File, size, None, 0)
    }

    /// A tree with every kind of thing the size rules care about.
    fn size_tree() -> Arc<FakeFs> {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\w",
            vec![
                dir("app"),
                dir("docs"),
                dir("$Recycle.Bin"),
                sized("top.txt", 5),
                Entry::new("jdocs", EntryKind::Link { is_dir: true }, 0, None, 0),
            ],
        );
        fs.insert_dir(
            r"C:\w\app",
            vec![
                sized("Cargo.toml", 10),
                dir("src"),
                dir("target"),
                dir("node_modules"),
                // A file symlink: links never count.
                Entry::new("link.txt", EntryKind::Link { is_dir: false }, 0, None, 0),
                // Hidden + system folder: not indexed, still counted by a walk.
                Entry::new("sys", EntryKind::Dir, 0, None, 0x6),
            ],
        );
        fs.insert_dir(
            r"C:\w\app\src",
            vec![sized("main.rs", 100), sized("lib.rs", 200)],
        );
        fs.insert_dir(r"C:\w\app\target", vec![sized("app.exe", 1000)]);
        fs.insert_dir(r"C:\w\app\node_modules", vec![sized("x.js", 3000)]);
        fs.insert_dir(r"C:\w\app\sys", vec![sized("s.bin", 7)]);
        fs.insert_dir(r"C:\w\docs", vec![sized("a.pdf", 50), dir("old")]);
        fs.insert_dir(r"C:\w\docs\old", vec![sized("b.pdf", 60)]);
        fs.insert_dir(r"C:\w\$Recycle.Bin", vec![sized("gone", 9)]);
        fs
    }

    fn walked(fs: &FakeFs, path: &str) -> u64 {
        crate::dirsize::dir_size(fs, Path::new(path), &AtomicBool::new(false))
            .unwrap()
            .bytes
    }

    /// Index sums plus walking what it reports unindexed: same as walking everything.
    fn from_index(
        index: &Index,
        fs: &FakeFs,
        dir: &str,
        overlay: &Overlay,
    ) -> Vec<(String, u64, u64)> {
        let cancel = AtomicBool::new(false);
        let mut out: Vec<(String, u64, u64)> = index
            .child_dir_sizes(Path::new(dir), overlay, &cancel)
            .unwrap()
            .into_iter()
            .map(|c| {
                let mut size = c.size;
                for u in &c.unindexed {
                    let w = crate::dirsize::dir_size(fs, u, &cancel).unwrap();
                    size.bytes += w.bytes;
                    size.files += w.files;
                }
                (c.name, size.bytes, size.files)
            })
            .collect();
        out.sort();
        out
    }

    /// The Properties count from the index (totals, categories, space on disk, folders, each
    /// folder inside), with the folders it skips walked: the same as walking everything.
    #[test]
    fn usage_from_the_index_matches_a_walk() {
        let fs = size_tree();
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\w")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        );
        let cancel = AtomicBool::new(false);
        let cluster = 4096;
        let (direct, children) = index
            .usage_below(Path::new(r"C:\w"), &Overlay::default(), cluster, &cancel)
            .unwrap();
        let mut total = direct;
        let mut sizes: Vec<(String, u64)> = Vec::new();
        // All the unindexed folders of all the children in one pass.
        let roots: Vec<(PathBuf, usize)> = children
            .iter()
            .enumerate()
            .flat_map(|(i, c)| c.unindexed.iter().map(move |u| (u.clone(), i)))
            .collect();
        let walked = crate::dirsize::usage_of_many(
            fs.as_ref(),
            roots,
            children.len(),
            cluster,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        for (child, more) in children.into_iter().zip(walked) {
            let mut usage = child.usage;
            usage += more;
            total += usage;
            sizes.push((child.name, usage.bytes));
        }
        sizes.sort();
        let walk = crate::dirsize::usage(
            fs.as_ref(),
            Path::new(r"C:\w"),
            cluster,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(total, walk.usage, "totals, categories, on disk and folders");
        let mut walked: Vec<(String, u64)> = walk
            .children
            .iter()
            .map(|(p, bytes)| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    *bytes,
                )
            })
            .collect();
        walked.sort();
        assert_eq!(sizes, walked, "each folder inside");
    }

    /// Files added or changed right in the folder after the build (a fresh download) count: the
    /// index's old copy of a changed one is left out, the new size goes in.
    #[test]
    fn usage_from_the_index_counts_files_changed_since_the_build() {
        let fs = size_tree();
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\w")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        );
        let seen = |size| Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size,
            modified: 0,
        };
        let mut overlay = Overlay::default();
        overlay.record(PathBuf::from(r"C:\w\download.iso"), Some(seen(2_000)));
        overlay.record(PathBuf::from(r"C:\w\top.txt"), Some(seen(50)));
        let cancel = AtomicBool::new(false);
        let (direct, _) = index
            .usage_below(Path::new(r"C:\w"), &overlay, 4096, &cancel)
            .unwrap();
        assert_eq!(direct.files, 2, "top.txt once, plus the download");
        assert_eq!(direct.bytes, 2_050);
    }

    /// A tree with build folders (one inside another, one with a hidden system folder the
    /// listing doesn't go into) and an excluded folder, for the totals of skipped folders.
    fn skipped_tree() -> Arc<FakeFs> {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\w",
            vec![dir("app"), dir("docs"), dir("vm"), sized("top.txt", 5)],
        );
        fs.insert_dir(
            r"C:\w\app",
            vec![
                sized("Cargo.toml", 10),
                dir("src"),
                dir("target"),
                dir("node_modules"),
                Entry::new("sys", EntryKind::Dir, 0, None, 0x6),
            ],
        );
        fs.insert_dir(r"C:\w\app\src", vec![sized("main.rs", 100)]);
        fs.insert_dir(
            r"C:\w\app\target",
            vec![
                sized("app.exe", 1000),
                dir("debug"),
                Entry::new("locked", EntryKind::Dir, 0, None, 0x6),
            ],
        );
        fs.insert_dir(r"C:\w\app\target\debug", vec![sized("app.pdb", 4000)]);
        fs.insert_dir(r"C:\w\app\target\locked", vec![sized("l.bin", 11)]);
        fs.insert_dir(
            r"C:\w\app\node_modules",
            vec![sized("x.js", 3000), dir("lodash")],
        );
        fs.insert_dir(
            r"C:\w\app\node_modules\lodash",
            vec![sized("l.js", 20), dir("node_modules")],
        );
        fs.insert_dir(
            r"C:\w\app\node_modules\lodash\node_modules",
            vec![sized("n.js", 7)],
        );
        fs.insert_dir(r"C:\w\app\sys", vec![sized("s.bin", 7)]);
        fs.insert_dir(r"C:\w\docs", vec![sized("a.pdf", 50)]);
        fs.insert_dir(r"C:\w\vm", vec![sized("disk.vhdx", 5 << 32), dir("snap")]);
        fs.insert_dir(r"C:\w\vm\snap", vec![sized("s.avhdx", 300)]);
        fs
    }

    /// The index built from a listing of [`skipped_tree`], skipping build folders and `vm`.
    fn listed_skipping(fs: &FakeFs) -> Index {
        let journal = crate::journal::FakeJournal::new(1);
        journal.set_listing_from(fs, r"C:\w");
        let list = move |root: &Path, sink: ListSink| journal.list(root, sink);
        Index::build_listed(
            fs,
            &[PathBuf::from(r"C:\w")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            &BuildRules {
                skip_build_dirs: true,
                excluded: vec![PathBuf::from(r"C:\w\vm")],
                max_items: None,
            },
            &list,
        )
    }

    /// A count from the index (what the walk counts of each child added: the folders it has no
    /// contents for walked, its skipped folders' totals) and the folders walked.
    fn counted(
        index: &Index,
        fs: &FakeFs,
        overlay: &Overlay,
    ) -> (crate::dirsize::Usage, Vec<String>) {
        let cancel = AtomicBool::new(false);
        let (mut total, children) = index
            .usage_below(Path::new(r"C:\w"), overlay, SKIPPED_CLUSTER, &cancel)
            .unwrap();
        let mut walked = Vec::new();
        for child in children {
            total += child.usage;
            for (_, usage) in &child.skipped {
                total += *usage;
            }
            for path in &child.unindexed {
                let space =
                    crate::dirsize::usage(fs, path, SKIPPED_CLUSTER, &cancel, &mut |_| {}).unwrap();
                total += space.usage;
                walked.push(path.display().to_string());
            }
        }
        walked.sort();
        (total, walked)
    }

    /// A whole-volume listing has the contents of the folders the rules skip: the index counts
    /// them while it's built (build folders, one inside another, an exclusion), so a count walks
    /// only what the listing doesn't go into (a hidden system folder, and the build folder that
    /// has one) and gets what walking everything gets. The totals survive saving, mapping and
    /// folding changes in; an index built by walking has none.
    #[test]
    fn skipped_folders_are_counted_from_the_listing() {
        let fs = skipped_tree();
        let index = listed_skipping(&fs);
        assert!(
            !all_paths(&index).iter().any(|p| p.ends_with("x.js")),
            "build folders' contents aren't indexed"
        );
        let cancel = AtomicBool::new(false);
        let walk = |fs: &FakeFs| {
            crate::dirsize::usage(
                fs,
                Path::new(r"C:\w"),
                SKIPPED_CLUSTER,
                &cancel,
                &mut |_| {},
            )
            .unwrap()
            .usage
        };
        let want_walked = [r"C:\w\app\sys", r"C:\w\app\target"];
        let (total, walked) = counted(&index, &fs, &Overlay::default());
        assert_eq!(total, walk(&fs), "totals, categories, on disk, folders");
        assert_eq!(walked, want_walked);
        let mut skipped: Vec<String> = index
            .skipped_ids
            .iter()
            .filter(|&&id| index.skipped_usage(id).is_some())
            .map(|&id| index.path_of(id).display().to_string())
            .collect();
        skipped.sort();
        assert_eq!(skipped, [r"C:\w\app\node_modules", r"C:\w\vm"]);

        // Saved, read back and mapped.
        let dir = std::env::temp_dir().join(format!("arke-index-skipped-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
        let mapped = Index::open(&path).unwrap();
        for again in [&copied, &mapped] {
            assert_eq!(
                counted(again, &fs, &Overlay::default()),
                (total, want_walked.map(String::from).to_vec())
            );
        }
        drop(mapped);
        let _ = std::fs::remove_dir_all(&dir);

        // A file added after the build, folded in: the totals stay with their folders.
        fs.add_file(Path::new(r"C:\w\docs"), "new.pdf", 70);
        let mut overlay = Overlay::default();
        overlay.record(
            PathBuf::from(r"C:\w\docs\new.pdf"),
            Some(Seen {
                is_dir: false,
                hidden: false,
                cloud: false,
                attrs: 0,
                size: 70,
                modified: 0,
            }),
        );
        let merged = index
            .merged(&overlay, &BuildRules::default(), &cancel)
            .unwrap()
            .index;
        let (total, walked) = counted(&merged, &fs, &Overlay::default());
        assert_eq!(total, walk(&fs));
        assert_eq!(walked, want_walked);

        // Built by walking: nothing counted, the skipped folders are walked.
        let walked_index = Index::build_listed(
            fs.as_ref(),
            &[PathBuf::from(r"C:\w")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            &BuildRules {
                skip_build_dirs: true,
                excluded: vec![PathBuf::from(r"C:\w\vm")],
                max_items: None,
            },
            &|_, _| Err(io::ErrorKind::Unsupported.into()),
        );
        assert!(walked_index.skipped_ids.is_empty());
        let (total, walked) = counted(&walked_index, &fs, &Overlay::default());
        assert_eq!(total, walk(&fs));
        assert_eq!(
            walked,
            [
                r"C:\w\app\node_modules",
                r"C:\w\app\sys",
                r"C:\w\app\target",
                r"C:\w\vm"
            ]
        );
    }

    #[test]
    fn folder_sizes_from_the_index_match_a_walk() {
        let fs = size_tree();
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\w")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        );
        let none = Overlay::default();
        let sizes = from_index(&index, &fs, r"C:\w", &none);
        assert_eq!(
            sizes,
            [
                ("$Recycle.Bin".to_string(), 9, 1),
                ("app".to_string(), 4317, 6),
                ("docs".to_string(), 110, 2),
            ],
            "the junction is skipped, as by the walker"
        );
        for (name, bytes, _) in &sizes {
            assert_eq!(*bytes, walked(&fs, &format!(r"C:\w\{name}")), "{name}");
        }
        // Any letter case finds the folder; folders the index has no contents for don't resolve.
        assert_eq!(from_index(&index, &fs, r"c:\W\APP", &none).len(), 4);
        let cancel = AtomicBool::new(false);
        assert!(
            index
                .child_dir_sizes(Path::new(r"C:\w\app\node_modules"), &none, &cancel)
                .is_none()
        );
        assert!(
            index
                .child_dir_sizes(Path::new(r"C:\w\jdocs"), &none, &cancel)
                .is_none()
        );
        assert!(
            index
                .child_dir_sizes(Path::new(r"C:\other"), &none, &cancel)
                .is_none()
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(
            index
                .child_dir_sizes(Path::new(r"C:\w"), &none, &cancel)
                .is_none()
        );
    }

    #[test]
    fn folder_sizes_follow_the_overlay() {
        let fs = size_tree();
        let index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\w")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        );
        let file = |size| {
            Some(Seen {
                is_dir: false,
                hidden: false,
                cloud: false,
                attrs: 0,
                size,
                modified: 0,
            })
        };
        let mut overlay = Overlay::default();
        // Modified, deleted, a deleted folder, new files in an old and in a new folder, and a
        // change inside a folder that is walked anyway (must not count twice).
        overlay.record(PathBuf::from(r"C:\w\app\src\main.rs"), file(150));
        overlay.record(PathBuf::from(r"C:\w\app\src\lib.rs"), None);
        overlay.record(PathBuf::from(r"C:\w\docs\old"), None);
        overlay.record(PathBuf::from(r"C:\w\docs\new.pdf"), file(1));
        overlay.record(PathBuf::from(r"C:\w\fresh\a.txt"), file(2));
        overlay.record(PathBuf::from(r"C:\w\app\sys\s2.bin"), file(1000));
        overlay.record(PathBuf::from(r"C:\w\top2.txt"), file(1000));
        let sub = overlay.under(Path::new(r"C:\w"));
        assert_eq!(sub.len(), overlay.len());
        assert_eq!(
            from_index(&index, &fs, r"C:\w", &sub),
            [
                ("$Recycle.Bin".to_string(), 9, 1),
                ("app".to_string(), 4317 + 50 - 200, 5),
                ("docs".to_string(), 51, 2),
                ("fresh".to_string(), 2, 1),
            ]
        );
        // A removed folder (or one under it) has no size.
        assert!(
            index
                .child_dir_sizes(
                    Path::new(r"C:\w\docs\old"),
                    &overlay,
                    &AtomicBool::new(false)
                )
                .is_none()
        );
        assert!(overlay.under(Path::new(r"C:\w\docs")).len() < overlay.len());
    }

    /// Folder sizes from the index vs walking (`cargo test --release -p arke-core -- --ignored
    /// --nocapture folder_size_speed`). Builds a tree under `%TEMP%` and removes it afterwards.
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn folder_size_speed() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let root = tmp_dir.path().to_path_buf();
        for top in 0..20 {
            for sub in 0..50 {
                let dir = root
                    .join(format!("top{top:02}"))
                    .join(format!("sub{sub:02}"));
                std::fs::create_dir_all(&dir).unwrap();
                for f in 0..100 {
                    std::fs::write(dir.join(format!("f{f:03}.txt")), [0u8; 10]).unwrap();
                }
            }
        }
        let fs = crate::fs::RealFs;
        let cancel = AtomicBool::new(false);
        let t = std::time::Instant::now();
        let mut walked = 0;
        for top in 0..20 {
            walked += crate::dirsize::dir_size(&fs, &root.join(format!("top{top:02}")), &cancel)
                .unwrap()
                .bytes;
        }
        let walk_time = t.elapsed();
        let t = std::time::Instant::now();
        let index = Index::build(
            &fs,
            std::slice::from_ref(&root),
            8,
            &cancel,
            &BuildProgress::default(),
            &|| {},
            false,
        );
        let build_time = t.elapsed();
        let t = std::time::Instant::now();
        let sizes = index
            .child_dir_sizes(&root, &Overlay::default(), &cancel)
            .unwrap();
        let index_time = t.elapsed();
        let from_index: u64 = sizes.iter().map(|c| c.size.bytes).sum();
        assert_eq!(from_index, walked);
        println!(
            "{} files in 20 folders: walk {walk_time:?}, index pass {index_time:?} \
             (one-off build {build_time:?})",
            index.len()
        );
        // The pass over a large index, for a folder near the root.
        let mut big = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let top = big.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        let mut dirs = vec![top];
        for i in 0..20_000u32 {
            let parent = dirs[(i as usize) / 20];
            dirs.push(big.push(parent, &format!("d{i}"), FLAG_DIR, 0, 0).unwrap());
        }
        for i in 0..3_000_000u32 {
            big.push(dirs[i as usize % dirs.len()], &format!("f{i}"), 0, 10, 0);
        }
        let t = std::time::Instant::now();
        let sizes = big
            .child_dir_sizes(Path::new(r"C:\"), &Overlay::default(), &cancel)
            .unwrap();
        println!(
            "{} items: {} subfolders of C:\\ in {:?}",
            big.len(),
            sizes.len(),
            t.elapsed()
        );
        // What the Properties window asks for a whole drive: categories and space on disk too.
        let t = std::time::Instant::now();
        let (_, usage) = big
            .usage_below(Path::new(r"C:\"), &Overlay::default(), 4096, &cancel)
            .unwrap();
        println!(
            "{} items: Properties usage of C:\\ ({} folders inside) in {:?}",
            big.len(),
            usage.len(),
            t.elapsed()
        );
    }

    /// Builds an index from `text`, one full path per line (a trailing `\` marks a folder; a path
    /// that has children is a folder anyway). Sizes are made up from the name length. Returns the
    /// index and its distinct names.
    fn index_from_paths(text: &str) -> (Index, HashSet<&str>) {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let mut index = Index::default();
        index.reserve(lines.len(), text.len() / 4);
        // Every path added so far (slices of `text`) -> its id.
        let mut ids: HashMap<&str, u32> = HashMap::with_capacity(lines.len());
        let mut unique: HashSet<&str> = HashSet::new();
        for line in lines {
            let folder_line = line.ends_with('\\');
            let path = line.trim_end_matches('\\');
            let Some(cut) = path.find('\\') else {
                continue;
            };
            let root = &line[..=cut];
            let mut parent = if let Some(&id) = ids.get(root) {
                id
            } else {
                let Some(id) = index.push(NO_PARENT, root, FLAG_DIR, 0, 0) else {
                    break;
                };
                index.roots.push(PathBuf::from(root));
                ids.insert(root, id);
                unique.insert(root);
                id
            };
            let parts: Vec<&str> = path[cut + 1..].split('\\').collect();
            let last = parts.len().saturating_sub(1);
            let mut start = cut + 1;
            for (k, part) in parts.into_iter().enumerate() {
                let end = start + part.len();
                let key = &path[..end];
                start = end + 1;
                if part.is_empty() {
                    continue;
                }
                let folder = k < last || folder_line;
                if let Some(&id) = ids.get(key) {
                    if folder {
                        index.nodes.owned()[id as usize].add_flags(FLAG_DIR);
                    }
                    parent = id;
                    continue;
                }
                let (flags, size) = if folder {
                    (FLAG_DIR, 0)
                } else {
                    (0, part.len() as u64 * 1000)
                };
                let Some(id) = index.push(parent, part, flags, size, 0) else {
                    break;
                };
                ids.insert(key, id);
                unique.insert(part);
                parent = id;
            }
        }
        index.dedup = None;
        index.shrink_to_fit();
        (index, unique)
    }

    /// Whole-index numbers from a real disk's paths, the same code on every branch, so runs can
    /// be compared: set `ARKE_INDEX_BENCH_NAMES` to a UTF-8 file with one full path per line
    /// (`index_from_paths`) and run `cargo test --release -p arke-core -- --ignored --nocapture
    /// index_bench_from_paths`. Prints the sizes, build and load times, and per query the median
    /// of 20 runs with a checksum of the hits (equal checksums: equal results).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its numbers"
    )]
    fn index_bench_from_paths() {
        use std::fmt::Write as _;
        let Ok(list) = std::env::var("ARKE_INDEX_BENCH_NAMES") else {
            println!("set ARKE_INDEX_BENCH_NAMES to a file with one full path per line");
            return;
        };
        let text = std::fs::read_to_string(&list).unwrap();
        let mb = |bytes: usize| bytes as f64 / 1e6;

        let t = std::time::Instant::now();
        let (built, unique) = index_from_paths(&text);
        let build_time = t.elapsed();
        println!(
            "items {}, unique names {}, build {build_time:.2?} (includes parsing the list)",
            built.len(),
            unique.len()
        );
        println!(
            "memory: heap {:.1} MB (all columns), name storage {:.1} MB, nodes {:.1} MB",
            mb(built.heap_bytes()),
            mb(built.name_bytes()),
            mb(built.len() * size_of::<Node>())
        );

        let dir = std::env::temp_dir().join(format!("arke-index-bench-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.bin");
        {
            let mut w = io::BufWriter::new(std::fs::File::create(&path).unwrap());
            built.write_to(&mut w).unwrap();
            w.flush().unwrap();
        }
        let file_size = std::fs::metadata(&path).unwrap().len();
        drop(built);
        let t = std::time::Instant::now();
        let index = Index::open(&path).unwrap();
        let load_time = t.elapsed();
        println!(
            "saved file {:.1} MB, load (map and validate, file cached) {load_time:.2?}",
            file_size as f64 / 1e6
        );

        // Longest name, ties broken by the text: the same "rare long name" on every branch.
        let longest = unique
            .iter()
            .copied()
            .max_by_key(|n| (n.len(), *n))
            .unwrap_or("x")
            .to_owned();
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        for text in ["a", "png", longest.as_str(), "報告", r"windows\dll"] {
            let query = q(text);
            let hits = index.find(&query, 100, false, threads);
            let mut listed = String::new();
            for h in &hits {
                let _ = writeln!(listed, "{}|{}", h.score, h.path.display());
            }
            let mut times: Vec<Duration> = (0..20)
                .map(|_| {
                    let t = std::time::Instant::now();
                    std::hint::black_box(index.find(&query, 100, false, threads));
                    t.elapsed()
                })
                .collect();
            times.sort_unstable();
            println!(
                "{:>24}: {:>3} hits, checksum {:016x}, median {:>9.2?} ({threads} threads)",
                text.chars().take(24).collect::<String>(),
                hits.len(),
                name_hash(&listed),
                times[times.len() / 2]
            );
        }
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where the first pass over the distinct names stops paying, from a real disk's paths (the
    /// list `index_bench_from_paths` takes, `ARKE_INDEX_BENCH_NAMES`): `cargo test --release -p
    /// arke-core -- --ignored --nocapture first_pass_crossover`. Per query of short terms: the
    /// share of names the char mask lets through, the median of 20 runs with the first pass and
    /// item by item, and which one `first_pass_pays` picks. [`BROAD_SHARE`] should sit where the
    /// faster one changes.
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its numbers"
    )]
    fn first_pass_crossover() {
        let Ok(list) = std::env::var("ARKE_INDEX_BENCH_NAMES") else {
            println!("set ARKE_INDEX_BENCH_NAMES to a file with one full path per line");
            return;
        };
        let paths = std::fs::read_to_string(&list).unwrap();
        let (index, unique) = index_from_paths(&paths);
        println!("items {}, unique names {}", index.len(), unique.len());
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        let letters: Vec<String> = ('a'..='z').map(String::from).collect();
        let more = [
            "ab",
            "er",
            "in",
            "st",
            "zq",
            "e s",
            "a ext:txt",
            "1",
            "_",
            ".",
        ];
        for text in letters.iter().map(String::as_str).chain(more) {
            let query = q(text);
            let (_, name) = split_query(query.text.trim());
            let (passed, sampled) = index.mask_share(Needle::new(name));
            let median = |on: Option<bool>| {
                let mut times: Vec<Duration> = (0..20)
                    .map(|_| {
                        FORCE_FIRST_PASS.set(on);
                        let t = std::time::Instant::now();
                        std::hint::black_box(index.find(&query, 100, false, threads));
                        let took = t.elapsed();
                        FORCE_FIRST_PASS.set(None);
                        took
                    })
                    .collect();
                times.sort_unstable();
                times[times.len() / 2]
            };
            let (two_pass, per_item, auto) =
                (median(Some(true)), median(Some(false)), median(None));
            let picks = index.first_pass_pays(name, Some(Needle::new(name)));
            println!(
                "{text:>10}: mask share {:>5.1}%, first pass {two_pass:>9.2?}, item by item \
                 {per_item:>9.2?}, picked {} ({auto:>9.2?})",
                100.0 * passed as f64 / sampled.max(1) as f64,
                if picks { "first pass" } else { "item by item" }
            );
        }
    }

    /// Query speed over many items (`cargo test -p arke-core -- --ignored --nocapture
    /// index_speed`).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn index_speed() {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        // A CJK word keeps the non-ASCII match path in the measurement.
        let words = [
            "report",
            "photo",
            "季報告",
            "main",
            "readme",
            "cargo",
            "index",
            "src",
        ];
        for i in 0..2_000_000u32 {
            let name = format!(
                "{}_{i:07}.{}",
                words[i as usize % words.len()],
                ["txt", "rs", "jpg"][i as usize % 3]
            );
            index.push(root + i / 1000, &name, 0, u64::from(i), 1_700_000_000 + i);
        }
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        // Median of many runs: one keystroke is one query, so this is the per-keystroke latency.
        let median = |text: &str| {
            let query = q(text);
            let mut times: Vec<Duration> = (0..41)
                .map(|_| {
                    let t = std::time::Instant::now();
                    std::hint::black_box(index.find(&query, 50, false, threads));
                    t.elapsed()
                })
                .collect();
            times.sort_unstable();
            times[times.len() / 2]
        };
        for text in [
            "r",
            "rp",
            "rprt",
            "季報",
            "main_00012",
            "zzzz",
            "ext:rs size:>1000000",
        ] {
            let hits = index.find(&q(text), 50, false, threads).len();
            println!(
                "{text:>22}: {hits:>2} hits, median {:>9.2?} ({threads} threads, {} items)",
                median(text),
                index.len()
            );
        }
        // A small index, where getting the scan going weighs the most.
        let small = Index {
            nodes: Column::Owned(index.nodes[..40_000].to_vec()),
            // index_speed's sizes are all small.
            sizes: Column::Owned(index.sizes[..40_000].to_vec()),
            mtimes: Column::Owned(index.mtimes[..40_000].to_vec()),
            attrs: Column::Owned(index.attrs[..40_000].to_vec()),
            names: Names::Owned(index.names.to_string()),
            name_marks: Column::Owned(index.name_marks.to_vec()),
            name_count: index.name_count,
            roots: index.roots.clone(),
            ..Index::default()
        };
        let zzzz = q("zzzz");
        let mut times: Vec<Duration> = (0..201)
            .map(|_| {
                let t = std::time::Instant::now();
                std::hint::black_box(small.find(&zzzz, 50, false, threads));
                t.elapsed()
            })
            .collect();
        times.sort_unstable();
        println!(
            "{:>22}: median {:>9.2?} ({} items)",
            "zzzz (small)",
            times[times.len() / 2],
            small.len()
        );
    }

    /// The contents of several folders in one pass: names in any letter case find the folder,
    /// nested folders and the root work, and folders the index lacks (or holds only as a file or
    /// a link) are left out.
    #[test]
    fn children_of_finds_each_folder_once() {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        let users = index.push(root, "Users", FLAG_DIR, 0, 0).unwrap();
        let build = index.push(users, "build", FLAG_DIR, 0, 0).unwrap();
        index.push(build, "a.txt", 0, 1, 0).unwrap();
        let sub = index.push(build, "Sub", FLAG_DIR, 0, 0).unwrap();
        index.push(sub, "b.txt", 0, 1, 0).unwrap();
        index.push(users, "notes.txt", 0, 1, 0).unwrap();
        index
            .push(users, "link", FLAG_DIR | FLAG_LINK, 0, 0)
            .unwrap();
        let dirs = [
            PathBuf::from(r"C:\users\BUILD"),
            PathBuf::from(r"C:\Users\build\sub"),
            PathBuf::from(r"C:\"),
            PathBuf::from(r"C:\Users\missing"),
            PathBuf::from(r"C:\Users\notes.txt"),
            PathBuf::from(r"C:\Users\link"),
            PathBuf::from(r"D:\elsewhere"),
        ];
        let got = index.children_of(&dirs, &AtomicBool::new(false));
        let names = |d: &str| -> Option<Vec<(String, bool)>> {
            got.iter()
                .find(|(p, _)| p == Path::new(d))
                .map(|(_, c)| c.clone())
        };
        assert_eq!(
            names(r"C:\users\BUILD"),
            Some(vec![("a.txt".to_owned(), false), ("Sub".to_owned(), true)])
        );
        assert_eq!(
            names(r"C:\Users\build\sub"),
            Some(vec![("b.txt".to_owned(), false)])
        );
        assert_eq!(names(r"C:\"), Some(vec![("Users".to_owned(), true)]));
        assert_eq!(got.len(), 3, "{got:?}");
    }

    /// Comparing the folders of one batch of changes with a 4M-item index: one pass for all of them
    /// (`cargo test --release -p arke-core -- --ignored --nocapture children_of_speed`).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn children_of_speed() {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        let mut dirs = Vec::new();
        for d in 0..4000u32 {
            dirs.push(
                index
                    .push(root, &format!("dir{d:04}"), FLAG_DIR, 0, 0)
                    .unwrap(),
            );
        }
        for i in 0..4_000_000u32 {
            index.push(
                dirs[(i % 4000) as usize],
                &format!("file_{i:07}.txt"),
                0,
                1,
                0,
            );
        }
        for count in [1usize, 100, 2000] {
            let wanted: Vec<PathBuf> = (0..count)
                .map(|d| PathBuf::from(format!(r"C:\dir{:04}", d * 2 % 4000)))
                .collect();
            let t = std::time::Instant::now();
            let got = index.children_of(&wanted, &AtomicBool::new(false));
            println!(
                "children_of {count} folders in {} items: {:?} ({} children)",
                index.len(),
                t.elapsed(),
                got.iter().map(|(_, c)| c.len()).sum::<usize>()
            );
        }
    }

    /// Folding 100k changes into a 4M-item index, what replaces a full rebuild when the overlay
    /// fills up (`cargo test --release -p arke-core -- --ignored --nocapture merge_speed`).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn merge_speed() {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        let mut dirs = Vec::new();
        for d in 0..4000u32 {
            dirs.push(
                index
                    .push(root, &format!("dir{d:04}"), FLAG_DIR, 0, 0)
                    .unwrap(),
            );
        }
        for i in 0..4_000_000u32 {
            index.push(
                dirs[(i % 4000) as usize],
                &format!("file_{i:07}.txt"),
                0,
                1,
                0,
            );
        }
        let mut overlay = Overlay::default();
        let seen = Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 7,
            modified: 0,
        };
        for i in 0..100_000u32 {
            let path = PathBuf::from(format!(r"C:\dir{:04}\file_{i:07}.txt", i % 4000));
            // Half changed in place, a quarter deleted, a quarter new.
            let seen = match i % 4 {
                0 | 1 => Some(seen),
                2 => None,
                _ => {
                    overlay.record(
                        PathBuf::from(format!(r"C:\dir{:04}\new_{i:07}.txt", i % 4000)),
                        Some(seen),
                    );
                    continue;
                }
            };
            overlay.record(path, seen);
        }
        let t = std::time::Instant::now();
        let merged = index
            .merged(&overlay, &BuildRules::default(), &AtomicBool::new(false))
            .unwrap();
        println!(
            "merged {} changes into {} items: {:?} ({} items after, {} unplaced)",
            overlay.len(),
            index.len(),
            t.elapsed(),
            merged.index.len(),
            merged.unplaced.len()
        );
    }

    /// Fast typing: four queries 2 ms apart, each on its own thread like the app's. Latency of
    /// the last one, with the earlier ones left running or cancelled (`cargo test --release -p
    /// arke-core -- --ignored --nocapture typing_burst_speed`).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn typing_burst_speed() {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        for i in 0..2_000_000u32 {
            let name = format!("{}_{i:07}.txt", ["report", "photo", "main"][i as usize % 3]);
            index.push(root + i / 1000, &name, 0, u64::from(i), 0);
        }
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        let texts = ["r", "rp", "rpr", "rprt"].map(q);
        for cancel in [false, true] {
            let mut last: Vec<Duration> = (0..21)
                .map(|_| {
                    let flags: Vec<AtomicBool> =
                        texts.iter().map(|_| AtomicBool::new(false)).collect();
                    std::thread::scope(|scope| {
                        let mut handles = Vec::new();
                        for (k, query) in texts.iter().enumerate() {
                            if cancel && k > 0 {
                                flags[k - 1].store(true, Ordering::Relaxed);
                            }
                            let flag = &flags[k];
                            let index = &index;
                            let started = std::time::Instant::now();
                            handles.push(scope.spawn(move || {
                                index.search(&Search {
                                    query,
                                    limit: 50,
                                    show_hidden: false,
                                    threads,
                                    within: None,
                                    collect_matched: false,
                                    cancel: Some(flag),
                                });
                                started.elapsed()
                            }));
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        handles.pop().unwrap().join().unwrap()
                    })
                })
                .collect();
            last.sort_unstable();
            println!(
                "typing burst, earlier queries {}: last query median {:>9.2?}",
                if cancel { "cancelled" } else { "left running" },
                last[last.len() / 2]
            );
        }
    }

    /// Cost of the final ranking (`crate::rank`) on top of a query over 1M items, with a full
    /// visit history (`cargo test --release -p arke-core -- --ignored --nocapture rank_speed`).
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn rank_speed() {
        use crate::frecency::Frecency;
        use crate::rank::{RankSignals, Stat, frecent_hits, merge};
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        // 1000 folders of 1000 files; many identical names, like README.md on a developer disk.
        let words = [
            "report",
            "photo",
            "readme",
            "main",
            "index",
            "季報告",
            "cargo",
            "notes",
        ];
        let mut dirs = Vec::new();
        for d in 0..1000u32 {
            dirs.push(
                index
                    .push(root, &format!("dir{d:04}"), FLAG_DIR, 0, 0)
                    .unwrap(),
            );
        }
        for i in 0..1_000_000u32 {
            let w = words[i as usize % words.len()];
            let name = if i % 7 == 0 {
                format!("{w}.md")
            } else {
                format!("{w}_{i:07}.txt")
            };
            index.push(
                dirs[(i / 1000) as usize],
                &name,
                0,
                u64::from(i),
                1_700_000_000 + i,
            );
        }
        let now = 1_800_000_000;
        let mut history = Frecency::default();
        for i in 0..crate::frecency::MAX_ITEMS as u32 {
            let w = words[i as usize % words.len()];
            history.record(
                Path::new(&format!(r"C:\dir{:04}\{w}.md", i % 1000)),
                false,
                now + u64::from(i) * 60,
            );
        }
        let snapshot = Arc::new(history.snapshot(now + 86_400));
        let signals = RankSignals::new(
            Some(Arc::clone(&snapshot)),
            Some(Path::new(r"C:\Users\me")),
            &[PathBuf::from(r"C:\Windows")],
        );
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        let stat = |_: &Path| {
            Some(Stat {
                is_dir: false,
                size: 1,
                modified: None,
                hidden: false,
            })
        };
        for text in [
            "readme",
            "rprt",
            "季報",
            "main_00012",
            "notes ext:md",
            "zzzz",
        ] {
            let query = q(text);
            let mut search = Duration::MAX;
            let mut ranked = Duration::MAX;
            let mut out = Vec::new();
            for _ in 0..5 {
                let t = std::time::Instant::now();
                let hits = index.find(&query, 1000, false, threads);
                search = search.min(t.elapsed());
                let t = std::time::Instant::now();
                let extra = frecent_hits(&snapshot, &query, false, 32, |_| true, stat);
                out = merge(hits, extra, &query, &signals, 1000);
                ranked = ranked.min(t.elapsed());
            }
            println!(
                "{text:>14}: {:>4} hits, search {search:>9.2?}, rank {ranked:>9.2?}  {}",
                out.len(),
                out.first().map_or_default(|h| h.path.display().to_string())
            );
        }
    }

    /// Real disk (lists directories only, opens no files): `cargo test --release -p arke-core --
    /// --ignored --nocapture real_drive_index`
    #[test]
    #[ignore = "benchmark; run manually (walks the whole local drive)"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn real_drive_index() {
        let roots: Vec<PathBuf> = std::env::var("ARKE_INDEX_ROOTS")
            .unwrap_or_else(|_| r"C:\".into())
            .split(';')
            .map(PathBuf::from)
            .collect();
        let threads = 8;
        let t = std::time::Instant::now();
        let index = Index::build(
            &crate::fs::RealFs,
            &roots,
            threads,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        println!(
            "build {roots:?}: {} items, {:.1} s, {:.0} MB (names {:.0} MB)",
            index.len(),
            t.elapsed().as_secs_f32(),
            index.heap_bytes() as f64 / 1e6,
            index.names.len() as f64 / 1e6
        );
        let mut bytes = Vec::new();
        let t = std::time::Instant::now();
        index.write_to(&mut bytes).unwrap();
        let back = Index::read_from(&mut bytes.as_slice()).unwrap();
        println!(
            "save+load: {:.0} MB, {:?} ({} items)",
            bytes.len() as f64 / 1e6,
            t.elapsed(),
            back.len()
        );
        let cpus = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        for text in [
            "cargo.toml",
            "rprt",
            "notepad",
            r"system32\drivers\etc",
            "zzzzqq",
            "ext:pdf size:>10mb",
            "dm:7d",
            "c",
            "ca",
            // Non-ASCII query path.
            "季報",
        ] {
            // Take the best of several runs (the first is affected by caching).
            let mut best = Duration::MAX;
            let mut hits = Vec::new();
            for _ in 0..5 {
                let t = std::time::Instant::now();
                hits = index.find(&q(text), 50, false, cpus);
                best = best.min(t.elapsed());
            }
            println!(
                "{text:>24}: {:>2} hits, {:>8.2?}  {}",
                hits.len(),
                best,
                hits.first()
                    .map_or_default(|h| h.path.display().to_string())
            );
        }
        // Narrow while typing: c -> ca -> car -> carg -> cargo.
        let mut within: Option<Vec<u32>> = None;
        for text in ["c", "ca", "car", "carg", "cargo"] {
            let narrowable = text.len() >= 3;
            let t = std::time::Instant::now();
            let query = q(text);
            let result = index.search(&Search {
                query: &query,
                limit: 50,
                show_hidden: false,
                threads: cpus,
                within: within.as_deref(),
                collect_matched: narrowable,
                cancel: None,
            });
            println!(
                "{text:>24}: {:>8.2?}  narrowed to {}",
                t.elapsed(),
                result.matched.as_ref().map_or(0, Vec::len)
            );
            within = result.matched;
        }
    }
}
