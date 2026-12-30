// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Automatic file dialog jump facade (Windows: `platform/windows/dialog_jump.rs`).

#[cfg(windows)]
pub(crate) use super::windows::dialog_jump::Watcher;
