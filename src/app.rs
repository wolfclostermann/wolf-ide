//! The `App` state machine and the event loop (clanker-wrangler §3.1, §3.3): panes, focus, mode,
//! every user action. Owns all UI state on the main thread.

mod mouse;

use std::io::Write;
use std::path::Path;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, MouseEventKind};
use ratatui::layout::Rect;
use uuid::Uuid;

use crate::clipboard;
use crate::input::{self, BareModifiers};
use crate::keys;
use crate::notice::Notices;
use crate::panics;
use crate::selection::Selection;
use crate::session::{self, Launch};
use crate::session_hook::{self, Report, SessionFile};
use crate::subagent::{Column, Config as ColumnConfig, Status as AgentStatus};
use crate::subagent_view::{self, Region};
use crate::term::{Status, Term};
use crate::transcript::SessionWatcher;
use crate::ui;

/// Lines of scrollback kept per pane (the config's `scrollback` default, SPEC §3.3).
pub const SCROLLBACK: usize = 10_000;
/// How long to wait for input before the next tick.
const EVENT_POLL: Duration = Duration::from_millis(50);
/// How long a copied selection flashes (SPEC §4.4 "Feedback").
pub const FLASH: Duration = Duration::from_millis(250);
/// Redraw at least this often while idle (clocks, file changes).
const IDLE_REDRAW: Duration = Duration::from_secs(1);
/// Transcript poll interval while something is running (SPEC §5.1).
const POLL_FAST: Duration = Duration::from_millis(500);
/// Transcript poll interval when nothing is.
const POLL_SLOW: Duration = Duration::from_secs(2);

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
    /// Bumped when the subagent column changes (new transcript lines, focus, mode).
    pub column_seq: u64,
    /// Whole seconds the running subagents have run, so their clocks tick once a second.
    pub clocks: u64,
    /// Bumped when the mouse changes what is shown (scrolling, selection).
    pub view_seq: u64,
    /// Which status-line notice is showing (`None`: none), so one appearing, being replaced and
    /// expiring each redraw.
    pub notice: Option<u64>,
    /// The copied selection is flashing.
    pub flash: bool,
}

/// How often to poll the subagent transcripts: fast while a subagent or the orchestrator is
/// working, slowly otherwise.
pub fn poll_interval(fast: bool) -> Duration {
    if fast { POLL_FAST } else { POLL_SLOW }
}

/// Whether a transcript poll is due, `since_last` after the previous one (`None`: never polled).
pub fn poll_due(since_last: Option<Duration>, fast: bool) -> bool {
    since_last.is_none_or(|d| d >= poll_interval(fast))
}

pub struct App {
    /// How the orchestrator was started; its session id follows `/clear` and `/resume`.
    launch: Launch,
    /// Where Claude reports session changes; `None` for another command, or if setting it up
    /// failed.
    session_file: Option<SessionFile>,
    term: Term,
    mode: Mode,
    quit: bool,
    /// Watches the session's `subagents/` folder; `None` if the projects root is unknown.
    watcher: Option<SessionWatcher>,
    /// The watched folder is the right one (it exists, or a scan found the session).
    located: bool,
    column: Column,
    column_seq: u64,
    last_poll: Option<Instant>,
    /// Where things were drawn last, for the mouse.
    areas: Option<ui::Areas>,
    regions: Vec<Region>,
    mouse: mouse::State,
    /// The orchestrator's screen as it was when the drag selecting in it began.
    frozen: Option<vt100::Parser>,
    view_seq: u64,
    /// Bytes for the real terminal (OSC 52 clipboard writes), written by the event loop.
    to_terminal: Vec<u8>,
    notices: Notices,
    /// The selection flashes until then (set when it is copied).
    flash_until: Option<Instant>,
    double_tap: keys::DoubleTap,
    /// Whether the terminal reports bare modifiers, as last heard from the input seam.
    bare_modifiers: BareModifiers,
    /// The notice that double-tap Ctrl is unavailable has been shown (it is shown once).
    double_tap_notice_shown: bool,
}

impl App {
    /// Start the orchestrator in `cwd` at the size the main pane will have in a `screen` this big.
    pub fn new(
        cwd: &Path,
        screen: Rect,
        launch: Launch,
        command_override: Option<&str>,
    ) -> Result<App> {
        let watcher =
            session::subagents_dir(cwd, &launch.session_id.to_string()).map(SessionWatcher::new);
        let mut notices = Notices::default();
        let mut session_file = None;
        let command = session::override_command(command_override).unwrap_or_else(|| {
            match create_session_file() {
                Ok(file) => session_file = Some(file),
                // Claude still works; only /clear and /resume go unnoticed.
                Err(e) => notices.show(
                    format!("Can't follow /clear and /resume: {e:#}"),
                    Instant::now(),
                ),
            }
            session::orchestrator_command(&launch, session_file.as_ref().map(SessionFile::settings))
        });
        let size = ui::layout(screen).main_term_size();
        let term = Term::spawn(cwd, &command, size, SCROLLBACK)?;
        Ok(App {
            launch,
            session_file,
            term,
            mode: Mode::Insert,
            quit: false,
            watcher,
            located: false,
            column: Column::new(ColumnConfig::default()),
            column_seq: 0,
            last_poll: None,
            areas: None,
            regions: Vec::new(),
            mouse: mouse::State::default(),
            frozen: None,
            view_seq: 0,
            to_terminal: Vec::new(),
            notices,
            flash_until: None,
            double_tap: keys::DoubleTap::default(),
            bare_modifiers: BareModifiers::Unknown,
            double_tap_notice_shown: false,
        })
    }

    pub fn launch(&self) -> &Launch {
        &self.launch
    }

    pub fn term(&self) -> &Term {
        &self.term
    }

    pub fn column(&self) -> &Column {
        &self.column
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Per-loop housekeeping: notice the orchestrator exiting, poll the subagent transcripts when
    /// due.
    pub fn tick(&mut self) {
        let now = Instant::now();
        self.term.poll_exit();
        self.poll_column(now);
        if let Some(thread) = panics::take_new() {
            self.notices.show(
                format!("Internal error in {thread}: a pane may be stuck, details on quit"),
                now,
            );
        }
        // Forward the pane's clipboard writes (clanker-wrangler §3.3).
        for (selector, data) in self.term.take_clipboard() {
            if let Some(seq) = clipboard::forward(&selector, &data) {
                self.to_terminal.extend(seq);
            }
        }
    }

    /// Bytes to write to the real terminal, outside the drawn frame.
    pub fn take_terminal_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.to_terminal)
    }

    /// The selection to highlight: the content area it lies in and the cells.
    pub fn selection(&self) -> Option<(Rect, Selection)> {
        self.mouse.selection()
    }

    /// The screen to show instead of the orchestrator's live one, while a selection is dragged
    /// in it (SPEC §4.4 "Selection").
    pub fn frozen_screen(&self) -> Option<&vt100::Screen> {
        self.frozen.as_ref().map(vt100::Parser::screen)
    }

    /// The status-line notice to show at `now`.
    pub fn notice(&self, now: Instant) -> Option<&str> {
        self.notices.text(now)
    }

    /// Whether double-tap Ctrl toggles the mode: on unless the terminal is known not to report
    /// bare modifiers (on Windows that is only known after the first key press).
    pub fn double_tap_enabled(&self) -> bool {
        !matches!(self.bare_modifiers, BareModifiers::NotReported(_))
    }

    /// What the input seam says about bare modifiers, at `now`. The first time it says they
    /// aren't reported, a notice says double-tap Ctrl is unavailable (SPEC §4.4).
    pub fn set_bare_modifiers(&mut self, support: BareModifiers, now: Instant) {
        if let BareModifiers::NotReported(why) = support
            && !self.double_tap_notice_shown
        {
            self.double_tap_notice_shown = true;
            self.notices.show(
                format!("Double-tap Ctrl unavailable ({why}): Ctrl-a for COMMAND"),
                now,
            );
        }
        if support != self.bare_modifiers {
            self.bare_modifiers = support;
            // The key hints depend on it.
            self.view_seq += 1;
        }
    }

    fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            Mode::Insert => Mode::Command,
            Mode::Command => Mode::Insert,
        };
    }

    /// Whether the selection is flashing after a copy, at `now`.
    pub fn flashing(&self, now: Instant) -> bool {
        self.flash_until.is_some_and(|t| now < t)
    }

    fn poll_column(&mut self, now: Instant) {
        // New lines would move the text under a drag; they are picked up after the release.
        if matches!(self.mouse.selecting(), Some(mouse::Target::Subagent(_))) {
            return;
        }
        let fast = self.column.any_running() || self.term.status() == Status::Working;
        let since = self.last_poll.map(|t| now.saturating_duration_since(t));
        if !poll_due(since, fast) {
            return;
        }
        self.last_poll = Some(now);
        if let Some(report) = self.session_file.as_mut().and_then(SessionFile::poll) {
            self.follow_session(&report);
        }
        self.locate_session();
        if let Some(watcher) = &mut self.watcher
            && self.column.sync(watcher, SystemTime::now())
        {
            self.column_seq += 1;
        }
    }

    /// Claude reported its session: after `/clear` or `/resume` a different one, whose subagents
    /// replace the column (SPEC §7.3).
    fn follow_session(&mut self, report: &Report) {
        let changed = report.session_id != self.launch.session_id;
        if !changed && self.located {
            return;
        }
        if changed {
            self.launch.session_id = report.session_id;
            self.column = Column::new(self.column.config().clone());
            self.column_seq += 1;
            self.mouse.clear_subagent_selection();
            self.watcher = None;
            self.located = false;
        }
        if let Some(dir) = report.subagents_dir() {
            self.watcher = Some(SessionWatcher::new(dir));
            self.located = true;
        }
    }

    /// Settles which folder to watch: the expected one once it exists, else the session's folder
    /// found by scanning the projects root (for slugs we couldn't predict). Retried on each poll
    /// until one of them works.
    fn locate_session(&mut self) {
        if self.located {
            return;
        }
        if self.watcher.as_ref().is_some_and(|w| w.dir().is_dir()) {
            self.located = true;
        } else if let Some(dir) = session::find_session_dir(&self.launch.session_id.to_string()) {
            self.watcher = Some(SessionWatcher::new(dir.join("subagents")));
            self.located = true;
        }
    }

    pub fn frame_key(&self) -> FrameKey {
        self.frame_key_at(Instant::now())
    }

    /// The frame key for a frame drawn at `now`.
    pub fn frame_key_at(&self, now: Instant) -> FrameKey {
        FrameKey {
            output_seq: self.term.output_seq(),
            status: self.term.status(),
            exit_code: self.term.exit_code(),
            mode: self.mode,
            column_seq: self.column_seq,
            clocks: self.running_seconds(),
            view_seq: self.view_seq,
            notice: self.notices.key(now),
            flash: self.flashing(now),
        }
    }

    fn running_seconds(&self) -> u64 {
        let now = SystemTime::now();
        self.column
            .agents()
            .iter()
            .filter(|a| a.status() == AgentStatus::Running)
            .map(|a| a.elapsed(now).as_secs())
            .sum()
    }

    /// Fit the orchestrator's PTY to its pane, and remember where the frame drawn at `now` puts
    /// everything, for the mouse.
    pub fn layout_frame(&mut self, areas: &ui::Areas, now: SystemTime) {
        self.term.resize(areas.main_term_size());
        self.areas = Some(*areas);
        self.regions = subagent_view::regions(&self.column, areas.subagents, now);
    }

    pub fn handle_event(&mut self, event: Event) {
        self.handle_event_at(event, Instant::now());
    }

    /// Handle `event` arriving at `now`.
    pub fn handle_event_at(&mut self, event: Event, now: Instant) {
        match &event {
            Event::Key(_) | Event::Resize(..) => {}
            Event::Mouse(m) if m.kind == MouseEventKind::Moved => {}
            // A paste, a click or a focus change breaks a tap in progress.
            _ => self.double_tap.interrupt(),
        }
        match event {
            Event::Key(key) => {
                // The detector sees every key event, releases included (SPEC §4.4). A bare Ctrl
                // encodes to nothing, so the taps themselves never reach the pane.
                if self.double_tap_enabled() && self.double_tap.key(&key, now) {
                    self.toggle_mode();
                } else if keys::is_press(&key) {
                    self.handle_key(key);
                }
            }
            Event::Paste(text) if self.mode == Mode::Insert => {
                self.typed_into_pane();
                let bracketed = self.term.parser().screen().bracketed_paste();
                self.term.write(keys::encode_paste(&text, bracketed));
            }
            // COMMAND-mode keys drive the UI, so a paste goes nowhere; say so (SPEC §4.4).
            Event::Paste(_) => self.notices.show("Paste ignored in COMMAND mode", now),
            Event::Mouse(ev) => self.handle_mouse(ev, now),
            _ => {}
        }
    }

    /// Input for the pane: back to the live screen, and the selection goes.
    fn typed_into_pane(&mut self) {
        let scrolled = self.term.scroll_to_live();
        let selected = self.mouse.clear_selection();
        self.frozen = None;
        if scrolled || selected {
            self.view_seq += 1;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        match self.mode {
            Mode::Insert => {
                if keys::is_command_key(&key) {
                    self.mode = Mode::Command;
                } else {
                    let app_cursor = self.term.parser().screen().application_cursor();
                    let bytes = keys::encode_key(&key, app_cursor);
                    // Only a key that reaches the pane ends scrollback and the selection (SPEC
                    // §4.4): a bare Shift / Ctrl / Alt encodes to nothing.
                    if !bytes.is_empty() {
                        self.typed_into_pane();
                        self.term.write(bytes);
                    }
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
                    KeyCode::Char('s') => {
                        self.column.focus_next();
                        self.column_seq += 1;
                    }
                    KeyCode::Char('S') => {
                        self.column.focus_prev();
                        self.column_seq += 1;
                    }
                    KeyCode::Char('f') => {
                        self.column.toggle_focused_mode();
                        self.column_seq += 1;
                    }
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

/// The session file for a new pane, with this program as the hook.
fn create_session_file() -> Result<SessionFile> {
    let dir = session_hook::sessions_dir().context("no data folder")?;
    let exe = std::env::current_exe().context("finding wi itself")?;
    SessionFile::create(&dir, Uuid::new_v4(), &exe)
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

/// The key of the frame just drawn, from the keys taken `before` and `after` drawing. Resizing
/// inside the draw may change the key, so it is taken again afterwards; but output parsed after
/// the pane was rendered must not count as drawn, so the output count is the one from before
/// (the screen rendered holds at least that much output).
pub fn drawn_key(before: &FrameKey, after: FrameKey) -> FrameKey {
    FrameKey {
        output_seq: before.output_seq,
        ..after
    }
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
        app.set_bare_modifiers(input::bare_modifiers(), Instant::now());

        let key = app.frame_key();
        if needs_draw(&key, last_key.as_ref(), last_draw.elapsed(), forced) {
            terminal.draw(|frame| {
                let areas = ui::layout(frame.area());
                let now = SystemTime::now();
                app.layout_frame(&areas, now);
                ui::draw(frame, app, &areas, now);
            })?;
            last_key = Some(drawn_key(&key, app.frame_key()));
            last_draw = Instant::now();
            forced = false;
        }

        if input::poll(EVENT_POLL)? {
            // Drain the queue so a paste or fast typing costs one frame, not one per key.
            loop {
                match input::read()? {
                    Event::Resize(..) => {
                        // Best effort: a terminal without some mode still works.
                        let _ = reset_modes();
                        terminal.clear()?;
                        forced = true;
                    }
                    ev => app.handle_event(ev),
                }
                if app.should_quit() || !input::poll(Duration::ZERO)? {
                    break;
                }
            }
        }

        let out = app.take_terminal_output();
        if !out.is_empty() {
            // Best effort: a terminal that ignores OSC 52 just doesn't get the clipboard.
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(&out).and_then(|_| stdout.flush());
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
            column_seq: 0,
            clocks: 0,
            view_seq: 0,
            notice: None,
            flash: false,
        }
    }

    /// Bare modifiers (reported on Windows) send nothing, so they leave scrollback and the
    /// selection alone; a key that reaches the pane ends both (SPEC §4.4).
    #[test]
    fn only_keys_sent_to_the_pane_end_scrollback_and_the_selection() {
        use ratatui::crossterm::event::{
            KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind,
        };
        let cwd = std::env::current_dir().unwrap();
        let screen = Rect::new(0, 0, 120, 40);
        let program = crate::platform::shell::echoing_program().join(" ");
        let mut app = App::new(&cwd, screen, Launch::new_session(), Some(&program)).unwrap();
        app.layout_frame(&ui::layout(screen), SystemTime::now());
        {
            let mut parser = app.term.parser();
            for i in 0..100 {
                parser.process(format!("line {i}\r\n").as_bytes());
            }
        }
        app.term.scroll(10);
        let mouse = |kind, column, row| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Left), 3, 3));
        app.handle_event(mouse(MouseEventKind::Drag(MouseButton::Left), 9, 4));
        assert!(app.selection().is_some());
        assert!(app.term.parser().screen().scrollback() > 0);

        for m in [
            ModifierKeyCode::LeftShift,
            ModifierKeyCode::LeftControl,
            ModifierKeyCode::RightAlt,
        ] {
            let mods = KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT;
            let key = KeyEvent::new_with_kind(KeyCode::Modifier(m), mods, KeyEventKind::Press);
            app.handle_event(Event::Key(key));
        }
        assert!(
            app.selection().is_some(),
            "a bare modifier kept the selection"
        );
        assert!(
            app.term.parser().screen().scrollback() > 0,
            "a bare modifier kept the view scrolled"
        );

        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        )));
        assert!(app.selection().is_none());
        assert_eq!(app.term.parser().screen().scrollback(), 0);
        if let Some(h) = app.close() {
            h.join().unwrap();
        }
    }

    fn test_app() -> App {
        let cwd = std::env::current_dir().unwrap();
        let screen = Rect::new(0, 0, 120, 40);
        let program = crate::platform::shell::echoing_program().join(" ");
        let mut app = App::new(&cwd, screen, Launch::new_session(), Some(&program)).unwrap();
        app.layout_frame(&ui::layout(screen), SystemTime::now());
        app
    }

    /// After `/clear` the column shows the new session's subagents, not the old one's, and the
    /// status line its id (SPEC §7.3).
    #[test]
    fn a_reported_session_change_replaces_the_column() {
        let root = std::env::temp_dir().join(format!("wi-test-follow-{}", Uuid::new_v4()));
        let mut app = test_app();
        let report = |agent: &str| {
            let session_id = Uuid::new_v4();
            let dir = root.join(session_id.to_string()).join("subagents");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("agent-{agent}.jsonl")), "").unwrap();
            let meta = r#"{"agentType":"scout","description":"d"}"#;
            std::fs::write(dir.join(format!("agent-{agent}.meta.json")), meta).unwrap();
            Report {
                session_id,
                transcript: Some(root.join(format!("{session_id}.jsonl"))),
            }
        };
        let ids = |app: &App| -> Vec<String> {
            let agents = app.column.agents().iter();
            agents.map(|a| a.id.clone()).collect()
        };
        let t0 = Instant::now();
        let first = report("one");
        app.follow_session(&first);
        app.poll_column(t0);
        assert_eq!(ids(&app), ["one"]);

        // The same session again (a compaction) changes nothing.
        let seq = app.column_seq;
        app.follow_session(&first);
        assert_eq!((app.column_seq, ids(&app).len()), (seq, 1));

        let second = report("two");
        app.follow_session(&second);
        assert_eq!(app.launch().session_id, second.session_id);
        assert!(ids(&app).is_empty() && app.column_seq > seq, "redraws");
        app.poll_column(t0 + POLL_SLOW);
        assert_eq!(ids(&app), ["two"]);
        finish(app);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn finish(app: App) {
        if let Some(h) = app.close() {
            h.join().unwrap();
        }
    }

    /// A paste in COMMAND mode is dropped with a notice, and nothing reaches the pane.
    #[test]
    fn a_paste_in_command_mode_shows_a_notice_and_sends_nothing() {
        let mut app = test_app();
        app.mode = Mode::Command;
        let t0 = Instant::now();
        let before = app.frame_key_at(t0);
        app.handle_event_at(Event::Paste("pasted-marker".into()), t0);
        assert_eq!(app.notice(t0), Some("Paste ignored in COMMAND mode"));
        assert_ne!(app.frame_key_at(t0), before, "the notice redraws");
        assert_eq!(
            app.frame_key_at(t0 + crate::notice::LIFETIME),
            before,
            "expiry redraws"
        );
        // An echoing program would show anything written to it.
        std::thread::sleep(Duration::from_millis(300));
        let screen = app.term.parser().screen().contents();
        assert!(!screen.contains("pasted-marker"), "nothing was written");
        finish(app);
    }

    /// Releasing a selection copies it, says how much, and flashes the cells for a moment.
    #[test]
    fn copying_a_selection_shows_a_notice_and_flashes() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut app = test_app();
        app.term.parser().process(b"abcdefghij\r\n");
        let t0 = Instant::now();
        let mouse = |kind, column| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row: 1,
                modifiers: KeyModifiers::NONE,
            })
        };
        let before = app.frame_key_at(t0);
        app.handle_event_at(mouse(MouseEventKind::Down(MouseButton::Left), 1), t0);
        app.handle_event_at(mouse(MouseEventKind::Drag(MouseButton::Left), 4), t0);
        assert_eq!(app.notice(t0), None, "nothing is copied before release");
        app.handle_event_at(mouse(MouseEventKind::Up(MouseButton::Left), 4), t0);
        assert_eq!(app.notice(t0), Some("Copied 4 characters"));
        assert!(!app.take_terminal_output().is_empty(), "OSC 52 written");
        assert!(app.flashing(t0));
        let shown = app.frame_key_at(t0);
        assert!(shown.flash && shown.notice.is_some());
        assert_ne!(shown, before);

        let flash_over = app.frame_key_at(t0 + FLASH);
        assert!(!flash_over.flash && flash_over.notice.is_some());
        assert_ne!(flash_over, shown, "the flash ending redraws");
        let gone = app.frame_key_at(t0 + crate::notice::LIFETIME);
        assert!(gone.notice.is_none());
        assert_ne!(gone, flash_over, "the notice expiring redraws");
        finish(app);
    }

    /// Output that scrolls the pane during a drag changes neither what is shown nor what is
    /// copied; after the release the pane is live again.
    #[test]
    fn output_during_a_drag_does_not_change_what_is_copied() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut app = test_app();
        app.term.parser().process(b"\x1b[2J\x1b[Habcdefghij\r\n");
        let t0 = Instant::now();
        let mouse = |kind, column| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row: 1,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.handle_event_at(mouse(MouseEventKind::Down(MouseButton::Left), 1), t0);
        app.term.parser().process(b"\x1b[2J\x1b[HXXXXXXXXXX\r\n");
        app.handle_event_at(mouse(MouseEventKind::Drag(MouseButton::Left), 4), t0);
        let frozen = app.frozen_screen().expect("frozen while dragging");
        assert!(frozen.contents().contains("abcdefghij"));
        app.handle_event_at(mouse(MouseEventKind::Up(MouseButton::Left), 4), t0);
        assert_eq!(app.take_terminal_output(), clipboard::osc52("abcd"));
        assert!(app.frozen_screen().is_none(), "live again");
        finish(app);
    }

    fn bare_ctrl(kind: ratatui::crossterm::event::KeyEventKind) -> Event {
        use ratatui::crossterm::event::{KeyModifiers, ModifierKeyCode};
        let mods = if kind == ratatui::crossterm::event::KeyEventKind::Release {
            KeyModifiers::NONE
        } else {
            KeyModifiers::CONTROL
        };
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftControl),
            mods,
            kind,
        ))
    }

    /// Two quick taps of Ctrl from `t0`.
    fn double_tap(app: &mut App, t0: Instant) {
        use ratatui::crossterm::event::KeyEventKind::{Press, Release};
        for (ms, kind) in [(0, Press), (50, Release), (100, Press), (150, Release)] {
            app.handle_event_at(bare_ctrl(kind), t0 + Duration::from_millis(ms));
        }
    }

    /// A double tap of Ctrl toggles INSERT and COMMAND (SPEC §4.4); the taps reach neither the
    /// pane nor its scrollback.
    #[test]
    fn a_double_tap_toggles_the_mode_and_sends_nothing() {
        let mut app = test_app();
        app.set_bare_modifiers(BareModifiers::Reported, Instant::now());
        {
            let mut parser = app.term.parser();
            for i in 0..100 {
                parser.process(format!("line {i}\r\n").as_bytes());
            }
        }
        app.term.scroll(10);
        let t0 = Instant::now();
        double_tap(&mut app, t0);
        assert_eq!(app.mode, Mode::Command);
        assert!(
            app.term.parser().screen().scrollback() > 0,
            "still scrolled"
        );
        double_tap(&mut app, t0 + Duration::from_secs(1));
        assert_eq!(app.mode, Mode::Insert, "toggles back");
        assert!(
            app.term.parser().screen().scrollback() > 0,
            "still scrolled"
        );
        assert_eq!(app.notice(t0), None);

        // A paste between the taps breaks it.
        use ratatui::crossterm::event::KeyEventKind::{Press, Release};
        let t1 = t0 + Duration::from_secs(2);
        let ms = |n| t1 + Duration::from_millis(n);
        app.handle_event_at(bare_ctrl(Press), ms(0));
        app.handle_event_at(bare_ctrl(Release), ms(50));
        app.handle_event_at(Event::Paste("p".into()), ms(70));
        app.handle_event_at(bare_ctrl(Press), ms(100));
        app.handle_event_at(bare_ctrl(Release), ms(150));
        assert_eq!(app.mode, Mode::Insert);
        finish(app);
    }

    /// Where bare modifiers aren't reported, double taps do nothing and a notice says so, once;
    /// Ctrl-a still works.
    #[test]
    fn without_bare_modifiers_a_notice_says_so_once() {
        use ratatui::crossterm::event::KeyModifiers;
        let mut app = test_app();
        let t0 = Instant::now();
        app.set_bare_modifiers(BareModifiers::Unknown, t0);
        assert!(app.double_tap_enabled());
        assert_eq!(app.notice(t0), None);
        app.set_bare_modifiers(BareModifiers::NotReported("no win32-input-mode"), t0);
        assert!(!app.double_tap_enabled());
        let shown = app.notice(t0).unwrap().to_string();
        assert!(shown.contains("Double-tap Ctrl unavailable") && shown.contains("Ctrl-a"));
        let later = t0 + crate::notice::LIFETIME;
        app.set_bare_modifiers(BareModifiers::NotReported("no win32-input-mode"), later);
        assert_eq!(app.notice(later), None, "shown once");

        double_tap(&mut app, later);
        assert_eq!(app.mode, Mode::Insert);
        app.handle_event_at(
            Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            later,
        );
        assert_eq!(app.mode, Mode::Command);
        finish(app);
    }

    /// A click without movement copies nothing and says nothing.
    #[test]
    fn an_empty_copy_shows_no_notice() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut app = test_app();
        let t0 = Instant::now();
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.handle_event_at(
                Event::Mouse(MouseEvent {
                    kind,
                    column: 3,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                }),
                t0,
            );
        }
        assert_eq!(app.notice(t0), None);
        assert!(!app.flashing(t0));
        finish(app);
    }
    #[test]
    fn polls_fast_when_busy_and_slow_when_idle() {
        let ms = Duration::from_millis;
        assert!(poll_due(None, false), "first poll is immediate");
        assert!(!poll_due(Some(ms(499)), true));
        assert!(poll_due(Some(ms(500)), true));
        assert!(!poll_due(Some(ms(1999)), false));
        assert!(poll_due(Some(ms(2000)), false));
        assert_eq!(poll_interval(true), ms(500));
        assert_eq!(poll_interval(false), ms(2000));
    }

    #[test]
    fn a_changed_column_or_clock_redraws() {
        let k = key(1, Status::Idle);
        let short = Duration::from_millis(100);
        let mut seq = k.clone();
        seq.column_seq = 1;
        assert!(needs_draw(&seq, Some(&k), short, false));
        let mut clock = k.clone();
        clock.clocks = 1;
        assert!(needs_draw(&clock, Some(&k), short, false));
    }

    #[test]
    fn output_arriving_during_a_draw_is_drawn_next_pass() {
        let short = Duration::from_millis(100);
        let before = key(1, Status::Idle);
        // Output parsed while the frame was being drawn, and a resize changed the status.
        let after = key(2, Status::Working);
        let drawn = drawn_key(&before, after.clone());
        assert_eq!(drawn.output_seq, 1);
        assert_eq!(drawn.status, Status::Working);
        assert!(needs_draw(&after, Some(&drawn), short, false));
        assert!(!needs_draw(&drawn, Some(&drawn), short, false));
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
