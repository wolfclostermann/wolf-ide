//! `x` and closing (SPEC §4.2 "Closing"): a pane, a whole session, and `wi` without any. Ending the
//! programs happens off the UI thread; [`App::tick`] forgets the threads that are done.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{Event, KeyCode, MouseEventKind};

use super::open_task::REPEAT;
use super::{App, Mode, WorkspaceId};
use crate::keys;
use crate::notice;
use crate::sidebar::Kind;

/// How long another `x` counts as the answer to the warning: as long as that is on the screen.
const CONFIRM: Duration = notice::LIFETIME;

const NOT_A_SUBAGENT: &str =
    "x closes a pane of the main area or a session: a subagent ends with its Claude";
const NOTHING_SELECTED: &str = "x closes a session: select one that is open";

/// A warning that another `x` on the session overrides.
pub(super) struct Confirm {
    session: WorkspaceId,
    warned: Instant,
    last: Instant,
}

impl App {
    /// `x`: close the focused pane of the main area. On Claude's, or in the sidebar, the session.
    pub(super) fn close_focused(&mut self, now: Instant) {
        if self.sidebar_focused {
            if let Some(id) = self.selected_session(now) {
                self.close_session(id, now);
            }
            return;
        }
        let Some(workspace) = self.current_mut() else {
            return;
        };
        if workspace.column().focused().is_some() {
            self.notices.show(NOT_A_SUBAGENT, now);
            return;
        }
        let pane = workspace.focused_pane().id();
        match workspace.close_pane(pane) {
            Some(closed) => {
                self.closing.extend(closed.reaper);
                self.ignore_drag |= closed.held;
            }
            None => {
                let id = workspace.id();
                self.close_session(id, now);
            }
        }
    }

    /// The open session selected in the sidebar; a notice says so if there is none.
    fn selected_session(&mut self, now: Instant) -> Option<WorkspaceId> {
        let row = self.sidebar.selected_row();
        let id = row.and_then(|r| r.workspace);
        if id.is_none() {
            let text = match row {
                Some(r) if r.kind == Kind::Task && r.opening => {
                    format!("Still opening \u{201c}{}\u{201d}", r.title)
                }
                Some(r) if r.kind == Kind::Task => {
                    format!("\u{201c}{}\u{201d} isn't open", r.title)
                }
                _ => NOTHING_SELECTED.to_string(),
            };
            self.notices.show(text, now);
        }
        id
    }

    /// Close session `id`, if nothing runs in it. Else a warning says what does, and the next `x`
    /// closes it.
    fn close_session(&mut self, id: WorkspaceId, now: Instant) {
        let confirm = self.confirm_close.take().filter(|c| c.session == id);
        let Some(workspace) = self.workspaces.iter().find(|w| w.id() == id) else {
            return;
        };
        let name = format!("\u{201c}{}\u{201d}", workspace.name());
        // Its place, panes and lock are promised to the Claude about to start.
        if self.openings.iter().any(|o| o.replaces == Some(id)) {
            self.notices.show(format!("Still opening {name}"), now);
            return;
        }
        let (claude, others) = workspace.running();
        if !claude && others == 0 {
            self.close_workspace(id);
            return;
        }
        if let Some(mut confirm) = confirm {
            // Too soon after the last one is a held key or a double press, not an answer.
            let answer = now.saturating_duration_since(confirm.last) >= REPEAT;
            if now.saturating_duration_since(confirm.warned) < CONFIRM {
                if answer {
                    self.notices.clear_feedback(now);
                    self.close_workspace(id);
                } else {
                    confirm.last = now;
                    self.confirm_close = Some(confirm);
                }
                return;
            }
        }
        let panes = match others {
            1 => "1 pane beside it".to_string(),
            n => format!("{n} panes beside it"),
        };
        let ends = match (claude, others) {
            (true, 0) => "Claude".to_string(),
            (true, _) => format!("Claude and {panes}"),
            (false, _) => format!("{panes}, though Claude has exited"),
        };
        let text = format!("x again closes {name}, ending {ends}");
        self.notices.show(text, now);
        self.confirm_close = Some(Confirm {
            session: id,
            warned: now,
            last: now,
        });
    }

    /// `event` arrives. Anything done other than another `x` takes the warning back.
    pub(super) fn before_event(&mut self, event: &Event, now: Instant) {
        let keep = match event {
            Event::Key(key) => {
                !keys::is_press(key)
                    || matches!(key.code, KeyCode::Char('x') | KeyCode::Modifier(_))
            }
            Event::Mouse(ev) => matches!(
                ev.kind,
                MouseEventKind::Moved | MouseEventKind::Drag(_) | MouseEventKind::Up(_)
            ),
            Event::Paste(_) => false,
            _ => true,
        };
        if !keep {
            self.cancel_close(now);
        }
    }

    pub(super) fn cancel_close(&mut self, now: Instant) {
        if self.confirm_close.take().is_some() {
            self.notices.clear_feedback(now);
        }
    }

    /// Close a workspace, ending its programs in the background, and return whether there was one.
    /// If it was shown, the one after it is shown, else the one before. Without any left the sidebar
    /// has the focus, in COMMAND: there is nothing to type into.
    pub fn close_workspace(&mut self, id: WorkspaceId) -> bool {
        let Some(index) = self.workspaces.iter().position(|w| w.id() == id) else {
            return false;
        };
        let was_shown = index == self.shown;
        if was_shown {
            self.close_viewer();
            self.leave_shown();
        }
        if self.workspaces.len() == 1 {
            // So that the keys go on from there; a task closed can be opened again with `Enter`.
            self.sidebar.select_workspace_if_none(id);
            self.sidebar_focused = true;
            self.mode = Mode::Command;
        }
        self.closing.extend(self.workspaces.remove(index).close());
        if index < self.shown || (index == self.workspaces.len() && index > 0 && was_shown) {
            self.shown -= 1;
        }
        let sidebar = self.sidebar_focused;
        if was_shown && let Some(workspace) = self.current_mut() {
            workspace.on_shown();
            if sidebar {
                workspace.focus_main();
            }
        }
        self.refresh_sidebar();
        true
    }

    /// Close the panes whose program has ended, except for Claude's.
    pub(super) fn close_ended(&mut self) {
        for (i, workspace) in self.workspaces.iter_mut().enumerate() {
            for closed in workspace.close_ended() {
                self.closing.extend(closed.reaper);
                self.ignore_drag |= closed.held && i == self.shown;
            }
        }
    }
}

#[cfg(test)]
mod tests;
