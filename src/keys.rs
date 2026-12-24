//! Encoding crossterm key events into the bytes an xterm-like program expects, and the
//! COMMAND-mode prefix / double-tap detector (clanker-wrangler §4.4).
//!
//! The app owns the real terminal's keyboard mode, so every key is re-encoded as legacy xterm
//! input for the pane: `CSI 1;<mod>X` for modified cursor keys, `SS3` in application cursor mode,
//! `CSI n;<mod>~` for editing and function keys, an ESC prefix for Alt and control bytes for Ctrl.
//! The double-tap detector is not built yet; `Ctrl-a` is the command key.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

const ESC: u8 = 0x1b;

/// Whether a key event should be acted on at all: presses and repeats, not releases (Windows
/// reports releases too).
pub fn is_press(key: &KeyEvent) -> bool {
    key.kind != KeyEventKind::Release
}

/// `Ctrl-a`: enters COMMAND mode from INSERT; pressed again in COMMAND it is sent through.
pub fn is_command_key(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char('a' | 'A'))
}

/// The xterm modifier parameter: 1 + Shift(1) + Alt(2) + Ctrl(4); `None` without modifiers.
fn modifier_param(m: KeyModifiers) -> Option<u8> {
    let mut p = 0;
    if m.contains(KeyModifiers::SHIFT) {
        p += 1;
    }
    if m.contains(KeyModifiers::ALT) {
        p += 2;
    }
    if m.contains(KeyModifiers::CONTROL) {
        p += 4;
    }
    (p > 0).then_some(p + 1)
}

/// The control byte for Ctrl+`c`, as xterm sends it.
fn ctrl_byte(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        'A'..='Z' => c as u8 - b'A' + 1,
        '@' | ' ' | '2' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// `ESC` prefix when Alt is held.
fn with_alt(alt: bool, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1);
    if alt {
        out.push(ESC);
    }
    out.extend_from_slice(bytes);
    out
}

/// A cursor key (`A`–`D`, `H`, `F`): `CSI X` / `SS3 X` (application cursor mode), or
/// `CSI 1;<mod>X` when modified.
fn cursor_key(letter: u8, mods: KeyModifiers, app_cursor: bool) -> Vec<u8> {
    match modifier_param(mods) {
        Some(m) => format!("\x1b[1;{m}{}", letter as char).into_bytes(),
        None if app_cursor => vec![ESC, b'O', letter],
        None => vec![ESC, b'[', letter],
    }
}

/// An editing or function key with a numeric code: `CSI n~` or `CSI n;<mod>~`.
fn tilde_key(n: u8, mods: KeyModifiers) -> Vec<u8> {
    match modifier_param(mods) {
        Some(m) => format!("\x1b[{n};{m}~").into_bytes(),
        None => format!("\x1b[{n}~").into_bytes(),
    }
}

/// Encode a key press for a program on a PTY. `app_cursor` is the program's application cursor
/// mode (DECCKM). Returns no bytes for keys that have no legacy encoding.
pub fn encode_key(key: &KeyEvent, app_cursor: bool) -> Vec<u8> {
    let mods = key.modifiers;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    let shift = mods.contains(KeyModifiers::SHIFT);

    match key.code {
        KeyCode::Char(c) => {
            // AltGr arrives as Ctrl+Alt on Windows; a symbol it produced (`@`, `\`, `{`, …) is
            // typed as is. Ctrl+Alt+letter is a real chord: ESC + control byte.
            if ctrl && alt && !c.is_ascii_alphabetic() {
                return c.to_string().into_bytes();
            }
            if ctrl && let Some(b) = ctrl_byte(c) {
                return with_alt(alt, &[b]);
            }
            with_alt(alt, c.to_string().as_bytes())
        }
        // Shift+Enter sends ESC CR (as Alt+Enter), which Claude Code takes as a newline.
        KeyCode::Enter => with_alt(alt || shift, b"\r"),
        KeyCode::Tab => with_alt(alt, b"\t"),
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Backspace => with_alt(alt, if ctrl { &[0x08] } else { &[0x7f] }),
        KeyCode::Esc => with_alt(alt, &[ESC]),
        KeyCode::Null => vec![0x00],
        KeyCode::Up => cursor_key(b'A', mods, app_cursor),
        KeyCode::Down => cursor_key(b'B', mods, app_cursor),
        KeyCode::Right => cursor_key(b'C', mods, app_cursor),
        KeyCode::Left => cursor_key(b'D', mods, app_cursor),
        KeyCode::Home => cursor_key(b'H', mods, app_cursor),
        KeyCode::End => cursor_key(b'F', mods, app_cursor),
        KeyCode::Insert => tilde_key(2, mods),
        KeyCode::Delete => tilde_key(3, mods),
        KeyCode::PageUp => tilde_key(5, mods),
        KeyCode::PageDown => tilde_key(6, mods),
        KeyCode::F(n @ 1..=4) => {
            let letter = b'P' + (n - 1);
            match modifier_param(mods) {
                Some(m) => format!("\x1b[1;{m}{}", letter as char).into_bytes(),
                None => vec![ESC, b'O', letter],
            }
        }
        KeyCode::F(n @ 5..=12) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)];
            tilde_key(code, mods)
        }
        _ => Vec::new(),
    }
}

/// Encode pasted text: line endings become CR as a terminal sends them, and if the program asked
/// for bracketed paste the text is wrapped in its markers (any end marker inside is dropped so a
/// paste can't end the bracket early).
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let text = text.replace("\x1b[201~", "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    fn enc(code: KeyCode, mods: KeyModifiers) -> Vec<u8> {
        encode_key(&key(code, mods), false)
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    #[test]
    fn plain_characters() {
        assert_eq!(enc(KeyCode::Char('x'), NONE), b"x");
        assert_eq!(enc(KeyCode::Char('X'), SHIFT), b"X");
        assert_eq!(enc(KeyCode::Char('ä'), NONE), "ä".as_bytes());
    }

    #[test]
    fn ctrl_gives_control_bytes() {
        assert_eq!(enc(KeyCode::Char('c'), CTRL), [0x03]);
        assert_eq!(enc(KeyCode::Char('a'), CTRL), [0x01]);
        assert_eq!(enc(KeyCode::Char('C'), CTRL | SHIFT), [0x03]);
        assert_eq!(enc(KeyCode::Char(' '), CTRL), [0x00]);
        assert_eq!(enc(KeyCode::Char('['), CTRL), [0x1b]);
        assert_eq!(enc(KeyCode::Char('\\'), CTRL), [0x1c]);
        assert_eq!(enc(KeyCode::Char('_'), CTRL), [0x1f]);
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(enc(KeyCode::Char('b'), ALT), b"\x1bb");
        assert_eq!(enc(KeyCode::Char('x'), CTRL | ALT), [0x1b, 0x18]);
        assert_eq!(enc(KeyCode::Backspace, ALT), [0x1b, 0x7f]);
        assert_eq!(enc(KeyCode::Enter, ALT), b"\x1b\r");
    }

    #[test]
    fn altgr_symbols_pass_through() {
        // German layout: AltGr+Q = '@', AltGr+ß = '\'.
        assert_eq!(enc(KeyCode::Char('@'), CTRL | ALT), b"@");
        assert_eq!(enc(KeyCode::Char('\\'), CTRL | ALT), b"\\");
        assert_eq!(enc(KeyCode::Char('{'), CTRL | ALT), b"{");
    }

    #[test]
    fn simple_keys() {
        assert_eq!(enc(KeyCode::Enter, NONE), b"\r");
        assert_eq!(enc(KeyCode::Enter, SHIFT), b"\x1b\r");
        assert_eq!(enc(KeyCode::Tab, NONE), b"\t");
        assert_eq!(enc(KeyCode::BackTab, SHIFT), b"\x1b[Z");
        assert_eq!(enc(KeyCode::Backspace, NONE), [0x7f]);
        assert_eq!(enc(KeyCode::Backspace, CTRL), [0x08]);
        assert_eq!(enc(KeyCode::Esc, NONE), [0x1b]);
    }

    #[test]
    fn cursor_keys_normal_and_application_mode() {
        assert_eq!(enc(KeyCode::Up, NONE), b"\x1b[A");
        assert_eq!(enc(KeyCode::Left, NONE), b"\x1b[D");
        assert_eq!(enc(KeyCode::Home, NONE), b"\x1b[H");
        assert_eq!(enc(KeyCode::End, NONE), b"\x1b[F");
        let app = |c| encode_key(&key(c, NONE), true);
        assert_eq!(app(KeyCode::Up), b"\x1bOA");
        assert_eq!(app(KeyCode::Right), b"\x1bOC");
        assert_eq!(app(KeyCode::Home), b"\x1bOH");
    }

    #[test]
    fn modified_cursor_keys() {
        assert_eq!(enc(KeyCode::Up, SHIFT), b"\x1b[1;2A");
        assert_eq!(enc(KeyCode::Right, ALT), b"\x1b[1;3C");
        assert_eq!(enc(KeyCode::Left, CTRL), b"\x1b[1;5D");
        assert_eq!(enc(KeyCode::Down, CTRL | SHIFT), b"\x1b[1;6B");
        assert_eq!(enc(KeyCode::End, CTRL | ALT | SHIFT), b"\x1b[1;8F");
        // Modified keys ignore application cursor mode.
        assert_eq!(
            encode_key(&key(KeyCode::Up, CTRL), true),
            b"\x1b[1;5A".to_vec()
        );
    }

    #[test]
    fn editing_keys() {
        assert_eq!(enc(KeyCode::Insert, NONE), b"\x1b[2~");
        assert_eq!(enc(KeyCode::Delete, NONE), b"\x1b[3~");
        assert_eq!(enc(KeyCode::PageUp, NONE), b"\x1b[5~");
        assert_eq!(enc(KeyCode::PageDown, SHIFT), b"\x1b[6;2~");
        assert_eq!(enc(KeyCode::Delete, CTRL), b"\x1b[3;5~");
    }

    #[test]
    fn function_keys() {
        assert_eq!(enc(KeyCode::F(1), NONE), b"\x1bOP");
        assert_eq!(enc(KeyCode::F(4), NONE), b"\x1bOS");
        assert_eq!(enc(KeyCode::F(2), SHIFT), b"\x1b[1;2Q");
        assert_eq!(enc(KeyCode::F(5), NONE), b"\x1b[15~");
        assert_eq!(enc(KeyCode::F(6), NONE), b"\x1b[17~");
        assert_eq!(enc(KeyCode::F(10), NONE), b"\x1b[21~");
        assert_eq!(enc(KeyCode::F(11), NONE), b"\x1b[23~");
        assert_eq!(enc(KeyCode::F(12), CTRL), b"\x1b[24;5~");
        assert_eq!(enc(KeyCode::F(13), NONE), b"");
    }

    #[test]
    fn command_key_and_releases() {
        assert!(is_command_key(&key(KeyCode::Char('a'), CTRL)));
        assert!(!is_command_key(&key(KeyCode::Char('a'), NONE)));
        assert!(!is_command_key(&key(KeyCode::Char('a'), CTRL | ALT)));
        let mut release = key(KeyCode::Char('a'), NONE);
        assert!(is_press(&release));
        release.kind = KeyEventKind::Release;
        assert!(!is_press(&release));
    }

    /// What the Windows input parser decodes re-encodes to the bytes the terminal sent, so keys
    /// reach a pane unchanged (SPEC §2.1 "Terminal input").
    #[test]
    fn decoded_terminal_input_round_trips() {
        use crate::platform::vt_input::Parser;
        use ratatui::crossterm::event::Event;
        let inputs = [
            "a",
            "Z",
            "é",
            "\r",
            "\t",
            "\x7f",
            "\x08",
            "\x03",
            "\x01",
            "\x1a",
            "\n",
            "\x00",
            "\x1c",
            "\x1d",
            "\x1e",
            "\x1f",
            "\x1bx",
            "\x1b\r",
            "\x1b\x7f",
            "\x1b\x18",
            "\x1b[A",
            "\x1b[1;5A",
            "\x1b[1;2B",
            "\x1b[1;3C",
            "\x1b[1;8D",
            "\x1b[H",
            "\x1b[F",
            "\x1b[2~",
            "\x1b[3~",
            "\x1b[3;5~",
            "\x1b[5~",
            "\x1b[6;2~",
            "\x1bOP",
            "\x1bOS",
            "\x1b[1;2Q",
            "\x1b[15~",
            "\x1b[24;5~",
            "\x1b[Z",
        ];
        for input in inputs {
            let mut p = Parser::new();
            for u in input.encode_utf16() {
                p.feed_unit(u);
            }
            p.expire();
            let mut out = Vec::new();
            while let Some(ev) = p.next() {
                let Event::Key(key) = ev else {
                    panic!("{input:?} gave {ev:?}")
                };
                out.extend(encode_key(&key, false));
            }
            assert_eq!(out, input.as_bytes(), "{input:?}");
        }
    }

    /// A conhost paste of "a\r\n\nb" (CRLF as Enter, LF as Ctrl+Enter, SPEC §2.1) reaches the
    /// pane with both line breaks.
    #[test]
    fn a_windows_paste_keeps_its_line_count() {
        use crate::platform::vt_input::Parser;
        use ratatui::crossterm::event::Event;
        let w32 = |vk: u16, uc: u16, cs: u32| format!("\x1b[{vk};0;{uc};1;{cs};1_");
        let injected = |s: &str| s.encode_utf16().map(|u| w32(0, u, 0)).collect::<String>();
        let input = [
            injected("\x1b[200~"),
            w32(0x41, 'a' as u16, 0),
            w32(0x0D, 13, 0),
            w32(0x0D, 10, 0x08),
            w32(0x42, 'b' as u16, 0),
            injected("\x1b[201~"),
        ]
        .concat();
        let mut p = Parser::new();
        p.feed_str(&input);
        let Some(Event::Paste(text)) = p.next() else {
            panic!("no paste")
        };
        assert_eq!(encode_paste(&text, false), b"a\r\rb");
    }

    #[test]
    fn paste() {
        assert_eq!(encode_paste("a\r\nb\nc", false), b"a\rb\rc");
        assert_eq!(encode_paste("hi", true), b"\x1b[200~hi\x1b[201~");
        assert_eq!(
            encode_paste("x\x1b[201~y", true),
            b"\x1b[200~xy\x1b[201~".to_vec()
        );
    }
}
