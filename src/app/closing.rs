//! `x` and `X` (SPEC §4.2 "Hiding and closing"): hiding a session or a pane, ending a session,
//! closing a pane, a session whose Claude has ended, and `wi` without any session on the screen. Ending the programs happens off the UI
//! thread; [`App::tick`] forgets the threads that are done.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEventKind};

use super::{App, Mode, Workspace, WorkspaceId};
use crate::keys::{self, REPEAT};
use crate::notice;
use crate::sidebar::Kind;
use crate::tiling::PaneId;

/// How long another `X` counts as the answer to the warning: as long as that is on the screen.
const CONFIRM: Duration = notice::LIFETIME;
/// How long `X` has to be held to be its own answer.
const HOLD: Duration = Duration::from_secs(1);

/// Which of the two keys.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Hide,
    End,
}

const NOT_A_SUBAGENT: &str =
    "x and X are for a session or a pane of the main area: a subagent ends with its Claude";
const NOTHING_SELECTED: &str = "x hides a session and X ends it: select one that is open";

/// A warning that another `X` on the session overrides.
pub(super) struct Confirm {
    session: WorkspaceId,
    warned: Instant,
    last: Instant,
}

fn quoted(workspace: &Workspace) -> String {
    format!("\u{201c}{}\u{201d}", workspace.name())
}

/// Whether `key` is `c` alone. A capital comes with or without Shift, depending on the terminal.
fn is_plain(key: &KeyEvent, c: char) -> bool {
    key.code == KeyCode::Char(c) && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

impl App {
    /// `x`: hide the focused pane of the main area. On Claude's, or in the sidebar, hide the session.
    /// Held, it does one thing only.
    pub(super) fn hide_focused(&mut self, now: Instant) {
        if let Some(id) = self.focused_session(Key::Hide, now) {
            self.hide_session(id, now);
        }
    }

    /// `X`: close the focused pane, or end the session. Held, it does one thing only: a repeat counts for
    /// nothing but the warning that the key has given.
    pub(super) fn end_focused(&mut self, now: Instant) {
        if self.held.since().is_some() && self.confirm_end.is_none() {
            return;
        }
        if let Some(id) = self.focused_session(Key::End, now) {
            self.end_session(id, now);
        }
    }

    /// The session that `key` is for. If it is for a pane other than Claude's that is hidden or closed
    /// here, and if it is for nothing a notice says so.
    fn focused_session(&mut self, key: Key, now: Instant) -> Option<WorkspaceId> {
        // A held key must not go on to the session shown next, and close a pane there.
        let held = self.held.since().is_some();
        if let Some(last) = &mut self.session_left
            && (held || now.saturating_duration_since(*last) < REPEAT)
        {
            *last = now.max(*last);
            return None;
        }
        self.session_left = None;
        // `X` held comes here only for its warning, which is for a session.
        if held && key == Key::Hide {
            return None;
        }
        if self.sidebar_focused {
            if let Some(pane) = self.sidebar.selected_row().and_then(|r| r.pane) {
                self.on_hidden_pane(pane, key, now);
                return None;
            }
            return self.selected_session(NOTHING_SELECTED, now);
        }
        let workspace = self.current_mut()?;
        if workspace.column().focused().is_some() {
            self.notices.show(NOT_A_SUBAGENT, now);
            return None;
        }
        if workspace.orchestrator_focused() {
            return Some(workspace.id());
        }
        let pane = workspace.focused_pane();
        let (id, name) = (pane.id(), pane.name().to_string());
        if key == Key::Hide
            && let Some(held) = workspace.hide_pane(id)
        {
            self.ignore_drag |= held;
            let text = format!(
                "\u{201c}{name}\u{201d} is hidden and runs on: \u{23ce} on it in the sidebar brings it back"
            );
            self.notices.show(text, now);
        } else if let Some(closed) = workspace.close_pane(id) {
            self.closing.extend(closed.reaper);
            self.ignore_drag |= closed.held;
        }
        self.refresh_sidebar();
        None
    }

    /// `x` or `X` on the row of hidden pane `id`.
    fn on_hidden_pane(&mut self, id: PaneId, key: Key, now: Instant) {
        let Some(session) = self.session_hiding(id) else {
            return;
        };
        if key == Key::End {
            let closed = self.session_mut(session).and_then(|w| w.close_pane(id));
            self.closing.extend(closed.and_then(|c| c.reaper));
            self.refresh_sidebar();
            return;
        }
        let hidden = self
            .session(session)
            .map_or(&[][..], Workspace::hidden_panes);
        let name = hidden
            .iter()
            .find(|p| p.id() == id)
            .map_or("", |p| p.name());
        let text = format!(
            "\u{201c}{name}\u{201d} is hidden already: \u{23ce} brings it back, X closes it"
        );
        self.notices.show(text, now);
    }

    /// The session, itself hidden or not, that has `pane` hidden.
    pub(super) fn session_hiding(&self, pane: PaneId) -> Option<WorkspaceId> {
        let hides = |w: &&Workspace| w.hidden_panes().iter().any(|p| p.id() == pane);
        self.sessions().find(hides).map(Workspace::id)
    }

    /// The open session selected in the sidebar. If there is none a notice says so, or `otherwise` if
    /// no task is selected either.
    pub(super) fn selected_session(
        &mut self,
        otherwise: &str,
        now: Instant,
    ) -> Option<WorkspaceId> {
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
                _ => otherwise.to_string(),
            };
            self.notices.show(text, now);
        }
        id
    }

    /// Whether session `id` is being started again. Its place, panes and lock are promised to the
    /// Claude about to start, so it is left alone, and a notice says so.
    fn is_starting_again(&mut self, id: WorkspaceId, name: &str, now: Instant) -> bool {
        let starting = self.openings.iter().any(|o| o.replaces == Some(id));
        if starting {
            self.notices.show(format!("Still opening {name}"), now);
        }
        starting
    }

    /// Hide session `id`: it goes on, off the screen and without a number. An ad-hoc agent in which
    /// nothing runs any more is closed: it couldn't be started again.
    pub(super) fn hide_session(&mut self, id: WorkspaceId, now: Instant) {
        let Some(workspace) = self.session(id) else {
            return;
        };
        let name = quoted(workspace);
        let over = workspace.task().is_none() && workspace.running().nothing();
        if self.is_starting_again(id, &name, now) {
            return;
        }
        let Some(index) = self.workspaces.iter().position(|w| w.id() == id) else {
            let text = format!("{name} is hidden already: \u{23ce} brings it back, X ends it");
            self.notices.show(text, now);
            return;
        };
        self.session_left = Some(now);
        if over {
            self.close_workspace(id);
            return;
        }
        let workspace = self.take_out(index);
        self.hidden.push(workspace);
        self.refresh_sidebar();
        let text = format!("{name} is hidden: \u{23ce} on it in the sidebar brings it back");
        self.notices.show(text, now);
    }

    /// Put hidden session `id` back among the others, after them, and return its index.
    pub(super) fn bring_back(&mut self, id: WorkspaceId) -> Option<usize> {
        let at = self.hidden.iter().position(|w| w.id() == id)?;
        let mut workspace = self.hidden.remove(at);
        // Here, as `show` does nothing for the only one.
        workspace.on_shown();
        self.workspaces.push(workspace);
        Some(self.workspaces.len() - 1)
    }

    /// End session `id`, hidden or not, if nothing runs in it. Else a warning says what does, and
    /// the next `X` ends it, or this one being held.
    fn end_session(&mut self, id: WorkspaceId, now: Instant) {
        let confirm = self.confirm_end.take().filter(|c| c.session == id);
        let Some(workspace) = self.session(id) else {
            return;
        };
        let name = quoted(workspace);
        let running = workspace.running();
        if self.is_starting_again(id, &name, now) {
            return;
        }
        if running.nothing() {
            self.session_left = Some(now);
            self.close_workspace(id);
            return;
        }
        if let Some(mut confirm) = confirm {
            let answer = match self.held.since() {
                // Each repeat says that the key is down still. So no release that got lost, and no
                // delay or rate of the repeating, can end anything that isn't being held.
                Some(since) => {
                    let since = since.max(confirm.warned);
                    now.saturating_duration_since(since) >= HOLD
                }
                // Too soon after the last one is a double press, not an answer.
                None => now.saturating_duration_since(confirm.last) >= REPEAT,
            };
            if now.saturating_duration_since(confirm.warned) < CONFIRM {
                if answer {
                    self.notices.clear_feedback(now);
                    self.session_left = Some(now);
                    self.close_workspace(id);
                } else {
                    confirm.last = now;
                    self.confirm_end = Some(confirm);
                }
                return;
            }
        }
        let mut ends = running.in_words().unwrap_or_default();
        if !running.claude {
            ends.push_str(" (Claude has exited)");
        }
        let text = format!("X again, or holding it, ends {name}, with {ends}");
        self.notices.show(text, now);
        self.confirm_end = Some(Confirm {
            session: id,
            warned: now,
            last: now,
        });
    }

    /// `event` arrives. Anything done other than another `X` takes the warning back.
    pub(super) fn before_event(&mut self, event: &Event, now: Instant) {
        let idle = match event {
            Event::Key(key) => !keys::is_press(key) || matches!(key.code, KeyCode::Modifier(_)),
            Event::Mouse(ev) => matches!(
                ev.kind,
                MouseEventKind::Moved | MouseEventKind::Drag(_) | MouseEventKind::Up(_)
            ),
            Event::Paste(_) => false,
            _ => true,
        };
        if idle {
            return;
        }
        let is = |c| matches!(event, Event::Key(key) if is_plain(key, c));
        if !is('X') {
            self.cancel_end(now);
        }
        // Neither key is being held.
        if !is('X') && !is('x') {
            self.session_left = None;
        }
    }

    pub(super) fn cancel_end(&mut self, now: Instant) {
        if self.confirm_end.take().is_some() {
            self.notices.clear_feedback(now);
        }
    }

    /// Close a workspace, hidden or not, ending its programs in the background, and return whether
    /// there was one.
    pub fn close_workspace(&mut self, id: WorkspaceId) -> bool {
        let is = |w: &Workspace| w.id() == id;
        let workspace = if let Some(at) = self.hidden.iter().position(is) {
            self.hidden.remove(at)
        } else if let Some(index) = self.workspaces.iter().position(is) {
            self.take_out(index)
        } else {
            return false;
        };
        self.closing.extend(workspace.close());
        self.refresh_sidebar();
        true
    }

    /// Take the workspace at `index` off the list, for the caller to keep or close. If it was shown,
    /// the one after it is, else the one before. Without any left the sidebar has the focus, in
    /// COMMAND: there is nothing to type into. The sidebar is to be refreshed afterwards.
    fn take_out(&mut self, index: usize) -> Workspace {
        let was_shown = index == self.shown;
        if was_shown {
            self.close_viewer();
            self.leave_shown();
        }
        if self.workspaces.len() == 1 {
            // So that the keys go on from there: `Enter` opens it again or brings it back.
            self.sidebar
                .select_workspace_if_none(self.workspaces[index].id());
            self.sidebar_focused = true;
            self.mode = Mode::Command;
        }
        let workspace = self.workspaces.remove(index);
        if index < self.shown || (index == self.workspaces.len() && index > 0 && was_shown) {
            self.shown -= 1;
        }
        let sidebar = self.sidebar_focused;
        if was_shown && let Some(next) = self.current_mut() {
            next.on_shown();
            if sidebar {
                next.focus_main();
            }
        }
        workspace
    }

    /// End the sessions whose Claude was told to end (`/exit`), as `X` would: it exited with 0. After
    /// any other exit, or while the code isn't known, the pane stays, for what it says to be read.
    pub(super) fn end_finished(&mut self, now: Instant) {
        // One being started again has its place, panes and lock promised to the next Claude.
        let replaced = |id| self.openings.iter().any(|o| o.replaces == Some(id));
        let finished = self.sessions().filter(|w| w.term().exit_code() == Some(0));
        let ids: Vec<WorkspaceId> = finished.map(Workspace::id).collect();
        for id in ids
            .into_iter()
            .filter(|&id| !replaced(id))
            .collect::<Vec<_>>()
        {
            let text = self.session(id).map(|w| {
                let panes = w.running().in_words();
                let panes = panes.map_or(String::new(), |p| format!(", and with it {p}"));
                format!("Claude in {} has ended{panes}", quoted(w))
            });
            if self.confirm_end.as_ref().is_some_and(|c| c.session == id) {
                self.cancel_end(now);
            }
            let typing = self.mode == Mode::Insert && self.current().is_some_and(|w| w.id() == id);
            // A file being read stays open. Without it, the sidebar would take the focus.
            let viewer = self.viewer.take();
            self.close_workspace(id);
            if viewer.is_some() {
                self.viewer = viewer;
                self.sidebar_focused = false;
            }
            if typing {
                self.mode = Mode::Command;
                self.typing_cut_off = Some(now);
            }
            self.notices.queue(text.unwrap_or_default(), now);
        }
    }

    /// Whether a key in COMMAND was meant for the program that the user was typing into: it ended, and
    /// the typing goes on.
    pub(super) fn is_typing_on(&mut self, now: Instant) -> bool {
        match &mut self.typing_cut_off {
            // A held key too, such as the `Enter` after `/exit`.
            Some(last)
                if self.held.since().is_some() || now.saturating_duration_since(*last) < REPEAT =>
            {
                *last = now.max(*last);
                true
            }
            // From now on a held key is one that was meant.
            _ => {
                self.typing_cut_off = None;
                false
            }
        }
    }

    /// Close the panes whose program has ended, except for Claude's. Of one that failed at once a notice
    /// says so.
    pub(super) fn close_ended(&mut self, now: Instant) {
        let all = self.workspaces.iter_mut().chain(&mut self.hidden);
        for (i, workspace) in all.enumerate() {
            for closed in workspace.close_ended() {
                self.closing.extend(closed.reaper);
                self.ignore_drag |= closed.held && i == self.shown;
                if let Some(text) = closed.failed {
                    self.notices.queue(text, now);
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
