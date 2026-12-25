//! `wi`: wolf-ide, a terminal UI for running Claude Code sessions per project and task.
//!
//! Milestone 1 (docs/SPEC.md §9): one hard-coded task, a `claude` orchestrator on a PTY in the
//! main pane and the subagent column replaying its subagents' transcripts live.

mod app;
mod clipboard;
mod input;
mod keys;
mod mouse;
mod notice;
mod platform;
mod selection;
mod session;
mod subagent;
mod subagent_view;
mod term;
mod transcript;
mod ui;
mod version;

use std::io::{self, Write};
use std::time::{Duration, Instant};

use anyhow::Context;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use ratatui::crossterm::terminal::{
    self, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::crossterm::{cursor, execute};
use ratatui::layout::Rect;

/// How long to wait on quit for the orchestrator to be killed and reaped.
const QUIT_REAP_TIMEOUT: Duration = Duration::from_secs(2);

fn main() -> anyhow::Result<()> {
    // Before anything touches the terminal. Other arguments are ignored, as before.
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("{}", version::line());
        return Ok(());
    }

    let cwd = std::env::current_dir().context("reading the current directory")?;
    let (cols, rows) = terminal::size().context("reading the terminal size")?;
    let command_override = std::env::var(session::COMMAND_ENV).ok();

    // Spawn before taking over the terminal so a failure prints normally.
    let mut app = app::App::new(
        &cwd,
        Rect::new(0, 0, cols, rows),
        command_override.as_deref(),
    )?;

    install_panic_hook();
    enter_terminal()?;
    let result = (|| {
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        terminal.clear()?;
        app::run(&mut terminal, &mut app, set_modes)
    })();
    restore_terminal();

    // The terminal is back; now make sure the orchestrator is gone, without hanging on it.
    if let Some(reaper) = app.close() {
        let deadline = Instant::now() + QUIT_REAP_TIMEOUT;
        while !reaper.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    result
}

/// The modes `wi` needs from the real terminal. Sent at start and again after every resize.
fn set_modes() -> io::Result<()> {
    // Best effort: keys still work without bracketed paste (pastes then arrive as keys), and
    // without mouse reporting the terminal keeps the mouse to itself.
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    let _ = input::set_mouse_capture(true);
    Ok(())
}

fn enter_terminal() -> anyhow::Result<()> {
    enable_raw_mode().context("enabling raw mode")?;
    input::enable().context("switching the terminal to VT input")?;
    execute!(io::stdout(), EnterAlternateScreen).context("entering the alternate screen")?;
    // Best effort: without it double-tap Ctrl is off and the app says so (SPEC §4.4).
    let _ = input::enable_keyboard();
    set_modes()?;
    Ok(())
}

/// Put the terminal back as we found it. Safe to call more than once and from a panic.
fn restore_terminal() {
    input::restore();
    let mut out = io::stdout();
    let _ = execute!(
        out,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        cursor::Show
    );
    let _ = disable_raw_mode();
    let _ = out.flush();
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}
