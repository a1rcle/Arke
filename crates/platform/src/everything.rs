// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Everything search backend types (Windows: `windows/everything.rs`).

use std::path::PathBuf;
use std::time::SystemTime;

/// Everything sort mode: date modified descending.
pub const EVERYTHING_SORT_DATE_MODIFIED_DESCENDING: u32 = 14;
/// Everything sort mode: run count descending.
pub const EVERYTHING_SORT_RUN_COUNT_DESCENDING: u32 = 20;

/// High-level availability state of the Everything search backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EverythingState {
    /// Not probed yet or disabled.
    #[default]
    Idle,
    /// Starting `Everything.exe -startup` or waiting for its database to finish loading.
    Starting,
    /// Connected to a running Everything instance whose database is loaded.
    Ready,
    /// `Everything64.dll` could not be found or loaded.
    DllMissing,
    /// `Everything.exe` is not running and could not be found on the machine.
    NotInstalled,
    /// `Everything.exe` was found, but failed to start or its IPC did not become ready in time.
    NotRunning,
}

/// One raw item returned by Everything.
#[derive(Clone, Debug)]
pub struct EverythingItem {
    /// Full filesystem path reported by Everything.
    pub path: PathBuf,
    /// Whether the matched entry is a folder.
    pub is_dir: bool,
    /// File size in bytes (`0` for folders or when unavailable).
    pub size: u64,
    /// Last modified timestamp, when available.
    pub modified: Option<SystemTime>,
    /// Whether the Windows `FILE_ATTRIBUTE_HIDDEN` attribute is set.
    pub hidden: bool,
    /// Raw Win32 file attributes (`0` when unavailable).
    pub attributes: u32,
}

/// Output of an Everything query.
#[derive(Clone, Debug, Default)]
pub struct EverythingOutput {
    /// Matched items in Everything's returned order.
    pub items: Vec<EverythingItem>,
}

/// Error returned when an Everything query could not be executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryError {
    /// `Everything64.dll` could not be found or loaded.
    DllMissing,
    /// Everything IPC is not reachable (client not running).
    IpcNotRunning,
    /// Everything is running, but its database is still loading.
    DbLoading,
    /// Everything SDK returned a non-IPC error code.
    Sdk(u32),
}
