//! `e` (SPEC §4.1 "Editor panes"): the file being viewed, or a task's or project's, in an editor in a
//! pane beside Claude's. After that it is a pane with a program like a shell's, but for `closing`
//! asking before it ends one.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;

use super::viewer::task_owner;
use super::{App, Content, Editing, Workspace, WorkspaceId};
use crate::platform::{editor, shell};
use crate::term::Term;
use crate::tiling::PaneId;
use crate::viewer::Owner;

const NOTHING_TO_EDIT: &str = "e edits a file: select a task or a project in the sidebar";
const NO_TASK_FILE: &str = "There is no task file to edit: this agent has no task";
const TASK_NOT_FOUND: &str = "There is no task file to edit: the task isn't in the tracker now";
const NO_SESSION: &str = "e edits in a pane beside Claude: open a task or an agent first";

impl App {
    /// Edit the file that the focus stands for, and type into the editor. A file that an editor from
    /// `e` has already is shown there. If none can be started nothing changes but for a notice.
    pub(super) fn open_editor(&mut self, now: Instant) {
        let Some((owner, file)) = self.file_to_edit(now) else {
            return;
        };
        let file = std::path::absolute(&file).unwrap_or(file);
        let open = self
            .sessions()
            .find_map(|w| Some((w.id(), w.editor_of(&file)?)));
        if let Some((session, pane)) = open {
            self.show_editor(session, pane, now);
            return;
        }
        if !file.is_file() {
            let text = format!("There is no file to edit at {}", file.display());
            self.notices.show(text, now);
            return;
        }
        let Some(session) = self.session_for_editor(&owner) else {
            self.notices.show(NO_SESSION, now);
            return;
        };
        match self.start_editor(session, owner.title, file) {
            Ok(pane) => self.show_editor(session, pane, now),
            Err(e) => self
                .notices
                .show(format!("Can't open an editor: {e:#}"), now),
        }
    }

    /// The file that `e` is for, and whose it is; a notice says so if there is none.
    fn file_to_edit(&mut self, now: Instant) -> Option<(Owner, PathBuf)> {
        // Over the main area, or in a pane: the file shown, or selected in the list.
        let viewer = match &self.viewer {
            Some(viewer) => Some(viewer),
            None if self.on_viewer_pane() => {
                let pane = self.current().map(Workspace::focused_pane);
                pane.and_then(|p| p.viewer())
            }
            None => None,
        };
        if let Some(viewer) = viewer {
            return viewer.file().map(|file| (viewer.owner().clone(), file));
        }
        if self.sidebar_focused {
            let found = self.selected_file();
            if found.is_none() {
                let row = self.sidebar.selected_owner();
                // An agent's row, and that of a hidden pane of one.
                let text = if row.is_some_and(|r| r.workspace.is_some()) {
                    NO_TASK_FILE
                } else {
                    NOTHING_TO_EDIT
                };
                self.notices.show(text, now);
            }
            return found;
        }
        let Some(task) = self.current()?.task() else {
            self.notices.show(NO_TASK_FILE, now);
            return None;
        };
        let found = self.sidebar.task(task);
        let found = found.map(|(_, task)| (task_owner(task), task.path.clone()));
        if found.is_none() {
            self.notices.show(TASK_NOT_FOUND, now);
        }
        found
    }

    /// The session that an editor for `owner`'s file goes in: the task's own if it is open, hidden or
    /// not, else the one shown.
    fn session_for_editor(&self, owner: &Owner) -> Option<WorkspaceId> {
        let task = owner.id.as_deref().filter(|_| owner.task);
        let own = task.and_then(|id| self.sessions().find(|w| w.task() == Some(id)));
        own.or_else(|| self.current()).map(Workspace::id)
    }

    /// Start an editor of `file` in a pane of `session`, in the file's folder.
    fn start_editor(
        &mut self,
        session: WorkspaceId,
        owner: String,
        file: PathBuf,
    ) -> Result<PaneId> {
        let command = editor::command(&self.config.editor, &file)?;
        let folder = file.parent().unwrap_or(Path::new(".")).to_path_buf();
        let name = file.file_name().unwrap_or(file.as_os_str());
        let name = format!("{} {}", shell::name(&command), name.to_string_lossy());
        let (areas, scrollback) = (self.areas, self.config.scrollback);
        let workspace = self.session_mut(session);
        let workspace = workspace.ok_or_else(|| anyhow::anyhow!("the session has gone"))?;
        let name = workspace.free_name(&name);
        let pane = workspace.open_pane(&name, &folder, &areas, |size| {
            let term = Term::spawn(&folder, &command, &[], size, scrollback)?;
            Ok(Content::Term(term))
        })?;
        workspace.set_editing(pane, Editing { file, owner });
        Ok(pane)
    }

    /// Show editor `pane` of `session`, bringing both back if they are hidden, and type into it.
    fn show_editor(&mut self, session: WorkspaceId, pane: PaneId, now: Instant) {
        if let Some(workspace) = self.session_mut(session)
            && !workspace.bring_back_pane(pane)
        {
            workspace.focus_main();
            workspace.focus_pane(pane);
        }
        // It covers the panes. One in a pane stays, so that the change can be seen.
        self.viewer = None;
        self.show_session(session);
        self.insert(now);
    }
}

#[cfg(test)]
mod tests;
