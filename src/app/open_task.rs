//! Opening a task (SPEC §4.3 "Opening a task"): `Enter` takes the task's lock and has its
//! worktrees made in the background, while the rest of `wi` stays usable; once they are there,
//! [`App::poll_openings`] writes the brief, starts Claude and shows it.

use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::workspace::{ForTask, Start, Workspace, WorkspaceId};
use super::{App, Mode};
use crate::brief::{self, Missing};
use crate::git::{Job, Request};
use crate::keys::REPEAT;
use crate::session::Launch;
use crate::task_lock::{self, TaskLock};
use crate::term::Status;
use crate::tracker::{self, Task};

/// How long another `Enter` counts as the answer to a warning.
const CONFIRM: Duration = Duration::from_secs(10);
/// How long to wait for the tracker to find a task whose folder was just renamed.
const MOVED: Duration = Duration::from_secs(10);

/// A task being opened.
pub(super) struct Opening {
    /// The task's id. Its title and folder may change meanwhile.
    pub(super) task: String,
    /// The title when it was opened, in quotes.
    title: String,
    /// The folder of its worktrees.
    folder: PathBuf,
    job: Job,
    lock: Option<Arc<TaskLock>>,
    /// The workspace whose orchestrator has exited, which the new one takes the place of.
    pub(super) replaces: Option<WorkspaceId>,
    /// When the worktrees were ready.
    done: Option<Instant>,
}

/// A warning that another `Enter` on the task overrides.
pub(super) struct Confirm {
    task: String,
    warned: Instant,
    last: Instant,
}

/// The task's title in quotes, or its folder's name while it has none.
fn quoted(task: &Task) -> String {
    let title = Some(&task.doc.title).filter(|t| !t.is_empty());
    format!("\u{201c}{}\u{201d}", title.unwrap_or(&task.slug))
}

impl App {
    /// Open the task selected in the sidebar, or start it again in place of the workspace
    /// `replaces`, whose orchestrator has exited.
    pub(super) fn open_task(&mut self, replaces: Option<WorkspaceId>, now: Instant) {
        let Some((project, task)) = self.sidebar.selected_task() else {
            return;
        };
        let title = quoted(task);
        let Some((project, task)) = tracker::reread(project, task) else {
            let text = format!("The file of {title} has gone or moved: try again in a moment");
            self.notices.show(text, now);
            return;
        };
        let title = quoted(&task);
        let root = &self.config.worktrees.root;
        let prefix = &self.config.worktrees.branch_prefix;
        let Some(request) = Request::new(root, prefix, &project, &task) else {
            let text = format!("{title} has no id yet: try again in a few seconds");
            self.notices.show(text, now);
            return;
        };
        let id = request.task_id.clone();
        if self.openings.iter().any(|o| o.task == id) {
            self.notices.show(format!("Still opening {title}"), now);
            return;
        }
        // Starting it again, this instance has the lock already.
        let replaced = replaces.and_then(|id| self.session_mut(id));
        let held = replaced.is_some_and(|w| w.lock_mut().is_some());
        let lock = if held {
            None
        } else {
            match self.lock_task(&id, &title, now) {
                Ok(lock) => lock,
                Err(Warned) => return,
            }
        };
        self.openings.push(Opening {
            task: id,
            title,
            folder: request.folder(),
            job: Job::start(request),
            lock,
            replaces,
            done: None,
        });
        self.opening_seq += 1;
        self.refresh_sidebar();
        // Without repos there is nothing to wait for.
        self.poll_openings(now);
    }

    /// Lock the task for this instance. If another has it, or that can't be told, a warning says
    /// so, and the next `Enter` goes ahead: without a lock if there can't be one.
    fn lock_task(
        &mut self,
        id: &str,
        title: &str,
        now: Instant,
    ) -> Result<Option<Arc<TaskLock>>, Warned> {
        let confirm = self.confirm.take().filter(|c| c.task == id);
        if let Some(mut confirm) = confirm {
            // A held key or a double press is no answer.
            let answer = self.held.since().is_none()
                && now.saturating_duration_since(confirm.last) >= REPEAT;
            let in_time = now.saturating_duration_since(confirm.warned) < CONFIRM;
            if answer && in_time {
                self.notices.clear_feedback(now);
                return Ok(self.take_lock(id).ok());
            }
            if in_time {
                confirm.last = now;
                self.confirm = Some(confirm);
                return Err(Warned);
            }
        }
        let lock = self.take_lock(id);
        let elsewhere = match &lock {
            Ok(lock) => lock.elsewhere(),
            Err(e) => Err(anyhow::anyhow!("{e:#}")),
        };
        let warning = match elsewhere {
            Ok(false) => return Ok(lock.ok()),
            Ok(true) => format!("{title} is open in another wi: \u{23ce} again opens it here too"),
            Err(e) => format!(
                "{title} may be open in another wi: \u{23ce} again opens it anyway. That can't be \
                 checked: {e:#}"
            ),
        };
        self.notices.show(warning, now);
        self.confirm = Some(Confirm {
            task: id.to_string(),
            warned: now,
            last: now,
        });
        Err(Warned)
    }

    /// The lock on the task for this instance: the one it has already, if the Claude of a session just
    /// ended isn't gone yet and so still holds it, which can take longer than a new one is tried for.
    fn take_lock(&mut self, id: &str) -> anyhow::Result<Arc<TaskLock>> {
        if let Some(lock) = self.locks.get(id).and_then(Weak::upgrade) {
            return Ok(lock);
        }
        let Some(data) = &self.data else {
            anyhow::bail!("no data folder");
        };
        let lock = TaskLock::take(&data.join(task_lock::DIR), id, self.instance)?;
        let lock = Arc::new(lock);
        self.locks.insert(id.to_string(), Arc::downgrade(&lock));
        Ok(lock)
    }

    /// What is being opened, for the status line.
    pub fn opening_text(&self) -> Option<String> {
        let what = match &self.openings[..] {
            [] => return None,
            [one] => one.title.clone(),
            several => format!("{} tasks", several.len()),
        };
        let progress = self.openings.iter().map(|o| o.job.progress());
        let (ready, all) = progress.fold((0, 0), |sum, p| (sum.0 + p.0, sum.1 + p.1));
        Some(format!("Opening {what}: {ready}/{all} worktrees"))
    }

    /// Start the tasks whose worktrees are ready.
    pub(super) fn poll_openings(&mut self, now: Instant) {
        let mut at = 0;
        let before = self.opening_seq;
        while let Some(opening) = self.openings.get_mut(at) {
            if opening.job.poll() {
                self.opening_seq += 1;
            }
            if !opening.job.is_done() {
                at += 1;
                continue;
            }
            let opening = self.openings.remove(at);
            match self.finish_opening(opening, now) {
                Some(waiting) => {
                    self.openings.insert(at, waiting);
                    at += 1;
                }
                None => self.opening_seq += 1,
            }
        }
        if self.opening_seq != before {
            self.refresh_sidebar();
        }
    }

    /// The worktrees are there, or failed: start Claude. Returns the opening if it has to wait.
    fn finish_opening(&mut self, mut opening: Opening, now: Instant) -> Option<Opening> {
        let title = &opening.title;
        let mut notes = Vec::new();
        let mut worktrees = Vec::new();
        let mut missing = Vec::new();
        for outcome in opening.job.outcomes() {
            match &outcome.result {
                Ok(worktree) => {
                    notes.extend(outcome.notices());
                    worktrees.push(brief::Worktree {
                        repo: outcome.repo.clone(),
                        path: worktree.path.clone(),
                        branch: worktree.branch.clone(),
                    });
                }
                Err(why) => missing.push(Missing {
                    repo: outcome.repo.clone(),
                    why: why.clone(),
                }),
            }
        }
        if worktrees.is_empty() && !missing.is_empty() {
            for Missing { repo, why } in missing {
                let text = format!("{title} wasn't opened. No worktree for {repo}: {why}");
                self.notices.queue(text, now);
            }
            return None;
        }

        // As it is now, minutes later perhaps. The worktrees stay where they were made.
        let listed = self.sidebar.task(&opening.task);
        let is_listed = listed.is_some();
        let Some((project, task)) = listed.and_then(|(p, t)| tracker::reread(p, t)) else {
            let done = *opening.done.get_or_insert(now);
            if is_listed && now.saturating_duration_since(done) < MOVED {
                return Some(opening);
            }
            let mut text = format!("{title} wasn't opened: it is no longer in the tracker");
            if !worktrees.is_empty() {
                let folder = opening.folder.display();
                text.push_str(&format!(". Its worktrees are in {folder}"));
            }
            self.notices.queue(text, now);
            return None;
        };

        let start = brief::start(&brief::Input {
            tracker_dir: &self.config.tracker.dir,
            project: &project,
            task: &task,
            worktree_dir: &opening.folder,
            worktrees: &worktrees,
            missing: &missing,
            brief_agents: self.config.tracker.brief_agents,
            wi_run: false,
        });
        let session = opening.replaces.and_then(|id| self.session_to_resume(id));
        // Beside the panes that stay, if there are any.
        let replaced = opening.replaces.and_then(|id| self.session(id));
        let size = replaced.map_or(self.areas.main_term_size(), |w| {
            w.next_orchestrator_size(&self.areas, self.may_show())
        });
        let opened = start.and_then(|start| {
            let mut launch = session.map_or_else(Launch::new_session, Launch::resume);
            launch.add_dirs = start.add_dirs;
            let start = Start {
                cwd: &start.cwd,
                size,
                launch,
                command_override: self.command_override.as_deref(),
                config: &self.config,
                data: self.data.as_deref(),
                task: Some(ForTask {
                    id: opening.task.clone(),
                    title: task.doc.title.clone(),
                    brief: start.brief,
                }),
            };
            Workspace::open(WorkspaceId(self.next_id), start)
        });
        let (mut workspace, warning) = match opened {
            Ok(opened) => opened,
            Err(e) => {
                let text = format!("{title} wasn't opened: {e:#}");
                self.notices.queue(text, now);
                return None;
            }
        };
        self.next_id += 1;
        *workspace.lock_mut() = opening.lock.take();
        if let Some(number) = self.place(workspace, opening.replaces) {
            let text = format!("Opened {title} in the background, as number {number}");
            self.notices.queue(text, now);
        }
        for Missing { repo, why } in missing {
            let text = format!("Opened {title} without {repo}: {why}");
            self.notices.queue(text, now);
        }
        for note in notes.into_iter().chain(warning) {
            self.notices.queue(note, now);
        }
        None
    }

    /// The session that the exited orchestrator of workspace `id` was in, if it can be resumed. Not
    /// one that another workspace has gone over to with `/resume`.
    fn session_to_resume(&mut self, id: WorkspaceId) -> Option<Uuid> {
        let session = self.session_mut(id)?.session_to_resume()?;
        let in_use = self.sessions().any(|w| {
            w.id() != id && w.launch().session_id == session && w.term().status() != Status::Exited
        });
        (!in_use).then_some(session)
    }

    /// Whether a task that is ready may be shown and focused: not while the user types or reads.
    pub(super) fn may_show(&self) -> bool {
        let reading = self.viewer.is_some() || self.on_viewer_pane();
        self.mode == Mode::Command && self.form.is_none() && !reading
    }

    /// Put a task's new workspace in the place of `replaces`, or after the others if that is hidden or
    /// there is none. It is shown if the user is still in COMMAND and not reading a file: in INSERT
    /// or the form, what is typed must not end up in another program. Returns its number if it isn't
    /// shown.
    fn place(&mut self, mut new: Workspace, replaces: Option<WorkspaceId>) -> Option<usize> {
        let may_show = self.may_show();
        // With the main area to itself, but under what the user is reading.
        let unseen = self.workspaces.is_empty() && !may_show;
        let old = replaces.and_then(|id| {
            self.bring_back(id)
                .or_else(|| self.workspaces.iter().position(|w| w.id() == id))
        });
        let index = match old {
            Some(index) => {
                let was_shown = index == self.shown;
                if was_shown {
                    self.leave_shown();
                }
                let old = &mut self.workspaces[index];
                if new.lock_mut().is_none() {
                    *new.lock_mut() = old.lock_mut().take();
                }
                // Only its orchestrator had exited. Someone typing in a pane beside it goes on there.
                new.adopt_panes(old, may_show);
                let old = std::mem::replace(old, new);
                self.closing.extend(old.close());
                if was_shown {
                    self.workspaces[index].on_shown();
                }
                index
            }
            None => {
                self.workspaces.push(new);
                self.workspaces.len() - 1
            }
        };
        // Nor is someone reading taken away from the file.
        if may_show {
            self.show(index);
            self.sidebar_focused = false;
        }
        self.refresh_sidebar();
        (index != self.shown || unseen).then_some(index + 1)
    }
}

/// The user was warned, and has to press `Enter` again.
struct Warned;

#[cfg(test)]
mod tests;
