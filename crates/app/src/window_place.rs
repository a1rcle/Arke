//! Where a window opens and how big: the default and remembered sizes, and a saved window's
//! place on the screens there are now.

use gpui::{App, Bounds, WindowBounds, px, size};

use crate::{explorer, platform, settings};

/// Mica backdrop on Windows 11. Off when ARKE_THEME forces light or dark, since Mica follows the
/// system theme and a mismatch looks washed out. `ARKE_NO_MICA` disables it.
pub(crate) fn use_mica() -> bool {
    platform::sys::supports_mica()
        && std::env::var_os("ARKE_NO_MICA").is_none()
        && std::env::var_os("ARKE_THEME").is_none()
}

/// New window size: 75% of the usable screen (so large screens don't get a tiny window), clamped to
/// 1180×760 .. 2200×1400.
pub(crate) fn default_window_size(cx: &App) -> gpui::Size<gpui::Pixels> {
    let (min, max) = (size(px(1180.), px(760.)), size(px(2200.), px(1400.)));
    let Some(screen) = cx.primary_display().map(|d| d.visible_bounds().size) else {
        return min;
    };
    let fit = |want: gpui::Pixels, lo: gpui::Pixels, hi: gpui::Pixels, room: gpui::Pixels| {
        // Screens smaller than the minimum get 95% of the screen.
        (want.max(lo).min(hi)).min(room * 0.95)
    };
    size(
        fit(screen.width * 0.75, min.width, max.width, screen.width),
        fit(screen.height * 0.75, min.height, max.height, screen.height),
    )
}

/// The size a later window (not the first) opens at: the remembered window size, at most the
/// screen's usable area and at least the window minimum (unless the screen is smaller). The
/// position is not remembered; the window is centered.
fn remembered_size(
    place: settings::WindowPlace,
    usable: gpui::Size<gpui::Pixels>,
) -> gpui::Size<gpui::Pixels> {
    let fit = |want: f32, lo: f32, room: gpui::Pixels| px(want.max(lo)).min(room);
    size(
        fit(place.width, 720., usable.width),
        fit(place.height, 480., usable.height),
    )
}

/// Bounds for a window opened while another one exists: centered, in the remembered size
/// ([`remembered_size`]). `None` for the first window, or without a remembered size: the default
/// size.
pub(crate) fn later_window_bounds(
    first_window: bool,
    remembered: Option<settings::WindowPlace>,
    cx: &App,
) -> Option<WindowBounds> {
    if first_window {
        return None;
    }
    let usable = cx.primary_display()?.visible_bounds().size;
    let size = remembered_size(remembered?, usable);
    Some(WindowBounds::Windowed(Bounds::centered(None, size, cx)))
}

/// Where a saved window opens again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Restored {
    pub(crate) bounds: WindowBounds,
    /// The screen it goes on; `None` for the main one. Windows checks the bounds against this
    /// screen, and would put a window meant for another one at the main screen's default spot.
    pub(crate) display: Option<gpui::DisplayId>,
}

/// Last window position, on the screen that shows most of it.
pub(crate) fn restored_bounds(place: settings::WindowPlace, cx: &App) -> Option<Restored> {
    let screens: Vec<_> = cx.displays().iter().map(|d| (d.id(), d.bounds())).collect();
    let main = cx.primary_display().map(|d| d.bounds());
    place_on_screens(place, &screens, main)
}

/// [`restored_bounds`]: the screen showing most of the window, if at least a 240×120 patch of it
/// is still on one (so it never opens off-screen after unplugging a monitor). A maximized window
/// whose screen is gone is maximized on the main screen (`main`) instead; a window that wasn't
/// gets the default spot (`None`).
fn place_on_screens(
    place: settings::WindowPlace,
    screens: &[(gpui::DisplayId, Bounds<gpui::Pixels>)],
    main: Option<Bounds<gpui::Pixels>>,
) -> Option<Restored> {
    let bounds = Bounds::new(
        gpui::point(px(place.x), px(place.y)),
        size(px(place.width.max(720.)), px(place.height.max(480.))),
    );
    let shown = |screen: &Bounds<gpui::Pixels>| {
        let overlap = screen.intersect(&bounds);
        (overlap.size.width >= px(240.) && overlap.size.height >= px(120.))
            .then(|| f32::from(overlap.size.width) * f32::from(overlap.size.height))
    };
    let screen = screens
        .iter()
        .filter_map(|(id, screen)| Some((*id, shown(screen)?)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id);
    match screen {
        Some(id) => Some(Restored {
            bounds: if place.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            },
            display: Some(id),
        }),
        None if place.maximized => main.map(|main| {
            let size = bounds.size.min(&main.size);
            let origin = gpui::point(
                main.origin.x + (main.size.width - size.width) / 2.,
                main.origin.y + (main.size.height - size.height) / 2.,
            );
            Restored {
                bounds: WindowBounds::Maximized(Bounds::new(origin, size)),
                display: None,
            }
        }),
        None => None,
    }
}

/// Settings read only after the first window opened (a slow disk): it moves to where the window
/// it takes the tabs of was.
pub(crate) fn move_to_place(window: &mut gpui::Window, place: settings::WindowPlace, cx: &App) {
    let Some(restored) = restored_bounds(place, cx) else {
        return;
    };
    let bounds = restored.bounds.get_bounds();
    // gpui can resize a window but not move it.
    if let Some(hwnd) = explorer::Explorer::owner_from(window) {
        let screen = restored
            .display
            .and_then(|id| cx.find_display(id))
            .or_else(|| cx.primary_display());
        if let Some(screen) = screen {
            platform::sys::move_window(hwnd, u64::from(screen.id()), screen.bounds(), bounds);
        }
    }
    if matches!(restored.bounds, WindowBounds::Maximized(_)) && !window.is_maximized() {
        window.zoom_window();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(x: f32, y: f32, width: f32, height: f32) -> Bounds<gpui::Pixels> {
        Bounds::new(gpui::point(px(x), px(y)), size(px(width), px(height)))
    }

    fn place(x: f32, y: f32, maximized: bool) -> settings::WindowPlace {
        settings::WindowPlace {
            x,
            y,
            width: 1000.,
            height: 700.,
            maximized,
            other: serde_json::Map::new(),
        }
    }

    /// A window saved on the second screen opens there: gpui is told which screen, or Windows
    /// puts it at the main screen's default spot.
    #[test]
    fn a_window_comes_back_on_the_screen_it_was_on() {
        let main = screen(0., 0., 2560., 1440.);
        let second = screen(2560., 0., 1920., 1080.);
        let (one, two) = (gpui::DisplayId::new(1), gpui::DisplayId::new(2));
        let screens = [(one, main), (two, second)];
        let on_second = place_on_screens(place(2700., 100., false), &screens, Some(main)).unwrap();
        assert_eq!(on_second.display, Some(two));
        assert_eq!(
            on_second.bounds,
            WindowBounds::Windowed(screen(2700., 100., 1000., 700.))
        );
        let maximized = place_on_screens(place(2700., 100., true), &screens, Some(main)).unwrap();
        assert_eq!(maximized.display, Some(two));
        assert!(matches!(maximized.bounds, WindowBounds::Maximized(_)));
        // Across the edge: the screen that shows more of it.
        let across = place_on_screens(place(2200., 100., false), &screens, Some(main)).unwrap();
        assert_eq!(across.display, Some(two));
        let across = place_on_screens(place(1800., 100., false), &screens, Some(main)).unwrap();
        assert_eq!(across.display, Some(one));
    }

    /// The screen a window was on is gone: a window gets the default spot, a maximized one is
    /// maximized on the main screen.
    #[test]
    fn a_window_whose_screen_is_gone_falls_back_to_the_main_one() {
        let main = screen(0., 0., 2560., 1440.);
        let screens = [(gpui::DisplayId::new(1), main)];
        assert_eq!(
            place_on_screens(place(3000., 100., false), &screens, Some(main)),
            None
        );
        let maximized = place_on_screens(place(3000., 100., true), &screens, Some(main)).unwrap();
        assert_eq!(maximized.display, None);
        assert_eq!(
            maximized.bounds,
            WindowBounds::Maximized(screen(780., 370., 1000., 700.))
        );
        // Only a sliver left on a screen is as good as gone.
        assert_eq!(
            place_on_screens(place(2500., 100., false), &screens, Some(main)),
            None
        );
        // Small saved sizes grow to the window's minimum.
        let small = settings::WindowPlace {
            width: 100.,
            height: 100.,
            ..place(10., 10., false)
        };
        assert_eq!(
            place_on_screens(small, &screens, Some(main)).map(|r| r.bounds),
            Some(WindowBounds::Windowed(screen(10., 10., 720., 480.)))
        );
    }

    /// Later windows open at the remembered size, never larger than the usable screen and never
    /// below the window minimum.
    #[test]
    fn a_later_window_uses_the_remembered_size() {
        let usable = size(px(1920.), px(1040.));
        assert_eq!(
            remembered_size(place(50., 50., false), usable),
            size(px(1000.), px(700.))
        );
        let huge = settings::WindowPlace {
            width: 5000.,
            height: 3000.,
            ..place(0., 0., true)
        };
        assert_eq!(remembered_size(huge, usable), usable);
        let tiny = settings::WindowPlace {
            width: 100.,
            height: 100.,
            ..place(0., 0., false)
        };
        assert_eq!(
            remembered_size(tiny.clone(), usable),
            size(px(720.), px(480.))
        );
        // A screen smaller than the minimum wins over the minimum.
        assert_eq!(
            remembered_size(tiny, size(px(640.), px(400.))),
            size(px(640.), px(400.))
        );
    }
}
