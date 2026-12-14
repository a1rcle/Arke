//! Folder sizes summed from the index instead of walking the disk, with the overlay applied.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    FLAG_DIR, FLAG_LINK, FLAG_PRUNED, Index, NO_PARENT, Overlay, SKIPPED_UNKNOWN, SKIPPED_WORDS,
    eq_ignore_case, is_cloud_file, rel_components,
};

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
    ///
    /// [`SKIPPED_CLUSTER`]: super::SKIPPED_CLUSTER
    pub skipped: Vec<(PathBuf, crate::dirsize::Usage)>,
}

impl Index {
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
    /// in the second. A cloud file that isn't on this device takes no space on disk, as in a walk
    /// ([`crate::dirsize::file_on_disk`]). Same `None` and unindexed folders as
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
                        let cloud = is_cloud_file(flags);
                        count_indexed(&mut direct, self.name(node), self.size(i), cluster, cloud);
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
                    let (name, size) = (self.name(node), self.size(i));
                    count_indexed(&mut child.usage, name, size, cluster, is_cloud_file(flags));
                }
            }
        }
        overlay.add_files_under(dir, detail, &mut direct, &mut out);
        Some((direct, out))
    }

    /// The totals of skipped folder `id` (`skipped`), if the index has them.
    pub(super) fn skipped_usage(&self, id: u32) -> Option<crate::dirsize::Usage> {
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
}

impl Overlay {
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
                    count_indexed(direct, &rel[0], seen.size, cluster, seen.cloud);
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
                count_indexed(&mut child.usage, &name, seen.size, cluster, seen.cloud);
            }
        }
    }
}

/// Counts a file the index knows of (`name`, `size` bytes) into `usage`, as
/// [`crate::dirsize::count_file`] counts a listed one: a cloud file that isn't on this device
/// (`cloud`) takes no space on disk.
fn count_indexed(
    usage: &mut crate::dirsize::Usage,
    name: &str,
    size: u64,
    cluster: u64,
    cloud: bool,
) {
    let ext = name.rsplit_once('.').map_or_default(|(_, e)| e);
    let mut buf = [0; crate::filetype::EXT_MAX];
    let ext = crate::filetype::ext_lowercase(ext, &mut buf);
    usage.bytes += size;
    if !cloud {
        usage.on_disk += crate::dirsize::round_to_clusters(size, cluster);
    }
    usage.files += 1;
    usage.categories[crate::dirsize::Category::of_extension(ext).index()] += size;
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
