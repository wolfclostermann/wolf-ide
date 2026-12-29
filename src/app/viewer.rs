//! The viewer's part of [`App`] (SPEC §4.1 "Viewer"): opening it from the sidebar with `v`, the
//! keys and mouse while it is open, and closing it before anything else takes over. While it is
//! open nothing reaches the pane it covers.

use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::App;
use crate::mouse::WHEEL_LINES;
use crate::sidebar::Kind;
use crate::ui;
use crate::viewer::{Motion, Owner, Viewer};

const NOTHING_TO_READ: &str = "v reads a file: select a task or a project in the sidebar";

impl App {
    /// The viewer, while it is open over the main pane.
    pub fn viewer(&self) -> Option<&Viewer> {
        self.viewer.as_ref()
    }

    /// `v`: read the file of the task or project selected in the sidebar.
    pub(super) fn open_viewer(&mut self, now: Instant) {
        let kind = self.sidebar_focused.then(|| self.sidebar.selected_row());
        let found = match kind.flatten().map(|row| row.kind) {
            Some(Kind::Task) => self.sidebar.selected_task().map(|(_, task)| {
                let title = Some(&task.doc.title).filter(|t| !t.is_empty());
                let owner = Owner {
                    task: true,
                    id: task.doc.id.clone(),
                    title: title.unwrap_or(&task.slug).clone(),
                };
                (owner, task.path.clone(), "TASK.md")
            }),
            Some(Kind::Project { .. }) => self.sidebar.selected_project().map(|project| {
                let title = Some(&project.doc.title).filter(|t| !t.is_empty());
                let owner = Owner {
                    task: false,
                    id: project.doc.id.clone(),
                    title: title.unwrap_or(&project.slug).clone(),
                };
                (owner, project.path.clone(), "PROJECT.md")
            }),
            _ => None,
        };
        let Some((owner, mut dir, main)) = found else {
            self.notices.show(NOTHING_TO_READ, now);
            return;
        };
        dir.pop();
        // A drag in progress ends here: its pane is covered.
        self.ignore_drag |= self.shown_mut().on_hidden();
        let inner = self.areas.main_inner();
        let (width, height) = (usize::from(inner.width), usize::from(inner.height));
        self.viewer = Some(Viewer::open(owner, dir, main, width, height, now));
        self.viewer_count += 1;
        self.sidebar_focused = false;
    }

    /// Close the viewer if it is open, back to the sidebar it was opened from.
    pub(super) fn close_viewer(&mut self) {
        if self.viewer.take().is_some() {
            self.shown_mut().focus_main();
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
                let under = ui::Areas {
                    main: Rect::ZERO,
                    ..areas
                };
                self.pass_to_workspace(ev, &under, now);
            }
        }
        true
    }

    /// Follow the file shown, also through a rename of its task's or project's folder.
    pub(super) fn poll_viewer(&mut self, now: Instant) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        viewer.poll(now);
        if !viewer.is_missing() {
            return;
        }
        let owner = viewer.owner();
        let Some(id) = owner.id.as_deref() else {
            return;
        };
        let file = if owner.task {
            self.sidebar.task(id).map(|(_, t)| &t.path)
        } else {
            let mut projects = self.sidebar.projects().iter();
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
}

#[cfg(test)]
mod tests;
