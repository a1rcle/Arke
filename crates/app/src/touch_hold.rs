//! Touch screens: press and hold, then the finger works like the mouse (#378).
//!
//! The Windows platform reports a finger as touch, not as a mouse (see `third_party/README.md`),
//! and GPUI turns touches into gestures: a tap is a click, and a drag scrolls whatever is under
//! it, gliding on after a flick. That leaves out what only a press and move did: dragging files,
//! tabs and dividers, drawing a marquee. As in File Explorer, those take a press and hold first.
//!
//! The hold is claimed here, for the whole window, and replayed as a left press where the finger
//! went down. Moving the finger afterwards moves that press, so everything that follows a mouse
//! drag works unchanged. Lifting the finger without having moved is a right click instead, the
//! context menu, as Windows' own press and hold.
//!
//! While a hold drives the press, a drag isn't handed to Windows drag and drop when it leaves the
//! window ([`TouchPress`]): Windows' drag loop reads the mouse button, which a finger doesn't hold.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, DispatchPhase, IntoElement, LongPressEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, Styled, TouchPhase, Window, canvas,
};

/// A press and hold the window turned into a left press.
#[derive(Clone, Default)]
pub(crate) struct TouchHold(Rc<Cell<Option<Hold>>>);

#[derive(Clone, Copy)]
struct Hold {
    start: Point<Pixels>,
    /// The finger moved past the drag threshold: lifting it releases the press (a drop) instead
    /// of opening the context menu.
    moved: bool,
}

/// The current left press comes from a held finger, not the mouse.
pub(crate) struct TouchPress;

impl gpui::Global for TouchPress {}

impl TouchHold {
    /// The window-wide listener that claims presses and holds. It listens in the capture phase,
    /// so it claims a hold before an element's tooltip (which shows on a hold) can.
    pub(crate) fn watch(&self) -> AnyElement {
        let hold = Rc::clone(&self.0);
        canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let hold = Rc::clone(&hold);
                window.on_mouse_event(move |e: &LongPressEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        on_long_press(&hold, e, window, cx);
                    }
                });
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }
}

/// One step of a press and hold. GPUI's mouse listeners aren't available while it dispatches an
/// event, so the replayed mouse events go out after this one (`Window::defer`).
fn on_long_press(hold: &Cell<Option<Hold>>, e: &LongPressEvent, window: &mut Window, cx: &mut App) {
    match e.phase {
        TouchPhase::Started => {
            // Claimed: GPUI sends the rest of this touch here, instead of scrolling or tapping.
            window.prevent_default();
            hold.set(Some(Hold {
                start: e.start_position,
                moved: false,
            }));
            cx.set_global(TouchPress);
            let at = e.start_position;
            window.defer(cx, move |window, cx| {
                press(MouseButton::Left, at, window, cx);
                window.refresh();
            });
        }
        TouchPhase::Moved => {
            let Some(mut current) = hold.get() else {
                return;
            };
            if past_threshold(e.position - current.start, cx) {
                current.moved = true;
                hold.set(Some(current));
            }
            let to = e.position;
            window.defer(cx, move |window, cx| {
                let modifiers = window.modifiers();
                let _ = window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: to,
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    }),
                    cx,
                );
            });
        }
        TouchPhase::Ended => {
            let Some(current) = hold.take() else {
                return;
            };
            let at = e.position;
            window.defer(cx, move |window, cx| {
                if current.moved {
                    release(MouseButton::Left, at, window, cx);
                } else {
                    // Held in place: the context menu, from a right click where the finger is.
                    crate::press_guard::cancel_press(MouseButton::Left, window, cx);
                    press(MouseButton::Right, at, window, cx);
                    // A real press and release are frames apart, and what the press set up is
                    // drawn in between (an item's menu opens on release, from a listener the
                    // press adds).
                    window.draw(cx).clear(cx);
                    release(MouseButton::Right, at, window, cx);
                }
                end_touch_press(cx);
                window.refresh();
            });
        }
        TouchPhase::Cancelled => {
            if hold.take().is_none() {
                return;
            }
            window.defer(cx, |window, cx| {
                crate::press_guard::cancel_press(MouseButton::Left, window, cx);
                end_touch_press(cx);
                window.refresh();
            });
        }
    }
}

/// Whether a finger `moved` this far from where it was held counts as a drag: the system's drag
/// rectangle, as for the mouse.
fn past_threshold(moved: Point<Pixels>, cx: &App) -> bool {
    let threshold = cx.drag_threshold();
    moved.x.abs() > threshold.width || moved.y.abs() > threshold.height
}

fn press(button: MouseButton, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let modifiers = window.modifiers();
    let _ = window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: at,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
}

fn release(button: MouseButton, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let modifiers = window.modifiers();
    let _ = window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: at,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
}

fn end_touch_press(cx: &mut App) {
    if cx.has_global::<TouchPress>() {
        cx.remove_global::<TouchPress>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, point, px};

    #[gpui::test]
    fn a_hold_counts_as_a_drag_past_the_system_threshold(cx: &mut TestAppContext) {
        cx.set_drag_threshold(gpui::size(px(4.), px(4.)));
        cx.update(|cx| {
            assert!(!past_threshold(point(px(4.), px(-4.)), cx));
            assert!(past_threshold(point(px(5.), px(0.)), cx));
            assert!(past_threshold(point(px(0.), px(-5.)), cx));
        });
    }
}
