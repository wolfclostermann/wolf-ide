//! One workspace (SPEC §4.2): what `1`–`9` switch between. It holds everything that belongs to one
//! task or ad-hoc agent: the [`Pane`]s of its main area, of which the orchestrator's is the first,
//! the Claude session that is in, its subagent column, and what the mouse is doing in them.
//! [`App`](super::App) keeps the list and says which one is shown; the mode, notices and the real
//! terminal are the app's, so what a workspace wants from those it returns as [`Effect`]s.
//!
//! A workspace that isn't shown keeps running: its threads parse the output, and
//! [`Workspace::tick`] notices the exit and follows the session and its subagents.

use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, anyhow, ensure};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use uuid::Uuid;

use super::mouse::{self as routing, Action, Target};
use super::pane::{Content, Editing, Pane, PaneKey, size_of};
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
use crate::tiling::{self, Direction, PaneId, Slot, Tile};
use crate::transcript::SessionWatcher;
use crate::ui;
use crate::viewer::Viewer;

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

impl Scroll {
    /// The key that scrolls a full-screen Claude Code's conversation like this (its defaults).
    fn claude_key(self) -> KeyEvent {
        let (code, modifiers) = match self {
            Scroll::HalfUp => (KeyCode::PageUp, KeyModifiers::NONE),
            Scroll::HalfDown => (KeyCode::PageDown, KeyModifiers::NONE),
            Scroll::Top => (KeyCode::Home, KeyModifiers::CONTROL),
            Scroll::Follow => (KeyCode::End, KeyModifiers::CONTROL),
        };
        KeyEvent::new(code, modifiers)
    }
}

/// What a mouse event in a workspace asks of the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Back to INSERT.
    Insert,
    /// A click on a viewer pane: to COMMAND, as there is nothing to type into.
    Read,
    /// This text was selected: copy it to the clipboard.
    Copy(String),
}

/// A pane that was closed.
pub struct Closed {
    /// Finishes once its program is gone; `None` if it had none.
    pub reaper: Option<JoinHandle<()>>,
    /// A mouse button was down on it: the rest of that drag belongs to nobody.
    pub held: bool,
    /// What to say if its program failed as soon as it was started.
    pub failed: Option<String>,
}

/// What runs in a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Running {
    pub claude: bool,
    /// In how many panes beside Claude's a program does.
    pub beside: usize,
    /// And in how many hidden ones.
    pub hidden: usize,
}

impl Running {
    pub fn nothing(&self) -> bool {
        !self.claude && self.beside + self.hidden == 0
    }

    /// All of it in words, without Claude if that has exited; `None` if nothing runs.
    pub fn in_words(&self) -> Option<String> {
        let claude = self.claude.then(|| "Claude".to_string());
        let beside = match self.beside {
            0 => None,
            1 => Some("1 pane beside it".to_string()),
            n => Some(format!("{n} panes beside it")),
        };
        let hidden = match self.hidden {
            0 => None,
            1 => Some("1 hidden pane".to_string()),
            n => Some(format!("{n} hidden panes")),
        };
        let mut all: Vec<String> = claude.into_iter().chain(beside).chain(hidden).collect();
        let last = all.pop()?;
        Some(if all.is_empty() {
            last
        } else {
            format!("{} and {last}", all.join(", "))
        })
    }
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

/// One orchestrator, everything that is its own, and the panes beside it.
pub struct Workspace {
    id: WorkspaceId,
    /// What the sidebar calls it when it isn't listed as a task: the folder it was started in, by
    /// its last part, or the task's title at the time.
    name: String,
    /// The id of the tracker task it is for, which stays the same while its title and folder may
    /// change; `None` for an ad-hoc agent.
    task: Option<String>,
    /// Tells other instances that the task is open here (SPEC §3.4).
    /// Shared with a session of the task that takes over while this one's Claude is ending.
    lock: Option<Arc<TaskLock>>,
    /// Removed with the workspace.
    _brief: Option<BriefFile>,
    /// How the orchestrator was started; its session id follows `/clear` and `/resume`.
    launch: Launch,
    /// Where Claude reports session changes; `None` for another command, or if setting it up
    /// failed.
    session_file: Option<SessionFile>,
    /// Claude has reported its session, so it really started.
    reported: bool,
    /// The panes of the main area, in the order they are laid out. The first is always the
    /// orchestrator's, a [`Term`].
    panes: Vec<Pane>,
    /// Those hidden with `x`, in that order. Their programs run on, but they have no place, no focus and
    /// no mouse.
    hidden: Vec<Pane>,
    /// The smallest a pane is made to fit others in.
    min: tiling::Min,
    /// The focused pane has the main area to itself.
    zoomed: bool,
    /// Where the panes were drawn last, for the mouse. Empty until drawn after being shown.
    drawn: Vec<Tile>,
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
    /// Bumped when what is shown changes by itself: scrolling, the selection, the panes and which
    /// of them is focused or zoomed.
    view_seq: u64,
    /// The selection flashes until then (set when it is copied).
    flash_until: Option<Instant>,
    /// Claude has ended, and the notice has said that the session waits for its editors.
    waits_for_editors: bool,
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
            panes: vec![Pane::new(
                PaneId::next(),
                "orchestrator",
                cwd,
                Content::Term(term),
                0,
            )],
            hidden: Vec::new(),
            min: tiling::Min {
                width: config.layout.min_pane_width,
                height: config.layout.min_pane_height,
            },
            zoomed: false,
            drawn: Vec::new(),
            watcher,
            located: false,
            column: Column::new(config.subagents.clone()),
            column_seq: 0,
            last_poll: None,
            regions: Vec::new(),
            mouse: routing::State::default(),
            view_seq: 0,
            flash_until: None,
            waits_for_editors: false,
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
    pub fn lock_mut(&mut self) -> &mut Option<Arc<TaskLock>> {
        &mut self.lock
    }

    /// The session to go on with once the orchestrator has exited; `None` if there is nothing to
    /// resume, or if resuming it was tried and Claude didn't start.
    pub fn session_to_resume(&mut self) -> Option<Uuid> {
        self.poll_session_file();
        // A Claude that was told to end, in a session that an editor keeps open: that conversation is
        // over, as if the session had gone.
        if self.launch.resume && !self.reported || self.term().exit_code() == Some(0) {
            return None;
        }
        let id = self.launch.session_id;
        session::has_transcript(&id.to_string()).then_some(id)
    }

    pub fn launch(&self) -> &Launch {
        &self.launch
    }

    /// The orchestrator's terminal. What its session, its status in the sidebar and `exited` go by.
    pub fn term(&self) -> &Term {
        self.panes[0].term().expect("the first pane is Claude's")
    }

    /// The folder that Claude was started in.
    pub fn folder(&self) -> &Path {
        self.panes[0].folder()
    }

    /// The pane that keys go to in INSERT, and that is focused when neither the sidebar nor a
    /// subagent is: the one of the main area that was focused last.
    pub fn focused_pane(&self) -> &Pane {
        let latest = self.panes.iter().max_by_key(|p| p.focused_at);
        latest.unwrap_or(&self.panes[0])
    }

    #[cfg(test)]
    pub fn panes(&self) -> &[Pane] {
        &self.panes
    }

    /// The hidden ones, in the order they were hidden.
    pub fn hidden_panes(&self) -> &[Pane] {
        &self.hidden
    }

    fn all_panes(&self) -> impl Iterator<Item = &Pane> {
        self.panes.iter().chain(&self.hidden)
    }

    /// The pane that `e` opened for `file`, hidden or not.
    pub fn editor_of(&self, file: &Path) -> Option<PaneId> {
        let is = |p: &&Pane| p.editing().is_some_and(|e| e.file == file);
        self.all_panes().find(is).map(Pane::id)
    }

    /// Note that pane `id` is an editor.
    pub fn set_editing(&mut self, id: PaneId, editing: Editing) {
        let mut all = self.panes.iter_mut().chain(&mut self.hidden);
        if let Some(pane) = all.find(|p| p.id() == id) {
            pane.set_editing(editing);
        }
    }

    /// In how many panes, hidden ones included, an editor runs.
    pub fn running_editors(&self) -> usize {
        self.all_panes().filter(|p| p.is_running_editor()).count()
    }

    /// Note that the session is waiting for its editors. Whether that is news.
    pub fn wait_for_editors(&mut self) -> bool {
        !std::mem::replace(&mut self.waits_for_editors, true)
    }

    /// `name`, with a number if another pane, hidden or not, is called that.
    pub fn free_name(&self, name: &str) -> String {
        let taken = |name: &str| {
            self.panes
                .iter()
                .chain(&self.hidden)
                .any(|p| p.name() == name)
        };
        let numbered = (2..).map(|n| format!("{name} {n}"));
        let mut names = std::iter::once(name.to_string()).chain(numbered);
        names.find(|name| !taken(name)).unwrap_or_default()
    }

    /// How many panes the main area has, collapsed ones included.
    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    /// Whether the focused pane is zoomed.
    pub fn zoomed(&self) -> bool {
        self.zoomed
    }

    /// Its viewer pane, if it has one: there is no more than one.
    pub fn viewer_pane(&self) -> Option<PaneId> {
        let viewer = self.panes.iter().find(|p| p.viewer().is_some());
        viewer.map(Pane::id)
    }

    /// Whether the focused pane of the main area is a viewer.
    pub fn viewer_focused(&self) -> bool {
        self.focused_pane().viewer().is_some()
    }

    /// The viewer in its focused pane.
    pub fn focused_viewer(&mut self) -> Option<&mut Viewer> {
        let id = self.focused_pane().id();
        self.panes.iter_mut().find(|p| p.id() == id)?.viewer_mut()
    }

    /// The viewer in an open pane of the main area of `areas`: not one collapsed or zoomed away.
    pub fn open_viewer_mut(&mut self, areas: &ui::Areas) -> Option<&mut Viewer> {
        let id = self.viewer_pane()?;
        let open = self.tiles(areas).iter().any(|t| t.id == id && t.open);
        let pane = self.panes.iter_mut().find(|p| p.id() == id);
        pane.filter(|_| open)?.viewer_mut()
    }

    /// Focus Claude's pane, for typing.
    pub fn focus_orchestrator(&mut self) {
        self.focus_pane(self.panes[0].id());
    }

    /// `z`: give the focused pane the whole main area, or let the others back in. Whether there
    /// are any.
    pub fn toggle_zoom(&mut self) -> bool {
        if self.panes.len() < 2 {
            return false;
        }
        self.zoomed = !self.zoomed;
        self.view_seq += 1;
        true
    }

    /// Focus pane `id` among those of the main area, which opens it if it is collapsed.
    pub(super) fn focus_pane(&mut self, id: PaneId) {
        if self.focused_pane().id() == id {
            return;
        }
        let latest = self.focused_pane().focused_at;
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id() == id) {
            pane.focused_at = latest + 1;
            self.zoomed = false;
            self.view_seq += 1;
        }
    }

    /// `Tab` / `Shift-Tab`: focus the next or previous pane of the main area in the order they are laid
    /// out when all are open, which is the one they were opened in, wrapping. Collapsed ones are
    /// among them. Nothing while one is zoomed, as with `h` `j` `k` `l`.
    pub fn cycle_focus(&mut self, forward: bool) {
        let count = self.panes.len();
        let focused = self.focused_pane().id();
        let at = self.panes.iter().position(|p| p.id() == focused);
        if let Some(at) = at.filter(|_| !self.zoomed) {
            let to = (at + if forward { 1 } else { count - 1 }) % count;
            self.focus_pane(self.panes[to].id());
        }
    }

    /// `h` `j` `k` `l` in the main area of `areas`: focus the pane that way. Whether there is one.
    pub fn move_focus(&mut self, direction: Direction, areas: &ui::Areas) -> bool {
        let to = tiling::towards(&self.tiles(areas), &self.slots(), direction);
        if let Some(id) = to {
            self.focus_pane(id);
        }
        to.is_some()
    }

    /// Open a pane named `name` after the others, focused and not zoomed. `content` makes what is
    /// in it, at the size it will be drawn at in `areas`; if that fails nothing changes. `folder` is
    /// where a shell opened from it starts.
    pub fn open_pane(
        &mut self,
        name: &str,
        folder: &Path,
        areas: &ui::Areas,
        content: impl FnOnce(Size) -> Result<Content>,
    ) -> Result<PaneId> {
        let slot = Slot {
            id: PaneId::next(),
            focused_at: self.focused_pane().focused_at + 1,
        };
        let mut slots = self.slots();
        slots.push(slot);
        let size = self.size_in(&slots, slot.id, areas);
        self.panes.push(Pane::new(
            slot.id,
            name,
            folder,
            content(size)?,
            slot.focused_at,
        ));
        self.focus_main();
        self.zoomed = false;
        self.view_seq += 1;
        Ok(slot.id)
    }

    /// Close pane `id`, hidden or not, ending its program and what that started. The focus falls to the
    /// one focused before it. `None` for the orchestrator's: that goes with the workspace.
    pub fn close_pane(&mut self, id: PaneId) -> Option<Closed> {
        let (pane, held) = match self.hidden.iter().position(|p| p.id() == id) {
            Some(at) => (self.hidden.remove(at), false),
            None => self.take_out(id)?,
        };
        let failed = pane.failed_start();
        let reaper = pane.close(());
        Some(Closed {
            reaper,
            held,
            failed,
        })
    }

    /// Hide pane `id`: it leaves the main area, and its program goes on. The focus falls as on closing.
    /// Whether a mouse button was down on it; `None` if it can't be hidden.
    pub fn hide_pane(&mut self, id: PaneId) -> Option<bool> {
        if !self.pane(id)?.can_hide() {
            return None;
        }
        let (pane, held) = self.take_out(id)?;
        self.hidden.push(pane);
        Some(held)
    }

    /// Put hidden pane `id` back where it was among the others, focused and not zoomed. It gets its size
    /// when it is drawn. Whether there is one.
    pub fn bring_back_pane(&mut self, id: PaneId) -> bool {
        let Some(at) = self.hidden.iter().position(|p| p.id() == id) else {
            return false;
        };
        let mut pane = self.hidden.remove(at);
        // Clipboard writes since the last tick: dropped.
        pane.take_clipboard();
        pane.focused_at = self.focused_pane().focused_at + 1;
        // In the order they were opened. A Claude started again is newer, and the first all the same.
        let beside = self.panes.iter().skip(1);
        let index = 1 + beside.take_while(|p| p.id() < id).count();
        self.panes.insert(index, pane);
        self.focus_main();
        self.zoomed = false;
        self.drawn.clear();
        self.view_seq += 1;
        true
    }

    /// Take pane `id` out of the main area, and say whether a mouse button was down on it. `None` for
    /// the orchestrator's.
    fn take_out(&mut self, id: PaneId) -> Option<(Pane, bool)> {
        let index = self.panes.iter().position(|p| p.id() == id)?;
        if index == 0 {
            return None;
        }
        let mut held = false;
        if self.mouse.pane() == Some(id) {
            held = self.on_hidden();
            self.mouse.clear_selection();
        }
        // One zoomed stays so, while there is another to zoom it over.
        if self.focused_pane().id() == id || self.panes.len() == 2 {
            self.zoomed = false;
        }
        let pane = self.panes.remove(index);
        // Until the next frame, nothing is where it was drawn.
        self.drawn.clear();
        self.view_seq += 1;
        Some((pane, held))
    }

    /// Close the panes other than the orchestrator's whose program has ended.
    pub fn close_ended(&mut self) -> Vec<Closed> {
        let others = self.panes.iter().skip(1).chain(&self.hidden);
        let ids: Vec<PaneId> = others.filter(|p| p.has_ended()).map(Pane::id).collect();
        ids.into_iter()
            .filter_map(|id| self.close_pane(id))
            .collect()
    }

    pub fn is_orchestrator(&self, id: PaneId) -> bool {
        self.panes[0].id() == id
    }

    /// Whether the focused pane of the main area is the orchestrator's.
    pub fn orchestrator_focused(&self) -> bool {
        self.is_orchestrator(self.focused_pane().id())
    }

    /// What runs in it.
    pub fn running(&self) -> Running {
        let runs = |p: &&Pane| p.term().is_some_and(|t| t.status() != Status::Exited);
        Running {
            claude: runs(&&self.panes[0]),
            beside: self.panes.iter().skip(1).filter(runs).count(),
            hidden: self.hidden.iter().filter(runs).count(),
        }
    }

    /// The size that the orchestrator taking the place of this one's gets in `areas`, `focused` or
    /// with the focus staying where it is.
    pub fn next_orchestrator_size(&self, areas: &ui::Areas, focused: bool) -> Size {
        let mut slots = self.slots();
        if focused {
            slots[0].focused_at = self.focused_pane().focused_at + 1;
        }
        self.size_in(&slots, slots[0].id, areas)
    }

    /// Take over the panes beside the orchestrator, and the hidden ones, from `old`, whose place this
    /// workspace takes, with this one's orchestrator `focused` or the focus staying where it is.
    pub fn adopt_panes(&mut self, old: &mut Workspace, focused: bool) {
        if focused {
            self.panes[0].focused_at = old.focused_pane().focused_at + 1;
        } else {
            self.panes[0].focused_at = old.panes[0].focused_at;
            self.zoomed = old.zoomed;
        }
        self.panes.extend(old.panes.drain(1..));
        self.hidden.append(&mut old.hidden);
        self.view_seq += 1;
    }

    /// The size of the content area of pane `id`, with the panes `slots` in `areas`; the whole of it
    /// for one that isn't open.
    fn size_in(&self, slots: &[Slot], id: PaneId, areas: &ui::Areas) -> Size {
        let tiles = tiling::tile(areas.main, slots, self.min, false);
        let tile = tiles.iter().find(|t| t.id == id && t.open);
        tile.map_or(areas.main_term_size(), |t| size_of(t.inner()))
    }

    fn slots(&self) -> Vec<Slot> {
        let slot = |p: &Pane| Slot {
            id: p.id(),
            focused_at: p.focused_at,
        };
        self.panes.iter().map(slot).collect()
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id() == id)
    }

    /// Where the panes go in the main area of `areas`: the open ones, then the collapsed.
    pub fn tiles(&self, areas: &ui::Areas) -> Vec<Tile> {
        tiling::tile(areas.main, &self.slots(), self.min, self.zoomed)
    }

    /// Where the panes were drawn last, or will be if they weren't since the workspace was shown.
    fn drawn(&self, areas: &ui::Areas) -> Vec<Tile> {
        if self.drawn.is_empty() {
            self.tiles(areas)
        } else {
            self.drawn.clone()
        }
    }

    /// What a frame shows of the panes in the main area of `areas`, with that `covered` or not. The
    /// output of a collapsed pane isn't drawn, and nothing of one zoomed away.
    pub fn pane_keys(&self, areas: &ui::Areas, covered: bool) -> Vec<PaneKey> {
        let key = |t: &Tile| Some(self.pane(t.id)?.key(t.open && !covered));
        self.drawn(areas).iter().filter_map(key).collect()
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
    /// `now`. A full-screen Claude keeps its history to itself, so it is sent its own keys for
    /// this; no other program is ever sent anything.
    pub fn scroll_focused(&mut self, scroll: Scroll, areas: &ui::Areas, now: SystemTime) {
        // A pane holds still while a selection is dragged, as it does for the wheel.
        if self.mouse.selecting().is_some() {
            return;
        }
        let half = |height: u16| (height as isize / 2).max(1);
        let Some(id) = self.column.focused().map(str::to_owned) else {
            let pane = self.focused_pane();
            if self.orchestrator_focused() && pane.full_screen() {
                self.type_key(&scroll.claude_key());
                return;
            }
            let id = pane.id();
            let tiles = self.tiles(areas);
            let tile = tiles.iter().find(|t| t.id == id);
            let pane = self.panes.iter_mut().find(|p| p.id() == id);
            if let (Some(tile), Some(pane)) = (tile, pane)
                && pane.scroll(scroll, tile.inner().height)
            {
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

    /// Per-loop housekeeping, `shown` or not: notice programs exiting, and poll the
    /// session file and the subagent transcripts when due.
    pub fn tick(&mut self, shown: bool, now: Instant) {
        for pane in self.panes.iter_mut().chain(&mut self.hidden) {
            pane.poll_exit();
        }
        self.poll_column(shown, now);
    }

    fn poll_column(&mut self, shown: bool, now: Instant) {
        // New lines would move the text under a drag; they are picked up after the release.
        if matches!(self.mouse.selecting(), Some(Target::Subagent(_))) {
            return;
        }
        // Nobody sees a hidden column, so it can wait (SPEC §5.1); `on_shown` catches up.
        let fast = shown && (self.column.any_running() || self.term().status() == Status::Working);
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

    /// Fit the panes to where they are drawn, and remember where the frame drawn at `now` puts
    /// everything, for the mouse. Only the open panes of the shown workspace are fitted: one that is
    /// collapsed, zoomed away or in the background is when it is next drawn (SPEC §4.2). Returns
    /// whether a drag ended because its pane isn't drawn any more, as [`Workspace::on_hidden`] does.
    pub fn layout_frame(&mut self, areas: &ui::Areas, now: SystemTime) -> bool {
        self.regions = subagent_view::regions(&self.column, areas.subagents, now);
        self.drawn = self.tiles(areas);
        for tile in self.drawn.iter().filter(|t| t.open) {
            if let Some(pane) = self.panes.iter_mut().find(|p| p.id() == tile.id) {
                pane.fit(tile.inner());
            }
        }
        let Some(id) = self.mouse.pane() else {
            return false;
        };
        if let Some(tile) = self.drawn.iter().find(|t| t.id == id && t.open) {
            self.mouse.pane_moved(tile.inner());
            return false;
        }
        let held = self.on_hidden();
        self.mouse.clear_selection();
        held
    }

    /// This workspace is now the shown one: its transcripts are polled on the next tick, so the
    /// first frame is up to date.
    pub fn on_shown(&mut self) {
        self.last_poll = None;
        // Clipboard writes since the last tick came from the background: dropped.
        for pane in &self.panes {
            pane.take_clipboard();
        }
        // What was drawn last time may not be where it will be drawn now.
        self.regions.clear();
        self.drawn.clear();
    }

    /// The clipboard writes since the last call of the programs in open panes. Those of the others
    /// are dropped: the user can't see them (SPEC §4.4).
    pub fn take_clipboard(&self, areas: &ui::Areas) -> Vec<(Vec<u8>, Vec<u8>)> {
        let drawn = self.drawn(areas);
        let mut writes = Vec::new();
        for pane in &self.panes {
            let taken = pane.take_clipboard();
            if drawn.iter().any(|t| t.id == pane.id() && t.open) {
                writes.extend(taken);
            }
        }
        for pane in &self.hidden {
            pane.take_clipboard();
        }
        writes
    }

    /// It isn't shown from now on: another is, or it was hidden with `x`. A drag in progress ends: a selection is dropped
    /// uncopied, and the program gets the releases of the buttons pressed on it. A finished
    /// selection, the scrollback position and the subagent focus stay. Returns whether a button
    /// was held, so its drags and release still to come belong to nobody.
    pub fn on_hidden(&mut self) -> bool {
        let interrupted = self.mouse.interrupt();
        for pane in &mut self.panes {
            pane.freeze(false, false);
        }
        for (pane, button, cell) in interrupted.releases {
            if let Some(pane) = self.pane(pane) {
                pane.release(button, cell);
            }
        }
        interrupted.held
    }

    /// Type `key` into the focused pane. Only a key that reaches it ends scrollback and the
    /// selection (SPEC §4.4): a bare Shift / Ctrl / Alt encodes to nothing.
    pub fn type_key(&mut self, key: &KeyEvent) {
        let bytes = self.focused_pane().encode_key(key);
        if !bytes.is_empty() {
            self.type_in(bytes);
        }
    }

    /// Paste `text` into the focused pane.
    pub fn paste(&mut self, text: &str) {
        let bytes = self.focused_pane().encode_paste(text);
        self.type_in(bytes);
    }

    /// Send typed or pasted input to the focused pane: back to the live screen, and the selection
    /// goes, unless it is in another pane of the main area.
    fn type_in(&mut self, bytes: Vec<u8>) {
        let scrolled = self.focused_pane().scroll_to_live();
        let elsewhere = self
            .mouse
            .pane()
            .is_some_and(|p| p != self.focused_pane().id());
        let selected = !elsewhere && self.mouse.clear_selection();
        self.hold_still(false);
        if scrolled || selected {
            self.view_seq += 1;
        }
        self.focused_pane().write(bytes);
    }

    /// Freeze the pane that a selection is being dragged in, `again` if that drag is new, and
    /// show the others live.
    fn hold_still(&mut self, again: bool) {
        for pane in &mut self.panes {
            let selecting = self.mouse.selecting() == Some(&Target::Pane(pane.id()));
            pane.freeze(selecting, again);
        }
    }

    /// Handle a mouse event at `now`, with the panes where they were last drawn (`areas`), or with
    /// the main area `covered`: then it reaches none of the panes there.
    pub fn handle_mouse(
        &mut self,
        ev: &MouseEvent,
        areas: &ui::Areas,
        covered: bool,
        now: Instant,
    ) -> Vec<Effect> {
        let tiles = if covered {
            Vec::new()
        } else {
            self.drawn(areas)
        };
        let panes = &self.panes;
        let wants = |id| panes.iter().find(|p| p.id() == id).and_then(Pane::mouse);
        let actions = self.mouse.route(ev, &tiles, &self.regions, wants);
        let effects = actions
            .into_iter()
            .filter_map(|action| self.apply(ev, action, now))
            .collect();
        // After the actions: a copy reads the screen its drag froze, and the press that ends
        // one drag may start another.
        self.hold_still(matches!(ev.kind, MouseEventKind::Down(_)));
        effects
    }

    fn apply(&mut self, ev: &MouseEvent, action: Action, now: Instant) -> Option<Effect> {
        match action {
            Action::Forward(pane, cell) => {
                if self.pane(pane)?.forward_mouse(ev, cell) {
                    self.view_seq += 1;
                }
            }
            Action::ScrollPane(pane, lines) => {
                let pane = self.panes.iter_mut().find(|p| p.id() == pane)?;
                pane.scroll_lines(lines);
                self.view_seq += 1;
            }
            Action::WheelArrows { pane, up } => self.pane(pane)?.wheel_arrows(up),
            Action::ScrollSubagent { id, delta } => {
                let inner = self.regions.iter().find(|r| r.id == id)?.inner();
                self.scroll_subagent(&id, delta, inner);
            }
            Action::Insert(pane) => {
                self.focus_pane(pane);
                return Some(if self.viewer_focused() {
                    Effect::Read
                } else {
                    Effect::Insert
                });
            }
            Action::Focus(id) => self.change_column(|c| c.set_focus(Some(&id))),
            Action::Redraw => self.view_seq += 1,
            Action::Copy {
                target,
                area,
                selection,
            } => {
                let text = match target {
                    Target::Pane(id) => self.pane(id)?.text(&selection),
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

    /// End every program, with what it started, off the UI thread; the returned handles finish once they are gone. Only
    /// once the orchestrator is may another instance have the task.
    pub fn close(self) -> Vec<JoinHandle<()>> {
        let mut lock = self.lock;
        let panes = self.panes.into_iter().chain(self.hidden);
        panes.filter_map(|pane| pane.close(lock.take())).collect()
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
    fn scrolling_a_full_screen_claude_sends_its_default_keys() {
        for (scroll, bytes) in [
            (Scroll::HalfUp, "\x1b[5~"),
            (Scroll::HalfDown, "\x1b[6~"),
            (Scroll::Top, "\x1b[1;5H"),
            (Scroll::Follow, "\x1b[1;5F"),
        ] {
            let sent = crate::keys::encode_key(&scroll.claude_key(), false);
            assert_eq!(sent, bytes.as_bytes(), "{scroll:?}");
        }
    }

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
        for h in ws.close() {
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
        for h in ws.close() {
            h.join().unwrap();
        }
    }
}
