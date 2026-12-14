use std::default::Default;

use x11rb::protocol::{Event, xproto};
use xim::{
    AHashMap, AttributeName, Client, ClientError, ClientHandler, InputStyle, InputStyleList, Point,
};

pub enum XimCallbackEvent {
    XimXEvent(x11rb::protocol::Event),
    /// Text being composed, with the caret in it (a UTF-16 offset) when the input method placed
    /// one.
    XimPreeditEvent(xproto::Window, String, Option<usize>),
    XimCommitEvent(xproto::Window, String),
}

/// The client side of an XIM connection: one input context, made for the window with the
/// keyboard and focused while a text field there has the keyboard.
///
/// An input context's client window can't change, so when the keyboard goes to another window
/// the context is destroyed and another one made for that window. Input methods such as Fcitx 5
/// only convert keys for a context that was given focus (`SetICFocus`), and place their
/// candidate window at its spot location.
pub struct XimHandler {
    pub im_id: u16,
    pub last_callback_event: Option<XimCallbackEvent>,
    /// Whether the input method is open (`im_id` names it) and its input styles are known.
    im_open: bool,
    /// The input style asked for, among those the input method offers.
    style: InputStyle,
    /// The input context and the window it was made for.
    ic: Option<(u16, xproto::Window)>,
    /// The window a `CreateIC` was sent for, until its reply comes.
    ic_pending: Option<xproto::Window>,
    /// Whether `SetICFocus` is the last focus request sent for `ic`.
    ic_focused: bool,
    /// The window with the keyboard.
    window: Option<xproto::Window>,
    /// Whether a text field in `window` has the keyboard, so the input context should have focus.
    text_input: bool,
    /// Where the input method puts its candidate window: under the caret of `window`'s text
    /// field, in the window's device pixels.
    spot: Option<Point>,
    /// The spot last sent for `ic`.
    sent_spot: Option<Point>,
    /// Text being composed, as the input method drew it (characters, as `PreeditDraw` counts).
    preedit: Vec<char>,
}

impl XimHandler {
    pub fn new() -> Self {
        Self {
            im_id: Default::default(),
            last_callback_event: None,
            im_open: false,
            style: InputStyle::PREEDIT_CALLBACKS,
            ic: None,
            ic_pending: None,
            ic_focused: false,
            window: None,
            text_input: false,
            spot: None,
            sent_spot: None,
            preedit: Vec::new(),
        }
    }

    /// Whether key events of `window` go to the input method: its input context has focus.
    pub fn forwards_keys_for(&self, window: xproto::Window) -> bool {
        self.ic_focused && self.ic.is_some_and(|(_, ic_window)| ic_window == window)
    }

    /// The input context key events go to.
    pub fn ic_id(&self) -> Option<u16> {
        self.ic.map(|(ic_id, _)| ic_id)
    }

    /// `window` has the keyboard. `text_input` says whether a text field in it has the keyboard
    /// (the input context gets focus then, and loses it otherwise) and `spot` where its caret is.
    pub fn focus_window<C: Client>(
        &mut self,
        client: &mut C,
        window: xproto::Window,
        text_input: bool,
        spot: Option<Point>,
    ) -> Result<(), ClientError> {
        if self.window != Some(window) {
            self.spot = None;
        }
        self.window = Some(window);
        self.text_input = text_input;
        if spot.is_some() {
            self.spot = spot;
        }
        self.sync(client)
    }

    /// `window` lost the keyboard: its input context loses focus.
    pub fn blur_window<C: Client>(
        &mut self,
        client: &mut C,
        window: xproto::Window,
    ) -> Result<(), ClientError> {
        if self.window == Some(window) {
            self.text_input = false;
        }
        self.sync(client)
    }

    /// Drops what the input method is composing.
    pub fn reset<C: Client>(&mut self, client: &mut C) -> Result<(), ClientError> {
        self.preedit.clear();
        match self.ic {
            Some((ic_id, _)) => client.reset_ic(self.im_id, ic_id),
            None => Ok(()),
        }
    }

    /// Brings the input context in line with the window and text field that have the keyboard.
    /// Waits while the input method isn't open or a context is being made: its reply syncs again.
    fn sync<C: Client>(&mut self, client: &mut C) -> Result<(), ClientError> {
        if !self.im_open || self.ic_pending.is_some() {
            return Ok(());
        }
        let wanted = self.window.filter(|_| self.text_input);
        match (self.ic, wanted) {
            (Some((ic_id, ic_window)), Some(window)) if ic_window == window => {
                if self.spot.is_some() && self.spot != self.sent_spot {
                    let attributes = self.ic_attributes(client, None);
                    client.set_ic_values(self.im_id, ic_id, attributes)?;
                    self.sent_spot = self.spot.clone();
                }
                if !self.ic_focused {
                    client.set_focus(self.im_id, ic_id)?;
                    self.ic_focused = true;
                }
            }
            (Some((ic_id, _)), Some(window)) => {
                if self.ic_focused {
                    client.unset_focus(self.im_id, ic_id)?;
                }
                self.ic = None;
                self.ic_focused = false;
                self.preedit.clear();
                client.destroy_ic(self.im_id, ic_id)?;
                self.create_ic(client, window)?;
            }
            (Some((ic_id, _)), None) => {
                if self.ic_focused {
                    client.unset_focus(self.im_id, ic_id)?;
                    self.ic_focused = false;
                }
            }
            (None, Some(window)) => self.create_ic(client, window)?,
            (None, None) => {}
        }
        Ok(())
    }

    fn create_ic<C: Client>(
        &mut self,
        client: &mut C,
        window: xproto::Window,
    ) -> Result<(), ClientError> {
        let attributes = self.ic_attributes(client, Some(window));
        client.create_ic(self.im_id, attributes)?;
        self.ic_pending = Some(window);
        self.sent_spot = self.spot.clone();
        Ok(())
    }

    /// The input context's attributes: its style and windows when it is made for `window`, and
    /// the spot location when there is one.
    fn ic_attributes<C: Client>(
        &self,
        client: &C,
        window: Option<xproto::Window>,
    ) -> Vec<xim::Attribute> {
        let mut builder = client.build_ic_attributes();
        if let Some(window) = window {
            builder = builder
                .push(AttributeName::InputStyle, self.style)
                .push(AttributeName::ClientWindow, window)
                .push(AttributeName::FocusWindow, window);
        }
        if let Some(spot) = self.spot.clone() {
            builder = builder.nested_list(AttributeName::PreeditAttributes, |list| {
                list.push(AttributeName::SpotLocation, spot);
            });
        }
        builder.build()
    }

    /// The window the input context was made for, where what it composes and commits goes.
    fn ic_window(&self) -> Option<xproto::Window> {
        self.ic.map(|(_, window)| window)
    }
}

/// The input style to ask for among those the input method `offered`: text being composed
/// drawn in the text field (on the spot) when it can, else drawn by the input method at the
/// caret (over the spot), else in the input method's own window. Without a list, on the spot.
fn pick_input_style(offered: &[InputStyle]) -> InputStyle {
    [
        InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING,
        InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NONE,
        InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NOTHING,
        InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NONE,
        InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_CALLBACKS,
        InputStyle::PREEDIT_NOTHING | InputStyle::STATUS_NOTHING,
        InputStyle::PREEDIT_NOTHING | InputStyle::STATUS_NONE,
    ]
    .into_iter()
    .find(|style| offered.contains(style))
    .unwrap_or(InputStyle::PREEDIT_CALLBACKS)
}

/// Applies a `PreeditDraw`: `text` replaces the `chg_len` characters of `preedit` from
/// `chg_first` on (both clamped to the text).
fn apply_preedit_draw(preedit: &mut Vec<char>, chg_first: i32, chg_len: i32, text: &str) {
    let start = usize::try_from(chg_first).unwrap_or(0).min(preedit.len());
    let end = start
        .saturating_add(usize::try_from(chg_len).unwrap_or(0))
        .min(preedit.len());
    preedit.splice(start..end, text.chars());
}

/// The UTF-16 offset of character `caret` in `text`; `None` when it is negative (no caret).
fn caret_utf16(text: &[char], caret: i32) -> Option<usize> {
    let caret = usize::try_from(caret).ok()?;
    Some(text.iter().take(caret).map(|c| c.len_utf16()).sum())
}

impl<C: Client<XEvent = xproto::KeyPressEvent>> ClientHandler<C> for XimHandler {
    fn handle_connect(&mut self, client: &mut C) -> Result<(), ClientError> {
        client.open("C")
    }

    fn handle_open(&mut self, client: &mut C, input_method_id: u16) -> Result<(), ClientError> {
        self.im_id = input_method_id;

        client.get_im_values(input_method_id, &[AttributeName::QueryInputStyle])
    }

    fn handle_get_im_values(
        &mut self,
        client: &mut C,
        _input_method_id: u16,
        attributes: AHashMap<AttributeName, Vec<u8>>,
    ) -> Result<(), ClientError> {
        let offered = attributes
            .get(&AttributeName::QueryInputStyle)
            .and_then(|value| xim::read::<InputStyleList>(value).ok())
            .map(|list| list.styles)
            .unwrap_or_default();
        self.style = pick_input_style(&offered);
        self.im_open = true;
        // The input context is made once a text field has the keyboard.
        self.sync(client)
    }

    fn handle_create_ic(
        &mut self,
        client: &mut C,
        _input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        if let Some(window) = self.ic_pending.take() {
            self.ic = Some((input_context_id, window));
            self.ic_focused = false;
            self.preedit.clear();
        }
        // Focus it, or make another one if the keyboard went to another window meanwhile.
        self.sync(client)
    }

    fn handle_commit(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        text: &str,
    ) -> Result<(), ClientError> {
        self.preedit.clear();
        if let Some(window) = self.ic_window() {
            self.last_callback_event =
                Some(XimCallbackEvent::XimCommitEvent(window, String::from(text)));
        }
        Ok(())
    }

    fn handle_forward_event(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        _flag: xim::ForwardEventFlag,
        xev: C::XEvent,
    ) -> Result<(), ClientError> {
        match xev.response_type {
            x11rb::protocol::xproto::KEY_PRESS_EVENT => {
                self.last_callback_event = Some(XimCallbackEvent::XimXEvent(Event::KeyPress(xev)));
            }
            x11rb::protocol::xproto::KEY_RELEASE_EVENT => {
                self.last_callback_event =
                    Some(XimCallbackEvent::XimXEvent(Event::KeyRelease(xev)));
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_close(&mut self, client: &mut C, _input_method_id: u16) -> Result<(), ClientError> {
        client.disconnect()
    }

    fn handle_preedit_start(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
    ) -> Result<(), ClientError> {
        self.preedit.clear();
        Ok(())
    }

    fn handle_preedit_draw(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        caret: i32,
        chg_first: i32,
        chg_len: i32,
        status: xim::PreeditDrawStatus,
        preedit_string: &str,
        _feedbacks: Vec<xim::Feedback>,
    ) -> Result<(), ClientError> {
        // XIMReverse: 1, XIMPrimary: 8, XIMTertiary: 32: selected text
        // XIMUnderline: 2, XIMSecondary: 16: underlined text
        // XIMHighlight: 4: normal text
        // XIMVisibleToForward: 64, XIMVisibleToBackward: 128, XIMVisibleCenter: 256: text align position
        // XIMPrimary, XIMHighlight, XIMSecondary, XIMTertiary are not specified,
        // but interchangeable as above
        // Currently there's no way to support these: the whole text is marked (underlined).
        let text = if status.contains(xim::PreeditDrawStatus::NO_STRING) {
            ""
        } else {
            preedit_string
        };
        // A draw changes part of the text: `chg_len` characters from `chg_first` on.
        apply_preedit_draw(&mut self.preedit, chg_first, chg_len, text);
        if let Some(window) = self.ic_window() {
            self.last_callback_event = Some(XimCallbackEvent::XimPreeditEvent(
                window,
                self.preedit.iter().collect(),
                caret_utf16(&self.preedit, caret),
            ));
        }
        Ok(())
    }

    fn handle_preedit_done(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
    ) -> Result<(), ClientError> {
        // The composition ended without the input method clearing its text: clear it here.
        if !self.preedit.is_empty() {
            self.preedit.clear();
            if let Some(window) = self.ic_window() {
                self.last_callback_event = Some(XimCallbackEvent::XimPreeditEvent(
                    window,
                    String::new(),
                    None,
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    #[test]
    fn preedit_draw_replaces_the_changed_characters() {
        let mut preedit = Vec::new();
        apply_preedit_draw(&mut preedit, 0, 0, "ni");
        assert_eq!(preedit, chars("ni"));
        apply_preedit_draw(&mut preedit, 0, 2, "\u{4f60}");
        assert_eq!(preedit, chars("\u{4f60}"));
        apply_preedit_draw(&mut preedit, 1, 0, "hao");
        assert_eq!(preedit, chars("\u{4f60}hao"));
        apply_preedit_draw(&mut preedit, 1, 3, "\u{597d}");
        assert_eq!(preedit, chars("\u{4f60}\u{597d}"));
        // Cleared.
        apply_preedit_draw(&mut preedit, 0, 2, "");
        assert!(preedit.is_empty());
    }

    #[test]
    fn preedit_draw_clamps_to_the_text() {
        let mut preedit = chars("ab");
        apply_preedit_draw(&mut preedit, 5, 9, "c");
        assert_eq!(preedit, chars("abc"));
        apply_preedit_draw(&mut preedit, -1, -1, "x");
        assert_eq!(preedit, chars("xabc"));
        apply_preedit_draw(&mut preedit, 1, 99, "");
        assert_eq!(preedit, chars("x"));
    }

    #[test]
    fn caret_counts_utf16_units() {
        let text = chars("a\u{4f60}\u{1F600}b");
        assert_eq!(caret_utf16(&text, 0), Some(0));
        assert_eq!(caret_utf16(&text, 2), Some(2));
        assert_eq!(caret_utf16(&text, 3), Some(4));
        assert_eq!(caret_utf16(&text, 9), Some(5));
        assert_eq!(caret_utf16(&text, -1), None);
    }

    #[test]
    fn on_the_spot_is_preferred() {
        let offered = [
            InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NOTHING,
            InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING,
            InputStyle::PREEDIT_NOTHING | InputStyle::STATUS_NOTHING,
        ];
        assert_eq!(
            pick_input_style(&offered),
            InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING
        );
        assert_eq!(
            pick_input_style(&offered[..1]),
            InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NOTHING
        );
        assert_eq!(pick_input_style(&[]), InputStyle::PREEDIT_CALLBACKS);
    }
}
