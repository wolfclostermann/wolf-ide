//! `wi`: wolf-ide, a terminal UI for running Claude Code sessions per project and task.
//!
//! Milestones 1 and 2 (docs/SPEC.md §9) are done, and milestone 3 is being built. `app` holds several
//! workspaces, each a `claude` orchestrator on a PTY with the subagent column replaying its subagents'
//! transcripts live, and a sidebar listing the tracker's projects and tasks, where `N` creates a task
//! and `Enter` opens one in worktrees of its own. Of milestone 3, `v` in the sidebar reads a task's or
//! project's Markdown files over the main area (`viewer`, rendered by `markdown`), and a workspace can
//! tile several panes in that area (`tiling`, `app::pane`), where `!` opens a shell (`app::shell`) and `e` an editor (`app::editor`).
//! `x` hides a pane or a session, and `X` ends it (`app::closing`), with what its programs
//! started (`platform::descendants`).

mod app;
mod brief;
mod cli;
mod clipboard;
#[allow(dead_code)]
// Some settings are read by nothing yet.
mod config;
mod form;
mod form_view;
mod git;
mod input;
mod keys;
mod markdown;
mod mouse;
mod notice;
mod panics;
mod platform;
mod repo_scan;
mod selection;
mod session;
mod session_hook;
mod sidebar;
mod sidebar_view;
mod subagent;
mod subagent_view;
mod task_lock;
mod term;
mod tiling;
#[allow(dead_code, unused_imports)]
// Editing waits for the panes that change tasks (milestone 3 on).
mod tracker;
mod transcript;
mod ui;
mod version;
mod viewer;
mod viewer_view;

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context;
use config::Config;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use ratatui::crossterm::terminal::{
    self, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::crossterm::{cursor, execute};
use ratatui::layout::Rect;

/// How long to wait on quit for the orchestrators, all together, to be killed and reaped.
const QUIT_REAP_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether the alternate screen was entered and still has to be left.
static ALTERNATE_SCREEN: AtomicBool = AtomicBool::new(false);

fn main() -> anyhow::Result<()> {
    // Before anything touches the terminal.
    let launch = match cli::parse(std::env::args_os().skip(1))? {
        cli::Cli::Version => {
            println!("{}", version::line());
            return Ok(());
        }
        cli::Cli::SessionHook(file) => return session_hook::record(io::stdin().lock(), &file),
        cli::Cli::Run(launch) => launch,
    };

    if platform::console::is_classic() {
        anyhow::bail!(
            "wi doesn't run in a classic console window. Start it in Windows Terminal (wt.exe)."
        );
    }

    let cwd = std::env::current_dir().context("reading the current directory")?;
    let (cols, rows) = terminal::size().context("reading the terminal size")?;
    let command_override = std::env::var(session::COMMAND_ENV).ok();

    let data = config::data_dir();
    let loaded = match &data {
        Some(dir) => config::load(dir),
        None => config::Loaded {
            config: Config::default(),
            warnings: vec!["No data folder: using the default settings".to_string()],
        },
    };
    let tracker_dir = loaded.config.tracker.dir.clone();

    // Spawn before taking over the terminal so a failure prints normally.
    let mut app = app::App::new(
        &cwd,
        Rect::new(0, 0, cols, rows),
        launch,
        command_override.as_deref(),
        loaded.config,
        data.as_deref(),
    )?;
    app.show_warnings(loaded.warnings, Instant::now());
    app.watch_tracker(tracker_dir);

    panics::install(restore_terminal);
    let result = in_terminal(
        enter_terminal,
        || {
            let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
            terminal.clear()?;
            app::run(&mut terminal, &mut app, set_modes)
        },
        restore_terminal,
    );
    panics::print_background();

    // The terminal is back; now make sure the orchestrators are gone, without hanging on them.
    wait_for_reapers(&app.close(), QUIT_REAP_TIMEOUT);
    result
}

/// Wait until all of `reapers` have finished, for at most `timeout` in total.
fn wait_for_reapers(reapers: &[JoinHandle<()>], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !reapers.iter().all(JoinHandle::is_finished) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Run `body` between `enter` and `restore`. `restore` also runs when `enter` fails, which may be
/// partway, with raw mode already on.
fn in_terminal(
    enter: impl FnOnce() -> anyhow::Result<()>,
    body: impl FnOnce() -> anyhow::Result<()>,
    restore: impl FnOnce(),
) -> anyhow::Result<()> {
    let result = enter().and_then(|()| body());
    restore();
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
    ALTERNATE_SCREEN.store(true, Ordering::SeqCst);
    execute!(io::stdout(), EnterAlternateScreen).context("entering the alternate screen")?;
    // Best effort: without it double-tap Ctrl is off and the app says so (SPEC §4.4).
    let _ = input::enable_keyboard();
    set_modes()?;
    Ok(())
}

/// Put the terminal back as we found it, however far [`enter_terminal`] got. Safe to call more
/// than once and from a panic.
fn restore_terminal() {
    input::restore();
    let mut out = io::stdout();
    let _ = execute!(out, DisableBracketedPaste);
    // Leaving a screen never entered would move the cursor.
    if ALTERNATE_SCREEN.swap(false, Ordering::SeqCst) {
        let _ = execute!(out, LeaveAlternateScreen);
    }
    let _ = execute!(out, cursor::Show);
    let _ = disable_raw_mode();
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The timeout is for all of them, not for each.
    #[test]
    fn quitting_waits_for_all_reapers_within_one_timeout() {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let stopped = std::sync::Arc::new(std::sync::Mutex::new(stopped));
        let stuck: Vec<_> = (0..5)
            .map(|_| {
                let stopped = stopped.clone();
                std::thread::spawn(move || {
                    let _ = stopped.lock().unwrap().recv();
                })
            })
            .collect();
        let start = Instant::now();
        wait_for_reapers(&stuck, Duration::from_millis(200));
        let waited = start.elapsed();
        assert!(waited >= Duration::from_millis(200), "{waited:?}");
        assert!(waited < Duration::from_millis(800), "{waited:?}");

        drop(stop);
        wait_for_reapers(&stuck, Duration::from_secs(10));
        assert!(stuck.iter().all(JoinHandle::is_finished));
    }

    #[test]
    fn a_failed_start_still_restores_the_terminal() {
        let restored = Cell::new(0);
        let result = in_terminal(
            || anyhow::bail!("no VT input"),
            || panic!("must not run"),
            || restored.set(restored.get() + 1),
        );
        assert_eq!(result.unwrap_err().to_string(), "no VT input");
        assert_eq!(restored.get(), 1);
    }
}
