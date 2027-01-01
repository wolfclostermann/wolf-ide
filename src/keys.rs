//! Encoding crossterm key events into the bytes an xterm-like program expects, the COMMAND-mode
//! key and the double-tap Ctrl detector (SPEC §4.4 "Keys").
//!
//! The app owns the real terminal's keyboard mode, so every key is re-encoded as legacy xterm
//! input for the pane: `CSI 1;<mod>X` for modified cursor keys, `SS3` in application cursor mode,
//! `CSI n;<mod>~` for editing and function keys, an ESC prefix for Alt and control bytes for Ctrl.
//!
//! Modes: `Ctrl-a` enters COMMAND (pressed again there it is sent through), and [`DoubleTap`]
//! reports a double tap of a bare Ctrl, which toggles INSERT / COMMAND. The detector is a pure
//! state machine fed key events and the time each arrived, so it needs no clock; it only works
//! where the terminal reports bare modifier presses and releases (SPEC §2.1).
//!
//! [`Held`] tells a key that is being held from one that is pressed again.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode};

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

/// Longest a double tap of Ctrl may take, from the first press to the second release.
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(350);

/// Detects a double tap of a bare Ctrl key (SPEC §4.4 "Double-tap Ctrl"): two press-release
/// pairs of the same Ctrl key, from the first press to the second release within
/// the window ([`DOUBLE_TAP_WINDOW`] unless configured), with no other key pressed in between and
/// no other modifier held.
///
/// Feed it every key event, releases and repeats included, with [`DoubleTap::key`], and call
/// [`DoubleTap::interrupt`] for other input that breaks a tap (a paste, a click).
#[derive(Debug)]
pub struct DoubleTap {
    state: Tap,
    window: Duration,
}

impl Default for DoubleTap {
    fn default() -> Self {
        DoubleTap::new(DOUBLE_TAP_WINDOW)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tap {
    #[default]
    Idle,
    /// The first press of `ctrl`, at `start`, is held.
    FirstDown {
        ctrl: ModifierKeyCode,
        start: Instant,
    },
    /// The first tap is done.
    FirstUp {
        ctrl: ModifierKeyCode,
        start: Instant,
    },
    /// The second press is held.
    SecondDown {
        ctrl: ModifierKeyCode,
        start: Instant,
    },
}

/// A press this soon after the last one of the same key may be that key repeating, or a double press,
/// where the terminal doesn't report releases.
pub const REPEAT: Duration = Duration::from_millis(500);
/// Where it does: the longest a held key takes to repeat, for the first time, on Windows' slowest
/// setting, and some more.
const LONGEST_DELAY: Duration = Duration::from_millis(1200);

/// Tells a held key from one pressed again (SPEC §4.2 "Hiding and closing"). A repeat mostly arrives as
/// just another press, so what counts is whether the key was let go in between. Releases may not be
/// reported at all, and one is lost if the window loses the focus first, so a press that comes long
/// after the last one is always a new one.
///
/// It has no timer: a key is only known to be held still when it repeats.
#[derive(Debug, Default)]
pub struct Held {
    last: Option<Pressed>,
    /// The terminal has reported one.
    releases: bool,
}

#[derive(Debug)]
struct Pressed {
    code: KeyCode,
    since: Instant,
    /// When it was pressed or repeated last.
    at: Instant,
    released: bool,
    repeating: bool,
    /// Shift was let go before `X`, which repeats as `x` since.
    without_shift: bool,
}

impl Held {
    /// Feed every key event, arriving at `now`.
    pub fn key(&mut self, key: &KeyEvent, now: Instant) {
        if key.kind == KeyEventKind::Release {
            self.releases = true;
        }
        if matches!(key.code, KeyCode::Modifier(_)) {
            return;
        }
        if key.kind == KeyEventKind::Release {
            if let Some(last) = &mut self.last
                && is_same_key(last.code, key.code)
            {
                last.released = true;
            }
            return;
        }
        let limit = if self.releases { LONGEST_DELAY } else { REPEAT };
        let known_repeat = key.kind == KeyEventKind::Repeat;
        let held = self.last.take().filter(|last| {
            let soon = now.saturating_duration_since(last.at) < limit;
            !last.released && (soon || known_repeat)
        });
        self.last = Some(match held {
            Some(last) if last.code == key.code => Pressed {
                // With Shift back, it starts again.
                since: if last.without_shift { now } else { last.since },
                at: now,
                repeating: true,
                without_shift: false,
                ..last
            },
            Some(last) if (last.code, key.code) == WITHOUT_SHIFT => Pressed {
                at: now,
                repeating: true,
                without_shift: true,
                ..last
            },
            _ => Pressed {
                code: key.code,
                since: now,
                at: now,
                released: false,
                repeating: known_repeat,
                without_shift: false,
            },
        });
    }

    /// Whatever was held may have been let go without `wi` hearing of it: the window lost the focus.
    pub fn let_go(&mut self) {
        if let Some(last) = &mut self.last {
            last.released = true;
        }
    }

    /// Since when the key pressed last has been held, if that press was it repeating.
    pub fn since(&self) -> Option<Instant> {
        let last = self.last.as_ref()?;
        last.repeating.then_some(last.since)
    }

    /// Whether the last press was `X` repeating as `x`, which wasn't meant.
    pub fn is_without_shift(&self) -> bool {
        self.last.as_ref().is_some_and(|last| last.without_shift)
    }
}

/// `X` is the capital that is meant to be held. `G` and then `g` are two keys.
const WITHOUT_SHIFT: (KeyCode, KeyCode) = (KeyCode::Char('X'), KeyCode::Char('x'));

/// Whether these come from one key, with Shift or without.
fn is_same_key(a: KeyCode, b: KeyCode) -> bool {
    match (a, b) {
        (KeyCode::Char(a), KeyCode::Char(b)) => a.to_lowercase().eq(b.to_lowercase()),
        _ => a == b,
    }
}

/// Which Ctrl `key` is, if it is a bare Left or Right Ctrl.
fn bare_ctrl(key: &KeyEvent) -> Option<ModifierKeyCode> {
    match key.code {
        KeyCode::Modifier(m @ (ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl)) => {
            Some(m)
        }
        _ => None,
    }
}

impl DoubleTap {
    pub fn new(window: Duration) -> DoubleTap {
        DoubleTap {
            state: Tap::default(),
            window,
        }
    }

    /// Feed a key event that arrived at `now`. Returns true when it completes a double tap.
    pub fn key(&mut self, key: &KeyEvent, now: Instant) -> bool {
        let within = |start: Instant| now.saturating_duration_since(start) <= self.window;
        self.state = match (bare_ctrl(key), key.kind, self.state) {
            // A press with only Ctrl held (Shift held, then Ctrl, doesn't count).
            (Some(c), KeyEventKind::Press, state) if key.modifiers == KeyModifiers::CONTROL => {
                match state {
                    Tap::FirstUp { ctrl, start } if ctrl == c && within(start) => {
                        Tap::SecondDown { ctrl, start }
                    }
                    // A new tap begins (also after a first tap that came too long ago).
                    Tap::Idle | Tap::FirstUp { .. } => Tap::FirstDown {
                        ctrl: c,
                        start: now,
                    },
                    // The other Ctrl went down while one was held: not a tap.
                    Tap::FirstDown { .. } | Tap::SecondDown { .. } => Tap::Idle,
                }
            }
            (Some(c), KeyEventKind::Release, state) => match state {
                Tap::FirstDown { ctrl, start } if ctrl == c && within(start) => {
                    Tap::FirstUp { ctrl, start }
                }
                Tap::SecondDown { ctrl, start } if ctrl == c && within(start) => {
                    self.state = Tap::Idle;
                    return true;
                }
                // The release of a Ctrl used in a chord, or pressed before the tap began.
                Tap::Idle | Tap::FirstUp { .. } => state,
                // Held too long, or the other Ctrl's release.
                Tap::FirstDown { .. } | Tap::SecondDown { .. } => Tap::Idle,
            },
            // Another key's release: its press came before the tap began (a press in between
            // resets it), as when typing rolls into the tap.
            (None, KeyEventKind::Release, state) => state,
            // Any other key pressed (a chord such as Ctrl+c, AltGr's Right Alt), autorepeat (Ctrl
            // held down), or Ctrl pressed with another modifier held.
            _ => Tap::Idle,
        };
        false
    }

    /// Input other than a key arrived (a paste, a mouse click, a focus change): a tap in progress
    /// is broken.
    pub fn interrupt(&mut self) {
        self.state = Tap::Idle;
    }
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

    /// Keys as crossterm reports them with the kitty keyboard flags `wi` pushes (all keys as
    /// escape codes, alternate keys, event types; SPEC §2.1 "Terminal input") encode to the same
    /// legacy bytes as without them. Shift comes folded into the character by "alternate keys".
    #[test]
    fn kitty_shaped_keys_encode_as_legacy() {
        use ratatui::crossterm::event::KeyEventState;
        let k = |code, mods, kind| KeyEvent::new_with_kind(code, mods, kind);
        let p = KeyEventKind::Press;
        let cases: &[(KeyEvent, &[u8])] = &[
            // `CSI 13u`, `CSI 27u`, `CSI 127u`, `CSI 9u`, `CSI 9;2u`.
            (k(KeyCode::Enter, NONE, p), b"\r"),
            (k(KeyCode::Esc, NONE, p), b"\x1b"),
            (k(KeyCode::Backspace, NONE, p), b"\x7f"),
            (k(KeyCode::Tab, NONE, p), b"\t"),
            (k(KeyCode::BackTab, SHIFT, p), b"\x1b[Z"),
            (k(KeyCode::Enter, SHIFT, p), b"\x1b\r"),
            (k(KeyCode::Backspace, CTRL, p), b"\x08"),
            // `CSI 97;5u`, `CSI 97:65;6u` (Shift folded into 'A'), `CSI 99;5u`.
            (k(KeyCode::Char('a'), CTRL, p), b"\x01"),
            (k(KeyCode::Char('A'), CTRL, p), b"\x01"),
            (k(KeyCode::Char('c'), CTRL, p), b"\x03"),
            (k(KeyCode::Char('['), CTRL, p), b"\x1b"),
            (k(KeyCode::Char(' '), CTRL, p), b"\x00"),
            // `CSI 97:65;2u`, `CSI 49:33;2u`, `CSI 98;3u`, `CSI 97:65;4u`.
            (k(KeyCode::Char('A'), NONE, p), b"A"),
            (k(KeyCode::Char('!'), NONE, p), b"!"),
            (k(KeyCode::Char('b'), ALT, p), b"\x1bb"),
            (k(KeyCode::Char('A'), ALT, p), b"\x1bA"),
            (k(KeyCode::Char('x'), CTRL | ALT, p), b"\x1b\x18"),
            // Autorepeat `CSI 97;1:2u` types again.
            (k(KeyCode::Char('a'), NONE, KeyEventKind::Repeat), b"a"),
            // Keys with no legacy encoding send nothing.
            (k(KeyCode::CapsLock, NONE, p), b""),
            (
                k(
                    KeyCode::Modifier(ModifierKeyCode::LeftControl),
                    CTRL,
                    KeyEventKind::Press,
                ),
                b"",
            ),
        ];
        for (key, bytes) in cases {
            assert!(is_press(key));
            assert_eq!(encode_key(key, false), *bytes, "{key:?}");
        }
        // Keypad keys (`CSI 57399u` …) carry the keypad state and type their character.
        let mut kp = k(KeyCode::Char('5'), NONE, p);
        kp.state = KeyEventState::KEYPAD;
        assert_eq!(encode_key(&kp, false), b"5");
        // Releases (`CSI 97;1:3u`) are never acted on.
        assert!(!is_press(&k(KeyCode::Enter, NONE, KeyEventKind::Release)));
    }

    // Double-tap Ctrl (SPEC §4.4): one regression test per rule.

    const LCTRL: KeyCode = KeyCode::Modifier(ModifierKeyCode::LeftControl);
    const RCTRL: KeyCode = KeyCode::Modifier(ModifierKeyCode::RightControl);

    fn ctrl_down(code: KeyCode) -> KeyEvent {
        KeyEvent::new_with_kind(code, CTRL, KeyEventKind::Press)
    }

    /// As Windows reports it: no modifier left. (Crossterm's kitty decoder keeps Ctrl set on a
    /// Ctrl release; both count.)
    fn ctrl_up(code: KeyCode) -> KeyEvent {
        KeyEvent::new_with_kind(code, NONE, KeyEventKind::Release)
    }

    /// Feed `events`, each `ms` after the start; returns which of them completed a double tap.
    fn taps(d: &mut DoubleTap, events: &[(u64, KeyEvent)]) -> Vec<bool> {
        let t0 = Instant::now();
        events
            .iter()
            .map(|(ms, ev)| d.key(ev, t0 + Duration::from_millis(*ms)))
            .collect()
    }

    fn tap_tap(code: KeyCode, at: [u64; 4]) -> Vec<(u64, KeyEvent)> {
        vec![
            (at[0], ctrl_down(code)),
            (at[1], ctrl_up(code)),
            (at[2], ctrl_down(code)),
            (at[3], ctrl_up(code)),
        ]
    }

    #[test]
    fn the_window_is_the_one_given() {
        use KeyEventKind::{Press, Release};
        let taps = [(0, Press), (50, Release), (400, Press), (450, Release)];
        let fires = |mut tap: DoubleTap| {
            let t0 = Instant::now();
            taps.iter().any(|&(ms, kind)| {
                let key = KeyEvent::new_with_kind(
                    KeyCode::Modifier(ModifierKeyCode::LeftControl),
                    KeyModifiers::CONTROL,
                    kind,
                );
                tap.key(&key, t0 + Duration::from_millis(ms))
            })
        };
        assert!(!fires(DoubleTap::default()));
        assert!(fires(DoubleTap::new(Duration::from_millis(500))));
    }

    #[test]
    fn a_double_tap_fires_on_the_second_release() {
        let mut d = DoubleTap::default();
        assert_eq!(
            taps(&mut d, &tap_tap(LCTRL, [0, 60, 150, 220])),
            [false, false, false, true]
        );
        // Right Ctrl too, and the kitty decoder's release (Ctrl still set).
        let mut d = DoubleTap::default();
        let mut events = tap_tap(RCTRL, [0, 50, 100, 150]);
        for (_, ev) in &mut events {
            ev.modifiers = CTRL;
        }
        assert_eq!(taps(&mut d, &events), [false, false, false, true]);
    }

    #[test]
    fn the_window_runs_from_the_first_press_to_the_second_release() {
        let mut d = DoubleTap::default();
        assert_eq!(
            taps(&mut d, &tap_tap(LCTRL, [0, 100, 200, 350])).last(),
            Some(&true)
        );
        let mut d = DoubleTap::default();
        assert_eq!(
            taps(&mut d, &tap_tap(LCTRL, [0, 100, 200, 351])).last(),
            Some(&false),
            "too slow"
        );
    }

    #[test]
    fn a_slow_first_tap_is_forgotten_and_the_next_can_start_one() {
        let mut d = DoubleTap::default();
        // First tap at 0–50, the next presses come too late to pair with it but pair together.
        let events = [
            (0, ctrl_down(LCTRL)),
            (50, ctrl_up(LCTRL)),
            (400, ctrl_down(LCTRL)),
            (450, ctrl_up(LCTRL)),
            (500, ctrl_down(LCTRL)),
            (550, ctrl_up(LCTRL)),
        ];
        assert_eq!(
            taps(&mut d, &events),
            [false, false, false, false, false, true]
        );
    }

    #[test]
    fn another_key_in_between_breaks_it() {
        let mut d = DoubleTap::default();
        let x = KeyEvent::new_with_kind(KeyCode::Char('x'), NONE, KeyEventKind::Press);
        let events = [
            (0, ctrl_down(LCTRL)),
            (50, ctrl_up(LCTRL)),
            (80, x),
            (100, ctrl_down(LCTRL)),
            (150, ctrl_up(LCTRL)),
        ];
        assert_eq!(taps(&mut d, &events), [false; 5]);
        // So does another modifier: bare Shift between the taps.
        let mut d = DoubleTap::default();
        let shift = KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftShift),
            SHIFT,
            KeyEventKind::Press,
        );
        let events = [
            (0, ctrl_down(LCTRL)),
            (50, ctrl_up(LCTRL)),
            (80, shift),
            (100, ctrl_down(LCTRL)),
            (150, ctrl_up(LCTRL)),
        ];
        assert_eq!(taps(&mut d, &events).last(), Some(&false));
    }

    #[test]
    fn a_release_of_a_key_pressed_before_does_not_break_it() {
        let mut d = DoubleTap::default();
        let x_up = KeyEvent::new_with_kind(KeyCode::Char('x'), NONE, KeyEventKind::Release);
        let events = [
            (0, ctrl_down(LCTRL)),
            (30, x_up),
            (50, ctrl_up(LCTRL)),
            (100, ctrl_down(LCTRL)),
            (150, ctrl_up(LCTRL)),
        ];
        assert_eq!(taps(&mut d, &events).last(), Some(&true));
    }

    #[test]
    fn a_held_ctrl_does_not_count() {
        // Autorepeat while held.
        let mut d = DoubleTap::default();
        let repeat = KeyEvent::new_with_kind(LCTRL, CTRL, KeyEventKind::Repeat);
        let events = [
            (0, ctrl_down(LCTRL)),
            (40, repeat),
            (50, ctrl_up(LCTRL)),
            (100, ctrl_down(LCTRL)),
            (150, ctrl_up(LCTRL)),
        ];
        assert_eq!(taps(&mut d, &events).last(), Some(&false));
        // Held past the window without repeats.
        let mut d = DoubleTap::default();
        assert_eq!(
            taps(&mut d, &tap_tap(LCTRL, [0, 360, 400, 450])),
            [false; 4]
        );
    }

    #[test]
    fn ctrl_in_a_chord_does_not_count() {
        let mut d = DoubleTap::default();
        let chord = |c| KeyEvent::new_with_kind(KeyCode::Char(c), CTRL, KeyEventKind::Press);
        let up = |c| KeyEvent::new_with_kind(KeyCode::Char(c), CTRL, KeyEventKind::Release);
        // Ctrl+a then Ctrl+c, quickly.
        let events = [
            (0, ctrl_down(LCTRL)),
            (20, chord('a')),
            (40, up('a')),
            (60, ctrl_up(LCTRL)),
            (100, ctrl_down(LCTRL)),
            (120, chord('c')),
            (140, up('c')),
            (160, ctrl_up(LCTRL)),
        ];
        assert_eq!(taps(&mut d, &events), [false; 8]);
        // A chord, then one tap: one tap only.
        let mut d = DoubleTap::default();
        let events = [
            (0, ctrl_down(LCTRL)),
            (20, chord('c')),
            (60, ctrl_up(LCTRL)),
            (100, ctrl_down(LCTRL)),
            (150, ctrl_up(LCTRL)),
        ];
        assert_eq!(taps(&mut d, &events), [false; 5]);
        // Shift+Ctrl pressed together isn't a bare Ctrl.
        let mut d = DoubleTap::default();
        let mut events = tap_tap(LCTRL, [0, 50, 100, 150]);
        events[0].1.modifiers = CTRL | SHIFT;
        assert_eq!(taps(&mut d, &events).last(), Some(&false));
    }

    /// AltGr arrives on Windows as a Left Ctrl press then a Right Alt press (SPEC §4.4).
    #[test]
    fn altgr_does_not_count() {
        let mut d = DoubleTap::default();
        let ralt = |kind, mods| {
            KeyEvent::new_with_kind(KeyCode::Modifier(ModifierKeyCode::RightAlt), mods, kind)
        };
        let altgr = |t: u64| {
            [
                (t, ctrl_down(LCTRL)),
                (t + 1, ralt(KeyEventKind::Press, CTRL | ALT)),
                (t + 40, ralt(KeyEventKind::Release, CTRL)),
                (t + 41, ctrl_up(LCTRL)),
            ]
        };
        let events = [altgr(0), altgr(100)].concat();
        assert_eq!(taps(&mut d, &events), [false; 8]);
        // A tap, then AltGr: still nothing.
        let mut d = DoubleTap::default();
        let events = [
            vec![(0, ctrl_down(LCTRL)), (40, ctrl_up(LCTRL))],
            altgr(100).to_vec(),
        ]
        .concat();
        assert_eq!(taps(&mut d, &events), [false; 6]);
    }

    #[test]
    fn left_and_right_ctrl_do_not_mix() {
        let mut d = DoubleTap::default();
        let events = [
            (0, ctrl_down(LCTRL)),
            (50, ctrl_up(LCTRL)),
            (100, ctrl_down(RCTRL)),
            (150, ctrl_up(RCTRL)),
        ];
        assert_eq!(taps(&mut d, &events), [false; 4]);
        // Both held at once isn't a tap either.
        let mut d = DoubleTap::default();
        let events = [
            (0, ctrl_down(LCTRL)),
            (20, ctrl_down(RCTRL)),
            (40, ctrl_up(RCTRL)),
            (60, ctrl_up(LCTRL)),
            (100, ctrl_down(LCTRL)),
            (150, ctrl_up(LCTRL)),
        ];
        assert_eq!(taps(&mut d, &events), [false; 6]);
    }

    #[test]
    fn it_fires_again_for_the_next_double_tap_and_interrupt_resets() {
        let mut d = DoubleTap::default();
        let mut events = tap_tap(LCTRL, [0, 50, 100, 150]);
        events.extend(tap_tap(LCTRL, [600, 650, 700, 750]));
        assert_eq!(
            taps(&mut d, &events),
            [false, false, false, true, false, false, false, true]
        );
        // Three quick taps are one double tap; the third starts a new one.
        let mut d = DoubleTap::default();
        let mut events = tap_tap(LCTRL, [0, 40, 80, 120]);
        events.extend([(160, ctrl_down(LCTRL)), (200, ctrl_up(LCTRL))]);
        assert_eq!(taps(&mut d, &events).iter().filter(|f| **f).count(), 1);

        let mut d = DoubleTap::default();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        d.key(&ctrl_down(LCTRL), ms(0));
        d.key(&ctrl_up(LCTRL), ms(50));
        d.interrupt();
        d.key(&ctrl_down(LCTRL), ms(100));
        assert!(
            !d.key(&ctrl_up(LCTRL), ms(150)),
            "a paste or click broke it"
        );
    }

    /// End to end on Windows' input: win32-input-mode records (SPEC §2.1) decoded by the parser
    /// reach the detector as a tap, and AltGr doesn't.
    #[test]
    fn win32_records_through_the_parser() {
        use crate::platform::vt_input::Parser;
        use ratatui::crossterm::event::Event;
        // `CSI Vk;Sc;Uc;Kd;Cs;Rc _`; 0x08 Left Ctrl, 0x01 | 0x100 Right Alt (enhanced).
        let w32 = |vk: u16, sc: u16, down: bool, cs: u32| {
            format!("\x1b[{vk};{sc};0;{};{cs};1_", u8::from(down))
        };
        let lctrl = |down| w32(0x11, 0x1d, down, if down { 0x08 } else { 0 });
        let feed = |input: &str| {
            let mut p = Parser::new();
            p.feed_str(input);
            let mut d = DoubleTap::default();
            let t0 = Instant::now();
            let mut fired = 0;
            let mut n = 0;
            while let Some(ev) = p.next() {
                let Event::Key(key) = ev else { continue };
                n += 1;
                fired += u32::from(d.key(&key, t0 + Duration::from_millis(n * 30)));
            }
            fired
        };
        let tap = [lctrl(true), lctrl(false), lctrl(true), lctrl(false)].concat();
        assert_eq!(feed(&tap), 1);
        let altgr = [
            lctrl(true),
            w32(0x12, 0x38, true, 0x08 | 0x01 | 0x100),
            w32(0x12, 0x38, false, 0x08 | 0x100),
            lctrl(false),
        ]
        .concat();
        assert_eq!(feed(&[altgr.as_str(), altgr.as_str()].concat()), 0);
        // Held: conhost repeats the press; the parser reports it as a repeat.
        let held = [
            lctrl(true),
            lctrl(true),
            lctrl(false),
            lctrl(true),
            lctrl(false),
        ]
        .concat();
        assert_eq!(feed(&held), 0);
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
