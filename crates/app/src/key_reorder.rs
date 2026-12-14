//! Moving an item of a list that is reordered by dragging with the keyboard instead (#836), as
//! Windows 11's Quick Settings and Start pins do: Shift+Alt with an arrow moves it where the arrow
//! alone would take the keyboard (one place, or a row up or down in a grid), with Home or End to
//! the first or the last place. The keyboard stays on the item, and screen readers are told its
//! new place ("2 of 6").
//!
//! The lists bind these keys in their own key context ([`bind_keys`]) and move the item with the
//! code their drag saves the order with: Home's favorite cards and the sidebar's favorites
//! (`move_pin`), and the pinned commands in Settings › Context menu (`menuprefs.rs`).

use arke_core::format::format_count;
use gpui::{App, KeyBinding, actions};
use rust_i18n::t;

actions!(
    key_reorder,
    [
        /// Shift+Alt+Up (or Left where the items sit side by side): one place earlier.
        MoveEarlier,
        /// Shift+Alt+Down (or Right where the items sit side by side): one place later.
        MoveLater,
        /// Shift+Alt+Up in a grid: to the place in the row above that Up goes to.
        MoveAbove,
        /// Shift+Alt+Down in a grid: to the place in the row below that Down goes to.
        MoveBelow,
        /// Shift+Alt+Home: the first place.
        MoveFirst,
        /// Shift+Alt+End: the last place.
        MoveLast
    ]
);

/// How a list's items are laid out, which says where the arrows move one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layout {
    /// One column: Up and Down.
    Column,
    /// Side by side, walked one at a time by Up and Down too (the sidebar's tiles): all four
    /// arrows move one place.
    Tiles,
    /// Rows the arrows move between (Home's cards): Left and Right one place, Up and Down a row.
    Grid,
}

/// Binds the keys in `context`, laid out as `layout`.
pub(crate) fn bind_keys(cx: &mut App, context: &'static str, layout: Layout) {
    let ctx = Some(context);
    cx.bind_keys([
        KeyBinding::new("alt-shift-home", MoveFirst, ctx),
        KeyBinding::new("alt-shift-end", MoveLast, ctx),
    ]);
    if layout == Layout::Grid {
        cx.bind_keys([
            KeyBinding::new("alt-shift-up", MoveAbove, ctx),
            KeyBinding::new("alt-shift-down", MoveBelow, ctx),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("alt-shift-up", MoveEarlier, ctx),
            KeyBinding::new("alt-shift-down", MoveLater, ctx),
        ]);
    }
    if layout != Layout::Column {
        cx.bind_keys([
            KeyBinding::new("alt-shift-left", MoveEarlier, ctx),
            KeyBinding::new("alt-shift-right", MoveLater, ctx),
        ]);
    }
}

/// Where an item is moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyMove {
    Earlier,
    Later,
    /// A row up: the list finds the place (`target` takes it as one place earlier).
    Above,
    /// A row down: the list finds the place (`target` takes it as one place later).
    Below,
    First,
    Last,
}

impl From<&MoveEarlier> for KeyMove {
    fn from(_: &MoveEarlier) -> Self {
        Self::Earlier
    }
}

impl From<&MoveLater> for KeyMove {
    fn from(_: &MoveLater) -> Self {
        Self::Later
    }
}

impl From<&MoveAbove> for KeyMove {
    fn from(_: &MoveAbove) -> Self {
        Self::Above
    }
}

impl From<&MoveBelow> for KeyMove {
    fn from(_: &MoveBelow) -> Self {
        Self::Below
    }
}

impl From<&MoveFirst> for KeyMove {
    fn from(_: &MoveFirst) -> Self {
        Self::First
    }
}

impl From<&MoveLast> for KeyMove {
    fn from(_: &MoveLast) -> Self {
        Self::Last
    }
}

/// The place the item at `at` of `count` goes to; `None` when it stays where it is (already
/// first or last).
pub(crate) fn target(at: usize, count: usize, to: KeyMove) -> Option<usize> {
    let place = match to {
        KeyMove::Earlier | KeyMove::Above => at.checked_sub(1)?,
        KeyMove::Later | KeyMove::Below => at + 1,
        KeyMove::First => 0,
        KeyMove::Last => count.checked_sub(1)?,
    };
    (place < count && place != at).then_some(place)
}

/// What screen readers are told of the item's new place `at` (from 0) of `count`: "2 of 6".
pub(crate) fn position_text(at: usize, count: usize) -> String {
    t!(
        "a11y.position",
        position = format_count(at + 1),
        count = format_count(count)
    )
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_moves_one_place_or_to_an_end_and_stays_at_its_edges() {
        assert_eq!(target(2, 5, KeyMove::Earlier), Some(1));
        assert_eq!(target(2, 5, KeyMove::Later), Some(3));
        assert_eq!(target(2, 5, KeyMove::First), Some(0));
        assert_eq!(target(2, 5, KeyMove::Last), Some(4));
        assert_eq!(target(0, 5, KeyMove::Earlier), None, "already first");
        assert_eq!(target(0, 5, KeyMove::First), None);
        assert_eq!(target(4, 5, KeyMove::Later), None, "already last");
        assert_eq!(target(4, 5, KeyMove::Last), None);
        assert_eq!(target(0, 1, KeyMove::Later), None, "alone");
        assert_eq!(target(0, 0, KeyMove::Last), None);
    }

    #[test]
    fn the_place_is_told_from_one() {
        assert_eq!(
            position_text(1, 6),
            t!("a11y.position", position = "2", count = "6")
        );
    }
}
