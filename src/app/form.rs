//! The new-task form's part of [`App`] (SPEC §4.4 "New-task form"): opening it, giving it all
//! input while it is open, and doing what it asks: scanning for repos, saving, and selecting the
//! task created.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use ratatui::crossterm::event::{Event, MouseEventKind};

use super::{App, Mode};
use crate::form::{Action, Choice, Form};
use crate::keys;
use crate::repo_scan::{self, Scan};
use crate::sidebar::Kind;
use crate::tracker::watch::Reply;
use crate::tracker::{Failed, NewTask};

/// The open form, and what is being done for it.
pub(super) struct FormState {
    pub(super) form: Form,
    scan: Option<Scan>,
    check: Option<Receiver<Result<PathBuf, String>>>,
    saving: Option<(NewTask, Receiver<Reply>)>,
}

/// What came on a one-off channel: `None` while nothing has, `gone` if nothing will.
fn answer<T>(from: &Receiver<T>, gone: T) -> Option<T> {
    match from.try_recv() {
        Ok(value) => Some(value),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(gone),
    }
}

impl App {
    /// The new-task form, while it is open. All input goes to it.
    pub fn form(&self) -> Option<&Form> {
        self.form.as_ref().map(|f| &f.form)
    }

    /// `N`
    pub(super) fn open_form(&mut self) {
        let projects = Choice::all(self.sidebar.projects());
        let selected = self.sidebar.selected_project().map(|p| p.slug.clone());
        let root = self.config.projects_root.clone();
        self.form = Some(FormState {
            form: Form::new(projects, selected.as_deref(), root),
            scan: None,
            check: None,
            saving: None,
        });
        self.form_count += 1;
        // A drag in progress ends here: the rest of it would be the form's.
        self.ignore_drag |= self.shown_mut().on_hidden();
        self.double_tap.interrupt();
    }

    /// Input while the form is open: none of it reaches a pane, the sidebar or the mode.
    pub(super) fn form_event(&mut self, event: Event, now: Instant) {
        let Some(state) = &mut self.form else {
            return;
        };
        let action = match event {
            Event::Key(key) if keys::is_press(&key) => state.form.key(&key),
            Event::Paste(text) => {
                state.form.paste(&text);
                Action::None
            }
            Event::Mouse(mouse) => {
                // Should the form close before the button is up.
                if matches!(mouse.kind, MouseEventKind::Down(_)) {
                    self.ignore_drag = true;
                }
                Action::None
            }
            _ => Action::None,
        };
        match action {
            Action::None => {}
            Action::Close => self.form = None,
            Action::CheckPath(path) => state.check = Some(repo_scan::check(path)),
            Action::Save(new) => match &self.tracker {
                Some(tracker) => state.saving = Some((new.clone(), tracker.create(new))),
                None => {
                    let why = "The tracker isn't being read".to_string();
                    state.form.failed(&new, Failed { project: None, why });
                }
            },
        }
        self.poll_form(now);
    }

    /// Start the scan once it is wanted, and take what has come in.
    pub(super) fn poll_form(&mut self, now: Instant) {
        let Some(state) = &mut self.form else {
            return;
        };
        if state.form.wants_scan() {
            state.form.scan_started();
            let root = state.form.root().to_path_buf();
            match Scan::spawn(root, self.config.scan_depth) {
                Ok(scan) => state.scan = Some(scan),
                Err(_) => state.form.scanned(Vec::new(), true),
            }
        }
        if let Some(scan) = &state.scan {
            let (found, done) = scan.poll();
            state.form.scanned(found, done);
            if done {
                state.scan = None;
            }
        }
        let gone = || Err("The path couldn't be checked".to_string());
        if let Some(result) = state.check.as_ref().and_then(|c| answer(c, gone())) {
            state.check = None;
            state.form.checked(result);
        }
        let gone = Err(Failed {
            project: None,
            why: "The tracker stopped answering".to_string(),
        });
        let Some((_, reply)) = &state.saving else {
            return;
        };
        let Some(reply) = answer(reply, gone) else {
            return;
        };
        // What was saved, or made before it failed, was sent ahead of the reply.
        self.refresh_sidebar();
        match reply {
            Ok(saved) => {
                self.form = None;
                self.task_created(&saved.task_id, now);
            }
            Err(failed) => {
                if let Some(state) = &mut self.form
                    && let Some((new, _)) = state.saving.take()
                {
                    state.form.failed(&new, failed);
                }
            }
        }
    }

    /// Select the new task in the sidebar, which previews it. It isn't opened (SPEC §4.4).
    fn task_created(&mut self, id: &str, now: Instant) {
        self.mode = Mode::Command;
        self.focus_sidebar();
        self.sidebar.select_task(id);
        let title = self
            .sidebar
            .selected_row()
            .filter(|r| r.kind == Kind::Task)
            .map_or_else(String::new, |r| format!(" \u{201c}{}\u{201d}", r.title));
        self.notices.show(format!("Created task{title}"), now);
    }
}

#[cfg(test)]
mod tests;
