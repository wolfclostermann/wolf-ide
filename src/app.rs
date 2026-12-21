//! The `App` state machine and the event loop (clanker-wrangler §3.1, §3.3): panes, focus, mode,
//! every user action. Owns all UI state on the main thread.

use std::path::Path;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent};
use ratatui::layout::Rect;

use crate::keys;
use crate::session::{self, Launch};
use crate::term::{Status, Term};
use crate::ui;

/// Lines of scrollback kept per pane (the config's `scrollback` default, SPEC §3.3).
pub const SCROLLBACK: usize = 10_000;
/// How long to wait for input before the next tick.
const EVENT_POLL: Duration = Duration::from_millis(50);
/// Redraw at least this often while idle (clocks, file changes).
const IDLE_REDRAW: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Keys go to the focused pane.
    Insert,
    /// Single keys drive the UI.
    Command,
}

/// Everything a frame shows that can change without user input; a redraw happens only when this
/// changes (or once a second).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FrameKey {
    pub output_seq: u64,
    pub status: Status,
    pub exit_code: Option<u32>,
    pub mode: Mode,
}

pub struct App {
    launch: Launch,
    term: Term,
    mode: Mode,
    quit: bool,
}

impl App {
    /// Start the orchestrator in `cwd` at the size the main pane will have in a `screen` this big.
    pub fn new(cwd: &Path, screen: Rect, command_override: Option<&str>) -> Result<App> {
        let launch = Launch::new_session();
        let command = session::orchestrator_command(&launch, command_override);
        let size = ui::layout(screen).main_term_size();
        let term = Term::spawn(cwd, &command, size, SCROLLBACK)?;
        Ok(App {
            launch,
            term,
            mode: Mode::Insert,
            quit: false,
        })
    }

    pub fn launch(&self) -> &Launch {
        &self.launch
    }

    pub fn term(&self) -> &Term {
        &self.term
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Per-loop housekeeping: notice the orchestrator exiting.
    pub fn tick(&mut self) {
        self.term.poll_exit();
    }

    pub fn frame_key(&self) -> FrameKey {
        FrameKey {
            output_seq: self.term.output_seq(),
            status: self.term.status(),
            exit_code: self.term.exit_code(),
            mode: self.mode,
        }
    }

    /// Fit the orchestrator's PTY to its pane.
    pub fn resize_panes(&mut self, areas: &ui::Areas) {
        self.term.resize(areas.main_term_size());
    }

    pub fn handle_event(&mut self, event: Event) {
        match event {
            Event::Key(key) if keys::is_press(&key) => self.handle_key(key),
            Event::Paste(text) if self.mode == Mode::Insert => {
                let bracketed = self.term.parser().screen().bracketed_paste();
                self.term.write(keys::encode_paste(&text, bracketed));
            }
            _ => {}
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        match self.mode {
            Mode::Insert => {
                if keys::is_command_key(&key) {
                    self.mode = Mode::Command;
                } else {
                    let app_cursor = self.term.parser().screen().application_cursor();
                    self.term.write(keys::encode_key(&key, app_cursor));
                }
            }
            Mode::Command => {
                if keys::is_command_key(&key) {
                    // Pressed twice: send it through.
                    self.term.write(vec![0x01]);
                    self.mode = Mode::Insert;
                    return;
                }
                match key.code {
                    KeyCode::Char('q') => self.quit = true,
                    KeyCode::Char('i') | KeyCode::Esc => self.mode = Mode::Insert,
                    _ => {}
                }
            }
        }
    }

    /// Kill the orchestrator; the returned handle finishes once it is gone.
    pub fn close(self) -> Option<JoinHandle<()>> {
        self.term.close()
    }
}

/// Whether to draw this pass (clanker-wrangler §3.3): on a changed frame key, after a resize, or
/// once a second.
pub fn needs_draw(
    key: &FrameKey,
    last: Option<&FrameKey>,
    since_draw: Duration,
    forced: bool,
) -> bool {
    forced || last != Some(key) || since_draw >= IDLE_REDRAW
}

/// The event loop. `reset_modes` re-sends the terminal modes after a resize (which may mean a
/// new terminal after a reattach).
pub fn run<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    reset_modes: impl Fn() -> std::io::Result<()>,
) -> Result<()>
where
    B::Error: Send + Sync + 'static,
{
    let mut last_key: Option<FrameKey> = None;
    let mut last_draw = Instant::now();
    let mut forced = true;

    while !app.should_quit() {
        app.tick();

        let key = app.frame_key();
        if needs_draw(&key, last_key.as_ref(), last_draw.elapsed(), forced) {
            terminal.draw(|frame| {
                let areas = ui::layout(frame.area());
                app.resize_panes(&areas);
                ui::draw(frame, app, &areas);
            })?;
            // Resizing may have changed the key; take it after drawing.
            last_key = Some(app.frame_key());
            last_draw = Instant::now();
            forced = false;
        }

        if event::poll(EVENT_POLL)? {
            // Drain the queue so a paste or fast typing costs one frame, not one per key.
            loop {
                match event::read()? {
                    Event::Resize(..) => {
                        // Best effort: a terminal without some mode still works.
                        let _ = reset_modes();
                        terminal.clear()?;
                        forced = true;
                    }
                    ev => app.handle_event(ev),
                }
                if app.should_quit() || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seq: u64, status: Status) -> FrameKey {
        FrameKey {
            output_seq: seq,
            status,
            exit_code: None,
            mode: Mode::Insert,
        }
    }

    #[test]
    fn draws_only_on_change_or_each_second() {
        let k = key(1, Status::Idle);
        let short = Duration::from_millis(100);
        assert!(needs_draw(&k, None, short, false), "first frame");
        assert!(!needs_draw(&k, Some(&k), short, false), "nothing changed");
        assert!(needs_draw(&k, Some(&k), Duration::from_secs(1), false));
        assert!(needs_draw(&k, Some(&k), short, true), "forced by resize");
        assert!(needs_draw(&key(2, Status::Idle), Some(&k), short, false));
        assert!(needs_draw(&key(1, Status::Working), Some(&k), short, false));
        let mut cmd = k.clone();
        cmd.mode = Mode::Command;
        assert!(needs_draw(&cmd, Some(&k), short, false));
    }
}
