//! One workspace (SPEC §4.2): what `1`–`9` switch between. It holds everything that belongs to one
//! orchestrator: its terminal, the Claude session it is in, its subagent column, and what the
//! mouse is doing in them. [`App`](super::App) keeps the list and says which one is shown; the
//! mode, notices and the real terminal are the app's, so what a workspace wants from those it
//! returns as [`Effect`]s.
//!
//! A workspace that isn't shown keeps running: its threads parse the output, and
//! [`Workspace::tick`] notices the exit and follows the session and its subagents.

use std::path::Path;
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, anyhow, ensure};
use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use uuid::Uuid;

use super::mouse::{self as routing, Action, PaneMouse, Target};
use super::{FLASH, poll_due};
use crate::brief::{self, BriefFile};
use crate::config::Config;
use crate::mouse;
use crate::selection::{self, Selection};
use crate::session::{self, Launch};
use crate::session_hook::{self, Report, SessionFile};
use crate::subagent::{Column, Status as AgentStatus};
use crate::subagent_view::{self, Region};
use crate::task_lock::TaskLock;
use crate::term::{Size, Status, Term};
use crate::transcript::SessionWatcher;
use crate::ui;

/// Tells workspaces apart for as long as `wi` runs. Their position in the list won't do: it moves
/// when an earlier one closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceId(pub(crate) u64);

/// How the keys scroll the focused pane (SPEC §4.4 "Vim keys").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    HalfUp,
    HalfDown,
    Top,
    /// Back to following the latest output.
    Follow,
}

/// What a mouse event in a workspace asks of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Back to INSERT.
    Insert,
    /// This text was selected: copy it to the clipboard.
    Copy(String),
}

/// What a workspace starts with.
pub struct Start<'a> {
    pub cwd: &'a Path,
    pub size: Size,
    pub launch: Launch,
    pub command_override: Option<&'a str>,
    pub config: &'a Config,
    /// `wi`'s data folder, if there is one.
    pub data: Option<&'a Path>,
    /// `None` for an ad-hoc agent.
    pub task: Option<ForTask>,
}

/// The task a workspace is for.
pub struct ForTask {
    pub id: String,
    pub title: String,
    pub brief: Option<String>,
}

/// One orchestrator and everything that is its own.
pub struct Workspace {
    id: WorkspaceId,
    /// What the sidebar calls it when it isn't listed as a task: the folder it was started in, by
    /// its last part, or the task's title at the time.
    name: String,
    /// The id of the tracker task it is for, which stays the same while its title and folder may
    /// change; `None` for an ad-hoc agent.
    task: Option<String>,
    /// Tells other instances that the task is open here (SPEC §3.4).
    lock: Option<TaskLock>,
    /// Removed with the workspace.
    _brief: Option<BriefFile>,
    /// How the orchestrator was started; its session id follows `/clear` and `/resume`.
    launch: Launch,
    /// Where Claude reports session changes; `None` for another command, or if setting it up
    /// failed.
    session_file: Option<SessionFile>,
    /// Claude has reported its session, so it really started.
    reported: bool,
    term: Term,
    /// Watches the session's `subagents/` folder; `None` if the projects root is unknown.
    watcher: Option<SessionWatcher>,
    /// The watched folder is the right one (it exists, or a scan found the session).
    located: bool,
    column: Column,
    column_seq: u64,
    last_poll: Option<Instant>,
    /// Where the subagents were drawn last, for the mouse. Empty until drawn after being shown.
    regions: Vec<Region>,
    mouse: routing::State,
    /// The orchestrator's screen as it was when the drag selecting in it began.
    frozen: Option<vt100::Parser>,
    /// Bumped when the mouse changes what is shown (scrolling, selection).
    view_seq: u64,
    /// The selection flashes until then (set when it is copied).
    flash_until: Option<Instant>,
}

impl Workspace {
    /// Start an orchestrator. Also returns a warning to show if it runs with something missing.
    pub fn open(id: WorkspaceId, start: Start) -> Result<(Workspace, Option<String>)> {
        let Start {
            cwd,
            size,
            mut launch,
            command_override,
            config,
            data,
            task,
        } = start;
        // portable-pty would start the program in the home folder instead.
        ensure!(cwd.is_dir(), "{} is not a folder", cwd.display());
        let watcher =
            session::subagents_dir(cwd, &launch.session_id.to_string()).map(SessionWatcher::new);
        let mut warning = None;
        let mut session_file = None;
        let mut brief = None;
        let command = match session::override_command(command_override) {
            Some(command) => command,
            None => {
                let sessions = data.map(|dir| dir.join(session_hook::DIR));
                let sessions = sessions.as_deref().context("no data folder");
                // The pane's key: its files are named after it.
                let key = Uuid::new_v4();
                if let Some(text) = task.as_ref().and_then(|t| t.brief.as_deref()) {
                    let file = sessions
                        .as_ref()
                        .map_err(|e| anyhow!("{e}"))
                        .and_then(|dir| BriefFile::create(dir, key, text))
                        .context("its brief can't be written")?;
                    launch.brief_file = Some(file.path().to_path_buf());
                    brief = Some(file);
                }
                match sessions.and_then(|dir| create_session_file(dir, key)) {
                    Ok(file) => session_file = Some(file),
                    // Claude still works; only /clear and /resume go unnoticed.
                    Err(e) => warning = Some(format!("Can't follow /clear and /resume: {e:#}")),
                }
                let settings = session_file.as_ref().map(SessionFile::settings);
                session::orchestrator_command(&config.command, &launch, settings)
            }
        };
        let env: &[_] = if task.is_some() { &[brief::ENV] } else { &[] };
        let term = Term::spawn(cwd, &command, env, size, config.scrollback)?;
        let folder = || {
            let name = cwd.file_name().unwrap_or(cwd.as_os_str());
            name.to_string_lossy().into_owned()
        };
        let (task, title) = task.map(|t| (t.id, t.title)).unzip();
        let workspace = Workspace {
            id,
            name: title.filter(|t| !t.is_empty()).unwrap_or_else(folder),
            task,
            lock: None,
            _brief: brief,
            launch,
            session_file,
            reported: false,
            term,
            watcher,
            located: false,
            column: Column::new(config.subagents.clone()),
            column_seq: 0,
            last_poll: None,
            regions: Vec::new(),
            mouse: routing::State::default(),
            frozen: None,
            view_seq: 0,
            flash_until: None,
        };
        Ok((workspace, warning))
    }

    pub fn id(&self) -> WorkspaceId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn task(&self) -> Option<&str> {
        self.task.as_deref()
    }

    #[cfg(test)]
    pub fn set_task(&mut self, task: &str) {
        self.task = Some(task.to_string());
    }

    /// The lock on its task: the one it is given is kept until its orchestrator is gone.
    pub fn lock_mut(&mut self) -> &mut Option<TaskLock> {
        &mut self.lock
    }

    /// The session to go on with once the orchestrator has exited; `None` if there is nothing to
    /// resume, or if resuming it was tried and Claude didn't start.
    pub fn session_to_resume(&mut self) -> Option<Uuid> {
        self.poll_session_file();
        if self.launch.resume && !self.reported {
            return None;
        }
        let id = self.launch.session_id;
        session::has_transcript(&id.to_string()).then_some(id)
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

    pub fn column_seq(&self) -> u64 {
        self.column_seq
    }

    pub fn view_seq(&self) -> u64 {
        self.view_seq
    }

    /// The selection to highlight: the content area it lies in and the cells.
    pub fn selection(&self) -> Option<(Rect, Selection)> {
        self.mouse.selection()
    }

    /// Whether a button pressed on the program is still down: its drags and release are owed
    /// to the program wherever they happen.
    pub fn forwarding(&self) -> bool {
        self.mouse.forwarding()
    }

    /// The screen to show instead of the orchestrator's live one, while a selection is dragged
    /// in it (SPEC §4.4 "Selection").
    pub fn frozen_screen(&self) -> Option<&vt100::Screen> {
        self.frozen.as_ref().map(vt100::Parser::screen)
    }

    /// Whether the selection is flashing after a copy, at `now`.
    pub fn flashing(&self, now: Instant) -> bool {
        self.flash_until.is_some_and(|t| now < t)
    }

    /// Whole seconds the running subagents have run, added up.
    pub fn running_seconds(&self) -> u64 {
        let now = SystemTime::now();
        self.column
            .agents()
            .iter()
            .filter(|a| a.status() == AgentStatus::Running)
            .map(|a| a.elapsed(now).as_secs())
            .sum()
    }

    /// Change the subagent column (focus, pane mode), and have it redrawn.
    pub fn change_column(&mut self, change: impl FnOnce(&mut Column)) {
        change(&mut self.column);
        self.column_seq += 1;
    }

    /// `h`: from the subagent column to the main pane.
    pub fn focus_main(&mut self) {
        if self.column.focused().is_some() {
            self.change_column(|c| c.set_focus(None));
        }
    }

    /// `l`: from the main pane into the subagent column, if it has anything in it.
    pub fn focus_column(&mut self) {
        if self.column.focused().is_none() && !self.column.agents().is_empty() {
            self.change_column(Column::focus_last);
        }
    }

    /// `j` / `k`: the next or previous subagent, while the column is focused.
    pub fn step_in_column(&mut self, forward: bool) {
        if self.column.focused().is_some() {
            self.change_column(if forward {
                Column::focus_next
            } else {
                Column::focus_prev
            });
        }
    }

    /// `Ctrl-d`, `Ctrl-u`, `g`, `G`: scroll the focused pane, with the panes in `areas` at
    /// `now`. Nothing is ever sent to the program.
    pub fn scroll_focused(&mut self, scroll: Scroll, areas: &ui::Areas, now: SystemTime) {
        // A pane holds still while a selection is dragged, as it does for the wheel.
        if self.mouse.selecting().is_some() {
            return;
        }
        let half = |height: u16| (height as isize / 2).max(1);
        let Some(id) = self.column.focused().map(str::to_owned) else {
            // The alternate screen has no scrollback.
            if self.term.parser().screen().alternate_screen() {
                return;
            }
            let half = half(areas.main_inner().height);
            let offset = |term: &Term| term.parser().screen().scrollback();
            let before = offset(&self.term);
            match scroll {
                Scroll::HalfUp => self.term.scroll(half),
                Scroll::HalfDown => self.term.scroll(-half),
                Scroll::Top => self.term.scroll(isize::MAX),
                Scroll::Follow => {
                    self.term.scroll_to_live();
                }
            }
            if offset(&self.term) != before {
                self.view_seq += 1;
            }
            return;
        };
        // Laid out afresh: focus may have moved since the last frame was drawn.
        let Some(inner) = subagent_view::regions(&self.column, areas.subagents, now)
            .iter()
            .find(|r| r.id == id && r.pane)
            .map(Region::inner)
            .filter(|inner| !inner.is_empty())
        else {
            return;
        };
        match scroll {
            Scroll::HalfUp => self.scroll_subagent(&id, -half(inner.height), inner),
            Scroll::HalfDown => self.scroll_subagent(&id, half(inner.height), inner),
            Scroll::Top => self.scroll_subagent(&id, isize::MIN, inner),
            Scroll::Follow => {
                if self.column.get(&id).is_some_and(|a| a.scroll.is_some()) {
                    self.change_column(|c| c.set_scroll(&id, None));
                }
            }
        }
    }

    /// Scroll subagent `id`'s pane, whose content area is `inner`, by `delta` lines (negative:
    /// up), clamped to its content.
    fn scroll_subagent(&mut self, id: &str, delta: isize, inner: Rect) {
        let Some(agent) = self.column.get(id) else {
            return;
        };
        let total = subagent_view::content_len(agent, inner.width);
        let top = mouse::scroll_top(agent.scroll, delta, total, inner.height as usize);
        if top != agent.scroll {
            self.change_column(|c| c.set_scroll(id, top));
        }
    }

    /// Per-loop housekeeping, `shown` or not: notice the orchestrator exiting, and poll the
    /// session file and the subagent transcripts when due.
    pub fn tick(&mut self, shown: bool, now: Instant) {
        self.term.poll_exit();
        self.poll_column(shown, now);
    }

    fn poll_column(&mut self, shown: bool, now: Instant) {
        // New lines would move the text under a drag; they are picked up after the release.
        if matches!(self.mouse.selecting(), Some(Target::Subagent(_))) {
            return;
        }
        // Nobody sees a hidden column, so it can wait (SPEC §5.1); `on_shown` catches up.
        let fast = shown && (self.column.any_running() || self.term.status() == Status::Working);
        let since = self.last_poll.map(|t| now.saturating_duration_since(t));
        if !poll_due(since, fast) {
            return;
        }
        self.last_poll = Some(now);
        self.poll_session_file();
        self.locate_session();
        if let Some(watcher) = &mut self.watcher
            && self.column.sync(watcher, SystemTime::now())
        {
            self.column_seq += 1;
        }
    }

    fn poll_session_file(&mut self) {
        if let Some(report) = self.session_file.as_mut().and_then(SessionFile::poll) {
            self.reported = true;
            self.follow_session(&report);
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

    /// Fit the orchestrator's PTY to its pane, and remember where the frame drawn at `now` puts
    /// the subagents, for the mouse. Only the shown workspace is laid out, so one in the
    /// background is resized when it is next shown (SPEC §4.2).
    pub fn layout_frame(&mut self, areas: &ui::Areas, now: SystemTime) {
        self.term.resize(areas.main_term_size());
        self.regions = subagent_view::regions(&self.column, areas.subagents, now);
    }

    /// This workspace is now the shown one: its transcripts are polled on the next tick, so the
    /// first frame is up to date.
    pub fn on_shown(&mut self) {
        self.last_poll = None;
        // Clipboard writes since the last tick came from the background: dropped.
        self.term.take_clipboard();
        // What was drawn last time may not be where it will be drawn now.
        self.regions.clear();
    }

    /// Another workspace is shown from now on. A drag in progress ends: a selection is dropped
    /// uncopied, and the program gets the releases of the buttons pressed on it. A finished
    /// selection, the scrollback position and the subagent focus stay. Returns whether a button
    /// was held, so its drags and release still to come belong to nobody.
    pub fn on_hidden(&mut self) -> bool {
        let interrupted = self.mouse.interrupt();
        self.frozen = None;
        for (button, cell) in interrupted.releases {
            let release = MouseEvent {
                kind: MouseEventKind::Up(button),
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            };
            if let Some(bytes) = self.encode_mouse(&release, cell) {
                self.term.write(bytes);
            }
        }
        interrupted.held
    }

    /// Send typed or pasted input to the pane: back to the live screen, and the selection goes.
    pub fn type_into_pane(&mut self, bytes: Vec<u8>) {
        let scrolled = self.term.scroll_to_live();
        let selected = self.mouse.clear_selection();
        self.frozen = None;
        if scrolled || selected {
            self.view_seq += 1;
        }
        self.term.write(bytes);
    }

    /// Handle a mouse event at `now`, with the panes where they were last drawn (`areas`).
    pub fn handle_mouse(
        &mut self,
        ev: &MouseEvent,
        areas: &ui::Areas,
        now: Instant,
    ) -> Vec<Effect> {
        let pane = {
            let parser = self.term.parser();
            let screen = parser.screen();
            PaneMouse {
                mode: screen.mouse_protocol_mode(),
                alternate_screen: screen.alternate_screen(),
            }
        };
        let actions = self
            .mouse
            .route(ev, areas.main, areas.main_inner(), &self.regions, pane);
        let effects = actions
            .into_iter()
            .filter_map(|action| self.apply(ev, action, now))
            .collect();
        // After the actions: a copy reads the screen its drag froze, and the press that ends
        // one drag may start another.
        if self.mouse.selecting() != Some(&Target::Main) {
            self.frozen = None;
        } else if self.frozen.is_none() || matches!(ev.kind, MouseEventKind::Down(_)) {
            self.frozen = Some(selection::freeze(self.term.parser().screen()));
        }
        effects
    }

    fn apply(&mut self, ev: &MouseEvent, action: Action, now: Instant) -> Option<Effect> {
        match action {
            Action::Forward(cell) => {
                if let Some(bytes) = self.encode_mouse(ev, cell) {
                    if self.term.scroll_to_live() {
                        self.view_seq += 1;
                    }
                    self.term.write(bytes);
                }
            }
            Action::ScrollMain(delta) => {
                self.term.scroll(delta);
                self.view_seq += 1;
            }
            Action::WheelArrows { up } => {
                let app_cursor = self.term.parser().screen().application_cursor();
                self.term.write(mouse::wheel_arrows(up, app_cursor));
            }
            Action::ScrollSubagent { id, delta } => {
                let inner = self.regions.iter().find(|r| r.id == id)?.inner();
                self.scroll_subagent(&id, delta, inner);
            }
            Action::Insert => return Some(Effect::Insert),
            Action::Focus(id) => self.change_column(|c| c.set_focus(Some(&id))),
            Action::Redraw => self.view_seq += 1,
            Action::Copy {
                target,
                area,
                selection,
            } => {
                let text = match target {
                    Target::Main => match &self.frozen {
                        Some(frozen) => selection::screen_text(frozen.screen(), &selection),
                        None => selection::screen_text(self.term.parser().screen(), &selection),
                    },
                    Target::Subagent(id) => match self.column.get(&id) {
                        Some(agent) => selection::lines_text(
                            &subagent_view::shown_text(agent, area),
                            &selection,
                        ),
                        None => String::new(),
                    },
                };
                self.view_seq += 1;
                if !text.is_empty() {
                    self.flash_until = Some(now + FLASH);
                    return Some(Effect::Copy(text));
                }
            }
        }
        None
    }

    /// `ev` at `cell` as the orchestrator's program wants it reported, if it does.
    fn encode_mouse(&self, ev: &MouseEvent, cell: mouse::Cell) -> Option<Vec<u8>> {
        let parser = self.term.parser();
        let screen = parser.screen();
        mouse::encode(
            ev,
            cell,
            screen.mouse_protocol_mode(),
            screen.mouse_protocol_encoding(),
        )
    }

    /// Kill the orchestrator off the UI thread; the returned handle finishes once it is gone. Only
    /// then may another instance have the task.
    pub fn close(self) -> Option<JoinHandle<()>> {
        self.term.close(self.lock)
    }

    /// Follow `file` as if Claude had been started with it.
    #[cfg(test)]
    pub fn set_session_file(&mut self, file: SessionFile) {
        self.session_file = Some(file);
    }
}

/// The session file for the new pane `key` in `dir`, with this program as the hook.
fn create_session_file(dir: &Path, key: Uuid) -> Result<SessionFile> {
    let exe = std::env::current_exe().context("finding wi itself")?;
    SessionFile::create(dir, key, &exe)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::POLL_SLOW;
    use super::*;

    fn start<'a>(cwd: &'a Path, size: Size, program: &'a str, config: &'a Config) -> Start<'a> {
        Start {
            cwd,
            size,
            launch: Launch::new_session(),
            command_override: Some(program),
            config,
            data: None,
            task: None,
        }
    }

    /// After `/clear` the column shows the new session's subagents, not the old one's, and the
    /// status line its id (SPEC §7.3).
    #[test]
    fn a_reported_session_change_replaces_the_column() {
        let root = std::env::temp_dir().join(format!("wi-test-follow-{}", Uuid::new_v4()));
        let cwd = std::env::current_dir().unwrap();
        let size = Size { rows: 37, cols: 78 };
        let program = crate::platform::shell::echoing_program().join(" ");
        let config = Config::default();
        let (mut ws, warning) =
            Workspace::open(WorkspaceId(0), start(&cwd, size, &program, &config)).unwrap();
        assert_eq!(warning, None);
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
        let ids = |ws: &Workspace| -> Vec<String> {
            let agents = ws.column.agents().iter();
            agents.map(|a| a.id.clone()).collect()
        };
        let t0 = Instant::now();
        let first = report("one");
        ws.follow_session(&first);
        ws.poll_column(true, t0);
        assert_eq!(ids(&ws), ["one"]);
        ws.focus_column();
        assert_eq!(ws.column.focused(), Some("one"));
        ws.focus_main();

        // The same session again (a compaction) changes nothing.
        let seq = ws.column_seq;
        ws.follow_session(&first);
        assert_eq!((ws.column_seq, ids(&ws).len()), (seq, 1));

        let second = report("two");
        ws.follow_session(&second);
        assert_eq!(ws.launch().session_id, second.session_id);
        assert!(ids(&ws).is_empty() && ws.column_seq > seq, "redraws");
        ws.poll_column(true, t0 + POLL_SLOW);
        assert_eq!(ids(&ws), ["two"]);
        // The subagent focused last is forgotten with the old session.
        assert_eq!(ws.column.focused(), None);
        ws.focus_column();
        assert_eq!(ws.column.focused(), Some("two"));
        if let Some(h) = ws.close() {
            h.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A hidden column is polled slowly even while the orchestrator works, and at once when it is
    /// shown again (SPEC §5.1).
    #[test]
    fn a_hidden_workspace_is_polled_slowly_until_shown() {
        let cwd = std::env::current_dir().unwrap();
        let size = Size { rows: 37, cols: 78 };
        let program = crate::platform::shell::echoing_program().join(" ");
        let config = Config::default();
        let (mut ws, _) =
            Workspace::open(WorkspaceId(0), start(&cwd, size, &program, &config)).unwrap();
        let t0 = Instant::now();
        ws.poll_column(false, t0);
        assert_eq!(ws.last_poll, Some(t0));
        // As if a subagent was running, which makes a shown column poll fast.
        let line = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
        ws.column.apply(
            vec![crate::transcript::Update::Records {
                agent_id: "a".into(),
                records: crate::transcript::parse_line(line),
            }],
            SystemTime::now(),
        );
        assert!(ws.column.any_running());
        let short = Duration::from_millis(1900);
        ws.poll_column(false, t0 + short);
        assert_eq!(ws.last_poll, Some(t0), "hidden: not due yet");
        ws.poll_column(true, t0 + short);
        assert_eq!(ws.last_poll, Some(t0 + short), "shown: due");
        ws.on_shown();
        ws.poll_column(true, t0 + short);
        assert_eq!(ws.last_poll, Some(t0 + short), "just shown: at once");
        if let Some(h) = ws.close() {
            h.join().unwrap();
        }
    }
}
