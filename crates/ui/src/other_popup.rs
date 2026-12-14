//! Popups on systems Arke isn't ported to yet, so the UI crate builds there. A popup's window is
//! never found (`popup::hwnd_of` answers for Windows and X11 only), so nothing here is reached
//! but the monitors, which are unknown: popups stay inside the window that opened them.

use crate::popup::{Monitor, ScreenRect};

#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
pub(crate) const fn monitors() -> Vec<Monitor> {
    Vec::new()
}

pub(crate) const fn move_popup(_hwnd: isize, _frame: ScreenRect) {}

pub(crate) const fn pass_mouse_through(_hwnd: isize) {}

pub(crate) const fn set_hit_area(_hwnd: isize, _area: ScreenRect) {}
