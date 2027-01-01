//! The sidebar's state (SPEC §4.3): the projects with their tasks, then the ad-hoc agents, as a
//! list of rows with folding, a selection and a scroll position. Pure: [`App`](crate::app::App)
//! gives it the tracker's projects and the open workspaces, and `sidebar_view` draws it.

use std::path::{Path, PathBuf};

use crate::app::WorkspaceId;
use crate::term::Status;
use crate::tiling::PaneId;
use crate::tracker::{Project, Task};

/// Which project or task a row is for, across tracker changes: by id, or by file while it has
/// none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub id: Option<String>,
    pub path: PathBuf,
}

impl Key {
    fn new(id: &Option<String>, path: &Path) -> Key {
        Key {
            id: id.clone(),
            path: path.to_path_buf(),
        }
    }

    fn same_id(&self, other: &Key) -> bool {
        self.id.is_some() && self.id == other.id
    }
}

/// What a row can be selected as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Project(Key),
    Task(Key),
    /// A workspace that is no task's.
    Agent(WorkspaceId),
    /// A hidden pane.
    Pane(PaneId),
}

/// An open workspace, as the sidebar needs to know it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    pub id: WorkspaceId,
    pub name: String,
    /// The id of the task it is for; `None` for an ad-hoc agent.
    pub task: Option<String>,
    /// What its Claude is doing.
    pub status: Status,
    /// Hidden with `x`: it isn't among the numbered ones.
    pub hidden: bool,
    /// The panes hidden in it.
    pub panes: Vec<OpenPane>,
}

/// A hidden pane of an open workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPane {
    pub id: PaneId,
    pub name: String,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Project {
        folded: bool,
    },
    Task,
    /// The "Agents" heading, which can't be selected.
    Heading,
    Agent,
    /// A hidden pane, under the task or agent it belongs to.
    Pane,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// `None` for the heading.
    pub entry: Option<Entry>,
    pub kind: Kind,
    pub title: String,
    /// The open workspace of an agent or task. Not of a hidden pane, for whatever is done to a session not
    /// to be done from there.
    pub workspace: Option<WorkspaceId>,
    /// The hidden pane it is for.
    pub pane: Option<PaneId>,
    /// What the Claude in the workspace is doing, or the pane's program.
    pub status: Option<Status>,
    /// The workspace or pane is hidden.
    pub hidden: bool,
    /// A task being opened.
    pub opening: bool,
}

impl Open {
    fn pane_rows(&self) -> impl Iterator<Item = Row> {
        self.panes.iter().map(|pane| Row {
            entry: Some(Entry::Pane(pane.id)),
            kind: Kind::Pane,
            title: pane.name.clone(),
            workspace: None,
            pane: Some(pane.id),
            status: Some(pane.status),
            hidden: true,
            opening: false,
        })
    }
}

#[derive(Debug)]
pub struct Sidebar {
    projects: Vec<Project>,
    open: Vec<Open>,
    /// The ids of the tasks being opened.
    opening: Vec<String>,
    folded: Vec<Key>,
    rows: Vec<Row>,
    /// Index into `rows`; `None` until something is selected.
    selected: Option<usize>,
    /// The first row shown.
    top: usize,
    /// Rows that fit, as last drawn.
    height: usize,
    /// Bumped whenever what is drawn may have changed.
    seq: u64,
}

impl Default for Sidebar {
    fn default() -> Self {
        let mut sidebar = Sidebar {
            projects: Vec::new(),
            open: Vec::new(),
            opening: Vec::new(),
            folded: Vec::new(),
            rows: Vec::new(),
            selected: None,
            top: 0,
            height: 0,
            seq: 0,
        };
        sidebar.rows = sidebar.build();
        sidebar
    }
}

impl Sidebar {
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected?)
    }

    /// The selected row, or for a hidden pane that of its task or agent.
    pub fn selected_owner(&self) -> Option<&Row> {
        self.rows.get(self.owner_of(self.selected?)?)
    }

    /// The row that `index` belongs under if it is a hidden pane's, else `index`.
    fn owner_of(&self, index: usize) -> Option<usize> {
        let up_to = self.rows.get(..=index)?;
        up_to.iter().rposition(|r| r.kind != Kind::Pane)
    }

    pub fn top(&self) -> usize {
        self.top
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    /// The project selected, or that of the selected task or of a hidden pane's.
    pub fn selected_project(&self) -> Option<&Project> {
        match self.selected_row()?.entry.as_ref()? {
            Entry::Project(key) => self.projects.iter().find(|p| p.path == key.path),
            Entry::Task(_) | Entry::Pane(_) => self.selected_task().map(|(p, _)| p),
            Entry::Agent(_) => None,
        }
    }

    /// Select the task with `id`, unfolding its project.
    pub fn select_task(&mut self, id: &str) {
        let of = |t: &Task| t.doc.id.as_deref() == Some(id);
        let Some(project) = self.projects.iter().find(|p| p.tasks.iter().any(of)) else {
            return;
        };
        let path = project.path.clone();
        self.folded.retain(|k| k.path != path);
        self.rebuild();
        let row = self
            .rows
            .iter()
            .position(|r| matches!(&r.entry, Some(Entry::Task(k)) if k.id.as_deref() == Some(id)));
        if let Some(row) = row {
            self.select(row);
        }
    }

    /// The task with `id`, and its project.
    pub fn task(&self, id: &str) -> Option<(&Project, &Task)> {
        self.projects
            .iter()
            .flat_map(|p| p.tasks.iter().map(move |t| (p, t)))
            .find(|(_, t)| t.doc.id.as_deref() == Some(id))
    }

    /// The selected task with its project, or that of the selected hidden pane.
    pub fn selected_task(&self) -> Option<(&Project, &Task)> {
        let Some(Entry::Task(key)) = &self.selected_owner()?.entry else {
            return None;
        };
        self.projects
            .iter()
            .flat_map(|p| p.tasks.iter().map(move |t| (p, t)))
            .find(|(_, t)| t.path == key.path)
    }

    /// Take the tracker's projects as they are now.
    pub fn set_projects(&mut self, projects: Vec<Project>) {
        if projects == self.projects {
            return;
        }
        self.projects = projects;
        // Folding follows a project by id, also once it is given one or its folder is renamed.
        for folded in &mut self.folded {
            let keys = || self.projects.iter().map(|p| Key::new(&p.doc.id, &p.path));
            let now = keys()
                .find(|k| k.same_id(folded))
                .or_else(|| keys().find(|k| k.path == folded.path));
            if let Some(now) = now {
                *folded = now;
            }
        }
        // The preview may have changed even if no row did.
        self.seq += 1;
        self.rebuild();
    }

    /// Take the open workspaces as they are now.
    pub fn set_open(&mut self, open: Vec<Open>) {
        if open != self.open {
            self.open = open;
            self.rebuild();
        }
    }

    /// Take the ids of the tasks being opened now.
    pub fn set_opening(&mut self, opening: Vec<String>) {
        if opening != self.opening {
            self.opening = opening;
            self.rebuild();
        }
    }

    /// Rows that fit in the pane. A selection that was in view stays in view.
    pub fn set_height(&mut self, height: usize) {
        if height == self.height {
            return;
        }
        let visible = self.height == 0 || self.selection_visible();
        self.height = height;
        self.top = self.top.min(self.max_top());
        if visible {
            self.reveal();
        }
        self.seq += 1;
    }

    /// Select the row of workspace `id` if nothing is selected yet.
    pub fn select_workspace_if_none(&mut self, id: WorkspaceId) {
        if self.selected.is_none()
            && let Some(i) = self.rows.iter().position(|r| r.workspace == Some(id))
        {
            self.select(i);
        }
    }

    /// Select the row at `index`, if it can be.
    pub fn select(&mut self, index: usize) {
        if self.rows.get(index).is_some_and(|r| r.entry.is_some()) {
            if self.selected != Some(index) {
                self.selected = Some(index);
                self.seq += 1;
            }
            self.reveal();
        }
    }

    /// `j` / `k`: the next or previous entry, wrapping.
    pub fn step(&mut self, forward: bool) {
        let entries = self.entries();
        let Some(last) = entries.len().checked_sub(1) else {
            return;
        };
        let at = entries.iter().position(|&i| Some(i) == self.selected);
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(at), true) => (at + 1) % entries.len(),
            (Some(at), false) => at.checked_sub(1).unwrap_or(last),
        };
        self.select(entries[next]);
    }

    /// `Ctrl-d` / `Ctrl-u`: half the pane's height down or up, stopping at the ends.
    pub fn half_page(&mut self, down: bool) {
        let entries = self.entries();
        let Some(last) = entries.len().checked_sub(1) else {
            return;
        };
        let at = entries
            .iter()
            .position(|&i| Some(i) == self.selected)
            .unwrap_or(0);
        let by = (self.height / 2).max(1);
        let next = if down {
            (at + by).min(last)
        } else {
            at.saturating_sub(by)
        };
        self.select(entries[next]);
    }

    /// `g`
    pub fn first(&mut self) {
        if let Some(&i) = self.entries().first() {
            self.select(i);
            // Also shows a heading above it.
            self.set_top(0);
        }
    }

    /// `G`
    pub fn last(&mut self) {
        if let Some(&i) = self.entries().last() {
            self.select(i);
        }
    }

    /// The wheel: move the view `delta` rows (negative: up), leaving the selection.
    pub fn scroll(&mut self, delta: isize) {
        self.set_top(self.top.saturating_add_signed(delta));
    }

    /// Fold or unfold the selected project.
    pub fn toggle_fold(&mut self) {
        let Some(Entry::Project(key)) = self.selected_row().and_then(|r| r.entry.clone()) else {
            return;
        };
        match self.folded.iter().position(|k| k.path == key.path) {
            Some(i) => {
                self.folded.remove(i);
            }
            None => self.folded.push(key),
        }
        self.rebuild();
        self.reveal();
    }

    /// The indexes of the rows that can be selected.
    fn entries(&self) -> Vec<usize> {
        let rows = self.rows.iter().enumerate();
        rows.filter(|(_, r)| r.entry.is_some())
            .map(|(i, _)| i)
            .collect()
    }

    fn max_top(&self) -> usize {
        self.rows.len().saturating_sub(self.height.max(1))
    }

    fn set_top(&mut self, top: usize) {
        let top = top.min(self.max_top());
        if top != self.top {
            self.top = top;
            self.seq += 1;
        }
    }

    fn selection_visible(&self) -> bool {
        self.selected
            .is_some_and(|i| i >= self.top && i < self.top + self.height)
    }

    /// Scroll just far enough to show the selection.
    fn reveal(&mut self) {
        let (Some(i), true) = (self.selected, self.height > 0) else {
            return;
        };
        if i < self.top {
            self.set_top(i);
        } else if i >= self.top + self.height {
            self.set_top(i + 1 - self.height);
        }
    }

    fn build(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for project in &self.projects {
            let folded = self.folded.iter().any(|k| k.path == project.path);
            rows.push(Row {
                entry: Some(Entry::Project(Key::new(&project.doc.id, &project.path))),
                kind: Kind::Project { folded },
                title: project.doc.title.clone(),
                workspace: None,
                pane: None,
                status: None,
                hidden: false,
                opening: false,
            });
            if folded {
                continue;
            }
            for task in &project.tasks {
                let open = self
                    .open
                    .iter()
                    .find(|o| task.doc.id.is_some() && o.task == task.doc.id);
                rows.push(Row {
                    entry: Some(Entry::Task(Key::new(&task.doc.id, &task.path))),
                    kind: Kind::Task,
                    title: task.doc.title.clone(),
                    workspace: open.map(|o| o.id),
                    pane: None,
                    status: open.map(|o| o.status),
                    hidden: open.is_some_and(|o| o.hidden),
                    opening: task
                        .doc
                        .id
                        .as_ref()
                        .is_some_and(|id| self.opening.contains(id)),
                });
                rows.extend(open.into_iter().flat_map(Open::pane_rows));
            }
        }
        rows.push(Row {
            entry: None,
            kind: Kind::Heading,
            title: "Agents".to_string(),
            workspace: None,
            pane: None,
            status: None,
            hidden: false,
            opening: false,
        });
        // A workspace whose task the tracker doesn't list (yet) is still reachable.
        let listed = |id: &Option<String>| {
            id.is_some()
                && self
                    .projects
                    .iter()
                    .any(|p| p.tasks.iter().any(|t| &t.doc.id == id))
        };
        for open in self.open.iter().filter(|o| !listed(&o.task)) {
            rows.push(Row {
                entry: Some(Entry::Agent(open.id)),
                kind: Kind::Agent,
                title: open.name.clone(),
                workspace: Some(open.id),
                pane: None,
                status: Some(open.status),
                hidden: open.hidden,
                opening: false,
            });
            rows.extend(open.pane_rows());
        }
        rows
    }

    /// Build the rows again, keeping the selection on what it was on. If that has gone (or been
    /// folded away) it moves to its project, a hidden pane's to the task or agent it belonged to, else it
    /// stays at the same place in the list.
    fn rebuild(&mut self) {
        let visible = self.selection_visible();
        let old = self.selected_row().and_then(|r| r.entry.clone());
        let at = self.selected;
        let owner = self.selected_owner().and_then(|r| r.entry.clone());
        let rows = self.build();
        if rows == self.rows {
            return;
        }
        self.rows = rows;
        self.seq += 1;
        if let (Some(old), Some(at)) = (old, at) {
            // Of anything but a pane it is that itself.
            let owner = owner.as_ref().unwrap_or(&old);
            let found = self.find(&old).or_else(|| self.find(owner));
            let found = found.or_else(|| self.project_of(owner));
            let entries = self.entries();
            self.selected = found.or_else(|| {
                let below = entries.iter().copied().find(|&i| i >= at);
                below.or_else(|| entries.last().copied())
            });
        }
        self.top = self.top.min(self.max_top());
        if visible {
            self.reveal();
        }
    }

    /// The row for `entry`: by id first, so that a renamed folder keeps the selection even if
    /// something else now has its old path.
    fn find(&self, entry: &Entry) -> Option<usize> {
        let position = |matches: &dyn Fn(&Entry) -> bool| {
            self.rows
                .iter()
                .position(|r| r.entry.as_ref().is_some_and(matches))
        };
        match entry {
            Entry::Agent(_) | Entry::Pane(_) => position(&|e| e == entry),
            Entry::Project(key) => position(&|e| matches!(e, Entry::Project(k) if k.same_id(key)))
                .or_else(|| position(&|e| matches!(e, Entry::Project(k) if k.path == key.path))),
            Entry::Task(key) => position(&|e| matches!(e, Entry::Task(k) if k.same_id(key)))
                .or_else(|| position(&|e| matches!(e, Entry::Task(k) if k.path == key.path))),
        }
    }

    /// The row of the project whose folder holds the task `entry`.
    fn project_of(&self, entry: &Entry) -> Option<usize> {
        let Entry::Task(key) = entry else {
            return None;
        };
        let project = self.projects.iter().find(|p| {
            p.tasks.iter().any(|t| {
                let now = Key::new(&t.doc.id, &t.path);
                now.same_id(key) || now.path == key.path
            })
        })?;
        self.rows
            .iter()
            .position(|r| matches!(&r.entry, Some(Entry::Project(k)) if k.path == project.path))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::tracker::Doc;

    fn doc(id: &str, title: &str) -> Doc {
        Doc {
            id: (!id.is_empty()).then(|| id.to_string()),
            title: title.to_string(),
            ..Doc::default()
        }
    }

    /// A project in folder `slug` with tasks `(folder, id)`, titled like their folders.
    pub fn project(slug: &str, tasks: &[(&str, &str)]) -> Project {
        let dir = Path::new("tracker").join("projects").join(slug);
        Project {
            slug: slug.to_string(),
            path: dir.join("PROJECT.md"),
            has_file: true,
            doc: doc(&format!("p-{slug}"), slug),
            tasks: tasks
                .iter()
                .map(|&(task, id)| Task {
                    slug: task.to_string(),
                    path: dir.join("tasks").join(task).join("TASK.md"),
                    doc: doc(id, task),
                })
                .collect(),
        }
    }

    fn agent(n: u64, task: Option<&str>, working: bool) -> Open {
        Open {
            id: WorkspaceId(n),
            name: format!("agent{n}"),
            task: task.map(str::to_string),
            status: if working {
                Status::Working
            } else {
                Status::Idle
            },
            hidden: false,
            panes: Vec::new(),
        }
    }

    fn sidebar() -> Sidebar {
        let mut s = Sidebar::default();
        s.set_height(20);
        s.set_open(vec![agent(0, None, false)]);
        s.set_projects(vec![
            project("one", &[("a", "ida"), ("b", "idb")]),
            project("two", &[("c", "idc")]),
        ]);
        s
    }

    fn titles(s: &Sidebar) -> Vec<&str> {
        s.rows().iter().map(|r| r.title.as_str()).collect()
    }

    fn selected(s: &Sidebar) -> &str {
        &s.selected_row().unwrap().title
    }

    fn pick(s: &mut Sidebar, title: &str) {
        let i = titles(s).iter().position(|t| *t == title).unwrap();
        s.select(i);
    }

    #[test]
    fn projects_and_tasks_come_in_tracker_order_then_the_agents() {
        let s = sidebar();
        assert_eq!(
            titles(&s),
            ["one", "a", "b", "two", "c", "Agents", "agent0"]
        );
        assert_eq!(Sidebar::default().rows().len(), 1, "only the heading");
    }

    #[test]
    fn an_open_task_shows_its_status_and_is_not_listed_as_an_agent() {
        let mut s = sidebar();
        s.set_open(vec![agent(0, None, false), agent(1, Some("idb"), true)]);
        assert_eq!(
            titles(&s),
            ["one", "a", "b", "two", "c", "Agents", "agent0"]
        );
        let row = &s.rows()[2];
        let working = Some(Status::Working);
        assert_eq!((row.status, row.workspace), (working, Some(WorkspaceId(1))));
        assert_eq!((s.rows()[1].status, s.rows()[1].workspace), (None, None));
        // Its task isn't listed: it stays reachable under Agents.
        s.set_projects(vec![]);
        assert_eq!(titles(&s), ["Agents", "agent0", "agent1"]);
    }

    #[test]
    fn folding_hides_tasks_and_survives_an_id_arriving() {
        let mut s = sidebar();
        pick(&mut s, "one");
        s.toggle_fold();
        assert_eq!(titles(&s), ["one", "two", "c", "Agents", "agent0"]);
        assert_eq!(s.rows()[0].kind, Kind::Project { folded: true });
        // Renamed: it is still folded, by id.
        let mut renamed = project("uno", &[("a", "ida")]);
        renamed.doc.id = Some("p-one".into());
        s.set_projects(vec![renamed]);
        assert_eq!(titles(&s), ["uno", "Agents", "agent0"]);
        assert_eq!(selected(&s), "uno");
        s.toggle_fold();
        assert_eq!(titles(&s), ["uno", "a", "Agents", "agent0"]);
        // Only projects fold.
        pick(&mut s, "a");
        s.toggle_fold();
        assert_eq!(s.rows().len(), 4);
    }

    #[test]
    fn movement_skips_the_heading_wraps_and_pages() {
        let mut s = sidebar();
        assert_eq!(s.selected(), None);
        s.step(true);
        assert_eq!(selected(&s), "one");
        s.step(false);
        assert_eq!(selected(&s), "agent0", "wraps");
        s.step(false);
        assert_eq!(selected(&s), "c", "over the heading");
        s.step(true);
        s.step(true);
        assert_eq!(selected(&s), "one");

        s.set_height(4);
        s.half_page(true);
        assert_eq!(selected(&s), "b");
        for _ in 0..5 {
            s.half_page(true);
        }
        assert_eq!(selected(&s), "agent0", "stops at the end");
        assert_eq!(s.top(), 3, "kept in view");
        s.first();
        assert_eq!((selected(&s), s.top()), ("one", 0));
        s.last();
        assert_eq!((selected(&s), s.top()), ("agent0", 3));
        s.half_page(false);
        assert_eq!(selected(&s), "two");
    }

    #[test]
    fn the_wheel_moves_the_view_and_not_the_selection() {
        let mut s = sidebar();
        s.set_height(4);
        pick(&mut s, "one");
        let seq = s.seq();
        s.scroll(-3);
        assert_eq!((s.top(), s.seq()), (0, seq), "already at the top");
        s.scroll(3);
        s.scroll(3);
        assert_eq!((s.top(), selected(&s)), (3, "one"));
        assert!(s.seq() > seq);
        // A change in the tracker doesn't jump back to it.
        s.set_open(vec![agent(0, None, true)]);
        assert_eq!(s.top(), 3);
    }

    #[test]
    fn the_selection_stays_on_the_task_by_id() {
        let mut s = sidebar();
        pick(&mut s, "b");
        // Reordered, renamed and moved to the other project, with another task in its old place.
        s.set_projects(vec![
            project("two", &[("c", "idc"), ("renamed", "idb")]),
            project("one", &[("b", "idnew"), ("a", "ida")]),
        ]);
        assert_eq!(selected(&s), "renamed");
    }

    #[test]
    fn a_task_without_an_id_is_followed_by_its_file_until_it_has_one() {
        let mut s = sidebar();
        s.set_projects(vec![project("one", &[("x", ""), ("y", "")])]);
        pick(&mut s, "y");
        s.set_projects(vec![project(
            "one",
            &[("w", "idw"), ("x", "idx"), ("y", "idy")],
        )]);
        assert_eq!(selected(&s), "y");
        assert_eq!(s.selected_task().unwrap().1.slug, "y");
    }

    #[test]
    fn a_selection_that_goes_moves_to_its_neighbour_or_folded_project() {
        let mut s = sidebar();
        pick(&mut s, "a");
        s.set_projects(vec![
            project("one", &[("b", "idb")]),
            project("two", &[("c", "idc")]),
        ]);
        assert_eq!(selected(&s), "b", "the one now in its place");
        // Moved into a folded project.
        pick(&mut s, "two");
        s.toggle_fold();
        pick(&mut s, "b");
        s.set_projects(vec![
            project("one", &[]),
            project("two", &[("b", "idb"), ("c", "idc")]),
        ]);
        assert_eq!(selected(&s), "two");
        // The last entry goes.
        pick(&mut s, "agent0");
        s.set_open(vec![]);
        assert_eq!(selected(&s), "two");
    }
}
