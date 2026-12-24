//! Parsing the real terminal's input into crossterm-shaped events (SPEC §2.1 "Terminal input").
//!
//! Used on Windows, where `wi` reads the console's VT input itself (crossterm reads console
//! records there and never reports a paste). Plain code with no platform calls, so its tests run
//! everywhere.
//!
//! Input comes as UTF-16 units (the characters of console key-down records), raw key records
//! (console records with no character: bare modifiers, releases) and ready-made events (resize,
//! focus). It is decoded in two layers:
//!
//! 1. **win32-input-mode**: `CSI Vk;Sc;Uc;Kd;Cs;Rc _` is one console key event, press or release,
//!    bare modifiers included. One with no virtual key (`Vk` 0) is text the terminal injected
//!    (paste markers, query replies): its character goes on to layer 2 as text, releases dropped.
//! 2. **VT text**: control bytes, `CSI` / `SS3` keys with modifiers, `ESC`-prefixed Alt keys,
//!    mouse reports (SGR `CSI < b;x;y M/m` and legacy X10 `CSI M bxy`) and bracketed paste
//!    (`CSI 200 ~` … `CSI 201 ~` becomes one [`Event::Paste`]). Key records are mapped by
//!    virtual key; inside a paste only their characters count (each line break as CR), and only
//!    text, not key records, can end it.
//!
//! An incomplete sequence (a lone `ESC`, a paste whose end marker never comes) is settled by the
//! caller calling [`Parser::expire`] once input has been quiet for [`Parser::timeout`].

use std::collections::VecDeque;
use std::time::Duration;

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEvent,
    MouseEventKind,
};

/// How long a lone `ESC` (or another unfinished sequence) waits for the rest before it counts as
/// typed. Only text sequences need it: in win32-input-mode the Esc key is unambiguous.
pub const ESC_TIMEOUT: Duration = Duration::from_millis(30);
/// How long a bracketed paste waits for its end marker before what arrived is delivered.
pub const PASTE_TIMEOUT: Duration = Duration::from_secs(1);

const ESC: u16 = 0x1b;
/// Longest escape sequence kept; longer ones are garbage and dropped.
const MAX_SEQ: usize = 64;
/// At most this many events for one record's repeat count.
const MAX_REPEAT: u16 = 32;
const PASTE_END: &str = "\x1b[201~";
const REPLACEMENT: char = '\u{FFFD}';

// Console `dwControlKeyState` flags.
const RIGHT_ALT_PRESSED: u32 = 0x01;
const LEFT_ALT_PRESSED: u32 = 0x02;
const RIGHT_CTRL_PRESSED: u32 = 0x04;
const LEFT_CTRL_PRESSED: u32 = 0x08;
const SHIFT_PRESSED: u32 = 0x10;
const ENHANCED_KEY: u32 = 0x100;

/// `VK_PACKET`: a character with no key behind it (IME, injected Unicode).
const VK_PACKET: u16 = 0xE7;

/// One console key event, as a console record or a win32-input-mode sequence carries it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyRecord {
    /// Virtual key code (`VK_*`); 0 for injected text.
    pub vk: u16,
    pub scan: u16,
    /// The UTF-16 unit the key produced, 0 for none.
    pub ch: u16,
    pub down: bool,
    /// `dwControlKeyState`.
    pub state: u32,
    pub repeat: u16,
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Ground,
    /// After `ESC`.
    Esc,
    /// After `ESC [`: parameter and intermediate bytes so far.
    Csi(String),
    /// After `ESC O`.
    Ss3,
    /// After `CSI M` (legacy X10 mouse): the three coded bytes so far.
    X10(Vec<u32>),
    /// Inside a bracketed paste: the text so far.
    Paste(String),
}

#[derive(Debug, Default)]
pub struct Parser {
    /// Layer 1: units of what may be a win32-input-mode sequence (`ESC`, `ESC [`, digits, `;`).
    held: Vec<u16>,
    /// A high surrogate waiting for its low half.
    high: Option<u16>,
    /// Layer 2.
    state: State,
    /// Inside a paste: the start of an end marker the terminal sent, held back from the text
    /// until it is known to be one.
    paste_end: String,
    /// The text being fed is a pasted character (a key press inside a paste), which never ends
    /// the paste.
    literal: bool,
    /// Modifier keys currently held, by [`modifier_bit`], to tell a press from autorepeat.
    mods_held: u8,
    out: VecDeque<Event>,
    win32_seen: bool,
    /// A key press has been decoded (from either encoding).
    press_seen: bool,
}

impl Parser {
    pub fn new() -> Parser {
        Parser::default()
    }

    /// The next decoded event, if any.
    pub fn next(&mut self) -> Option<Event> {
        self.out.pop_front()
    }

    pub fn has_event(&self) -> bool {
        !self.out.is_empty()
    }

    /// Whether any win32-input-mode sequence has arrived (the terminal honoured `CSI ? 9001 h`).
    pub fn win32_seen(&self) -> bool {
        self.win32_seen
    }

    /// Whether any key press has been decoded. One decoded while [`Parser::win32_seen`] is still
    /// false means the console ignored `CSI ? 9001 h` (the fallback, SPEC §2.1). Releases don't
    /// count: the release of the Enter key that started `wi` can arrive before the mode is on.
    pub fn press_seen(&self) -> bool {
        self.press_seen
    }

    /// One UTF-16 unit of input text.
    pub fn feed_unit(&mut self, u: u16) {
        if self.held.is_empty() {
            if u == ESC {
                self.held.push(u);
            } else {
                self.text(u);
            }
            return;
        }
        let in_params = self.held.len() >= 2;
        let param_unit = (u16::from(b'0')..=u16::from(b'9')).contains(&u) || u == u16::from(b';');
        if (!in_params && u == u16::from(b'['))
            || (in_params && param_unit && self.held.len() < MAX_SEQ)
        {
            self.held.push(u);
        } else if in_params && u == u16::from(b'_') {
            let held = std::mem::take(&mut self.held);
            match parse_win32(&held[2..]) {
                Some(record) => self.win32(record),
                None => {
                    for h in held {
                        self.text(h);
                    }
                    self.text(u);
                }
            }
        } else {
            // Not win32-input-mode after all: what was held is ordinary text.
            self.release_held();
            self.feed_unit(u);
        }
    }

    /// Feed a whole string (tests).
    #[cfg(test)]
    pub fn feed_str(&mut self, s: &str) {
        for u in s.encode_utf16() {
            self.feed_unit(u);
        }
    }

    /// A raw console key record that carries no text (a bare modifier, a release). It also ends
    /// any escape sequence in progress.
    pub fn feed_record(&mut self, record: KeyRecord) {
        self.release_held();
        self.key_record(record);
    }

    /// An event decoded elsewhere (resize, focus), kept in order with the rest.
    pub fn push(&mut self, event: Event) {
        self.out.push_back(event);
    }

    /// How long input may stay quiet before [`Parser::expire`] should settle what is pending, or
    /// `None` when nothing is.
    pub fn timeout(&self) -> Option<Duration> {
        if matches!(self.state, State::Paste(_)) {
            Some(PASTE_TIMEOUT)
        } else if !self.held.is_empty()
            || self.high.is_some()
            || !matches!(self.state, State::Ground)
        {
            Some(ESC_TIMEOUT)
        } else {
            None
        }
    }

    /// Input went quiet: a lone `ESC` is the Esc key, `ESC x` pieces are Alt keys, a paste that
    /// never ended is delivered as it is.
    pub fn expire(&mut self) {
        self.release_held();
        if self.high.take().is_some() {
            self.char_in(REPLACEMENT);
        }
        match std::mem::take(&mut self.state) {
            State::Paste(mut text) => {
                text.push_str(&std::mem::take(&mut self.paste_end));
                self.out.push_back(Event::Paste(text));
            }
            other => {
                self.state = other;
                self.settle();
            }
        }
    }

    fn release_held(&mut self) {
        for u in std::mem::take(&mut self.held) {
            self.text(u);
        }
    }

    /// A decoded win32-input-mode event.
    fn win32(&mut self, record: KeyRecord) {
        self.win32_seen = true;
        if record.vk == 0 || record.vk == VK_PACKET {
            if record.down && record.ch != 0 {
                for _ in 0..record.repeat.clamp(1, MAX_REPEAT) {
                    self.text(record.ch);
                }
            }
        } else {
            self.key_record(record);
        }
    }

    /// Layer 2 entry for text: join surrogate pairs.
    fn text(&mut self, u: u16) {
        match (self.high.take(), u) {
            (None, 0xD800..=0xDBFF) => self.high = Some(u),
            (Some(high), 0xDC00..=0xDFFF) => {
                let c = 0x10000 + ((u32::from(high - 0xD800) << 10) | u32::from(u - 0xDC00));
                self.char_in(char::from_u32(c).unwrap_or(REPLACEMENT));
            }
            (Some(_), _) => {
                self.char_in(REPLACEMENT);
                self.text(u);
            }
            (None, 0xDC00..=0xDFFF) => self.char_in(REPLACEMENT),
            (None, _) => self.char_in(char::from_u32(u32::from(u)).unwrap_or(REPLACEMENT)),
        }
    }

    fn char_in(&mut self, c: char) {
        match std::mem::take(&mut self.state) {
            State::Ground => {
                if c == '\x1b' {
                    self.state = State::Esc;
                } else {
                    self.key_char(c, false);
                }
            }
            State::Esc => match c {
                '[' => self.state = State::Csi(String::new()),
                'O' => self.state = State::Ss3,
                '\x1b' => {
                    self.emit(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
                    self.state = State::Esc;
                }
                c => self.key_char(c, true),
            },
            State::Csi(mut params) => {
                if ('\x20'..='\x3f').contains(&c) {
                    // Past the limit the sequence is garbage: keep consuming it, drop it at the end.
                    if params.len() < MAX_SEQ {
                        params.push(c);
                    }
                    self.state = State::Csi(params);
                } else if ('\x40'..='\x7e').contains(&c) {
                    if params.len() < MAX_SEQ {
                        self.csi(&params, c);
                    }
                } else {
                    // A broken sequence: drop it, and take this character afresh.
                    self.char_in(c);
                }
            }
            State::Ss3 => self.ss3(c),
            State::X10(mut coded) => {
                coded.push(c as u32);
                if let [b, x, y] = coded[..] {
                    let at = |v: u32| v.saturating_sub(32);
                    self.mouse(at(b), at(x), at(y), false);
                } else {
                    self.state = State::X10(coded);
                }
            }
            State::Paste(mut text) => {
                if self.literal {
                    text.push_str(&std::mem::take(&mut self.paste_end));
                    text.push(c);
                } else {
                    self.paste_end.push(c);
                    if self.paste_end == PASTE_END {
                        self.paste_end.clear();
                        self.out.push_back(Event::Paste(text));
                        return;
                    }
                    if !PASTE_END.starts_with(self.paste_end.as_str()) {
                        // Not the end marker after all: text, but an ESC may start the next one.
                        let held = std::mem::take(&mut self.paste_end);
                        text.push_str(&held[..held.len() - c.len_utf8()]);
                        if c == '\x1b' {
                            self.paste_end.push(c);
                        } else {
                            text.push(c);
                        }
                    }
                }
                self.state = State::Paste(text);
            }
        }
    }

    /// Settle a pending escape sequence as keys (input went quiet, or a key record arrived).
    fn settle(&mut self) {
        match std::mem::take(&mut self.state) {
            State::Esc => self.emit(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
            State::Ss3 => self.key_char('O', true),
            State::Csi(params) if params.is_empty() => self.key_char('[', true),
            State::Paste(text) => self.state = State::Paste(text),
            State::Csi(_) | State::X10(_) | State::Ground => {}
        }
    }

    /// A character outside any sequence, `ESC`-prefixed when `alt`.
    fn key_char(&mut self, c: char, alt: bool) {
        let ctrl = KeyModifiers::CONTROL;
        let (code, mut mods) = match c {
            '\r' => (KeyCode::Enter, KeyModifiers::NONE),
            '\t' => (KeyCode::Tab, KeyModifiers::NONE),
            '\x7f' => (KeyCode::Backspace, KeyModifiers::NONE),
            '\x08' => (KeyCode::Backspace, ctrl),
            '\x1b' => (KeyCode::Esc, KeyModifiers::NONE),
            '\0' => (KeyCode::Char(' '), ctrl),
            // `\n` included: Ctrl+J keeps its byte rather than becoming Enter.
            '\x01'..='\x1a' => (KeyCode::Char((b'a' + c as u8 - 1) as char), ctrl),
            '\x1c'..='\x1f' => (
                KeyCode::Char(['\\', ']', '^', '_'][c as usize - 0x1c]),
                ctrl,
            ),
            c if c.is_uppercase() => (KeyCode::Char(c), KeyModifiers::SHIFT),
            c => (KeyCode::Char(c), KeyModifiers::NONE),
        };
        if alt {
            mods |= KeyModifiers::ALT;
        }
        self.emit(code, mods, KeyEventKind::Press);
    }

    fn csi(&mut self, params: &str, fin: char) {
        // SGR mouse: `CSI < b;x;y M` (press, motion, wheel) or `m` (release).
        if let Some(sgr) = params.strip_prefix('<') {
            let nums: Vec<u32> = sgr.split(';').filter_map(|p| p.parse().ok()).collect();
            if let ([b, x, y], 'M' | 'm') = (&nums[..], fin) {
                self.mouse(*b, *x, *y, fin == 'm');
            }
            return;
        }
        // Legacy X10 mouse: `CSI M` and three coded bytes.
        if params.is_empty() && fin == 'M' {
            self.state = State::X10(Vec::new());
            return;
        }
        // Other private sequences (`CSI ? …`, `CSI > …`) are replies, not keys.
        if params.starts_with(['?', '>', '=']) {
            return;
        }
        let nums: Vec<u32> = params
            .split(';')
            .map(|p| p.split(':').next().unwrap_or("").parse().unwrap_or(0))
            .collect();
        let p = |i: usize| nums.get(i).copied().unwrap_or(0);
        let mods = modifier_param(p(1));
        let code = match fin {
            'A' => KeyCode::Up,
            'B' => KeyCode::Down,
            'C' => KeyCode::Right,
            'D' => KeyCode::Left,
            'H' => KeyCode::Home,
            'F' => KeyCode::End,
            'Z' => {
                self.emit(
                    KeyCode::BackTab,
                    mods | KeyModifiers::SHIFT,
                    KeyEventKind::Press,
                );
                return;
            }
            'P' => KeyCode::F(1),
            'Q' => KeyCode::F(2),
            'S' => KeyCode::F(4),
            // `CSI 1;<mod> R` is modified F3; anything else ending in `R` is a cursor report.
            'R' if nums.len() == 2 && p(0) == 1 && p(1) >= 2 => KeyCode::F(3),
            'I' if params.is_empty() => {
                self.out.push_back(Event::FocusGained);
                return;
            }
            'O' if params.is_empty() => {
                self.out.push_back(Event::FocusLost);
                return;
            }
            '~' => match p(0) {
                200 => {
                    self.paste_end.clear();
                    self.state = State::Paste(String::new());
                    return;
                }
                1 | 7 => KeyCode::Home,
                2 => KeyCode::Insert,
                3 => KeyCode::Delete,
                4 | 8 => KeyCode::End,
                5 => KeyCode::PageUp,
                6 => KeyCode::PageDown,
                n @ 11..=15 => KeyCode::F((n - 10) as u8),
                n @ 17..=21 => KeyCode::F((n - 11) as u8),
                n @ 23..=26 => KeyCode::F((n - 12) as u8),
                n @ 28..=29 => KeyCode::F((n - 13) as u8),
                n @ 31..=34 => KeyCode::F((n - 14) as u8),
                _ => return,
            },
            _ => return,
        };
        self.emit(code, mods, KeyEventKind::Press);
    }

    fn ss3(&mut self, c: char) {
        let code = match c {
            'A' => KeyCode::Up,
            'B' => KeyCode::Down,
            'C' => KeyCode::Right,
            'D' => KeyCode::Left,
            'H' => KeyCode::Home,
            'F' => KeyCode::End,
            'P' => KeyCode::F(1),
            'Q' => KeyCode::F(2),
            'R' => KeyCode::F(3),
            'S' => KeyCode::F(4),
            '\x1b' => {
                self.key_char('O', true);
                self.char_in(c);
                return;
            }
            _ => return,
        };
        self.emit(code, KeyModifiers::NONE, KeyEventKind::Press);
    }

    /// A console key event, from a raw record or a win32-input-mode sequence.
    fn key_record(&mut self, r: KeyRecord) {
        if matches!(self.state, State::Paste(_)) {
            // Pasted text in win32-input-mode arrives as key presses; only the text counts, and
            // it can't end the paste (only the terminal's own marker, injected text, does).
            if r.down && r.ch != 0 {
                // Each press is one line break: CRLF comes as one Enter (`\r`), LF as Ctrl+Enter
                // (`\n`). Both become CR, so a CRLF line followed by an LF one isn't read as one
                // CRLF later.
                let ch = if r.ch == u16::from(b'\n') {
                    u16::from(b'\r')
                } else {
                    r.ch
                };
                self.literal = true;
                for _ in 0..r.repeat.clamp(1, MAX_REPEAT) {
                    self.text(ch);
                }
                self.literal = false;
            }
            return;
        }
        // A key record ends any escape sequence in progress (`ESC` then the Esc key's release).
        self.settle();

        let mods = state_modifiers(r.state);
        let shift = r.state & SHIFT_PRESSED != 0;
        let enhanced = r.state & ENHANCED_KEY != 0;
        let code = match r.vk {
            0x10 | 0xA0 | 0xA1 => {
                KeyCode::Modifier(if r.vk == 0xA1 || (r.vk == 0x10 && r.scan == 0x36) {
                    ModifierKeyCode::RightShift
                } else {
                    ModifierKeyCode::LeftShift
                })
            }
            0x11 | 0xA2 | 0xA3 => {
                KeyCode::Modifier(if r.vk == 0xA3 || (r.vk == 0x11 && enhanced) {
                    ModifierKeyCode::RightControl
                } else {
                    ModifierKeyCode::LeftControl
                })
            }
            0x12 | 0xA4 | 0xA5 => {
                KeyCode::Modifier(if r.vk == 0xA5 || (r.vk == 0x12 && enhanced) {
                    ModifierKeyCode::RightAlt
                } else {
                    ModifierKeyCode::LeftAlt
                })
            }
            0x5B => KeyCode::Modifier(ModifierKeyCode::LeftSuper),
            0x5C => KeyCode::Modifier(ModifierKeyCode::RightSuper),
            0x08 => KeyCode::Backspace,
            0x09 if shift => KeyCode::BackTab,
            0x09 => KeyCode::Tab,
            0x0D => KeyCode::Enter,
            0x1B => KeyCode::Esc,
            0x21 => KeyCode::PageUp,
            0x22 => KeyCode::PageDown,
            0x23 => KeyCode::End,
            0x24 => KeyCode::Home,
            0x25 => KeyCode::Left,
            0x26 => KeyCode::Up,
            0x27 => KeyCode::Right,
            0x28 => KeyCode::Down,
            0x2D => KeyCode::Insert,
            0x2E => KeyCode::Delete,
            vk @ 0x70..=0x87 => KeyCode::F((vk - 0x6F) as u8),
            _ => match record_char(&r) {
                Some(c) => KeyCode::Char(c),
                None => return,
            },
        };

        if let KeyCode::Modifier(m) = code {
            let bit = modifier_bit(m);
            let kind = if !r.down {
                self.mods_held &= !bit;
                KeyEventKind::Release
            } else if self.mods_held & bit != 0 {
                KeyEventKind::Repeat
            } else {
                self.mods_held |= bit;
                KeyEventKind::Press
            };
            self.emit(code, mods, kind);
        } else if r.down {
            for _ in 0..r.repeat.clamp(1, MAX_REPEAT) {
                self.emit(code, mods, KeyEventKind::Press);
            }
        } else {
            self.emit(code, mods, KeyEventKind::Release);
        }
    }

    /// A mouse report: button code `b` (xterm), 1-based cell `x`, `y`; `release` for SGR `m`.
    fn mouse(&mut self, b: u32, x: u32, y: u32, release: bool) {
        let mut modifiers = KeyModifiers::NONE;
        if b & 4 != 0 {
            modifiers |= KeyModifiers::SHIFT;
        }
        if b & 8 != 0 {
            modifiers |= KeyModifiers::ALT;
        }
        if b & 16 != 0 {
            modifiers |= KeyModifiers::CONTROL;
        }
        let button = match b & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            _ => MouseButton::Right,
        };
        let kind = if b & 64 != 0 {
            match b & 3 {
                0 => MouseEventKind::ScrollUp,
                1 => MouseEventKind::ScrollDown,
                2 => MouseEventKind::ScrollLeft,
                _ => MouseEventKind::ScrollRight,
            }
        } else if b & 32 != 0 {
            if b & 3 == 3 {
                MouseEventKind::Moved
            } else {
                MouseEventKind::Drag(button)
            }
        } else if release {
            MouseEventKind::Up(button)
        } else if b & 3 == 3 {
            // X10 reports every release as button 3, without saying which.
            MouseEventKind::Up(MouseButton::Left)
        } else {
            MouseEventKind::Down(button)
        };
        let cell = |v: u32| u16::try_from(v.saturating_sub(1)).unwrap_or(u16::MAX);
        self.out.push_back(Event::Mouse(MouseEvent {
            kind,
            column: cell(x),
            row: cell(y),
            modifiers,
        }));
    }

    fn emit(&mut self, code: KeyCode, mods: KeyModifiers, kind: KeyEventKind) {
        self.press_seen |= kind == KeyEventKind::Press;
        self.out
            .push_back(Event::Key(KeyEvent::new_with_kind(code, mods, kind)));
    }
}

/// `CSI Vk;Sc;Uc;Kd;Cs;Rc _` parameters (the units between `CSI` and `_`). Missing fields take
/// the defaults (0, and 1 for the repeat count).
fn parse_win32(params: &[u16]) -> Option<KeyRecord> {
    let text = String::from_utf16(params).ok()?;
    let parts: Vec<&str> = text.split(';').collect();
    if parts.len() > 6 {
        return None;
    }
    let mut f = [0u32, 0, 0, 0, 0, 1];
    for (field, part) in f.iter_mut().zip(&parts) {
        if !part.is_empty() {
            *field = part.parse().ok()?;
        }
    }
    Some(KeyRecord {
        vk: u16::try_from(f[0]).ok()?,
        scan: u16::try_from(f[1]).ok()?,
        ch: u16::try_from(f[2]).ok()?,
        down: f[3] != 0,
        state: f[4],
        repeat: u16::try_from(f[5]).unwrap_or(u16::MAX),
    })
}

/// The character key a record stands for, as crossterm reports it: Ctrl+letter as the letter
/// (the record carries a control byte), AltGr symbols as typed.
fn record_char(r: &KeyRecord) -> Option<char> {
    let ctrl = r.state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
    let letter = (0x41..=0x5A)
        .contains(&r.vk)
        .then(|| char::from(r.vk as u8 + 32));
    match r.ch {
        0 => letter.or(match r.vk {
            0x20 => Some(' '),
            vk @ 0x30..=0x39 => Some(char::from(vk as u8)),
            _ => None,
        }),
        0x01..=0x1f | 0x7f if ctrl => letter.or(match r.ch {
            0x1b => Some('['),
            0x1c => Some('\\'),
            0x1d => Some(']'),
            0x1e => Some('^'),
            0x1f => Some('_'),
            _ => None,
        }),
        0xD800..=0xDFFF => None,
        ch => char::from_u32(u32::from(ch)),
    }
}

fn state_modifiers(state: u32) -> KeyModifiers {
    let mut m = KeyModifiers::NONE;
    if state & SHIFT_PRESSED != 0 {
        m |= KeyModifiers::SHIFT;
    }
    if state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0 {
        m |= KeyModifiers::CONTROL;
    }
    if state & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0 {
        m |= KeyModifiers::ALT;
    }
    m
}

/// The xterm modifier parameter (1 + Shift 1, Alt 2, Ctrl 4, Meta 8).
fn modifier_param(p: u32) -> KeyModifiers {
    let mut m = KeyModifiers::NONE;
    let Some(bits) = p.checked_sub(1) else {
        return m;
    };
    if bits & 1 != 0 {
        m |= KeyModifiers::SHIFT;
    }
    if bits & 2 != 0 {
        m |= KeyModifiers::ALT;
    }
    if bits & 4 != 0 {
        m |= KeyModifiers::CONTROL;
    }
    if bits & 8 != 0 {
        m |= KeyModifiers::META;
    }
    m
}

fn modifier_bit(m: ModifierKeyCode) -> u8 {
    match m {
        ModifierKeyCode::LeftShift => 1,
        ModifierKeyCode::RightShift => 2,
        ModifierKeyCode::LeftControl => 4,
        ModifierKeyCode::RightControl => 8,
        ModifierKeyCode::LeftAlt => 16,
        ModifierKeyCode::RightAlt => 32,
        ModifierKeyCode::LeftSuper => 64,
        ModifierKeyCode::RightSuper => 128,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    fn events(p: &mut Parser) -> Vec<Event> {
        std::iter::from_fn(|| p.next()).collect()
    }

    fn parse(s: &str) -> Vec<Event> {
        let mut p = Parser::new();
        p.feed_str(s);
        events(&mut p)
    }

    fn press(code: KeyCode, mods: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Press))
    }

    fn release(code: KeyCode, mods: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Release))
    }

    fn ch(c: char) -> Event {
        press(KeyCode::Char(c), NONE)
    }

    /// A win32-input-mode sequence.
    fn w32(vk: u16, sc: u16, uc: u16, down: bool, cs: u32) -> String {
        format!("\x1b[{vk};{sc};{uc};{};{cs};1_", u8::from(down))
    }

    /// Text injected by the terminal in win32-input-mode: a `Vk` 0 press and release per unit.
    fn w32_text(s: &str) -> String {
        s.encode_utf16()
            .map(|u| w32(0, 0, u, true, 0) + &w32(0, 0, u, false, 0))
            .collect()
    }

    #[test]
    fn printable_and_utf8_text() {
        assert_eq!(
            parse("aZé😀"),
            vec![ch('a'), press(KeyCode::Char('Z'), SHIFT), ch('é'), ch('😀')]
        );
    }

    #[test]
    fn control_keys() {
        assert_eq!(parse("\r"), vec![press(KeyCode::Enter, NONE)]);
        assert_eq!(parse("\t"), vec![press(KeyCode::Tab, NONE)]);
        assert_eq!(parse("\x7f"), vec![press(KeyCode::Backspace, NONE)]);
        assert_eq!(parse("\x08"), vec![press(KeyCode::Backspace, CTRL)]);
        assert_eq!(parse("\x03"), vec![press(KeyCode::Char('c'), CTRL)]);
        assert_eq!(parse("\n"), vec![press(KeyCode::Char('j'), CTRL)]);
        assert_eq!(parse("\0"), vec![press(KeyCode::Char(' '), CTRL)]);
        assert_eq!(parse("\x1c"), vec![press(KeyCode::Char('\\'), CTRL)]);
        assert_eq!(parse("\x1f"), vec![press(KeyCode::Char('_'), CTRL)]);
    }

    #[test]
    fn csi_and_ss3_keys_with_modifiers() {
        let cases: &[(&str, KeyCode, KeyModifiers)] = &[
            ("\x1b[A", KeyCode::Up, NONE),
            ("\x1b[1;5A", KeyCode::Up, CTRL),
            ("\x1b[1;2D", KeyCode::Left, SHIFT),
            ("\x1b[1;3C", KeyCode::Right, ALT),
            ("\x1b[1;8F", KeyCode::End, SHIFT | ALT | CTRL),
            ("\x1bOA", KeyCode::Up, NONE),
            ("\x1bOH", KeyCode::Home, NONE),
            ("\x1b[H", KeyCode::Home, NONE),
            ("\x1b[2~", KeyCode::Insert, NONE),
            ("\x1b[3~", KeyCode::Delete, NONE),
            ("\x1b[5;3~", KeyCode::PageUp, ALT),
            ("\x1b[6~", KeyCode::PageDown, NONE),
            ("\x1bOP", KeyCode::F(1), NONE),
            ("\x1bOS", KeyCode::F(4), NONE),
            ("\x1b[1;2Q", KeyCode::F(2), SHIFT),
            ("\x1b[1;5R", KeyCode::F(3), CTRL),
            ("\x1b[15~", KeyCode::F(5), NONE),
            ("\x1b[17~", KeyCode::F(6), NONE),
            ("\x1b[21~", KeyCode::F(10), NONE),
            ("\x1b[23~", KeyCode::F(11), NONE),
            ("\x1b[24;5~", KeyCode::F(12), CTRL),
            ("\x1b[Z", KeyCode::BackTab, SHIFT),
        ];
        for (input, code, mods) in cases {
            assert_eq!(parse(input), vec![press(*code, *mods)], "{input:?}");
        }
    }

    #[test]
    fn alt_keys_and_lone_escape() {
        assert_eq!(parse("\x1bx"), vec![press(KeyCode::Char('x'), ALT)]);
        assert_eq!(parse("\x1b\r"), vec![press(KeyCode::Enter, ALT)]);
        assert_eq!(parse("\x1b\x7f"), vec![press(KeyCode::Backspace, ALT)]);
        assert_eq!(
            parse("\x1b\x18"),
            vec![press(KeyCode::Char('x'), CTRL | ALT)]
        );

        // A lone ESC waits for the rest, then counts as the Esc key.
        let mut p = Parser::new();
        p.feed_str("\x1b");
        assert!(events(&mut p).is_empty());
        assert_eq!(p.timeout(), Some(ESC_TIMEOUT));
        p.expire();
        assert_eq!(events(&mut p), vec![press(KeyCode::Esc, NONE)]);
        assert_eq!(p.timeout(), None);

        // ESC ESC: two Esc keys once input goes quiet.
        p.feed_str("\x1b\x1b");
        p.expire();
        assert_eq!(
            events(&mut p),
            vec![press(KeyCode::Esc, NONE), press(KeyCode::Esc, NONE)]
        );
        // ESC ESC x: Esc, then Alt+x.
        p.feed_str("\x1b\x1bx");
        assert_eq!(
            events(&mut p),
            vec![press(KeyCode::Esc, NONE), press(KeyCode::Char('x'), ALT)]
        );

        // Alt+[ and Alt+O look like the start of a sequence until the timeout.
        p.feed_str("\x1b[");
        p.expire();
        assert_eq!(events(&mut p), vec![press(KeyCode::Char('['), ALT)]);
        p.feed_str("\x1bO");
        p.expire();
        assert_eq!(events(&mut p), vec![press(KeyCode::Char('O'), SHIFT | ALT)]);
    }

    #[test]
    fn a_key_record_ends_a_pending_escape() {
        // Plain VT input: the Esc key is `ESC`, then the raw release record.
        let mut p = Parser::new();
        p.feed_str("\x1b");
        p.feed_record(KeyRecord {
            vk: 0x1B,
            scan: 1,
            ch: 0x1b,
            down: false,
            ..Default::default()
        });
        assert_eq!(
            events(&mut p),
            vec![press(KeyCode::Esc, NONE), release(KeyCode::Esc, NONE)]
        );
    }

    #[test]
    fn raw_modifier_records() {
        let mut p = Parser::new();
        let ctrl = |down| KeyRecord {
            vk: 0x11,
            scan: 0x1d,
            down,
            state: if down { LEFT_CTRL_PRESSED } else { 0 },
            repeat: 1,
            ..Default::default()
        };
        p.feed_record(ctrl(true));
        p.feed_record(ctrl(true));
        p.feed_record(ctrl(false));
        let lctrl = KeyCode::Modifier(ModifierKeyCode::LeftControl);
        assert_eq!(
            events(&mut p),
            vec![
                press(lctrl, CTRL),
                Event::Key(KeyEvent::new_with_kind(lctrl, CTRL, KeyEventKind::Repeat)),
                release(lctrl, NONE),
            ]
        );
    }

    #[test]
    fn win32_press_release_and_bare_ctrl() {
        let input = [
            w32(0x41, 30, 'a' as u16, true, 0),
            w32(0x41, 30, 'a' as u16, false, 0),
            w32(0x11, 29, 0, true, LEFT_CTRL_PRESSED),
            w32(0x11, 29, 0, false, 0),
            w32(0x11, 29, 0, true, RIGHT_CTRL_PRESSED | ENHANCED_KEY),
            w32(0x10, 0x36, 0, true, SHIFT_PRESSED | RIGHT_CTRL_PRESSED),
        ]
        .concat();
        let mut p = Parser::new();
        p.feed_str(&input);
        assert!(p.win32_seen());
        assert_eq!(
            events(&mut p),
            vec![
                ch('a'),
                release(KeyCode::Char('a'), NONE),
                press(KeyCode::Modifier(ModifierKeyCode::LeftControl), CTRL),
                release(KeyCode::Modifier(ModifierKeyCode::LeftControl), NONE),
                press(KeyCode::Modifier(ModifierKeyCode::RightControl), CTRL),
                press(KeyCode::Modifier(ModifierKeyCode::RightShift), SHIFT | CTRL),
            ]
        );
        assert_eq!(p.timeout(), None);
    }

    /// What tells the fallback from win32-input-mode (double-tap Ctrl needs the latter): a key
    /// press decoded before any win32-input sequence. A stray release doesn't decide it.
    #[test]
    fn presses_and_win32_input_are_tracked() {
        let mut p = Parser::new();
        assert!(!p.press_seen() && !p.win32_seen());
        p.feed_record(KeyRecord {
            vk: 0x0D,
            scan: 0x1c,
            down: false,
            repeat: 1,
            ..Default::default()
        });
        assert!(!p.press_seen(), "the release of the Enter that started wi");
        p.feed_str("x");
        assert!(p.press_seen() && !p.win32_seen(), "the fallback");

        let mut p = Parser::new();
        p.feed_str(&w32(0x41, 30, 'a' as u16, true, 0));
        assert!(p.press_seen() && p.win32_seen());
    }

    #[test]
    fn win32_keys_as_conhost_sends_them() {
        // Recorded from conhost with `CSI ? 9001 h` (SPEC §2.1).
        let cases: &[(String, KeyCode, KeyModifiers)] = &[
            (w32(13, 28, 13, true, 0x10), KeyCode::Enter, SHIFT),
            (w32(13, 28, 10, true, 0x08), KeyCode::Enter, CTRL),
            (w32(13, 28, 13, true, 0x02), KeyCode::Enter, ALT),
            (w32(8, 14, 127, true, 0x08), KeyCode::Backspace, CTRL),
            // AltGr+Q on a German layout: Left Ctrl + Right Alt, '@'.
            (w32(81, 16, 64, true, 0x09), KeyCode::Char('@'), CTRL | ALT),
            (w32(88, 45, 24, true, 0x0a), KeyCode::Char('x'), CTRL | ALT),
            (w32(116, 63, 0, true, 0), KeyCode::F(5), NONE),
            (w32(38, 72, 0, true, 0x108), KeyCode::Up, CTRL),
            (w32(27, 1, 27, true, 0), KeyCode::Esc, NONE),
            (w32(32, 57, 0, true, 0x08), KeyCode::Char(' '), CTRL),
            (w32(9, 15, 9, true, 0x10), KeyCode::BackTab, SHIFT),
            (w32(9, 15, 9, true, 0x08), KeyCode::Tab, CTRL),
            (w32(88, 45, 120, true, 0x02), KeyCode::Char('x'), ALT),
            (w32(67, 46, 3, true, 0x08), KeyCode::Char('c'), CTRL),
            (w32(0xDB, 26, 0x1b, true, 0x08), KeyCode::Char('['), CTRL),
            (w32(36, 71, 0, true, 0x100), KeyCode::Home, NONE),
            (w32(50, 3, 0, true, 0x08), KeyCode::Char('2'), CTRL),
            (w32(222, 40, 228, true, 0), KeyCode::Char('ä'), NONE),
            (w32(65, 30, 65, true, 0x10), KeyCode::Char('A'), SHIFT),
        ];
        for (input, code, mods) in cases {
            assert_eq!(parse(input), vec![press(*code, *mods)], "{input:?}");
        }
        // The Esc key needs no timeout in win32-input-mode.
        let mut p = Parser::new();
        p.feed_str(&w32(27, 1, 27, true, 0));
        assert_eq!(p.timeout(), None);
    }

    #[test]
    fn win32_injected_text_is_text() {
        // A cursor position reply injected by the terminal is dropped; its text is VT.
        let mut p = Parser::new();
        p.feed_str(&(w32_text("\x1b[1;1R") + &w32_text("x")));
        assert_eq!(events(&mut p), vec![ch('x')]);
        // A surrogate pair as two `Vk` 0 events.
        assert_eq!(parse(&w32_text("😀")), vec![ch('😀')]);
    }

    #[test]
    fn bracketed_paste() {
        assert_eq!(
            parse("\x1b[200~line1\r\nline2\nline3\x1b[201~x"),
            vec![Event::Paste("line1\r\nline2\nline3".into()), ch('x')]
        );
        // Escapes inside a paste are text.
        assert_eq!(
            parse("\x1b[200~a\x1b[Ab\x1b\x1b[201~"),
            vec![Event::Paste("a\x1b[Ab\x1b".into())]
        );
        // A stray end marker is ignored.
        assert_eq!(parse("\x1b[201~y"), vec![ch('y')]);
    }

    #[test]
    fn paste_split_across_reads() {
        let input = "\x1b[200~one\r\ntwo 😀\x1b[201~";
        let units: Vec<u16> = input.encode_utf16().collect();
        for split in 0..=units.len() {
            let mut p = Parser::new();
            for &u in &units[..split] {
                p.feed_unit(u);
            }
            if split < units.len() {
                assert!(events(&mut p).is_empty(), "split at {split}");
            }
            for &u in &units[split..] {
                p.feed_unit(u);
            }
            assert_eq!(
                events(&mut p),
                vec![Event::Paste("one\r\ntwo 😀".into())],
                "split at {split}"
            );
        }
    }

    #[test]
    fn win32_paste_as_conhost_sends_it() {
        // `CSI ? 9001 h` and bracketed paste on: the markers come as injected text, the pasted
        // characters as key presses and releases (CRLF as one Enter, LF as Ctrl+Enter). The
        // clipboard held "p1\r\n\nP": each press is one line break, so both become CR and the
        // blank line survives.
        let input = [
            w32_text("\x1b[200~"),
            w32(80, 25, 'p' as u16, true, 0),
            w32(80, 25, 'p' as u16, false, 0),
            w32(49, 2, '1' as u16, true, 0),
            w32(13, 28, 13, true, 0),
            w32(13, 28, 13, false, 0),
            w32(17, 29, 0, true, 0x08),
            w32(13, 28, 10, true, 0x08),
            w32(13, 28, 10, false, 0x08),
            w32(17, 29, 0, false, 0),
            w32(16, 42, 0, true, 0x10),
            w32(80, 25, 'P' as u16, true, 0x10),
            w32(16, 42, 0, false, 0),
            w32_text("\x1b[201~"),
        ]
        .concat();
        assert_eq!(parse(&input), vec![Event::Paste("p1\r\rP".into())]);

        // And split anywhere.
        let units: Vec<u16> = input.encode_utf16().collect();
        for split in 0..=units.len() {
            let mut p = Parser::new();
            for &u in &units[..split] {
                p.feed_unit(u);
            }
            for &u in &units[split..] {
                p.feed_unit(u);
            }
            assert_eq!(events(&mut p), vec![Event::Paste("p1\r\rP".into())]);
        }
    }

    /// Key presses (with their virtual keys) spelling `s`, as conhost sends pasted text.
    fn w32_pasted(s: &str) -> String {
        s.encode_utf16()
            .map(|u| {
                let vk = match u {
                    0x1b => 0x1B,
                    0x30..=0x39 => u,
                    0x61..=0x7a => u - 0x20,
                    // `[` and `~` on a US layout.
                    0x5b => 0xDB,
                    _ => 0xC0,
                };
                w32(vk, 1, u, true, 0) + &w32(vk, 1, u, false, 0)
            })
            .collect()
    }

    #[test]
    fn win32_pasted_end_marker_is_text() {
        // The pasted text holds the end marker; only the terminal's (injected text) ends it.
        let input = [
            w32_text("\x1b[200~"),
            w32_pasted("a\x1b[201~b"),
            w32_text("\x1b[201~"),
            w32(0x43, 1, 'c' as u16, true, 0),
        ]
        .concat();
        assert_eq!(
            parse(&input),
            vec![Event::Paste("a\x1b[201~b".into()), ch('c')]
        );
        // Pasted characters that complete a marker the terminal started don't end it either.
        let input = [
            w32_text("\x1b[200~"),
            w32_text("\x1b[20"),
            w32_pasted("1~x"),
            w32_text("\x1b[201~"),
        ]
        .concat();
        assert_eq!(parse(&input), vec![Event::Paste("\x1b[201~x".into())]);
    }

    #[test]
    fn plain_paste_ends_at_the_first_end_marker() {
        // Plain VT input can't tell a pasted marker from the terminal's: the first one ends the
        // paste, as in any terminal program; the stray second one is dropped.
        assert_eq!(
            parse("\x1b[200~a\x1b[201~b\x1b[201~"),
            vec![Event::Paste("a".into()), ch('b')]
        );
        // A partial marker is text.
        assert_eq!(
            parse("\x1b[200~a\x1b[20x\x1b\x1b[201~"),
            vec![Event::Paste("a\x1b[20x\x1b".into())]
        );
        // And is delivered with the rest if the paste never ends.
        let mut p = Parser::new();
        p.feed_str("\x1b[200~ab\x1b[2");
        p.expire();
        assert_eq!(events(&mut p), vec![Event::Paste("ab\x1b[2".into())]);
    }

    #[test]
    fn plain_paste_with_raw_releases_inside() {
        // Plain VT input: raw release records arrive between the pasted characters.
        let mut p = Parser::new();
        p.feed_str("\x1b[200~ab");
        p.feed_record(KeyRecord {
            vk: 0x42,
            ch: 'b' as u16,
            ..Default::default()
        });
        p.feed_str("\rc\x1b[201~");
        assert_eq!(events(&mut p), vec![Event::Paste("ab\rc".into())]);
    }

    #[test]
    fn unterminated_paste_is_delivered_after_its_timeout() {
        let mut p = Parser::new();
        p.feed_str("\x1b[200~abc");
        assert!(events(&mut p).is_empty());
        assert_eq!(p.timeout(), Some(PASTE_TIMEOUT));
        p.expire();
        assert_eq!(events(&mut p), vec![Event::Paste("abc".into())]);
        p.feed_str("d");
        assert_eq!(events(&mut p), vec![ch('d')]);
    }

    #[test]
    fn garbage_does_not_stall() {
        let long = format!("\x1b[{}q", "9".repeat(500));
        let cases = [
            "\x1b[999999999999999999999;;;;;q",
            &long,
            "\x1b[?1;2c",
            "\x1b[<0;10M",
            "\x1b[<0;1;2;3M",
            "\x1b[1;1R",
            "\x1b[12;40R",
            "\x1b[1;2;3;4;5;6;7_",
            "\x1b[99999999;1;1;1;1;1_",
            "\x1bO~",
        ];
        for input in cases {
            assert_eq!(parse(&format!("{input}a")), vec![ch('a')], "{input:?}");
        }
        // A sequence broken by a control byte: the byte still counts.
        assert_eq!(parse("\x1b[1\x03"), vec![press(KeyCode::Char('c'), CTRL)]);
        // Lone surrogates become U+FFFD instead of vanishing or stalling.
        let mut p = Parser::new();
        p.feed_unit(0xDC00);
        p.feed_unit(0xD800);
        p.feed_unit(u16::from(b'a'));
        p.feed_unit(0xD800);
        p.expire();
        assert_eq!(
            events(&mut p),
            vec![ch(REPLACEMENT), ch(REPLACEMENT), ch('a'), ch(REPLACEMENT)]
        );
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        })
    }

    #[test]
    fn sgr_mouse() {
        use MouseButton::{Left, Right};
        use MouseEventKind::*;
        let cases: &[(&str, Event)] = &[
            ("\x1b[<0;5;3M", mouse(Down(Left), 4, 2, NONE)),
            ("\x1b[<0;5;3m", mouse(Up(Left), 4, 2, NONE)),
            ("\x1b[<2;1;1M", mouse(Down(Right), 0, 0, NONE)),
            ("\x1b[<32;6;3M", mouse(Drag(Left), 5, 2, NONE)),
            ("\x1b[<35;6;3M", mouse(Moved, 5, 2, NONE)),
            ("\x1b[<64;5;3M", mouse(ScrollUp, 4, 2, NONE)),
            ("\x1b[<65;7;3M", mouse(ScrollDown, 6, 2, NONE)),
            ("\x1b[<81;7;3M", mouse(ScrollDown, 6, 2, CTRL)),
            ("\x1b[<20;9;4M", mouse(Down(Left), 8, 3, SHIFT | CTRL)),
            ("\x1b[<8;300;200M", mouse(Down(Left), 299, 199, ALT)),
        ];
        for (input, event) in cases {
            assert_eq!(parse(input), vec![event.clone()], "{input:?}");
        }
        // In win32-input-mode the terminal's mouse reports arrive as injected text.
        assert_eq!(
            parse(&w32_text("\x1b[<65;7;3M")),
            vec![mouse(ScrollDown, 6, 2, NONE)]
        );
    }

    #[test]
    fn x10_mouse() {
        use MouseEventKind::*;
        // Coded as 32 + value: button 0 at (1,1); wheel down at (10,5); release.
        assert_eq!(
            parse("\x1b[M !!\x1b[Ma*%\x1b[M#!!"),
            vec![
                mouse(Down(MouseButton::Left), 0, 0, NONE),
                mouse(ScrollDown, 9, 4, NONE),
                mouse(Up(MouseButton::Left), 0, 0, NONE),
            ]
        );
    }

    #[test]
    fn pushed_events_keep_their_place() {
        let mut p = Parser::new();
        p.feed_str("a");
        p.push(Event::Resize(80, 24));
        p.feed_str("b");
        assert_eq!(
            events(&mut p),
            vec![ch('a'), Event::Resize(80, 24), ch('b')]
        );
    }
}
