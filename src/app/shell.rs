//! `!` (SPEC §4.1 "Shell panes"): a shell in a pane beside Claude's. After that it is a pane like any
//! other with a program: `closing` hides, closes and ends it.

use std::time::Instant;

use anyhow::ensure;

use super::{App, Content, Workspace, WorkspaceId};
use crate::platform::shell;
use crate::term::Term;

const NO_SESSION: &str =
    "! opens a shell in a session: select a task or agent in the sidebar that is open";

impl App {
    /// Open a shell in the focused pane's folder, or in the session selected in the sidebar, show it
    /// and type into it. If it can't be started nothing changes but for a notice.
    pub(super) fn open_shell(&mut self, now: Instant) {
        let Some(id) = self.session_for_shell(now) else {
            return;
        };
        let (areas, scrollback) = (self.areas, self.config.scrollback);
        // From the sidebar or a subagent it is the session's.
        let of_pane = !self.sidebar_focused && !self.in_column();
        let command = shell::command(&self.config.shell);
        let Some(workspace) = self.session_mut(id) else {
            return;
        };
        let opened = command.and_then(|command| {
            let folder = if of_pane {
                workspace.focused_pane().folder()
            } else {
                workspace.folder()
            };
            let folder = folder.to_path_buf();
            // It would be started in the home folder instead.
            ensure!(folder.is_dir(), "{} is not a folder", folder.display());
            let name = workspace.free_name(&shell::name(&command));
            workspace.open_pane(&name, &folder, &areas, |size| {
                let term = Term::spawn(&folder, &command, &[], size, scrollback)?;
                Ok(Content::Term(term))
            })
        });
        match opened {
            Ok(_) => {
                self.show_session(id);
                self.insert(now);
            }
            Err(e) => self.notices.show(format!("Can't open a shell: {e:#}"), now),
        }
    }

    /// The session that the shell goes in; a notice says so if there is none.
    fn session_for_shell(&mut self, now: Instant) -> Option<WorkspaceId> {
        if !self.sidebar_focused {
            return self.current().map(Workspace::id);
        }
        // A hidden pane stands for its session.
        let pane = self.sidebar.selected_row().and_then(|r| r.pane);
        match pane.and_then(|pane| self.session_hiding(pane)) {
            Some(id) => Some(id),
            None => self.selected_session(NO_SESSION, now),
        }
    }
}

#[cfg(test)]
mod tests;
