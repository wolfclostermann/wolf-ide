//! Mouse helpers that don't depend on app state (SPEC §4.4 "Mouse"): screen-to-pane coordinates,
//! encoding mouse events for a program that asked for mouse reporting, and the arrow keys sent
//! for the wheel on an alternate screen.

use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use vt100::{MouseProtocolEncoding, MouseProtocolMode};

/// Lines scrolled per wheel notch.
pub const WHEEL_LINES: usize = 3;

/// A cell inside a pane, relative to its top-left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Cell {
    pub row: u16,
    pub col: u16,
}

/// `(column, row)` on the screen as a cell of `area`, if it lies inside.
pub fn relative(area: Rect, column: u16, row: u16) -> Option<Cell> {
    area.contains(Position::new(column, row)).then(|| Cell {
        row: row - area.y,
        col: column - area.x,
    })
}

/// `(column, row)` as a cell of `area`, moved onto its nearest edge if outside (a drag that
/// leaves the pane keeps selecting up to its border).
pub fn clamped(area: Rect, column: u16, row: u16) -> Cell {
    let clamp = |v: u16, start: u16, len: u16| v.clamp(start, start + len.max(1) - 1) - start;
    Cell {
        row: clamp(row, area.y, area.height),
        col: clamp(column, area.x, area.width),
    }
}

/// The bytes reporting `event` (its kind and modifiers; `at` is the pane-relative cell) to a
/// program in `mode` with `encoding`, or `None` if the mode doesn't report this kind of event
/// or the position can't be encoded.
pub fn encode(
    event: &MouseEvent,
    at: Cell,
    mode: MouseProtocolMode,
    encoding: MouseProtocolEncoding,
) -> Option<Vec<u8>> {
    use MouseEventKind::*;
    let reported = match (mode, event.kind) {
        (MouseProtocolMode::None, _) => false,
        (_, Down(_) | ScrollUp | ScrollDown | ScrollLeft | ScrollRight) => true,
        (MouseProtocolMode::Press, _) => false,
        (_, Up(_)) => true,
        (MouseProtocolMode::PressRelease, _) => false,
        (_, Drag(_)) => true,
        (MouseProtocolMode::ButtonMotion, _) => false,
        (MouseProtocolMode::AnyMotion, Moved) => true,
    };
    if !reported {
        return None;
    }

    let button_code = |b: MouseButton| match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    };
    let sgr = encoding == MouseProtocolEncoding::Sgr;
    let mut code: u32 = match event.kind {
        Down(b) => button_code(b),
        // Legacy encodings can't say which button was released.
        Up(b) if sgr => button_code(b),
        Up(_) => 3,
        Drag(b) => 32 + button_code(b),
        Moved => 32 + 3,
        ScrollUp => 64,
        ScrollDown => 65,
        ScrollLeft => 66,
        ScrollRight => 67,
    };
    // X10 mode reports no modifiers.
    if mode != MouseProtocolMode::Press {
        let m = event.modifiers;
        if m.contains(KeyModifiers::SHIFT) {
            code += 4;
        }
        if m.contains(KeyModifiers::ALT) {
            code += 8;
        }
        if m.contains(KeyModifiers::CONTROL) {
            code += 16;
        }
    }

    let x = u32::from(at.col) + 1;
    let y = u32::from(at.row) + 1;
    match encoding {
        MouseProtocolEncoding::Sgr => {
            let end = if matches!(event.kind, Up(_)) {
                'm'
            } else {
                'M'
            };
            Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes())
        }
        MouseProtocolEncoding::Default => {
            let byte = |v: u32| u8::try_from(32 + v).ok();
            Some(vec![0x1b, b'[', b'M', byte(code)?, byte(x)?, byte(y)?])
        }
        MouseProtocolEncoding::Utf8 => {
            let mut out = String::from("\x1b[M");
            for v in [code, x, y] {
                let v = 32 + v;
                if v > 2047 {
                    return None;
                }
                out.push(char::from_u32(v)?);
            }
            Some(out.into_bytes())
        }
    }
}

/// What the wheel sends on an alternate screen whose program didn't ask for the mouse, as a
/// terminal's alternate-scroll mode does: [`WHEEL_LINES`] arrow presses.
pub fn wheel_arrows(up: bool, application_cursor: bool) -> Vec<u8> {
    let key: &[u8] = match (up, application_cursor) {
        (true, false) => b"\x1b[A",
        (false, false) => b"\x1b[B",
        (true, true) => b"\x1bOA",
        (false, true) => b"\x1bOB",
    };
    key.repeat(WHEEL_LINES)
}

/// The new top line of a pane scrolled by `delta` lines (negative: up, towards older content)
/// that shows `height` of `total` lines. `None` means following the tail; scrolling to the end
/// returns there.
pub fn scroll_top(
    current: Option<usize>,
    delta: isize,
    total: usize,
    height: usize,
) -> Option<usize> {
    let max_top = total.saturating_sub(height);
    if max_top == 0 {
        return None;
    }
    let top = current.unwrap_or(max_top).min(max_top);
    let new = top.saturating_add_signed(delta).min(max_top);
    (new < max_top).then_some(new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use MouseEventKind::*;
    use vt100::MouseProtocolEncoding as Enc;
    use vt100::MouseProtocolMode as Mode;

    fn ev(kind: MouseEventKind, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers,
        }
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const AT: Cell = Cell { row: 4, col: 9 };

    fn sgr(kind: MouseEventKind, m: KeyModifiers) -> Option<String> {
        encode(&ev(kind, m), AT, Mode::AnyMotion, Enc::Sgr).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn translates_screen_cells_into_the_pane() {
        let area = Rect::new(10, 5, 20, 8);
        assert_eq!(relative(area, 10, 5), Some(Cell { row: 0, col: 0 }));
        assert_eq!(relative(area, 29, 12), Some(Cell { row: 7, col: 19 }));
        assert_eq!(relative(area, 30, 12), None);
        assert_eq!(relative(area, 9, 6), None);
        assert_eq!(clamped(area, 0, 100), Cell { row: 7, col: 0 });
        assert_eq!(clamped(area, 15, 6), Cell { row: 1, col: 5 });
    }

    #[test]
    fn sgr_encodes_every_button_and_modifier() {
        let s = |kind| sgr(kind, NONE).unwrap();
        assert_eq!(s(Down(MouseButton::Left)), "\x1b[<0;10;5M");
        assert_eq!(s(Down(MouseButton::Middle)), "\x1b[<1;10;5M");
        assert_eq!(s(Down(MouseButton::Right)), "\x1b[<2;10;5M");
        assert_eq!(s(Up(MouseButton::Right)), "\x1b[<2;10;5m");
        assert_eq!(s(Drag(MouseButton::Left)), "\x1b[<32;10;5M");
        assert_eq!(s(Moved), "\x1b[<35;10;5M");
        assert_eq!(s(ScrollUp), "\x1b[<64;10;5M");
        assert_eq!(s(ScrollDown), "\x1b[<65;10;5M");
        assert_eq!(s(ScrollLeft), "\x1b[<66;10;5M");
        assert_eq!(s(ScrollRight), "\x1b[<67;10;5M");
        let left = Down(MouseButton::Left);
        assert_eq!(sgr(left, KeyModifiers::SHIFT).unwrap(), "\x1b[<4;10;5M");
        assert_eq!(sgr(left, KeyModifiers::ALT).unwrap(), "\x1b[<8;10;5M");
        assert_eq!(sgr(left, KeyModifiers::CONTROL).unwrap(), "\x1b[<16;10;5M");
        let all = KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL;
        assert_eq!(sgr(ScrollDown, all).unwrap(), "\x1b[<93;10;5M");
    }

    #[test]
    fn legacy_encodings() {
        let left = ev(Down(MouseButton::Left), NONE);
        let up = ev(Up(MouseButton::Left), KeyModifiers::CONTROL);
        let at = AT;
        assert_eq!(
            encode(&left, at, Mode::PressRelease, Enc::Default).unwrap(),
            b"\x1b[M\x20\x2a\x25"
        );
        // Release is button 3, with the modifiers.
        assert_eq!(
            encode(&up, at, Mode::PressRelease, Enc::Default).unwrap(),
            vec![0x1b, b'[', b'M', 32 + 3 + 16, 42, 37]
        );
        // Positions past 223 don't fit in a byte.
        let far = Cell { row: 0, col: 223 };
        assert_eq!(encode(&left, far, Mode::PressRelease, Enc::Default), None);
        let edge = Cell { row: 0, col: 222 };
        assert_eq!(
            encode(&left, edge, Mode::PressRelease, Enc::Default).unwrap(),
            vec![0x1b, b'[', b'M', 32, 255, 33]
        );
        // UTF-8 (1005) encodes them as characters.
        assert_eq!(
            encode(&left, far, Mode::PressRelease, Enc::Utf8).unwrap(),
            "\x1b[M\u{20}\u{100}\u{21}".as_bytes()
        );
    }

    #[test]
    fn the_mode_decides_which_events_are_reported() {
        let enc = |kind, mode| encode(&ev(kind, KeyModifiers::SHIFT), AT, mode, Enc::Sgr);
        let down = Down(MouseButton::Left);
        let up = Up(MouseButton::Left);
        let drag = Drag(MouseButton::Left);
        assert_eq!(enc(down, Mode::None), None);
        // X10: presses only, without modifiers.
        assert_eq!(enc(down, Mode::Press).unwrap(), b"\x1b[<0;10;5M");
        assert_eq!(enc(up, Mode::Press), None);
        assert!(enc(ScrollUp, Mode::Press).is_some());
        assert!(enc(up, Mode::PressRelease).is_some());
        assert_eq!(enc(drag, Mode::PressRelease), None);
        assert!(enc(drag, Mode::ButtonMotion).is_some());
        assert_eq!(enc(Moved, Mode::ButtonMotion), None);
        assert!(enc(Moved, Mode::AnyMotion).is_some());
    }

    #[test]
    fn wheel_sends_arrows_in_the_cursor_mode() {
        assert_eq!(wheel_arrows(true, false), b"\x1b[A\x1b[A\x1b[A");
        assert_eq!(wheel_arrows(false, true), b"\x1bOB\x1bOB\x1bOB");
    }

    #[test]
    fn scrolling_is_clamped_and_returns_to_the_tail() {
        // 20 lines in a 5-line pane: tops 0..=15, 15 being the tail.
        assert_eq!(scroll_top(None, -3, 20, 5), Some(12));
        assert_eq!(scroll_top(Some(12), -3, 20, 5), Some(9));
        assert_eq!(scroll_top(Some(1), -3, 20, 5), Some(0));
        assert_eq!(scroll_top(Some(0), -3, 20, 5), Some(0));
        assert_eq!(scroll_top(Some(12), 3, 20, 5), None, "back at the tail");
        assert_eq!(scroll_top(Some(9), 3, 20, 5), Some(12));
        assert_eq!(scroll_top(None, 3, 20, 5), None);
        // Content that fits never scrolls.
        assert_eq!(scroll_top(None, -3, 4, 5), None);
        // A top beyond the content (after a resize) is pulled back first.
        assert_eq!(scroll_top(Some(40), -3, 20, 5), Some(12));
    }
}
