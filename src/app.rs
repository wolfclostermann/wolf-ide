//! The `App` state machine and the event loop (clanker-wrangler §3.1, §3.3): the open workspaces,
//! which one is shown, mode, every user action. Owns all UI state on the main thread. What belongs
//! to one orchestrator is in [`workspace`].

mod closing;
mod editor;
mod form;
mod mouse;
mod open_task;
mod pane;
mod shell;
mod sidebar;
mod viewer;
mod workspace;

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

use crate::clipboard;
use crate::config::Config;
use crate::form_view;
use crate::input::{self, BareModifiers};
use crate::keys;
use crate::notice::{self, Notices};
use crate::panics;
use crate::session::Launch;
use crate::sidebar::Sidebar;
use crate::subagent::Column;
use crate::task_lock::TaskLock;
use crate::tiling::Direction;
use crate::tracker::watch::Watch;
use crate::ui;
use crate::viewer::Viewer;

use form::FormState;
use open_task::{Confirm, Opening};
use pane::PaneKey;
pub use pane::{Content, Editing, Pane};
use uuid::Uuid;
use workspace::{Effect, Scroll, Start};
pub use workspace::{Workspace, WorkspaceId};

const NOTHING_TO_ZOOM: &str = "z zooms one of several panes: this one has the main area to itself";
const NOTHING_TO_TYPE_INTO: &str = "No session is open to type into: \u{23ce} on a task opens one";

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
    /// The workspace shown, if any is open. The fields up to `flash` are its own: one in the background must not
    /// cause redraws.
    pub workspace: Option<WorkspaceId>,
    /// The panes drawn in its main area, collapsed ones included.
    pub panes: Vec<PaneKey>,
    /// Bumped when the subagent column changes (new transcript lines, focus, mode).
    pub column_seq: u64,
    /// Whole seconds the running subagents have run, so their clocks tick once a second.
    pub clocks: u64,
    /// Bumped when it is scrolled or selected in, and when its panes, their focus or zoom change.
    pub view_seq: u64,
    /// The copied selection is flashing.
    pub flash: bool,
    pub mode: Mode,
    /// Double-tap Ctrl is available, which the key hints depend on.
    pub double_tap: bool,
    /// Which status-line notice is showing and how many wait (`None`: none), so one appearing,
    /// being replaced and expiring each redraw.
    pub notice: Option<(u64, usize)>,
    /// Bumped when the opening of a task moves on.
    pub opening_seq: u64,
    /// Bumped when the sidebar's rows, selection, scrolling or preview change.
    pub sidebar_seq: u64,
    pub sidebar_focused: bool,
    /// Which viewer is open, and bumped when what it shows changes.
    pub viewer: Option<(u64, u64)>,
    /// Which new-task form is open, and bumped when it changes.
    pub form: Option<(u64, u64)>,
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
    /// The open workspaces that aren't hidden; `1`–`9` go by position. Once the last one is hidden
    /// or closed it is empty: then the mode is COMMAND, and the sidebar is focused unless the viewer
    /// is open.
    workspaces: Vec<Workspace>,
    /// Those hidden with `x`, in that order (SPEC §4.2 "Hiding and closing"). They keep running and
    /// are looked after like any in the background, but have no number and can't be shown.
    hidden: Vec<Workspace>,
    /// Index of the workspace shown; 0 without any.
    shown: usize,
    /// The number the next workspace's id gets.
    next_id: u64,
    /// Ending the programs of closed panes and workspaces, until they are gone.
    closing: Vec<JoinHandle<()>>,
    mode: Mode,
    quit: bool,
    /// Where things were drawn last, for the mouse and the size of a new terminal.
    areas: ui::Areas,
    /// The workspace shown changed with a mouse button down: the rest of that drag belongs to
    /// nobody, up to the next press or plain move.
    ignore_drag: bool,
    /// Bytes for the real terminal (OSC 52 clipboard writes), written by the event loop.
    to_terminal: Vec<u8>,
    notices: Notices,
    double_tap: keys::DoubleTap,
    held: keys::Held,
    /// Whether the terminal reports bare modifiers, as last heard from the input seam.
    bare_modifiers: BareModifiers,
    /// The notice that double-tap Ctrl is unavailable has been shown (it is shown once).
    double_tap_notice_shown: bool,
    config: Config,
    sidebar: Sidebar,
    /// The sidebar is the focused pane. Then no subagent of the shown workspace is.
    sidebar_focused: bool,
    tracker: Option<Watch>,
    /// The new-task form, over the panes.
    form: Option<FormState>,
    /// Forms opened so far.
    form_count: u64,
    /// The file being read over the main pane. Only ever in COMMAND, with the sidebar not
    /// focused.
    viewer: Option<Viewer>,
    /// Viewers opened so far.
    viewer_count: u64,
    /// `WI_COMMAND`, which replaces the orchestrator's command.
    command_override: Option<String>,
    /// The data folder, if there is one: session files, briefs and locks.
    data: Option<PathBuf>,
    /// This instance, in the names of its lock files (SPEC §3.4).
    instance: Uuid,
    /// The tasks being opened, whose worktrees are being made.
    openings: Vec<Opening>,
    opening_seq: u64,
    /// The locks on tasks that this instance holds, by task id; one that is gone has been let go.
    locks: HashMap<String, Weak<TaskLock>>,
    /// The task that a warning was given for, which another `Enter` opens anyway.
    confirm: Option<Confirm>,
    /// A warning that the same key again overrides: `X` on a session or an editor, or `q`.
    confirm_end: Option<closing::Confirm>,
    /// When `x` or `X` last hid or ended a session, or was pressed too soon after that.
    session_left: Option<Instant>,
    /// When the program being typed into ended with its session, or a key was pressed too soon after
    /// that.
    typing_cut_off: Option<Instant>,
}

impl App {
    /// Start the first orchestrator in `cwd`, at the size the main pane will have in a `screen`
    /// this big.
    pub fn new(
        cwd: &Path,
        screen: Rect,
        launch: Launch,
        command_override: Option<&str>,
        config: Config,
        data: Option<&Path>,
    ) -> Result<App> {
        let mut app = App {
            workspaces: Vec::new(),
            hidden: Vec::new(),
            shown: 0,
            next_id: 0,
            closing: Vec::new(),
            mode: Mode::Insert,
            quit: false,
            areas: ui::layout_with_sidebar(screen, config.layout.sidebar_width, false),
            ignore_drag: false,
            to_terminal: Vec::new(),
            notices: Notices::default(),
            double_tap: keys::DoubleTap::new(config.keys.double_tap_window),
            held: keys::Held::default(),
            bare_modifiers: BareModifiers::Unknown,
            double_tap_notice_shown: false,
            config,
            sidebar: Sidebar::default(),
            sidebar_focused: false,
            tracker: None,
            form: None,
            form_count: 0,
            viewer: None,
            viewer_count: 0,
            command_override: command_override.map(str::to_string),
            data: data.map(Path::to_path_buf),
            instance: Uuid::new_v4(),
            openings: Vec::new(),
            opening_seq: 0,
            locks: HashMap::new(),
            confirm: None,
            confirm_end: None,
            session_left: None,
            typing_cut_off: None,
        };
        app.open(cwd, launch, command_override)?;
        Ok(app)
    }

    /// Start an orchestrator in `cwd` in a workspace of its own, after the others, and show it.
    /// If it can't be started nothing changes.
    pub fn open(
        &mut self,
        cwd: &Path,
        launch: Launch,
        command_override: Option<&str>,
    ) -> Result<WorkspaceId> {
        let id = WorkspaceId(self.next_id);
        let start = Start {
            cwd,
            size: self.areas.main_term_size(),
            launch,
            command_override,
            config: &self.config,
            data: self.data.as_deref(),
            task: None,
        };
        let (workspace, warning) = Workspace::open(id, start)?;
        self.next_id += 1;
        self.workspaces.push(workspace);
        self.show(self.workspaces.len() - 1);
        self.sidebar_focused = false;
        self.refresh_sidebar();
        if let Some(warning) = warning {
            self.notices.queue(warning, Instant::now());
        }
        Ok(id)
    }

    /// Show the workspace at `index`; nothing happens if there is none or it is shown already.
    fn show(&mut self, index: usize) {
        if index == self.shown || index >= self.workspaces.len() {
            return;
        }
        self.close_viewer();
        self.leave_shown();
        self.shown = index;
        if let Some(workspace) = self.current_mut() {
            workspace.on_shown();
        }
    }

    /// Show session `id`, bringing it back if it is hidden, and leave the sidebar.
    fn show_session(&mut self, id: WorkspaceId) {
        let index = self.bring_back(id);
        let index = index.or_else(|| self.workspaces.iter().position(|w| w.id() == id));
        if let Some(index) = index {
            self.show(index);
            self.sidebar_focused = false;
            self.refresh_sidebar();
        }
    }

    /// The workspace shown is about to go into the background, or away.
    fn leave_shown(&mut self) {
        // It wrote these while it was shown.
        self.forward_clipboard();
        self.end_drag();
    }

    /// A drag in progress in the workspace shown ends here: something else takes the mouse.
    fn end_drag(&mut self) {
        if let Some(workspace) = self.current_mut() {
            let held = workspace.on_hidden();
            self.ignore_drag |= held;
        }
    }

    /// The workspace on the screen, which keys and the mouse go to; `None` while none is open.
    pub fn current(&self) -> Option<&Workspace> {
        self.workspaces.get(self.shown)
    }

    fn current_mut(&mut self) -> Option<&mut Workspace> {
        self.workspaces.get_mut(self.shown)
    }

    /// Every open workspace, those hidden last.
    fn sessions(&self) -> impl Iterator<Item = &Workspace> {
        self.workspaces.iter().chain(&self.hidden)
    }

    /// The open workspace `id`, hidden or not.
    fn session(&self, id: WorkspaceId) -> Option<&Workspace> {
        self.sessions().find(|w| w.id() == id)
    }

    fn session_mut(&mut self, id: WorkspaceId) -> Option<&mut Workspace> {
        let mut all = self.workspaces.iter_mut().chain(&mut self.hidden);
        all.find(|w| w.id() == id)
    }

    /// How many sessions are hidden.
    pub fn hidden_count(&self) -> usize {
        self.hidden.len()
    }

    /// [`App::current`] where a test has one open.
    #[cfg(test)]
    pub fn shown(&self) -> &Workspace {
        self.current().expect("a workspace is open")
    }

    #[cfg(test)]
    fn shown_mut(&mut self) -> &mut Workspace {
        self.current_mut().expect("a workspace is open")
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Per-loop housekeeping, for every workspace: notice orchestrators exiting, follow their
    /// sessions and subagents, and take their clipboard writes.
    pub fn tick(&mut self) {
        self.tick_at(Instant::now());
    }

    fn tick_at(&mut self, now: Instant) {
        for (i, workspace) in self.workspaces.iter_mut().enumerate() {
            let shown = i == self.shown;
            workspace.tick(shown, now);
            if !shown {
                // Dropped: the user would find their clipboard replaced by something they can't
                // see (SPEC §4.4).
                workspace.take_clipboard(&self.areas);
            }
        }
        for workspace in &mut self.hidden {
            workspace.tick(false, now);
            workspace.take_clipboard(&self.areas);
        }
        self.forward_clipboard();
        // First, so that a session waiting for an editor that has just ended goes at once.
        self.close_ended(now);
        self.end_finished(now);
        self.closing.retain(|reaper| !reaper.is_finished());
        self.refresh_sidebar();
        self.poll_form(now);
        self.poll_openings(now);
        self.poll_viewer(now);
        self.leave_insert_on_viewer(now);
        if let Some(thread) = panics::take_new() {
            self.notices.queue(
                format!("Internal error in {thread}: a pane may be stuck, details on quit"),
                now,
            );
        }
    }

    /// Forward the clipboard writes of the panes on the screen to the real terminal
    /// (clanker-wrangler §3.3).
    fn forward_clipboard(&mut self) {
        let Some(workspace) = self.current() else {
            return;
        };
        for (selector, data) in workspace.take_clipboard(&self.areas) {
            if let Some(seq) = clipboard::forward(&selector, &data) {
                self.to_terminal.extend(seq);
            }
        }
    }

    /// Bytes to write to the real terminal, outside the drawn frame.
    pub fn take_terminal_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.to_terminal)
    }

    /// Show each of these, one after another.
    pub fn show_warnings(&mut self, warnings: Vec<String>, now: Instant) {
        for warning in warnings {
            self.notices.queue(warning, now);
        }
    }

    /// The status-line notice to show at `now`.
    pub fn notice(&self, now: Instant) -> Option<&str> {
        self.notices.text(now)
    }

    /// How many notices follow the one shown at `now`.
    pub fn notices_waiting(&self, now: Instant) -> usize {
        self.notices.waiting(now)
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
        self.bare_modifiers = support;
    }

    fn toggle_mode(&mut self, now: Instant) {
        self.cancel_end(now);
        match self.mode {
            Mode::Insert => self.mode = Mode::Command,
            Mode::Command => {
                self.close_viewer();
                self.insert(now);
            }
        }
    }

    /// To INSERT, if there is a program to type into. A viewer pane has none: then it is Claude's.
    fn insert(&mut self, now: Instant) {
        let Some(workspace) = self.current_mut() else {
            self.notices.show(NOTHING_TO_TYPE_INTO, now);
            return;
        };
        if workspace.viewer_focused() {
            workspace.focus_orchestrator();
        }
        self.mode = Mode::Insert;
    }

    /// The pane being typed into ended and the focus fell to a viewer: to COMMAND, without what is
    /// still being typed counting as commands.
    fn leave_insert_on_viewer(&mut self, now: Instant) {
        if self.mode == Mode::Insert && self.current().is_some_and(Workspace::viewer_focused) {
            self.mode = Mode::Command;
            self.typing_cut_off = Some(now);
        }
    }

    /// Whether a viewer pane has the focus: neither the sidebar nor a subagent does.
    fn on_viewer_pane(&self) -> bool {
        !self.sidebar_focused
            && !self.in_column()
            && self.current().is_some_and(Workspace::viewer_focused)
    }

    pub fn frame_key(&self) -> FrameKey {
        self.frame_key_at(Instant::now())
    }

    /// The frame key for a frame drawn at `now`.
    pub fn frame_key_at(&self, now: Instant) -> FrameKey {
        let workspace = self.current();
        FrameKey {
            workspace: workspace.map(Workspace::id),
            // Covered by the viewer, the panes don't redraw the screen.
            panes: workspace.map_or_else(Vec::new, |w| {
                w.pane_keys(&self.areas, self.viewer.is_some())
            }),
            column_seq: workspace.map_or(0, Workspace::column_seq),
            clocks: workspace.map_or(0, Workspace::running_seconds),
            view_seq: workspace.map_or(0, Workspace::view_seq),
            flash: workspace.is_some_and(|w| w.flashing(now)),
            mode: self.mode,
            double_tap: self.double_tap_enabled(),
            notice: self.notices.key(now),
            opening_seq: self.opening_seq,
            sidebar_seq: self.sidebar.seq(),
            sidebar_focused: self.sidebar_focused,
            viewer: self.viewer().map(|v| (self.viewer_count, v.seq())),
            form: self.form().map(|f| (self.form_count, f.seq())),
        }
    }

    /// Fit the shown workspace to `areas`, and remember where the frame drawn at `now` puts
    /// everything, for the mouse.
    pub fn layout_frame(&mut self, areas: &ui::Areas, now: SystemTime) {
        self.areas = *areas;
        // Its rows are inside a border, and as high as the panes, also while it isn't shown.
        let rows = areas.main.height.saturating_sub(2);
        self.sidebar.set_height(usize::from(rows));
        // The rest of a drag whose pane is gone from the screen is nobody's.
        if let Some(workspace) = self.current_mut() {
            let held = workspace.layout_frame(areas, now);
            self.ignore_drag |= held;
        }
        if let Some(viewer) = &mut self.viewer {
            let inner = areas.main_inner();
            viewer.set_size(usize::from(inner.width), usize::from(inner.height));
        }
        if let Some(state) = &mut self.form {
            state.form.set_width(form_view::text_width(areas.panes()));
        }
    }

    pub fn handle_event(&mut self, event: Event) {
        self.handle_event_at(event, Instant::now());
    }

    /// Handle `event` arriving at `now`.
    pub fn handle_event_at(&mut self, event: Event, now: Instant) {
        match &event {
            Event::Key(key) => self.held.key(key, now),
            Event::FocusLost => self.held.let_go(),
            _ => {}
        }
        // The form has all input while it is open, double taps and Ctrl-a included.
        if self.form.is_some() {
            self.form_event(event, now);
            return;
        }
        // `X` held, with Shift let go first, is not `x`.
        let typed = |k: &KeyEvent| keys::is_press(k) && !matches!(k.code, KeyCode::Modifier(_));
        let slipped = self.held.is_without_shift() && matches!(&event, Event::Key(k) if typed(k));
        if slipped && self.mode == Mode::Command {
            self.is_typing_on(now);
            return;
        }
        self.before_event(&event, now);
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
                    self.toggle_mode(now);
                } else if keys::is_press(&key) && !matches!(key.code, KeyCode::Modifier(_)) {
                    self.handle_key(key, now);
                }
            }
            Event::Paste(text) if self.mode == Mode::Insert => {
                if let Some(workspace) = self.current_mut() {
                    workspace.paste(&text);
                }
            }
            // COMMAND-mode keys drive the UI, so a paste goes nowhere; say so (SPEC §4.4).
            Event::Paste(_) => self.notices.show("Paste ignored in COMMAND mode", now),
            Event::Mouse(ev) => self.handle_mouse(ev, now),
            _ => {}
        }
    }

    fn handle_mouse(&mut self, ev: MouseEvent, now: Instant) {
        match ev.kind {
            MouseEventKind::Drag(_) | MouseEventKind::Up(_) if self.ignore_drag => return,
            MouseEventKind::Down(_) | MouseEventKind::Moved => self.ignore_drag = false,
            _ => {}
        }
        if self.viewer_mouse(&ev, now) {
            return;
        }
        if self.mouse_in_sidebar(&ev, now) {
            return;
        }
        self.pass_to_workspace(&ev, false, now);
    }

    /// Let the shown workspace handle `ev`, with its main area `covered` by something else or not.
    fn pass_to_workspace(&mut self, ev: &MouseEvent, covered: bool, now: Instant) {
        let areas = self.areas;
        let Some(workspace) = self.current_mut() else {
            return;
        };
        for effect in workspace.handle_mouse(ev, &areas, covered, now) {
            match effect {
                Effect::Insert => {
                    self.mode = Mode::Insert;
                    self.sidebar_focused = false;
                }
                Effect::Read => {
                    self.mode = Mode::Command;
                    self.sidebar_focused = false;
                    self.focus_main();
                }
                Effect::Copy(text) => {
                    self.to_terminal.extend(clipboard::osc52(&text));
                    if let Some(message) = notice::copied(&text) {
                        self.notices.show(message, now);
                    }
                }
            }
        }
        // A click on a subagent took the focus.
        if self.in_column() {
            self.sidebar_focused = false;
        }
    }

    /// Whether a subagent of the workspace shown is focused, or would be but for the sidebar.
    fn in_column(&self) -> bool {
        self.current()
            .is_some_and(|w| w.column().focused().is_some())
    }

    fn handle_key(&mut self, key: KeyEvent, now: Instant) {
        match self.mode {
            Mode::Insert => {
                if keys::is_command_key(&key) {
                    self.mode = Mode::Command;
                } else if let Some(workspace) = self.current_mut() {
                    workspace.type_key(&key);
                }
            }
            Mode::Command => {
                if self.is_typing_on(now) {
                    return;
                }
                if keys::is_command_key(&key) {
                    // Pressed twice: send it through, but not to a pane that the viewer covered
                    // when it was typed.
                    if self.viewer.is_some() {
                        self.close_viewer();
                    } else if let Some(workspace) = self.current() {
                        workspace.focused_pane().write(vec![0x01]);
                    }
                    self.insert(now);
                    return;
                }
                // Held, they act once: a repeat would open what the press closed, or after closing
                // a viewer go on to INSERT.
                let once = matches!(key.code, KeyCode::Esc | KeyCode::Char('v'));
                if once && self.held.since().is_some() {
                    return;
                }
                if self.viewer_key(key, now) {
                    return;
                }
                let Some(key) = self.viewer_pane_key(key, now) else {
                    return;
                };
                // The vim keys are exact about modifiers: `d` alone or Ctrl+H does nothing.
                let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
                let ctrl = key.modifiers.difference(KeyModifiers::SHIFT) == KeyModifiers::CONTROL;
                match key.code {
                    KeyCode::Char('q') => self.quit_asked(now),
                    KeyCode::Char('N') if plain => self.open_form(),
                    KeyCode::Char('v') if plain => self.open_viewer(now),
                    KeyCode::Char('e') if plain => self.open_editor(now),
                    KeyCode::Char('!') if plain => self.open_shell(now),
                    KeyCode::Char('x') if plain => self.hide_focused(now),
                    KeyCode::Char('X') if plain => self.end_focused(now),
                    KeyCode::Char('i') | KeyCode::Esc => self.insert(now),
                    KeyCode::Tab if key.modifiers.is_empty() => self.cycle_focus(true),
                    // Reported with Shift or without.
                    KeyCode::BackTab if plain => self.cycle_focus(false),
                    KeyCode::Enter if self.sidebar_focused => self.activate(now),
                    KeyCode::Char('h') if plain && !self.sidebar_focused => {
                        if self.in_column() {
                            self.focus_main();
                        } else if !self.move_focus(Direction::Left) {
                            self.focus_sidebar();
                        }
                    }
                    KeyCode::Char('l') if plain => {
                        if self.sidebar_focused {
                            // Without a session there is nothing else to focus.
                            self.sidebar_focused = self.workspaces.is_empty();
                        } else if !self.in_column()
                            && !self.move_focus(Direction::Right)
                            && let Some(workspace) = self.current_mut()
                        {
                            workspace.focus_column();
                        }
                    }
                    KeyCode::Char(c @ ('j' | 'k')) if plain => {
                        if self.sidebar_focused {
                            self.sidebar.step(c == 'j');
                        } else if self.in_column() {
                            if let Some(workspace) = self.current_mut() {
                                workspace.step_in_column(c == 'j');
                            }
                        } else if c == 'j' {
                            self.move_focus(Direction::Down);
                        } else {
                            self.move_focus(Direction::Up);
                        }
                    }
                    KeyCode::Char('d' | 'D') if ctrl && self.sidebar_focused => {
                        self.sidebar.half_page(true);
                    }
                    KeyCode::Char('u' | 'U') if ctrl && self.sidebar_focused => {
                        self.sidebar.half_page(false);
                    }
                    KeyCode::Char('g') if plain && self.sidebar_focused => self.sidebar.first(),
                    KeyCode::Char('G') if plain && self.sidebar_focused => self.sidebar.last(),
                    KeyCode::Char('d' | 'D') if ctrl => self.scroll_focused(Scroll::HalfDown),
                    KeyCode::Char('u' | 'U') if ctrl => self.scroll_focused(Scroll::HalfUp),
                    KeyCode::Char('g') if plain => self.scroll_focused(Scroll::Top),
                    KeyCode::Char('G') if plain => self.scroll_focused(Scroll::Follow),
                    KeyCode::Char('z') if plain => self.toggle_zoom(now),
                    KeyCode::Char('s') => self.step_subagent(Column::focus_next),
                    KeyCode::Char('S') => self.step_subagent(Column::focus_prev),
                    KeyCode::Char('f') => {
                        if let Some(workspace) = self.current_mut() {
                            workspace.change_column(|c| c.toggle_focused_mode());
                        }
                    }
                    KeyCode::Char(n @ '1'..='9') => {
                        let index = n as usize - '1' as usize;
                        if index < self.workspaces.len() {
                            self.show(index);
                            self.sidebar_focused = false;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Leave the subagent column of the workspace shown for its main area.
    fn focus_main(&mut self) {
        if let Some(workspace) = self.current_mut() {
            workspace.focus_main();
        }
    }

    /// Focus the pane that way in the main area; whether there is one.
    fn move_focus(&mut self, direction: Direction) -> bool {
        let areas = self.areas;
        self.current_mut()
            .is_some_and(|w| w.move_focus(direction, &areas))
    }

    /// `Tab` / `Shift-Tab`: from a pane of the main area to the next or previous one.
    fn cycle_focus(&mut self, forward: bool) {
        if !self.sidebar_focused
            && !self.in_column()
            && let Some(workspace) = self.current_mut()
        {
            workspace.cycle_focus(forward);
        }
    }

    /// `z`: zoom the focused pane of the main area, or back.
    fn toggle_zoom(&mut self, now: Instant) {
        let elsewhere = self.sidebar_focused || self.in_column();
        match self.current_mut() {
            Some(workspace) if !elsewhere => {
                if !workspace.toggle_zoom() {
                    self.notices.show(NOTHING_TO_ZOOM, now);
                }
            }
            _ => self.notices.show("z zooms a pane of the main area", now),
        }
    }

    /// `s` / `S`: focus a subagent, from wherever the focus is.
    fn step_subagent(&mut self, step: fn(&mut Column)) {
        if let Some(workspace) = self.current_mut() {
            workspace.change_column(step);
        }
        if self.in_column() {
            self.sidebar_focused = false;
        }
    }

    /// Scroll the shown workspace's focused pane, where it was last drawn.
    fn scroll_focused(&mut self, scroll: Scroll) {
        let areas = self.areas;
        if let Some(workspace) = self.current_mut() {
            workspace.scroll_focused(scroll, &areas, SystemTime::now());
        }
    }

    /// End every program with what it started, all at once, and stop following the tracker. The returned handles,
    /// including those of what was closed just before, finish once their processes are gone. Tasks
    /// being opened are given up: a git command under way still finishes (`git::Job`).
    pub fn close(self) -> Vec<JoinHandle<()>> {
        let mut closing = self.closing;
        closing.extend(self.tracker.map(Watch::stop));
        let workspaces = self.workspaces.into_iter().chain(self.hidden);
        closing.extend(workspaces.flat_map(Workspace::close));
        closing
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

/// The key of the frame just drawn, from the keys taken `before` and `after` drawing. Resizing
/// inside the draw may change the key, so it is taken again afterwards; but output parsed after
/// the pane was rendered must not count as drawn, so the output counts are those from before
/// (the screens rendered hold at least that much output). A pane that only showed up in the drawing
/// has none, which draws it once more.
pub fn drawn_key(before: &FrameKey, mut after: FrameKey) -> FrameKey {
    for pane in &mut after.panes {
        let old = before.panes.iter().find(|p| p.id == pane.id);
        pane.output_seq = old.map_or(0, |p| p.output_seq);
    }
    after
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
                let areas = app.areas(frame.area());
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
    use crate::term::Status;
    use crate::tiling::PaneId;

    fn key(seq: u64, status: Status) -> FrameKey {
        static PANE: std::sync::OnceLock<PaneId> = std::sync::OnceLock::new();
        FrameKey {
            workspace: Some(WorkspaceId(0)),
            panes: vec![PaneKey {
                id: *PANE.get_or_init(PaneId::next),
                output_seq: seq,
                status: Some(status),
                exit_code: None,
            }],
            mode: Mode::Insert,
            column_seq: 0,
            clocks: 0,
            view_seq: 0,
            notice: None,
            opening_seq: 0,
            flash: false,
            double_tap: true,
            sidebar_seq: 0,
            sidebar_focused: false,
            form: None,
            viewer: None,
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
        let mut app = App::new(
            &cwd,
            screen,
            Launch::new_session(),
            Some(&program),
            Config::default(),
            None,
        )
        .unwrap();
        app.layout_frame(&ui::layout(screen), SystemTime::now());
        {
            let mut parser = app.shown().term().parser();
            for i in 0..100 {
                parser.process(format!("line {i}\r\n").as_bytes());
            }
        }
        app.shown().term().scroll(10);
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
        assert!(app.shown().selection().is_some());
        assert!(app.shown().term().parser().screen().scrollback() > 0);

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
            app.shown().selection().is_some(),
            "a bare modifier kept the selection"
        );
        assert!(
            app.shown().term().parser().screen().scrollback() > 0,
            "a bare modifier kept the view scrolled"
        );

        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        )));
        assert!(app.shown().selection().is_none());
        assert_eq!(app.shown().term().parser().screen().scrollback(), 0);
        finish(app);
    }

    fn test_app() -> App {
        let cwd = std::env::current_dir().unwrap();
        let screen = Rect::new(0, 0, 120, 40);
        let program = crate::platform::shell::echoing_program().join(" ");
        let mut app = App::new(
            &cwd,
            screen,
            Launch::new_session(),
            Some(&program),
            Config::default(),
            None,
        )
        .unwrap();
        app.layout_frame(&ui::layout(screen), SystemTime::now());
        app
    }

    fn finish(app: App) {
        for h in app.close() {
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
        let screen = app.shown().term().parser().screen().contents();
        assert!(!screen.contains("pasted-marker"), "nothing was written");
        finish(app);
    }

    /// Releasing a selection copies it, says how much, and flashes the cells for a moment.
    #[test]
    fn copying_a_selection_shows_a_notice_and_flashes() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut app = test_app();
        app.shown().term().parser().process(b"abcdefghij\r\n");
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
        assert!(app.shown().flashing(t0));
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
        app.shown()
            .term()
            .parser()
            .process(b"\x1b[2J\x1b[Habcdefghij\r\n");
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
        app.shown()
            .term()
            .parser()
            .process(b"\x1b[2J\x1b[HXXXXXXXXXX\r\n");
        app.handle_event_at(mouse(MouseEventKind::Drag(MouseButton::Left), 4), t0);
        let frozen = app
            .shown()
            .focused_pane()
            .frozen_screen()
            .expect("frozen while dragging");
        assert!(frozen.contents().contains("abcdefghij"));
        app.handle_event_at(mouse(MouseEventKind::Up(MouseButton::Left), 4), t0);
        assert_eq!(app.take_terminal_output(), clipboard::osc52("abcd"));
        assert!(
            app.shown().focused_pane().frozen_screen().is_none(),
            "live again"
        );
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
            let mut parser = app.shown().term().parser();
            for i in 0..100 {
                parser.process(format!("line {i}\r\n").as_bytes());
            }
        }
        app.shown().term().scroll(10);
        let t0 = Instant::now();
        double_tap(&mut app, t0);
        assert_eq!(app.mode, Mode::Command);
        assert!(
            app.shown().term().parser().screen().scrollback() > 0,
            "still scrolled"
        );
        double_tap(&mut app, t0 + Duration::from_secs(1));
        assert_eq!(app.mode, Mode::Insert, "toggles back");
        assert!(
            app.shown().term().parser().screen().scrollback() > 0,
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
        assert!(!app.shown().flashing(t0));
        finish(app);
    }
    // --- Vim keys ------------------------------------------------------------------------------

    /// Give the shown workspace a running subagent that started `at` seconds ago-ish, with
    /// `lines` messages.
    fn add_agent(app: &mut App, id: &str, at: u64, lines: usize) {
        use crate::transcript::{Event as Line, Record, Update};
        let start = SystemTime::now() - Duration::from_secs(1000 - at);
        let records = (0..lines)
            .map(|i| Record {
                at: Some(start),
                event: Line::Text {
                    text: format!("message {i}"),
                },
            })
            .collect();
        app.shown_mut().change_column(|c| {
            c.apply(
                vec![Update::Records {
                    agent_id: id.into(),
                    records,
                }],
                SystemTime::now(),
            );
        });
    }

    /// An app in COMMAND mode, once the program's start-up output is in: later output would
    /// move a scrolled view.
    fn command_app() -> App {
        let mut app = test_app();
        app.shown().term().write(b"ready\r".to_vec());
        wait_until(&mut app, "the program", |app| {
            shows(app.shown().term(), "ready")
        });
        std::thread::sleep(Duration::from_millis(200));
        app.mode = Mode::Command;
        app
    }

    fn focused(app: &App) -> Option<String> {
        app.shown().column().focused().map(str::to_owned)
    }

    fn plain(app: &mut App, c: char) {
        press(app, c, KeyModifiers::NONE);
    }

    fn ctrl(app: &mut App, c: char) {
        press(app, c, KeyModifiers::CONTROL);
    }

    #[test]
    fn h_and_l_move_between_the_main_pane_and_the_column() {
        let mut app = command_app();
        let seq = app.shown().column_seq();
        plain(&mut app, 'l');
        assert_eq!(focused(&app), None);
        assert_eq!(app.shown().column_seq(), seq, "nothing to redraw");

        for (id, at) in [("a", 0), ("b", 1), ("c", 2)] {
            add_agent(&mut app, id, at, 1);
        }
        plain(&mut app, 'l');
        assert_eq!(focused(&app).as_deref(), Some("a"), "the first in order");
        plain(&mut app, 's');
        plain(&mut app, 'l');
        assert_eq!(focused(&app).as_deref(), Some("b"), "nothing further right");
        plain(&mut app, 'h');
        assert_eq!(focused(&app), None);
        plain(&mut app, 'h');
        assert!(app.sidebar_focused(), "further left is the sidebar");
        plain(&mut app, 'l');
        assert!(!app.sidebar_focused());
        assert_eq!(focused(&app), None, "back to the main pane first");
        plain(&mut app, 'l');
        assert_eq!(focused(&app).as_deref(), Some("b"), "the one focused last");
        assert_eq!(app.mode, Mode::Command);
        finish(app);
    }

    /// Only the pane that gets the keys has a coloured border.
    #[test]
    fn the_coloured_border_follows_the_focus() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::style::{Color, Modifier};
        let mut app = command_app();
        add_agent(&mut app, "a", 0, 1);
        let areas = ui::layout(Rect::new(0, 0, 100, 24));
        let look = |app: &App| {
            let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
            terminal
                .draw(|f| ui::draw(f, app, &areas, SystemTime::now()))
                .unwrap();
            let buf = terminal.backend().buffer();
            let (main, sub) = (areas.main, areas.subagents);
            // The number is the subagent's title, right after its corner.
            let badge = buf[(sub.x + 2, sub.y)]
                .modifier
                .contains(Modifier::REVERSED);
            (buf[(main.x, main.y)].fg, buf[(sub.x, sub.y)].fg, badge)
        };
        assert_eq!(look(&app), (Color::Yellow, Color::DarkGray, false));
        plain(&mut app, 'l');
        assert_eq!(look(&app), (Color::DarkGray, Color::Yellow, true));
        // Typing goes to the main pane; the subagent is still marked.
        plain(&mut app, 'i');
        assert_eq!(look(&app), (Color::Cyan, Color::DarkGray, true));
        app.mode = Mode::Command;
        plain(&mut app, 'h');
        assert_eq!(look(&app), (Color::Yellow, Color::DarkGray, false));
        finish(app);
    }

    #[test]
    fn j_and_k_step_through_the_focused_column_rows_included() {
        let mut app = command_app();
        // Four: one of them is a collapsed row.
        for (id, at) in [("a", 0), ("b", 1), ("c", 2), ("d", 3)] {
            add_agent(&mut app, id, at, 1);
        }
        plain(&mut app, 'j');
        plain(&mut app, 'k');
        assert_eq!(focused(&app), None, "the main pane is focused");
        plain(&mut app, 'l');
        for (key, expected) in [
            ('j', "b"),
            ('j', "c"),
            ('j', "d"),
            ('j', "a"),
            ('k', "d"),
            ('k', "c"),
        ] {
            plain(&mut app, key);
            assert_eq!(focused(&app).as_deref(), Some(expected), "{key}");
        }
        assert_eq!(app.mode, Mode::Command);
        finish(app);
    }

    #[test]
    fn scroll_keys_move_the_main_scrollback() {
        let mut app = command_app();
        // A subagent that isn't focused is left alone.
        add_agent(&mut app, "a", 0, 100);
        feed_lines(app.shown().term());
        let half = usize::from(app.areas.main_inner().height / 2);
        let seq = app.shown().view_seq();
        ctrl(&mut app, 'u');
        assert_eq!(scrollback(&app), half);
        assert!(app.shown().view_seq() > seq, "redraws");
        ctrl(&mut app, 'u');
        ctrl(&mut app, 'd');
        assert_eq!(scrollback(&app), half);
        ctrl(&mut app, 'd');
        assert_eq!(scrollback(&app), 0, "following again");
        let seq = app.shown().view_seq();
        ctrl(&mut app, 'd');
        plain(&mut app, 'G');
        assert_eq!((scrollback(&app), app.shown().view_seq()), (0, seq));

        plain(&mut app, 'g');
        assert!(scrollback(&app) > half * 2);
        assert!(shows(app.shown().term(), "line 0"), "the very top");
        press(&mut app, 'G', KeyModifiers::SHIFT);
        assert_eq!(scrollback(&app), 0);
        assert_eq!(app.shown().column().get("a").unwrap().scroll, None);
        assert_eq!(app.mode, Mode::Command);
        finish(app);
    }

    #[test]
    fn scroll_keys_move_the_focused_subagent_pane() {
        let mut app = command_app();
        add_agent(&mut app, "a", 0, 200);
        feed_lines(app.shown().term());
        plain(&mut app, 'l');
        let areas = app.areas;
        let inner =
            crate::subagent_view::regions(app.shown().column(), areas.subagents, SystemTime::now())
                [0]
            .inner();
        let half = usize::from(inner.height / 2);
        let end = 200 - usize::from(inner.height);
        let top = |app: &App| app.shown().column().get("a").unwrap().scroll;

        ctrl(&mut app, 'u');
        assert_eq!(top(&app), Some(end - half));
        ctrl(&mut app, 'u');
        assert_eq!(top(&app), Some(end - 2 * half));
        ctrl(&mut app, 'd');
        ctrl(&mut app, 'd');
        assert_eq!(top(&app), None, "reaching the end follows again");
        plain(&mut app, 'g');
        assert_eq!(top(&app), Some(0));
        ctrl(&mut app, 'u');
        assert_eq!(top(&app), Some(0));
        ctrl(&mut app, 'd');
        assert_eq!(top(&app), Some(half));
        plain(&mut app, 'G');
        assert_eq!(top(&app), None);
        assert_eq!(scrollback(&app), 0, "the main pane stayed");
        assert_eq!(app.mode, Mode::Command);
        finish(app);
    }

    #[test]
    fn a_pane_being_selected_in_holds_still() {
        let mut app = command_app();
        feed_lines(app.shown().term());
        // A click in the main pane returns to INSERT, so back to COMMAND mid-drag.
        app.handle_event(mouse_event(MouseEventKind::Down(LEFT), 1, 1));
        app.mode = Mode::Command;
        ctrl(&mut app, 'u');
        plain(&mut app, 'g');
        assert_eq!(scrollback(&app), 0);
        finish(app);
    }

    #[test]
    fn near_misses_do_nothing() {
        let mut app = command_app();
        for (id, at) in [("a", 0), ("b", 1)] {
            add_agent(&mut app, id, at, 100);
        }
        feed_lines(app.shown().term());
        app.shown().term().scroll(5);
        for focus in [None, Some("a")] {
            app.shown_mut().change_column(|c| c.set_focus(focus));
            let before = (focused(&app), scrollback(&app), app.shown().column_seq());
            plain(&mut app, 'd');
            plain(&mut app, 'u');
            for c in ['h', 'j', 'k', 'l', 'g'] {
                ctrl(&mut app, c);
            }
            for c in ['h', 'j', 'k', 'l', 'g', 'G', 'd', 'u'] {
                press(&mut app, c, KeyModifiers::ALT);
            }
            // AltGr arrives as Ctrl+Alt.
            for c in ['d', 'u'] {
                press(&mut app, c, KeyModifiers::CONTROL | KeyModifiers::ALT);
            }
            assert_eq!(
                (focused(&app), scrollback(&app), app.shown().column_seq()),
                before
            );
            assert_eq!(app.shown().column().get("a").unwrap().scroll, None);
            assert_eq!(app.mode, Mode::Command);
        }
        finish(app);
    }

    #[test]
    fn insert_mode_passes_the_vim_keys_to_the_pane() {
        let mut app = test_app();
        add_agent(&mut app, "a", 0, 100);
        for c in "hjklgGdu".chars() {
            plain(&mut app, c);
        }
        wait_until(&mut app, "the typed keys", |app| {
            shows(app.shown().term(), "hjklgGdu")
        });
        feed_lines(app.shown().term());
        for c in ['h', 'j', 'k', 'l', 'g', 'u', 'd'] {
            app.shown().term().scroll(5);
            ctrl(&mut app, c);
            // Only a key sent to the pane ends scrollback.
            assert_eq!(scrollback(&app), 0, "Ctrl-{c}");
        }
        assert_eq!(focused(&app), None);
        assert_eq!(app.mode, Mode::Insert);
        finish(app);
    }

    /// A notice is readable in a narrow window, in place of the hints.
    #[test]
    fn a_notice_replaces_the_command_hints() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut app = command_app();
        let now = Instant::now();
        app.notices.show("Something you should know about", now);
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal
            .draw(|f| ui::draw(f, &app, &ui::layout(f.area()), SystemTime::now()))
            .unwrap();
        let buf = terminal.backend().buffer();
        let line: String = (0..60).map(|x| buf[(x, 23)].symbol()).collect();
        assert_eq!(
            line.trim_end(),
            " COMMAND   Something you should know about"
        );
        finish(app);
    }

    /// At 80 columns the hints have the whole status line in COMMAND: hiding and ending, a new task, a
    /// shell, the mode, moving and scrolling.
    #[test]
    fn the_command_hints_that_matter_fit_in_80_columns() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut app = command_app();
        app.set_bare_modifiers(BareModifiers::NotReported("test"), Instant::now());
        // That shows a notice, which would take the place of the hints.
        app.notices = Notices::default();
        let screen = Rect::new(0, 0, 80, 24);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|f| ui::draw(f, &app, &ui::layout(screen), SystemTime::now()))
            .unwrap();
        let buf = terminal.backend().buffer();
        let line: String = (0..80).map(|x| buf[(x, 23)].symbol()).collect();
        assert!(
            line.starts_with(
                " COMMAND   q quit · x hide · X end · N new · ! shell · i insert · hjkl ^d^u move"
            ),
            "{line}"
        );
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
        assert_eq!(drawn.panes[0].output_seq, 1);
        assert_eq!(drawn.panes[0].status, Some(Status::Working));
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

    // --- Several workspaces --------------------------------------------------------------------

    use crate::platform::shell;
    use crate::term::Term;
    use ratatui::crossterm::event::{KeyModifiers, MouseButton};

    const LEFT: MouseButton = MouseButton::Left;

    /// An app with two workspaces, the second shown.
    fn two_workspaces() -> (App, WorkspaceId, WorkspaceId) {
        let mut app = test_app();
        let first = app.shown().id();
        let second = open(&mut app);
        assert_eq!(app.shown().id(), second, "a new one is shown");
        app.layout_frame(&ui::layout(Rect::new(0, 0, 120, 40)), SystemTime::now());
        (app, first, second)
    }

    fn open(app: &mut App) -> WorkspaceId {
        let cwd = std::env::current_dir().unwrap();
        let program = shell::echoing_program().join(" ");
        app.open(&cwd, Launch::new_session(), Some(&program))
            .unwrap()
    }

    fn press(app: &mut App, c: char, modifiers: KeyModifiers) {
        app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(c), modifiers)));
    }

    /// Press the number `n` in COMMAND mode, as the user does to switch.
    fn switch(app: &mut App, n: char) {
        if app.mode == Mode::Insert {
            press(app, 'a', KeyModifiers::CONTROL);
        }
        press(app, n, KeyModifiers::NONE);
    }

    fn mouse_event(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn wait_until(app: &mut App, what: &str, mut done: impl FnMut(&mut App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn shows(term: &Term, text: &str) -> bool {
        term.parser().screen().contents().contains(text)
    }

    fn feed_lines(term: &Term) {
        let mut parser = term.parser();
        for i in 0..100 {
            parser.process(format!("line {i}\r\n").as_bytes());
        }
    }

    fn scrollback(app: &App) -> usize {
        app.shown().term().parser().screen().scrollback()
    }

    #[test]
    fn a_background_workspace_keeps_reading_output_and_notices_its_exit() {
        let (mut app, _, second) = two_workspaces();
        app.workspaces[0].term().write(b"ping-123\r".to_vec());
        wait_until(&mut app, "output in the background", |app| {
            shows(app.workspaces[0].term(), "ping-123")
        });
        let fail = shell::fail_echoing_program();
        app.workspaces[0].term().write(fail);
        wait_until(&mut app, "its exit", |app| {
            app.tick();
            app.workspaces[0].term().exit_code().is_some()
        });
        assert_eq!(app.shown().id(), second);
        assert_ne!(app.shown().term().status(), Status::Exited);

        // The pane stays, and says so when shown.
        switch(&mut app, '1');
        assert_eq!(app.frame_key().panes[0].status, Some(Status::Exited));
        assert!(shows(app.shown().term(), "ping-123"));
        finish(app);
    }

    /// In the background `/clear` is followed and the new session's subagents are found, in that
    /// workspace only (SPEC §5.1, §7.3).
    #[test]
    fn a_background_workspace_follows_its_own_session_and_subagents() {
        follows_its_own_session(false);
    }

    #[test]
    fn a_hidden_workspace_follows_its_own_session_and_subagents() {
        follows_its_own_session(true);
    }

    fn follows_its_own_session(hidden: bool) {
        use crate::session_hook::{SessionFile, record};
        use uuid::Uuid;

        let root = std::env::temp_dir().join(format!("wi-test-bg-{}", Uuid::new_v4()));
        let (mut app, first, second) = two_workspaces();
        let pane = Uuid::new_v4();
        let file = SessionFile::create(&root, pane, Path::new("wi")).unwrap();
        app.workspaces[0].set_session_file(file);
        if hidden {
            app.show(0);
            switch(&mut app, 'x');
            assert_eq!((app.hidden.len(), app.shown().id()), (1, second));
        }
        let t0 = Instant::now();
        app.tick_at(t0);
        let shown_session = app.shown().launch().session_id;

        let session = Uuid::new_v4();
        let dir = root.join(session.to_string()).join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let line = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n";
        std::fs::write(dir.join("agent-one.jsonl"), line).unwrap();
        let report = serde_json::json!({
            "session_id": session.to_string(),
            "transcript_path": root.join(format!("{session}.jsonl")),
        });
        record(
            report.to_string().as_bytes(),
            &root.join(format!("{pane}.json")),
        )
        .unwrap();

        app.tick_at(t0 + POLL_SLOW);
        let other = app.session(first).unwrap();
        assert_eq!(other.launch().session_id, session);
        let ids: Vec<_> = other.column().agents().iter().collect();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].id, "one");
        assert_eq!(app.shown().launch().session_id, shown_session);
        assert!(app.shown().column().agents().is_empty());
        finish(app);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn numbers_switch_and_each_workspace_keeps_its_own_view() {
        let (mut app, first, second) = two_workspaces();
        for workspace in &mut app.workspaces {
            feed_lines(workspace.term());
            let line = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
            workspace.change_column(|c| {
                for id in ["a", "b"] {
                    c.apply(
                        vec![crate::transcript::Update::Records {
                            agent_id: id.into(),
                            records: crate::transcript::parse_line(line),
                        }],
                        SystemTime::now(),
                    );
                }
            });
        }
        // In the first: scrolled back, a finished selection and a focused subagent.
        switch(&mut app, '1');
        assert_eq!(app.shown().id(), first);
        assert_eq!(app.mode, Mode::Command, "as the other COMMAND keys");
        app.handle_event(mouse_event(MouseEventKind::ScrollUp, 3, 3));
        for (kind, column) in [
            (MouseEventKind::Down(LEFT), 1),
            (MouseEventKind::Drag(LEFT), 4),
            (MouseEventKind::Up(LEFT), 4),
        ] {
            app.handle_event(mouse_event(kind, column, 3));
        }
        assert_eq!(app.mode, Mode::Insert, "the click did that");
        press(&mut app, 'a', KeyModifiers::CONTROL);
        press(&mut app, 's', KeyModifiers::NONE);
        press(&mut app, 'f', KeyModifiers::NONE);
        let focus = app.shown().column().focused().map(str::to_owned);
        assert!(focus.is_some());
        let selection = app.shown().selection();
        assert!(selection.is_some());
        let scrolled = scrollback(&app);
        assert!(scrolled > 0);

        // None of it shows in the second, and typing there leaves the first alone.
        switch(&mut app, '2');
        assert_eq!(app.shown().id(), second);
        assert_eq!(scrollback(&app), 0);
        assert_eq!(app.shown().selection(), None);
        assert!(!app.shown().flashing(Instant::now()));
        assert_eq!(app.shown().column().focused(), None);
        press(&mut app, 'i', KeyModifiers::NONE);
        press(&mut app, 'x', KeyModifiers::NONE);
        app.workspaces[0].term().parser().process(b"more\r\n");

        // Numbers are input in INSERT, and one without a workspace does nothing.
        press(&mut app, '1', KeyModifiers::NONE);
        assert_eq!(app.shown().id(), second);
        for n in ['3', '9', '0'] {
            switch(&mut app, n);
            assert_eq!((app.shown().id(), app.mode), (second, Mode::Command));
        }

        switch(&mut app, '1');
        assert!(scrollback(&app) >= scrolled, "still scrolled back");
        assert_eq!(app.shown().selection(), selection);
        let column = app.shown().column();
        assert_eq!(column.focused(), focus.as_deref());
        let agent = column.get(focus.as_deref().unwrap()).unwrap();
        assert_eq!(agent.mode, crate::subagent::PaneMode::MessagesOnly);
        finish(app);
    }

    #[test]
    fn background_output_does_not_redraw_but_a_switch_does() {
        let (mut app, _, _) = two_workspaces();
        // The shown program's own start-up output, or its status settling, may come in between:
        // then try again.
        wait_until(
            &mut app,
            "a pass with output only in the background",
            |app| {
                let now = Instant::now();
                let own = |app: &App| {
                    let term = app.shown().term();
                    (term.output_seq(), term.status())
                };
                let before = (own(app), app.frame_key_at(now));
                let seq = app.workspaces[0].term().output_seq();
                app.workspaces[0].term().write(b"x\r".to_vec());
                wait_until(app, "background output", |app| {
                    app.workspaces[0].term().output_seq() > seq
                });
                app.workspaces[0].change_column(|_| {});
                app.tick();
                let after = app.frame_key_at(now);
                let pane = &after.panes[0];
                let keyed = (pane.output_seq, pane.status.unwrap());
                if own(app) != before.0 || keyed != before.0 {
                    return false;
                }
                // The background one starting to work does redraw: its sidebar marker.
                if after.sidebar_seq != before.1.sidebar_seq {
                    return false;
                }
                assert_eq!(after, before.1);
                true
            },
        );

        let before = app.frame_key();
        app.show(0);
        let after = app.frame_key();
        assert_ne!(before.workspace, after.workspace);
        assert!(needs_draw(&after, Some(&before), Duration::ZERO, false));
        finish(app);
    }

    /// A PTY in the background keeps its size until it is shown, and then has the right one before
    /// the first frame is drawn (SPEC §4.2).
    #[test]
    fn a_workspace_resized_in_the_background_fits_when_shown() {
        let (mut app, _, _) = two_workspaces();
        let size = |w: &Workspace| w.term().parser().screen().size();
        let old = size(&app.workspaces[0]);
        assert_eq!(size(&app.workspaces[1]), old);
        let areas = ui::layout(Rect::new(0, 0, 90, 25));
        let new = areas.main_term_size();
        app.layout_frame(&areas, SystemTime::now());
        assert_eq!(size(&app.workspaces[1]), (new.rows, new.cols));
        assert_eq!(size(&app.workspaces[0]), old);

        switch(&mut app, '1');
        app.layout_frame(&areas, SystemTime::now());
        assert_eq!(size(&app.workspaces[0]), (new.rows, new.cols));

        // One opened now starts at the size of the window as it is.
        open(&mut app);
        assert_eq!(size(app.shown()), (new.rows, new.cols));
        finish(app);
    }

    #[test]
    fn closing_a_workspace_leaves_the_others_running() {
        let (mut app, first, second) = two_workspaces();
        let third = open(&mut app);
        assert!(app.close_workspace(first), "one in the background");
        assert_eq!(app.shown().id(), third, "still the one shown");
        assert!(!app.close_workspace(first), "gone already");
        assert!(app.close_workspace(third), "the last in the list, shown");
        assert_eq!(app.shown().id(), second);

        app.shown().term().write(b"ping-456\r".to_vec());
        wait_until(&mut app, "output and the reapers", |app| {
            app.tick();
            shows(app.shown().term(), "ping-456") && app.closing.is_empty()
        });
        assert_ne!(app.shown().term().status(), Status::Exited);

        // The number belongs to the position, the id to the workspace.
        let fourth = open(&mut app);
        assert!(![first, second, third].contains(&fourth));
        switch(&mut app, '1');
        assert!(app.close_workspace(second), "shown, with one after it");
        assert_eq!(app.shown().id(), fourth);
        finish(app);
    }

    #[test]
    fn quitting_closes_every_workspace() {
        let (mut app, first, _) = two_workspaces();
        open(&mut app);
        app.close_workspace(first);
        // The reaper of the closed one is waited for too.
        assert_eq!(
            app.close().into_iter().map(|h| h.join().unwrap()).count(),
            3
        );
    }

    #[test]
    fn switching_ends_a_drag_and_ignores_the_rest_of_it() {
        let (mut app, _, _) = two_workspaces();
        for workspace in &app.workspaces {
            workspace
                .term()
                .parser()
                .process(b"\x1b[2J\x1b[Habcdefghij\r\n");
        }
        app.handle_event(mouse_event(MouseEventKind::Down(LEFT), 1, 1));
        app.handle_event(mouse_event(MouseEventKind::Drag(LEFT), 4, 1));
        assert!(app.shown().focused_pane().frozen_screen().is_some());
        switch(&mut app, '1');
        assert_eq!(app.shown().selection(), None);
        // The button is still down, and is let go here.
        app.handle_event(mouse_event(MouseEventKind::Drag(LEFT), 6, 1));
        app.handle_event(mouse_event(MouseEventKind::Up(LEFT), 6, 1));
        assert_eq!(app.shown().selection(), None);

        switch(&mut app, '2');
        assert_eq!(app.shown().selection(), None, "dropped, not kept");
        assert!(
            app.shown().focused_pane().frozen_screen().is_none(),
            "live again"
        );
        assert!(app.take_terminal_output().is_empty(), "nothing was copied");
        assert_eq!(app.notice(Instant::now()), None);

        // The next drag works.
        app.shown()
            .term()
            .parser()
            .process(b"\x1b[2J\x1b[Habcdefghij\r\n");
        app.handle_event(mouse_event(MouseEventKind::Down(LEFT), 1, 1));
        app.handle_event(mouse_event(MouseEventKind::Drag(LEFT), 4, 1));
        app.handle_event(mouse_event(MouseEventKind::Up(LEFT), 4, 1));
        assert_eq!(app.take_terminal_output(), clipboard::osc52("abcd"));
        finish(app);
    }

    #[test]
    fn a_failed_open_changes_nothing() {
        let mut app = test_app();
        app.handle_event(mouse_event(MouseEventKind::Down(LEFT), 1, 1));
        app.handle_event(mouse_event(MouseEventKind::Drag(LEFT), 4, 1));
        let shown = app.shown().id();
        let selection = app.shown().selection();
        let cwd = std::env::current_dir().unwrap();
        let program = shell::echoing_program().join(" ");
        for (cwd, command) in [
            (cwd.as_path(), "wi-test-no-such-program"),
            // portable-pty alone would start it in the home folder.
            (&cwd.join("no-such-folder"), &program),
        ] {
            let result = app.open(cwd, Launch::new_session(), Some(command));
            assert!(result.is_err(), "{command}");
            assert_eq!((app.workspaces.len(), app.shown().id()), (1, shown));
            assert_eq!(app.shown().selection(), selection, "the drag goes on");
            assert!(app.shown().focused_pane().frozen_screen().is_some());
            assert_eq!(app.notice(Instant::now()), None);
        }
        finish(app);
    }

    /// Only the workspace shown may write to the clipboard; what another wrote doesn't turn up
    /// later either (SPEC §4.4).
    #[test]
    fn only_the_shown_workspace_writes_to_the_clipboard() {
        let (mut app, _, _) = two_workspaces();
        let copy = |app: &App, i: usize| {
            let mut parser = app.workspaces[i].term().parser();
            parser.process(b"\x1b]52;c;aGk=\x07");
        };
        copy(&app, 0);
        app.tick();
        copy(&app, 0); // Not taken by a tick before the switch.
        switch(&mut app, '1');
        app.tick();
        assert!(app.take_terminal_output().is_empty());

        copy(&app, 0);
        app.tick();
        assert_eq!(app.take_terminal_output(), clipboard::osc52("hi"));
        // Written while shown, just before the switch.
        copy(&app, 0);
        switch(&mut app, '2');
        app.tick();
        assert_eq!(app.take_terminal_output(), clipboard::osc52("hi"));
        finish(app);
    }
}
