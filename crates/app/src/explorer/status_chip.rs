//! The status row (#528): the folder's item count and, with a selection, how many are selected
//! and their size, in a thin row along the bottom of each pane's paper, like File Explorer's
//! status bar. It used to be in the pane row, where it took room from the path bar.
//!
//! - A row of its own under the list (and the preview pane beside it), so it never covers a row:
//!   the list ends above it. Each pane of a split tab has its own; it doesn't reach the sidebar.
//! - Quiet: small subtle text on the paper itself, starting where the Name column does, nothing
//!   on the right. Only spacing sets it off from the list: a hairline sat right under the list's
//!   sideways scrollbar and looked cramped, in a split pane most of all. It has no background, so
//!   the paper's rounded bottom corners stay as they are.
//! - The size is what the selection's totals already know (`selection_totals.rs`): files, and
//!   folders once their size has been computed; nothing is computed for it.
//! - Settings › Files and folders hides it and the list takes the room. Screen readers still find
//!   the counts then, in a status line of no size.

use arke_core::format::{format_count, format_size};
use gpui::{AnyElement, App, div, prelude::*};
use rust_i18n::t;

use super::Explorer;
use crate::a11y::A11yExt as _;
use crate::theme;

impl Explorer {
    /// What the row says: the folder's or the search's info ("6 items"), and with a selection
    /// "1 selected · 12 B". `None` where no list is shown for it to count (a folder that failed to
    /// open, an empty disc).
    fn status_texts(&self, cx: &App) -> Option<(String, Option<String>)> {
        let blank_disc =
            self.blank_disc.is_some() && self.view().is_none_or(|entries| entries.is_empty());
        if self.failed.is_some() || blank_disc {
            return None;
        }
        let info = self.info_parts(cx).join(" · ");
        let selection = self.chip_selection_text();
        (!info.is_empty() || selection.is_some()).then_some((info, selection))
    }

    /// "3 selected · 1.2 MB": the size as far as the selection's totals know it (folders count
    /// once their size is known). In search results only the count, once something is selected
    /// (until then the hit under the cursor only stands in for a selection).
    fn chip_selection_text(&self) -> Option<String> {
        let count = if self.search.mode {
            if !self.search_pick.picked {
                return None;
            }
            self.search_selected_count()
        } else {
            self.selection.len()
        };
        if count == 0 {
            return None;
        }
        let mut text = t!("sel.count", count = format_count(count)).into_owned();
        if let Some(size) = self.selected_size().filter(|_| !self.search.mode) {
            text.push_str(" · ");
            text.push_str(&format_size(size));
        }
        Some(text)
    }

    /// The status row along the bottom of the paper, under the list. Always drawn while the
    /// setting is on and a list is shown, also while it has nothing to say yet, so the list
    /// doesn't change height as a folder loads. With the setting off, only a status line for
    /// screen readers.
    pub(super) fn render_status_row(&self, cx: &App) -> Option<AnyElement> {
        let texts = self.status_texts(cx);
        let spoken = crate::a11y::active()
            .then(|| {
                texts
                    .as_ref()
                    .map(|(info, selection)| join(info, selection.as_deref(), ", "))
            })
            .flatten();
        if !self.display.status_chip {
            let spoken = spoken?;
            return Some(
                div()
                    .id("status-row-a11y")
                    .a11y(gpui::Role::Status, spoken)
                    .absolute()
                    .size_0()
                    .into_any_element(),
            );
        }
        if self.failed.is_some() {
            return None;
        }
        let (info, selection) = texts.unwrap_or_default();
        Some(
            div()
                .id("status-row")
                .debug_selector(|| "status-row".to_owned())
                .a11y_lazy(gpui::Role::Status, move || spoken.unwrap_or_default())
                .flex_none()
                .h(theme::s_24())
                .flex()
                .items_center()
                .gap(theme::s_16())
                // Where the Name column starts (the list's inset and the row's padding).
                .pl(theme::list_inset() + super::layout::row_pad_l())
                .pr(theme::s_16())
                .overflow_hidden()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .when(!info.is_empty(), |d| {
                    d.child(
                        div()
                            .debug_selector(|| "status-row-info".to_owned())
                            .min_w_0()
                            .truncate()
                            .child(info),
                    )
                })
                .children(selection.map(|selection| {
                    div()
                        .debug_selector(|| "status-row-selection".to_owned())
                        .flex_none()
                        .child(selection)
                }))
                .into_any_element(),
        )
    }

    /// Tests: the row's text as drawn, or `None` where none is drawn.
    #[cfg(test)]
    pub(crate) fn status_chip_text_for_test(&self, cx: &App) -> Option<String> {
        if !self.display.status_chip {
            return None;
        }
        let (info, selection) = self.status_texts(cx)?;
        Some(join(&info, selection.as_deref(), " · "))
    }
}

/// The info and the selection's text on one line, `sep` between them.
fn join(info: &str, selection: Option<&str>, sep: &str) -> String {
    match selection {
        Some(selection) if !info.is_empty() => format!("{info}{sep}{selection}"),
        Some(selection) => selection.to_owned(),
        None => info.to_owned(),
    }
}
