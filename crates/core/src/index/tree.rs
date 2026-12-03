//! What the index holds below a folder: the children table, finding a folder's node, and the
//! items under it with the changes since the build applied.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    ATTR_HIDDEN, ATTR_RECALL_ON_DATA_ACCESS, FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_PRUNED, Index,
    IndexedTree, ItemSink, NO_PARENT, Node, Overlay, Seen, attrs_of, eq_ignore_case, is_cloud_file,
    is_skipped_dir, rel_components, to_system_time,
};
use crate::entry::{Entry, EntryKind};

/// Each folder's children, so a search visits just a folder's subtree instead of going over the
/// whole index (#563). Kept beside an installed index ([`Index::index_children`]), never saved:
/// a `u32` per item, a `u32` per folder that has children, and a bit and a half per item for
/// finding a folder's place.
#[derive(Debug, Default)]
pub(super) struct Children {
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

impl Index {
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

    /// Node of `dir` (any letter case), if the index has its contents. With the children table it
    /// goes down from the root by name; without, one pass over the nodes up to `dir`'s.
    pub(super) fn resolve(&self, dir: &Path, cancel: &AtomicBool) -> Option<u32> {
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
}
