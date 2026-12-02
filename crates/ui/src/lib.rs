//! arke-ui: Arke's design system and the GPUI widgets built on it. The theme's tokens and colors,
//! the icons, motion, scrollbars, splitters, sliders, popups, the text input, the shared controls
//! (`components`) and the accessibility and keyboard helpers.
//!
//! Nothing here knows about folders, tabs or settings files: the app hands in what a widget needs
//! (the system's animation and scrollbar settings, the edit menu's labels in the user's language)
//! and listens to what it reports. Windows is called only to place popups on the right monitor
//! (`win_popup`).

// Tests may unwrap and panic.
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]

pub mod a11y;
pub mod assets;
pub mod components;
pub mod keynav;
pub mod motion;
pub mod popup;
pub mod press;
pub mod reorder;
pub mod scrollbar;
pub mod slider;
pub mod splitter;
pub mod text_input;
pub mod theme;
mod win_popup;
