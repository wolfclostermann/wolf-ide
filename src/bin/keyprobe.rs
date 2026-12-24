//! `keyprobe`: shows which events this terminal reports through `wi`'s input reader
//! (`src/input.rs`), in particular whether a bare Ctrl press / release is visible (needed for
//! double-tap Ctrl) and whether a paste arrives as one `Paste` event (SPEC §2.1). Each double tap
//! `wi`'s detector sees is reported (SPEC §4.4).
//!
//! Run with `cargo run --bin keyprobe`. `--crossterm` reads with crossterm's own reader instead,
//! for comparison; `--mouse` turns on mouse reporting. Quit with `q` three times in a row or
//! Ctrl-C twice.

// The same input reader and double-tap detector `wi` uses.
#[path = "../input.rs"]
mod input;
#[allow(dead_code)]
#[path = "../keys.rs"]
mod keys;
#[allow(dead_code)]
#[path = "../platform/mod.rs"]
mod platform;

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use ratatui::crossterm::{
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, KeyboardEnhancementFlags, ModifierKeyCode, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{self, disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement},
};

/// Whether the keyboard enhancement flags were pushed and still need popping.
static FLAGS_PUSHED: AtomicBool = AtomicBool::new(false);
/// Whether raw mode / bracketed paste are active and still need undoing.
static TERM_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Whether `wi`'s input reader was enabled (not `--crossterm`) and still needs restoring.
static READER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Undo everything `main` set up. Safe to call more than once and from a panic hook.
fn restore_terminal() {
    let mut out = io::stdout();
    if FLAGS_PUSHED.swap(false, Ordering::SeqCst) {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    if READER_ACTIVE.swap(false, Ordering::SeqCst) {
        input::restore();
    }
    if TERM_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = execute!(out, DisableBracketedPaste);
        let _ = disable_raw_mode();
    }
    let _ = out.flush();
}

/// Restores the terminal when dropped (normal exit, error return or unwinding).
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Short, human-readable key kind.
fn kind_name(kind: KeyEventKind) -> &'static str {
    match kind {
        KeyEventKind::Press => "Press",
        KeyEventKind::Release => "Release",
        KeyEventKind::Repeat => "Repeat",
    }
}

/// Compact one-line summary of a key event.
fn summarize_key(key: &KeyEvent) -> String {
    format!(
        "code={:?} modifiers={:?} kind={} state={:?}",
        key.code,
        key.modifiers,
        kind_name(key.kind),
        key.state
    )
}

/// Is this a bare Ctrl key (left or right) rather than a key typed with Ctrl held?
fn is_bare_ctrl(key: &KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Modifier(ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl)
    )
}

/// Tracks whether bare Ctrl presses / releases have been seen.
#[derive(Debug, Default)]
struct Verdict {
    presses: u32,
    releases: u32,
}

impl Verdict {
    /// Record a key event. Returns true when it was a bare Ctrl press or release.
    fn observe(&mut self, key: &KeyEvent) -> bool {
        if !is_bare_ctrl(key) {
            return false;
        }
        match key.kind {
            KeyEventKind::Press => self.presses += 1,
            KeyEventKind::Release => self.releases += 1,
            KeyEventKind::Repeat => return false,
        }
        true
    }

    fn reported(&self) -> bool {
        self.presses + self.releases > 0
    }

    fn line(&self) -> String {
        format!(
            "bare Ctrl reported: {} (presses={}, releases={})",
            if self.reported() { "yes" } else { "no" },
            self.presses,
            self.releases
        )
    }
}

/// Counts consecutive `q` presses and consecutive Ctrl-C presses. Any other key press resets
/// both; releases, repeats and bare modifier keys are ignored (Ctrl-C produces a bare Ctrl
/// press first).
#[derive(Debug, Default)]
struct QuitCounter {
    q: u32,
    ctrl_c: u32,
}

impl QuitCounter {
    const Q_NEEDED: u32 = 3;
    const CTRL_C_NEEDED: u32 = 2;

    /// Feed a key event; returns true when a quit sequence has been completed.
    fn feed(&mut self, key: &KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press || matches!(key.code, KeyCode::Modifier(_)) {
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c' | 'C') if ctrl => {
                self.q = 0;
                self.ctrl_c += 1;
            }
            KeyCode::Char('q') if key.modifiers.is_empty() => {
                self.ctrl_c = 0;
                self.q += 1;
            }
            _ => {
                self.q = 0;
                self.ctrl_c = 0;
            }
        }
        self.q >= Self::Q_NEEDED || self.ctrl_c >= Self::CTRL_C_NEEDED
    }
}

/// Print a line in raw mode (needs an explicit carriage return).
fn say(out: &mut impl Write, text: &str) -> io::Result<()> {
    write!(out, "{text}\r\n")?;
    out.flush()
}

fn run(use_crossterm: bool, mouse: bool) -> Result<()> {
    let mut out = io::stdout();

    enable_raw_mode()?;
    TERM_ACTIVE.store(true, Ordering::SeqCst);
    let _guard = TerminalGuard;
    execute!(out, EnableBracketedPaste)?;
    if !use_crossterm {
        input::enable()?;
        READER_ACTIVE.store(true, Ordering::SeqCst);
        if mouse {
            input::set_mouse_capture(true)?;
        }
    }

    say(
        &mut out,
        "keyprobe: does this terminal report a bare Ctrl press / release?",
    )?;
    say(
        &mut out,
        "Tap Ctrl (left and right) on its own, and type other keys.",
    )?;
    say(
        &mut out,
        "Paste multi-line text: it should show as one Paste event.",
    )?;
    say(
        &mut out,
        "Quit: press q three times in a row, or Ctrl-C twice.",
    )?;
    let reader = if use_crossterm {
        "crossterm (--crossterm)".to_string()
    } else {
        input::describe()
    };
    let mouse_note = if mouse && !use_crossterm {
        ", mouse reporting on"
    } else {
        ""
    };
    say(&mut out, &format!("reader: {reader}{mouse_note}"))?;

    let supported = supports_keyboard_enhancement().unwrap_or(false);
    say(
        &mut out,
        &format!(
            "keyboard enhancement supported: {}",
            if supported { "yes" } else { "no" }
        ),
    )?;
    if supported {
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
            | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES;
        match execute!(out, PushKeyboardEnhancementFlags(flags)) {
            Ok(()) => {
                FLAGS_PUSHED.store(true, Ordering::SeqCst);
                say(&mut out, &format!("pushed enhancement flags: {flags:?}"))?;
            }
            Err(e) => say(&mut out, &format!("pushing enhancement flags failed: {e}"))?,
        }
    } else {
        say(
            &mut out,
            "not pushing flags; events below are whatever the terminal reports anyway",
        )?;
    }
    if let Ok((w, h)) = terminal::size() {
        say(&mut out, &format!("terminal size: {w}x{h}"))?;
    }
    say(&mut out, "")?;
    say(&mut out, &Verdict::default().line())?;

    let mut verdict = Verdict::default();
    let mut quit = QuitCounter::default();
    let mut double_tap = keys::DoubleTap::default();
    loop {
        let ev = if use_crossterm {
            event::read()?
        } else {
            input::read()?
        };
        let now = std::time::Instant::now();
        say(&mut out, &format!("{ev:?}"))?;
        if let Event::Key(key) = &ev {
            say(&mut out, &format!("  {}", summarize_key(key)))?;
            if verdict.observe(key) {
                say(&mut out, &format!("  >> {}", verdict.line()))?;
            }
            if double_tap.key(key, now) {
                say(
                    &mut out,
                    "  >> double tap Ctrl (wi toggles INSERT / COMMAND)",
                )?;
            }
            if quit.feed(key) {
                break;
            }
        } else if !matches!(&ev, Event::Resize(..))
            && !matches!(&ev, Event::Mouse(m) if m.kind == event::MouseEventKind::Moved)
        {
            // As in `wi`: a paste, click or focus change breaks a tap.
            double_tap.interrupt();
        }
    }
    say(&mut out, &format!("final: {}", verdict.line()))?;
    if !use_crossterm {
        say(&mut out, &format!("reader: {}", input::describe()))?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        default_hook(info);
    }));
    let has = |flag: &str| std::env::args().any(|a| a == flag);
    run(has("--crossterm"), has("--mouse"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEventState;

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind,
            state: KeyEventState::NONE,
        }
    }

    fn press(c: char) -> KeyEvent {
        key(KeyCode::Char(c), KeyModifiers::NONE, KeyEventKind::Press)
    }

    fn ctrl_c() -> KeyEvent {
        key(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        )
    }

    fn bare(code: ModifierKeyCode, kind: KeyEventKind) -> KeyEvent {
        key(KeyCode::Modifier(code), KeyModifiers::CONTROL, kind)
    }

    #[test]
    fn summary_has_all_fields() {
        let s = summarize_key(&press('a'));
        assert_eq!(
            s,
            "code=Char('a') modifiers=KeyModifiers(0x0) kind=Press state=KeyEventState(0x0)"
        );
        let r = key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
        assert!(summarize_key(&r).contains("kind=Release"));
        let rep = key(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert!(summarize_key(&rep).contains("kind=Repeat"));
    }

    #[test]
    fn verdict_starts_no_and_flips_on_bare_ctrl() {
        let mut v = Verdict::default();
        assert!(v.line().starts_with("bare Ctrl reported: no"));
        assert!(!v.observe(&press('a')));
        assert!(!v.observe(&ctrl_c()));
        assert!(!v.reported());
        assert!(v.observe(&bare(ModifierKeyCode::LeftControl, KeyEventKind::Press)));
        assert!(v.observe(&bare(ModifierKeyCode::RightControl, KeyEventKind::Release)));
        assert!(v.line().starts_with("bare Ctrl reported: yes"));
        assert_eq!(v.presses, 1);
        assert_eq!(v.releases, 1);
    }

    #[test]
    fn verdict_ignores_other_modifiers_and_repeats() {
        let mut v = Verdict::default();
        assert!(!v.observe(&bare(ModifierKeyCode::LeftShift, KeyEventKind::Press)));
        assert!(!v.observe(&bare(ModifierKeyCode::LeftControl, KeyEventKind::Repeat)));
        assert!(!v.reported());
    }

    #[test]
    fn three_q_in_a_row_quit() {
        let mut q = QuitCounter::default();
        assert!(!q.feed(&press('q')));
        assert!(!q.feed(&press('q')));
        assert!(q.feed(&press('q')));
    }

    #[test]
    fn other_key_resets_q() {
        let mut q = QuitCounter::default();
        q.feed(&press('q'));
        q.feed(&press('q'));
        assert!(!q.feed(&press('x')));
        assert!(!q.feed(&press('q')));
        assert!(!q.feed(&press('q')));
        assert!(q.feed(&press('q')));
    }

    #[test]
    fn releases_and_bare_modifiers_do_not_reset() {
        let mut q = QuitCounter::default();
        q.feed(&press('q'));
        q.feed(&key(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        q.feed(&bare(ModifierKeyCode::LeftShift, KeyEventKind::Press));
        q.feed(&press('q'));
        assert!(q.feed(&press('q')));
    }

    #[test]
    fn ctrl_c_twice_quits() {
        let mut q = QuitCounter::default();
        assert!(!q.feed(&bare(ModifierKeyCode::LeftControl, KeyEventKind::Press)));
        assert!(!q.feed(&ctrl_c()));
        assert!(q.feed(&ctrl_c()));
    }

    #[test]
    fn ctrl_c_interrupted_does_not_quit() {
        let mut q = QuitCounter::default();
        q.feed(&ctrl_c());
        q.feed(&press('a'));
        assert!(!q.feed(&ctrl_c()));
        assert!(q.feed(&ctrl_c()));
    }
}
