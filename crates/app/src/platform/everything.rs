// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Everything search backend facade (Windows: `arke_platform::windows::everything`).

pub(crate) use arke_platform::everything::{
    EVERYTHING_SORT_DATE_MODIFIED_DESCENDING, EVERYTHING_SORT_RUN_COUNT_DESCENDING, EverythingState,
};

#[cfg(windows)]
pub(crate) use super::windows::everything::{
    ensure_service, execute_query, is_db_loaded, rebuild_db,
};
