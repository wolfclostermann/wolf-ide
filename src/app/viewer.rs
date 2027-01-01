//! The viewer's part of [`App`] (SPEC §4.1 "Viewer"): opening it with `v`, from the sidebar over the
//! main area or from a session as a pane of it; the keys and mouse of the first, and closing that
//! before anything else takes over, as while it is open nothing reaches the pane it covers; the keys
//! that are a viewer pane's own; and following the files of both.

use std::path::PathBuf;
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use super::{App, Content};
use crate::mouse::WHEEL_LINES;
use crate::sidebar::{Kind, Sidebar};
use crate::tracker::Task;
use crate::viewer::{Motion, Owner, Viewer};

const NOTHING_TO_READ: &str = "v reads a file: select a task or a project in the sidebar";
const NO_TASK_FILE: &str = "There is no task file to read: this agent has no task";
const TASK_NOT_FOUND: &str = "There is no task file to read: the task isn't in the tracker now";

pub(super) fn task_owner(task: &Task) -> Owner {
    let title = Some(&task.doc.title).filter(|t| !t.is_empty());
    Owner {
        task: true,
        id: task.doc.id.clone(),
        title: title.unwrap_or(&task.slug).clone(),
    }
}

/// Look at the file of `viewer` again if that is due, also through a rename of its task's or project's
/// folder.
fn follow(viewer: &mut Viewer, sidebar: &Sidebar, now: Instant) {
    viewer.poll(now);
    if !viewer.is_missing() {
        return;
    }
    let owner = viewer.owner();
    let Some(id) = owner.id.as_deref() else {
        return;
    };
    let file = if owner.task {
        sidebar.task(id).map(|(_, t)| &t.path)
    } else {
        let mut projects = sidebar.projects().iter();
        projects
            .find(|p| p.doc.id.as_deref() == Some(id))
            .map(|p| &p.path)
    };
    if let Some(dir) = file.and_then(|f| f.parent())
        && dir != viewer.dir()
    {
        viewer.move_to(dir.to_path_buf(), now);
    }
}

impl App {
    /// The viewer, while it is open over the main pane.
    pub fn viewer(&self) -> Option<&Viewer> {
        self.viewer.as_ref()
    }

    /// `v`: read the file of the task or project selected in the sidebar, or from a session that of
    /// its task, in a pane.
    pub(super) fn open_viewer(&mut self, now: Instant) {
        if !self.sidebar_focused && self.current().is_some() {
            self.open_viewer_pane(now);
            return;
        }
        let Some((owner, mut dir)) = self.selected_file() else {
            self.notices.show(NOTHING_TO_READ, now);
            return;
        };
        let main = if owner.task { "TASK.md" } else { "PROJECT.md" };
        dir.pop();
        // A drag in progress ends here: its pane is covered.
        self.end_drag();
        let inner = self.areas.main_inner();
        let (width, height) = (usize::from(inner.width), usize::from(inner.height));
        self.viewer = Some(Viewer::open(owner, dir, main, width, height, now));
        self.viewer_count += 1;
        self.sidebar_focused = false;
    }

    /// The file of the task or project selected in the focused sidebar, and whose it is.
    pub(super) fn selected_file(&self) -> Option<(Owner, PathBuf)> {
        let row = self.sidebar_focused.then(|| self.sidebar.selected_row());
        match row.flatten()?.kind {
            // A hidden pane's is its task's.
            Kind::Task | Kind::Pane => self
                .sidebar
                .selected_task()
                .map(|(_, task)| (task_owner(task), task.path.clone())),
            Kind::Project { .. } => self.sidebar.selected_project().map(|project| {
                let title = Some(&project.doc.title).filter(|t| !t.is_empty());
                let owner = Owner {
                    task: false,
                    id: project.doc.id.clone(),
                    title: title.unwrap_or(&project.slug).clone(),
                };
                (owner, project.path.clone())
            }),
            _ => None,
        }
    }

    /// Read the TASK.md of the shown session's task in a pane beside Claude, or focus the pane that
    /// does already.
    fn open_viewer_pane(&mut self, now: Instant) {
        let (areas, in_column) = (self.areas, self.in_column());
        let Some(workspace) = self.current() else {
            return;
        };
        if let Some(id) = workspace.viewer_pane() {
            if let Some(workspace) = self.current_mut() {
                workspace.focus_main();
                workspace.focus_pane(id);
            }
            return;
        }
        let Some(id) = workspace.task() else {
            self.notices.show(NO_TASK_FILE, now);
            return;
        };
        let Some((_, task)) = self.sidebar.task(id) else {
            self.notices.show(TASK_NOT_FOUND, now);
            return;
        };
        let (owner, mut dir) = (task_owner(task), task.path.clone());
        dir.pop();
        // Where a shell opened from it starts: as from where it was opened.
        let folder = if in_column {
            workspace.folder()
        } else {
            workspace.focused_pane().folder()
        };
        let folder = folder.to_path_buf();
        let Some(workspace) = self.current_mut() else {
            return;
        };
        let opened = workspace.open_pane("viewer", &folder, &areas, |size| {
            let (width, height) = (usize::from(size.cols), usize::from(size.rows));
            let viewer = Viewer::open(owner, dir, "TASK.md", width, height, now);
            Ok(Content::Viewer(Box::new(viewer)))
        });
        if let Err(e) = opened {
            self.notices
                .show(format!("Can't read the file: {e:#}"), now);
        }
    }

    /// A key in COMMAND with a viewer pane focused: `None` if that used it, else the key to go on
    /// with. `Ctrl-d`, `Ctrl-u`, `g`, `G`, `x`, `X` and `z` do there what they do on any pane.
    pub(super) fn viewer_pane_key(&mut self, key: KeyEvent, now: Instant) -> Option<KeyEvent> {
        if !self.on_viewer_pane() {
            return Some(key);
        }
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let motion = match key.code {
            KeyCode::Char('j') | KeyCode::Down if plain => Motion::Lines(1),
            KeyCode::Char('k') | KeyCode::Up if plain => Motion::Lines(-1),
            KeyCode::Left if plain => return Some(KeyCode::Char('h').into()),
            KeyCode::Right if plain => return Some(KeyCode::Char('l').into()),
            KeyCode::Enter => {
                if let Some(viewer) = self.current_mut().and_then(|w| w.focused_viewer()) {
                    viewer.enter(now);
                }
                return None;
            }
            KeyCode::Esc => {
                self.close_viewer_pane();
                return None;
            }
            KeyCode::Char('v') if plain => {
                self.close_viewer_pane();
                return None;
            }
            _ => return Some(key),
        };
        if let Some(viewer) = self.current_mut().and_then(|w| w.focused_viewer()) {
            viewer.motion(motion);
        }
        None
    }

    fn close_viewer_pane(&mut self) {
        let Some(workspace) = self.current_mut() else {
            return;
        };
        let id = workspace.focused_pane().id();
        if let Some(closed) = workspace.close_pane(id) {
            self.ignore_drag |= closed.held;
        }
    }

    /// Close the viewer if it is open, back to the sidebar it was opened from.
    pub(super) fn close_viewer(&mut self) {
        if self.viewer.take().is_some() {
            self.focus_main();
            self.sidebar_focused = true;
        }
    }

    /// A key in COMMAND while the viewer is open. False if the key is to do what it does
    /// without it; where that shows something else the viewer is closed by then.
    pub(super) fn viewer_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let Some(viewer) = &mut self.viewer else {
            return false;
        };
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let ctrl = key.modifiers.difference(KeyModifiers::SHIFT) == KeyModifiers::CONTROL;
        if key.code == KeyCode::Char('e') && plain {
            self.open_editor(now);
            return true;
        }
        match key.code {
            KeyCode::Char('q') => return false,
            KeyCode::Char('v') if plain => self.close_viewer(),
            KeyCode::Char('h') if plain => self.close_viewer(),
            KeyCode::Esc => self.close_viewer(),
            KeyCode::Enter => viewer.enter(now),
            KeyCode::Char('j') if plain => viewer.motion(Motion::Lines(1)),
            KeyCode::Char('k') if plain => viewer.motion(Motion::Lines(-1)),
            KeyCode::Down if plain => viewer.motion(Motion::Lines(1)),
            KeyCode::Up if plain => viewer.motion(Motion::Lines(-1)),
            KeyCode::Char('d' | 'D') if ctrl => viewer.motion(Motion::HalfDown),
            KeyCode::Char('u' | 'U') if ctrl => viewer.motion(Motion::HalfUp),
            KeyCode::Char('g') if plain => viewer.motion(Motion::Top),
            KeyCode::Char('G') if plain => viewer.motion(Motion::Bottom),
            KeyCode::Char('i' | 'l' | 's' | 'S' | 'N') => {
                self.close_viewer();
                return false;
            }
            // A number without a workspace does nothing.
            KeyCode::Char(n @ '1'..='9') if (n as usize - '1' as usize) < self.workspaces.len() => {
                self.close_viewer();
                return false;
            }
            _ => {}
        }
        true
    }

    /// A mouse event while the viewer is open. True if nothing else is to see it.
    pub(super) fn viewer_mouse(&mut self, ev: &MouseEvent, now: Instant) -> bool {
        use MouseEventKind::{Down, ScrollDown, ScrollUp};
        let at = Position::new(ev.column, ev.row);
        let areas = self.areas;
        let Some(viewer) = &mut self.viewer else {
            return false;
        };
        if !areas.main.contains(at) {
            // A click elsewhere acts as it would without the viewer.
            if matches!(ev.kind, Down(_))
                && (areas.sidebar.contains(at) || areas.subagents.contains(at))
            {
                self.close_viewer();
            }
            return false;
        }
        match ev.kind {
            ScrollUp => viewer.motion(Motion::Lines(-(WHEEL_LINES as isize))),
            ScrollDown => viewer.motion(Motion::Lines(WHEEL_LINES as isize)),
            _ => {
                // The workspace still finishes a selection dragged from a subagent pane, without
                // the pane underneath seeing anything.
                self.pass_to_workspace(ev, true, now);
            }
        }
        true
    }

    /// Follow the file that can be seen: the viewer's over the main area, else that of an open viewer
    /// pane of the session shown. Others catch up when they are seen again.
    pub(super) fn poll_viewer(&mut self, now: Instant) {
        let areas = self.areas;
        let viewer = match &mut self.viewer {
            Some(viewer) => Some(viewer),
            None => self
                .workspaces
                .get_mut(self.shown)
                .and_then(|w| w.open_viewer_mut(&areas)),
        };
        if let Some(viewer) = viewer {
            follow(viewer, &self.sidebar, now);
        }
    }
}

#[cfg(test)]
mod pane_tests;
#[cfg(test)]
mod tests;
