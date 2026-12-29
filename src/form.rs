//! The new-task form's state (SPEC §4.4 "New-task form"): its fields, the focus, the project the
//! text names, the repos picked, and what each key does. Pure: [`App`](crate::app::App) feeds it
//! keys, pastes, the tracker's projects and the repos found, does what it asks in return, and
//! `form_view` draws it.

pub mod text;

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::git::is_folder_name;
use crate::tracker::{Failed, NewTask, Project, Repo, Target, expand_path, same_title};

use text::TextField;

/// How many repos the list shows at once.
pub const LIST_ROWS: usize = 8;

/// An existing project, as the form needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub slug: String,
    pub title: String,
    pub repos: Vec<String>,
    /// Its tasks' titles.
    pub tasks: Vec<String>,
}

impl Choice {
    pub fn all(projects: &[Project]) -> Vec<Choice> {
        projects
            .iter()
            .map(|p| Choice {
                slug: p.slug.clone(),
                title: p.doc.title.clone(),
                repos: p.doc.repos.iter().map(|r| r.name.clone()).collect(),
                tasks: p.tasks.iter().map(|t| t.doc.title.clone()).collect(),
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Project,
    Name,
    Summary,
    /// The list of repos to pick from.
    Repos,
    /// Where a new project's repo not in the list is typed.
    Path,
    Create,
}

/// What the project field names.
#[derive(Debug, PartialEq, Eq)]
pub enum Named<'a> {
    Nothing,
    Existing(&'a Choice),
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scanning {
    NotStarted,
    Running,
    Done,
}

/// A row of the repo list.
#[derive(Debug, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    /// Where a new project's repo is, as it will be written.
    pub path: Option<String>,
    pub picked: bool,
}

/// What a key asks of the app.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Close,
    Save(NewTask),
    /// Look whether this folder is a repo, and tell [`Form::checked`].
    CheckPath(PathBuf),
}

#[derive(Debug)]
pub struct Form {
    pub project: TextField,
    pub name: TextField,
    pub summary: TextField,
    pub path: TextField,
    focus: Field,
    projects: Vec<Choice>,
    /// Where typed paths without a root are.
    root: PathBuf,
    /// The slug of the project picked with the sidebar or the arrows, to tell equal titles apart.
    chosen: Option<String>,
    /// The project name the form opened with.
    prefill: String,
    /// The project this form created before its task failed. The project field stays on it.
    created: Option<Choice>,
    /// The repos of existing projects picked or dropped by hand, by (slug, name). The others
    /// follow [`picks_itself`].
    picked: HashMap<(String, String), bool>,
    /// A new project's candidates, and those picked.
    found: Vec<PathBuf>,
    picked_new: Vec<PathBuf>,
    scanning: Scanning,
    /// The highlighted row of the repo list, and whether it was ever moved.
    row: usize,
    row_moved: bool,
    error: Option<String>,
    confirm_close: bool,
    saving: bool,
    /// The cells a line of text is wrapped at, as last drawn.
    width: usize,
    /// Bumped whenever what is drawn may have changed.
    seq: u64,
}

impl Form {
    /// A form for `projects`, starting on the project with folder `selected`.
    pub fn new(projects: Vec<Choice>, selected: Option<&str>, root: PathBuf) -> Form {
        let mut form = Form {
            project: TextField::line(),
            name: TextField::line(),
            summary: TextField::lines(),
            path: TextField::line(),
            focus: Field::Project,
            projects,
            root,
            chosen: None,
            prefill: String::new(),
            created: None,
            picked: HashMap::new(),
            found: Vec::new(),
            picked_new: Vec::new(),
            scanning: Scanning::NotStarted,
            row: 0,
            row_moved: false,
            error: None,
            confirm_close: false,
            saving: false,
            width: 60,
            seq: 0,
        };
        if let Some(choice) = selected.and_then(|s| form.projects.iter().find(|p| p.slug == s)) {
            form.chosen = Some(choice.slug.clone());
            let title = choice.title.clone();
            form.project.set(&title);
            form.prefill = form.project.text().to_string();
            form.focus = Field::Name;
        }
        form
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn focus(&self) -> Field {
        self.focus
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn confirming_close(&self) -> bool {
        self.confirm_close
    }

    pub fn saving(&self) -> bool {
        self.saving
    }

    pub fn scanning(&self) -> Scanning {
        self.scanning
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn row(&self) -> usize {
        self.row
    }

    /// Whether this form made the project the field shows.
    pub fn project_locked(&self) -> bool {
        self.created.is_some()
    }

    pub fn set_width(&mut self, width: usize) {
        if width != self.width {
            self.width = width;
            self.seq += 1;
        }
    }

    pub fn set_projects(&mut self, projects: Vec<Choice>) {
        if projects != self.projects {
            self.projects = projects;
            self.settle();
        }
    }

    /// Which project the form is for.
    pub fn named(&self) -> Named<'_> {
        if let Some(created) = &self.created {
            let listed = self.projects.iter().find(|p| p.slug == created.slug);
            return Named::Existing(listed.unwrap_or(created));
        }
        let text = self.project.text().trim();
        if text.is_empty() {
            return Named::Nothing;
        }
        let titled = |p: &&Choice| same_title(&p.title, text);
        let found = self
            .projects
            .iter()
            .find(|p| Some(&p.slug) == self.chosen.as_ref() && titled(p))
            .or_else(|| self.projects.iter().find(titled))
            .or_else(|| {
                self.projects
                    .iter()
                    .find(|p| p.slug.eq_ignore_ascii_case(text))
            });
        found.map_or(Named::New, Named::Existing)
    }

    /// Whether the project has a task of the name typed.
    pub fn task_name_taken(&self) -> bool {
        let name = self.name.text();
        matches!(self.named(), Named::Existing(p)
            if !name.trim().is_empty() && p.tasks.iter().any(|t| same_title(t, name)))
    }

    /// The repo list's rows.
    pub fn items(&self) -> Vec<Item> {
        match self.named() {
            Named::Nothing => Vec::new(),
            Named::Existing(p) => p
                .repos
                .iter()
                .map(|name| Item {
                    name: name.clone(),
                    path: None,
                    picked: self.is_picked(p, name),
                })
                .collect(),
            Named::New => self
                .found
                .iter()
                .map(|path| Item {
                    name: repo_name(path),
                    path: Some(written(path)),
                    picked: self.picked_new.contains(path),
                })
                .collect(),
        }
    }

    fn is_picked(&self, project: &Choice, repo: &str) -> bool {
        let by_hand = self.picked.get(&(project.slug.clone(), repo.to_string()));
        by_hand.copied().unwrap_or_else(|| picks_itself(project))
    }

    /// The fields there are, in Tab order.
    fn fields(&self) -> Vec<Field> {
        let mut fields = Vec::new();
        if self.created.is_none() {
            fields.push(Field::Project);
        }
        fields.extend([Field::Name, Field::Summary]);
        if !self.items().is_empty() {
            fields.push(Field::Repos);
        }
        if self.named() == Named::New {
            fields.push(Field::Path);
        }
        fields.push(Field::Create);
        fields
    }

    fn step(&mut self, forward: bool) {
        let fields = self.fields();
        let at = fields.iter().position(|&f| f == self.focus).unwrap_or(0);
        let by = if forward { 1 } else { fields.len() - 1 };
        self.focus = fields[(at + by) % fields.len()];
    }

    /// Keep the focus on a field there is and the highlight in the list, after a change.
    fn settle(&mut self) {
        self.seq += 1;
        let rows = self.items().len();
        self.row = self.row.min(rows.saturating_sub(1));
        if !self.fields().contains(&self.focus) {
            self.focus = Field::Name;
        }
    }

    /// Whether the new project's candidates are wanted and not yet looked for.
    pub fn wants_scan(&self) -> bool {
        self.scanning == Scanning::NotStarted
            && self.focus != Field::Project
            && self.named() == Named::New
    }

    pub fn scan_started(&mut self) {
        self.scanning = Scanning::Running;
        self.seq += 1;
    }

    /// Repos the scan found, and whether it is over.
    pub fn scanned(&mut self, found: Vec<PathBuf>, done: bool) {
        if found.is_empty() && !done {
            return;
        }
        for path in found {
            self.add(path);
        }
        if done {
            self.scanning = Scanning::Done;
        }
        self.settle();
    }

    /// Put `path` into the candidates, by name, keeping the highlight on what it was on.
    fn add(&mut self, path: PathBuf) {
        if path.to_str().is_none() || self.found.contains(&path) {
            return;
        }
        let key = |p: &Path| (repo_name(p).to_lowercase(), p.to_path_buf());
        let at = self.found.partition_point(|p| key(p) < key(&path));
        self.found.insert(at, path);
        if self.row_moved && at <= self.row {
            self.row += 1;
        }
    }

    /// What came of looking at the typed path.
    pub fn checked(&mut self, result: Result<PathBuf, String>) {
        match result {
            Ok(path) => {
                self.add(path.clone());
                if !self.picked_new.contains(&path) && self.pick_new(&path) {
                    self.path.set("");
                }
                if let Some(at) = self.found.iter().position(|p| *p == path) {
                    self.row = at;
                    self.row_moved = true;
                }
            }
            Err(why) => self.error = Some(why),
        }
        self.settle();
    }

    /// Pick or drop a candidate of a new project. Repos are told apart by name (their worktrees
    /// are folders side by side, SPEC §3.2), so a second of a name is refused.
    fn pick_new(&mut self, path: &Path) -> bool {
        if let Some(at) = self.picked_new.iter().position(|p| p == path) {
            self.picked_new.remove(at);
            self.error = None;
            return true;
        }
        let name = repo_name(path);
        if !is_folder_name(&name) {
            self.error = Some(format!("{} can't be a repo's name", path.display()));
            false
        } else if self
            .picked_new
            .iter()
            .any(|p| repo_name(p).eq_ignore_ascii_case(&name))
        {
            self.error = Some(format!("A repo called {name} is picked already"));
            false
        } else {
            self.picked_new.push(path.to_path_buf());
            self.error = None;
            true
        }
    }

    fn toggle(&mut self) {
        let toggled = match self.named() {
            Named::Existing(p) => p
                .repos
                .get(self.row)
                .map(|r| ((p.slug.clone(), r.clone()), !self.is_picked(p, r))),
            Named::New => {
                if let Some(path) = self.found.get(self.row).cloned() {
                    self.row_moved = true;
                    self.pick_new(&path);
                }
                None
            }
            Named::Nothing => None,
        };
        if let Some((repo, picked)) = toggled {
            self.picked.insert(repo, picked);
        }
    }

    /// Up / Down in the project field: the other existing projects.
    fn cycle_project(&mut self, forward: bool) {
        let count = self.projects.len();
        if count == 0 {
            return;
        }
        let at = match self.named() {
            Named::Existing(p) => self.projects.iter().position(|q| q.slug == p.slug),
            _ => None,
        };
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
        };
        self.chosen = Some(self.projects[next].slug.clone());
        let title = self.projects[next].title.clone();
        self.project.set(&title);
    }

    /// Whether closing would lose something typed, picked or dropped. A repo that picked itself
    /// is none of these.
    fn dirty(&self) -> bool {
        !self.name.text().is_empty()
            || !self.summary.text().is_empty()
            || !self.path.text().is_empty()
            || self.project.text() != self.prefill
            || self.picked.iter().any(|((slug, repo), &picked)| {
                let by_itself = self
                    .projects
                    .iter()
                    .any(|p| p.slug == *slug && picks_itself(p) && p.repos.contains(repo));
                picked != by_itself
            })
            || !self.picked_new.is_empty()
    }

    pub fn paste(&mut self, text: &str) {
        if self.saving {
            return;
        }
        self.confirm_close = false;
        match self.focus {
            Field::Project => self.project.insert(text),
            Field::Name => self.name.insert(text),
            Field::Summary => self.summary.insert(text),
            Field::Path => self.path.insert(text),
            Field::Repos | Field::Create => {}
        }
        self.settle();
    }

    pub fn key(&mut self, key: &KeyEvent) -> Action {
        // Nothing can be taken back once it is being written.
        if self.saving || matches!(key.code, KeyCode::Modifier(_)) {
            return Action::None;
        }
        if key.code == KeyCode::Esc {
            if self.confirm_close || !self.dirty() {
                return Action::Close;
            }
            self.confirm_close = true;
            self.seq += 1;
            return Action::None;
        }
        self.confirm_close = false;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let action = match key.code {
            KeyCode::Char('s' | 'S') if ctrl && !alt => self.submit(),
            KeyCode::BackTab => self.moved(false),
            KeyCode::Tab => self.moved(!shift),
            KeyCode::Enter => self.enter(),
            // Ctrl+J, or a line feed from a terminal without bracketed paste.
            KeyCode::Char('j') if ctrl && !alt && self.focus == Field::Summary => {
                self.summary.insert("\n");
                Action::None
            }
            _ => self.field_key(key),
        };
        self.settle();
        action
    }

    fn moved(&mut self, forward: bool) -> Action {
        self.step(forward);
        Action::None
    }

    /// Enter, with or without Shift or Alt: terminals don't all tell those apart.
    fn enter(&mut self) -> Action {
        match self.focus {
            Field::Summary => self.summary.insert("\n"),
            Field::Create => return self.submit(),
            Field::Path if !self.path.text().trim().is_empty() => {
                return Action::CheckPath(resolve(self.path.text(), &self.root));
            }
            _ => self.step(true),
        }
        Action::None
    }

    fn field_key(&mut self, key: &KeyEvent) -> Action {
        let up = key.code == KeyCode::Up;
        let vertical = up || key.code == KeyCode::Down;
        match self.focus {
            Field::Project if vertical => self.cycle_project(!up),
            Field::Name | Field::Path | Field::Create if vertical => self.step(!up),
            Field::Summary if vertical => {
                let width = self.width;
                self.summary.move_rows(if up { -1 } else { 1 }, width);
            }
            Field::Project => {
                self.project.key(key);
            }
            Field::Name => {
                self.name.key(key);
            }
            Field::Summary => {
                self.summary.key(key);
            }
            Field::Path => {
                if self.path.key(key) {
                    self.error = None;
                }
            }
            Field::Repos => {
                let last = self.items().len().saturating_sub(1);
                let row = match key.code {
                    KeyCode::Up => self.row.saturating_sub(1),
                    KeyCode::Down => (self.row + 1).min(last),
                    KeyCode::PageUp => self.row.saturating_sub(LIST_ROWS),
                    KeyCode::PageDown => (self.row + LIST_ROWS).min(last),
                    KeyCode::Home => 0,
                    KeyCode::End => last,
                    KeyCode::Char(' ') => {
                        self.toggle();
                        return Action::None;
                    }
                    _ => return Action::None,
                };
                self.row = row;
                self.row_moved = true;
            }
            Field::Create => {
                if key.code == KeyCode::Char(' ') {
                    return self.submit();
                }
            }
        }
        Action::None
    }

    /// What to create, or the reason there is nothing yet, with the focus on what is missing.
    fn submit(&mut self) -> Action {
        let missing = |form: &mut Form, field, why: &str| {
            form.focus = field;
            form.error = Some(why.to_string());
            Action::None
        };
        let title = self.name.text().trim().to_string();
        let (project, repos) = match self.named() {
            Named::Nothing => return missing(self, Field::Project, "A project is needed"),
            _ if title.is_empty() => return missing(self, Field::Name, "A name is needed"),
            Named::Existing(p) => {
                let repos: Vec<String> = p
                    .repos
                    .iter()
                    .filter(|r| self.is_picked(p, r))
                    .cloned()
                    .collect();
                (Target::Existing(p.slug.clone()), repos)
            }
            Named::New => {
                if !self.path.text().trim().is_empty() {
                    return missing(
                        self,
                        Field::Path,
                        "Press Enter to add the path, or clear it",
                    );
                }
                let repos: Vec<Repo> = self
                    .found
                    .iter()
                    .filter(|p| self.picked_new.contains(p))
                    .map(|p| Repo {
                        name: repo_name(p),
                        path: Some(written(p)),
                    })
                    .collect();
                // A new project's first task has all of its repos.
                let names = repos.iter().map(|r| r.name.clone()).collect();
                let title = self.project.text().trim().to_string();
                (Target::New { title, repos }, names)
            }
        };
        self.error = None;
        self.saving = true;
        Action::Save(NewTask {
            project,
            title,
            summary: self.summary.text().to_string(),
            repos,
        })
    }

    /// Nothing, or only the project, was created: everything typed stays.
    pub fn failed(&mut self, new: &NewTask, failed: Failed) {
        self.saving = false;
        self.error = Some(failed.why);
        if let (Some(slug), Target::New { title, repos }) = (failed.project, &new.project) {
            let names: Vec<String> = repos.iter().map(|r| r.name.clone()).collect();
            self.picked
                .extend(names.iter().map(|n| ((slug.clone(), n.clone()), true)));
            self.created = Some(Choice {
                slug,
                title: title.clone(),
                repos: names,
                tasks: Vec::new(),
            });
            self.error = self.error.take().map(|why| {
                format!("The project was created, but not the task: {why}. Try again to add it.")
            });
        }
        self.settle();
    }
}

/// Whether an existing project's repos are picked without being asked for: when it has only one
/// (SPEC §4.4). Never stored, so it follows the tracker as the project's repos change.
fn picks_itself(project: &Choice) -> bool {
    project.repos.len() == 1
}

/// A repo's name: its folder's.
fn repo_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The folder a typed path means: `~` is home, and one without a root is below `root`. Quotes
/// around it, as "Copy as path" gives, go.
fn resolve(typed: &str, root: &Path) -> PathBuf {
    let typed = typed.trim();
    let unquoted = typed
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(typed);
    let path = expand_path(unquoted);
    // Rebuilt from its parts: the OS's own separators, none at the end.
    root.join(path).components().collect()
}

/// `path` as written to PROJECT.md: below the home folder as `~/…`.
pub fn written(path: &Path) -> String {
    let home = directories::BaseDirs::new();
    let below = home
        .as_ref()
        .and_then(|d| path.strip_prefix(d.home_dir()).ok());
    match below {
        Some(rest) if rest.components().next().is_some() => {
            let parts: Vec<_> = rest
                .components()
                .filter_map(|c| match c {
                    Component::Normal(part) => Some(part.to_string_lossy()),
                    _ => None,
                })
                .collect();
            format!("~/{}", parts.join("/"))
        }
        _ => path.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests;
