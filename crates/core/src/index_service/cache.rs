//! The saved index files: loading the newer usable one, installing an index, and saving to the
//! file not mapped.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use super::{Rebuild, Shared, spawn};
use crate::index::{Index, IndexHeader};

impl Shared {
    /// Loads the saved index: picks the newer of `cache` and its alternate (see [`alt_path`]),
    /// mapped directly rather than copied into memory. The other one is deleted. Only the headers
    /// are read to choose; only the file used is validated (the older one only if the newer turns
    /// out damaged), and it is read ahead in the background ([`crate::index::Readahead::run`]).
    pub(super) fn load_cache(&self) {
        let Some(path) = &self.opts.cache else {
            return;
        };
        let fingerprint = self.rules().fingerprint();
        // Roots or the skip-build-dirs setting changed: the old index is unusable.
        let (candidates, mut missing) = usable_caches(path, |header| {
            header.roots == self.opts.roots
                && header.skipped_build_dirs == self.opts.skip_build_dirs
                && header.excluded_hash == fingerprint
        });
        let mut best: Option<(Index, PathBuf)> = None;
        for candidate in candidates {
            let init = &self.opts.thread_init;
            let opened = Index::open_with(&candidate, |ahead| {
                spawn("index-readahead", init, move || {
                    ahead.run();
                });
            });
            match opened {
                Ok(index) => {
                    best = Some((index, candidate));
                    break;
                }
                Err(err) => {
                    if missing == Rebuild::NoIndex {
                        missing = Rebuild::Unreadable;
                    }
                    log::info!(
                        "global search index unusable, rebuilding {}: {err}",
                        candidate.display()
                    );
                }
            }
        }
        let Some((index, from)) = best else {
            *self.no_index.lock() = missing;
            return;
        };
        log::info!("loaded index: {} items ({})", index.len(), from.display());
        for other in [path.clone(), alt_path(path)] {
            if other != from {
                let _ = std::fs::remove_file(&other);
            }
        }
        *self.cache_file.lock() = Some(from);
        *self.last_full_walk.lock() = std::fs::read_to_string(walked_path(path))
            .ok()
            .and_then(|s| s.trim().parse().ok());
        self.set_index(index);
    }

    /// Installs a loaded, built, refreshed or merged index, with the table of each folder's
    /// children that lets a search visit just a subtree (built here, on the service's thread, so
    /// no search waits for it).
    pub(super) fn set_index(&self, mut index: Index) {
        index.index_children();
        *self.index.write() = Some(Arc::new(index));
        (self.on_change)();
    }

    /// Writes `index` to the cache file not currently mapped and maps it instead (the in-memory
    /// copy can then go). Returns the index to use and the file it replaces.
    pub(super) fn save_and_map(&self, index: Index) -> (Index, Option<PathBuf>) {
        let mut index = index;
        let mut replaced = None;
        if let Some(path) = &self.opts.cache {
            // The currently mapped file can't be overwritten: write the other one and map that
            // instead (the in-memory copy can then be released).
            let current = self.cache_file.lock().clone();
            let target = if current.as_deref() == Some(path.as_path()) {
                alt_path(path)
            } else {
                path.clone()
            };
            match save(&target, &index) {
                Ok(()) => match Index::open(&target) {
                    Ok(mapped) if mapped.len() == index.len() => {
                        index = mapped;
                        replaced = self.cache_file.lock().replace(target);
                    }
                    Ok(_) => log::warn!("index file read back differently: {}", target.display()),
                    Err(err) => log::warn!("cannot reread index file {}: {err}", target.display()),
                },
                Err(err) => log::warn!("failed to save index file {}: {err}", target.display()),
            }
        }
        if index.heap_bytes() > 0 {
            // Not saved (or not read back): it stays in memory, so give back the room set aside.
            index.shrink_to_fit();
        }
        (index, replaced)
    }
}

/// When the saved index was last walked in full (not refreshed), in Unix seconds as text.
pub(super) fn walked_path(cache: &Path) -> PathBuf {
    cache.with_extension("walked")
}

/// Alternate save name (`index.bin` -> `index.alt.bin`). The mapped file can't be
/// overwritten, so saves alternate between the two names.
pub(super) fn alt_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map_or_default(|s| s.to_string_lossy().into_owned());
    let name = match path.extension() {
        Some(ext) => format!("{stem}.alt.{}", ext.to_string_lossy()),
        None => format!("{stem}.alt"),
    };
    path.with_file_name(name)
}

/// The saved files (`cache` and its alternate) whose header `fits` the current settings, newest
/// first (on a tie `cache` first), and why there's no usable one if none fits. Reads only each
/// file's header ([`Index::read_header`]), however big the files are.
pub(super) fn usable_caches(
    cache: &Path,
    fits: impl Fn(&IndexHeader) -> bool,
) -> (Vec<PathBuf>, Rebuild) {
    let mut usable: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut missing = Rebuild::NoIndex;
    for candidate in [cache.to_path_buf(), alt_path(cache)] {
        match Index::read_header(&candidate) {
            Ok(header) if fits(&header) => usable.push((header.built_at, candidate)),
            Ok(_) => missing = Rebuild::SettingsChanged,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                if missing == Rebuild::NoIndex {
                    missing = Rebuild::Unreadable;
                }
                log::info!(
                    "global search index unusable, rebuilding {}: {err}",
                    candidate.display()
                );
            }
        }
    }
    // Stable: equal times keep `cache` first.
    usable.sort_by_key(|(built_at, _)| std::cmp::Reverse(*built_at));
    (usable.into_iter().map(|(_, path)| path).collect(), missing)
}

/// Not flushed to disk like settings (`fs::replace_file`): the index is large and rebuilt when a
/// power loss leaves it unreadable (its magic check fails on load).
pub(super) fn save(path: &Path, index: &Index) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut w = io::BufWriter::new(std::fs::File::create(&tmp)?);
        index.write_to(&mut w)?;
        io::Write::flush(&mut w)?;
    }
    std::fs::rename(&tmp, path)
}
