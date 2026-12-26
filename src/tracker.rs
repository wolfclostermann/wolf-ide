//! The tracker (SPEC §3.1, §3.4): `projects/<slug>/PROJECT.md` and
//! `projects/<slug>/tasks/<slug>/TASK.md`, plain Markdown shared with people, agents and other
//! `wi` instances.
//!
//! - `parse`: one file's bytes into a [`Doc`]. Never fails.
//! - `edit`: an [`Edit`] to named lines of a file as it is now ([`apply`]).
//! - `create`: new projects and tasks.
//! - [`Tracker`] (here): the projects and tasks, kept up to date by [`Tracker::poll`], which also
//!   gives ids to files that lack one.

mod create;
mod edit;
mod parse;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use uuid::Uuid;

pub use create::Created;
pub use edit::{Edit, Outcome, apply};
pub use parse::{Doc, Progress, Repo, expand_path};

const PROJECT_FILE: &str = "PROJECT.md";
const TASK_FILE: &str = "TASK.md";

/// A project: its folder, its PROJECT.md and its tasks in display order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// The folder's name.
    pub slug: String,
    /// The PROJECT.md path, whether or not the file exists.
    pub path: PathBuf,
    /// False for a folder of tasks without a PROJECT.md.
    pub has_file: bool,
    pub doc: Doc,
    pub tasks: Vec<Task>,
}

/// A task: its folder and its TASK.md.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The folder's name.
    pub slug: String,
    /// The TASK.md path.
    pub path: PathBuf,
    pub doc: Doc,
}

/// A file's length and modification time.
type Stamp = (u64, Option<SystemTime>);

/// What is remembered about one file.
#[derive(Debug, Default)]
struct Cached {
    /// The stamp of the content in `doc`; `None` if the file has to be read again.
    stamp: Option<Stamp>,
    /// The last good content; empty if the file was never read.
    doc: Doc,
}

/// The files found by one listing: each with its stamp, or `None` if it couldn't be had.
#[derive(Debug, Default)]
struct Listing {
    files: BTreeMap<PathBuf, Option<Stamp>>,
    /// Folders that couldn't be listed: what was known below them is kept.
    unlisted: Vec<PathBuf>,
}

impl Listing {
    /// The folders in `dir`.
    fn folders(&mut self, dir: &Path) -> Vec<PathBuf> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                if !is_absent(&e) {
                    self.unlisted.push(dir.to_path_buf());
                }
                return Vec::new();
            }
        };
        let mut folders = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) if entry.path().is_dir() => folders.push(entry.path()),
                Ok(_) => {}
                Err(_) => self.unlisted.push(dir.to_path_buf()),
            }
        }
        folders
    }

    fn file(&mut self, path: PathBuf) {
        match fs::metadata(&path) {
            Ok(md) if md.is_file() => {
                self.files
                    .insert(path, Some((md.len(), md.modified().ok())));
            }
            Ok(_) => {}
            Err(e) if is_absent(&e) => {}
            Err(_) => {
                self.files.insert(path, None);
            }
        }
    }
}

fn is_absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The tracker folder's projects and tasks.
#[derive(Debug)]
pub struct Tracker {
    dir: PathBuf,
    projects: Vec<Project>,
    files: BTreeMap<PathBuf, Cached>,
}

impl Tracker {
    /// An empty view of the tracker in `dir`; [`Tracker::poll`] fills it. The folder need not
    /// exist.
    pub fn new(dir: impl Into<PathBuf>) -> Tracker {
        Tracker {
            dir: dir.into(),
            projects: Vec::new(),
            files: BTreeMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The projects, sorted by priority then title; those without a priority last.
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    /// Bring the view up to date, giving ids to files that lack one. Reads only files whose
    /// mtime or length changed. True if [`Tracker::projects`] changed.
    pub fn poll(&mut self) -> bool {
        let listing = self.list();
        let before = self.files.len();
        self.files.retain(|path, _| {
            listing.files.contains_key(path)
                || listing.unlisted.iter().any(|dir| path.starts_with(dir))
        });
        let mut changed = self.files.len() != before;
        for (path, stamp) in &listing.files {
            changed |= self.refresh(path, *stamp);
        }
        changed |= self.assign_ids();
        if changed {
            let projects = self.build();
            changed = projects != self.projects;
            self.projects = projects;
        }
        changed
    }

    fn list(&self) -> Listing {
        let mut listing = Listing::default();
        for project in listing.folders(&self.dir.join("projects")) {
            listing.file(project.join(PROJECT_FILE));
            for task in listing.folders(&project.join("tasks")) {
                listing.file(task.join(TASK_FILE));
            }
        }
        listing
    }

    /// Read `path` if it isn't what `stamp` says was read before. True if the view of it changed.
    fn refresh(&mut self, path: &Path, stamp: Option<Stamp>) -> bool {
        let new = !self.files.contains_key(path);
        let cached = self.files.entry(path.to_path_buf()).or_default();
        if stamp.is_some() && cached.stamp == stamp {
            return false;
        }
        let Ok(bytes) = fs::read(path) else {
            // Retried at the next poll; the last good content stays.
            cached.stamp = None;
            return new;
        };
        let doc = Doc::parse(&bytes);
        cached.stamp = stamp;
        let changed = new || doc != cached.doc;
        cached.doc = doc;
        changed
    }

    /// Give an id to each file without one, and a new one to each file whose id belongs to a
    /// path sorting before it. True if any file's content changed.
    fn assign_ids(&mut self) -> bool {
        let mut taken: HashSet<String> = self
            .files
            .values()
            .filter_map(|c| c.doc.id.clone())
            .collect();
        let mut owned = HashSet::new();
        let mut needy = Vec::new();
        for (path, cached) in &self.files {
            let owns = matches!(&cached.doc.id, Some(id) if owned.insert(id.clone()));
            // A file that can't be read now is left alone.
            if !owns && cached.stamp.is_some() {
                needy.push((path.clone(), cached.doc.id.clone()));
            }
        }
        let mut changed = false;
        for (path, seen) in needy {
            let new = new_id(&taken);
            taken.insert(new.clone());
            // A failure is retried at the next poll, since the file still has no id of its own.
            // Another instance may have got there first: what the file says now is what counts.
            let _ = apply(&path, &Edit::Id { seen, new });
            let stamp = fs::metadata(&path)
                .ok()
                .map(|md| (md.len(), md.modified().ok()));
            if let Some(cached) = self.files.get_mut(&path) {
                cached.stamp = None;
            }
            changed |= self.refresh(&path, stamp);
        }
        changed
    }

    /// The projects from the files, sorted. An id shared with an earlier path (because it
    /// couldn't be replaced) is left out, so that no id appears twice.
    fn build(&self) -> Vec<Project> {
        let root = self.dir.join("projects");
        let mut projects: BTreeMap<PathBuf, Project> = BTreeMap::new();
        let mut owned = HashSet::new();
        for (path, cached) in &self.files {
            let Some(folder) = path.parent() else {
                continue;
            };
            let is_task = path.file_name().is_some_and(|n| n == TASK_FILE);
            let project_dir = if is_task {
                folder.parent().and_then(Path::parent)
            } else {
                Some(folder)
            };
            let Some(project_dir) = project_dir.filter(|d| d.parent() == Some(&root)) else {
                continue;
            };
            let mut doc = cached.doc.clone();
            if doc.id.as_ref().is_some_and(|id| !owned.insert(id.clone())) {
                doc.id = None;
            }
            let slug = folder_name(folder);
            if doc.title.is_empty() {
                doc.title = slug.clone();
            }
            let project = projects
                .entry(project_dir.to_path_buf())
                .or_insert_with(|| {
                    let slug = folder_name(project_dir);
                    Project {
                        path: project_dir.join(PROJECT_FILE),
                        has_file: false,
                        doc: Doc {
                            title: slug.clone(),
                            ..Doc::default()
                        },
                        tasks: Vec::new(),
                        slug,
                    }
                });
            if is_task {
                project.tasks.push(Task {
                    slug,
                    path: path.clone(),
                    doc,
                });
            } else {
                project.has_file = true;
                project.doc = doc;
            }
        }
        let mut projects: Vec<Project> = projects.into_values().collect();
        projects.sort_by_cached_key(|p| order(&p.doc, &p.slug));
        for project in &mut projects {
            project.tasks.sort_by_cached_key(|t| order(&t.doc, &t.slug));
        }
        projects
    }
}

fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Priority, then title ignoring case, then folder; no priority comes last.
fn order(doc: &Doc, slug: &str) -> (bool, Option<u32>, String, String) {
    (
        doc.priority.is_none(),
        doc.priority,
        doc.title.to_lowercase(),
        slug.to_string(),
    )
}

/// A random id that isn't in `taken`: a letter, then five of a-z0-9.
fn new_id(taken: &HashSet<String>) -> String {
    const CHARS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    loop {
        // The first six bytes of a v4 UUID are all random.
        let random = Uuid::new_v4();
        let id: String = random.as_bytes()[..6]
            .iter()
            .enumerate()
            .map(|(i, &b)| {
                let choices = if i == 0 { 26 } else { CHARS.len() };
                char::from(CHARS[usize::from(b) % choices])
            })
            .collect();
        if !taken.contains(&id) {
            return id;
        }
    }
}

/// A temporary folder for a test, removed on drop.
#[cfg(test)]
struct TempDir(PathBuf);

#[cfg(test)]
impl TempDir {
    fn new() -> TempDir {
        let dir = std::env::temp_dir().join(format!("wi-test-tracker-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_id(id: &str) -> bool {
        id.len() == 6
            && id.starts_with(|c: char| c.is_ascii_lowercase())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    }

    fn titles(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| t.doc.title.as_str()).collect()
    }

    fn task(id: &str, priority: &str, title: &str) -> String {
        format!("---\nid: {id}\n{priority}---\n# {title}\n")
    }

    #[test]
    fn a_missing_folder_is_an_empty_tracker() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(tmp.0.join("nowhere"));
        assert!(!tracker.poll());
        assert!(tracker.projects().is_empty());
        assert!(!tmp.0.join("nowhere").exists());
    }

    #[test]
    fn polling_follows_new_changed_and_vanished_files() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(&tmp.0);
        assert!(!tracker.poll());

        tmp.write("projects/kroak/PROJECT.md", task("paaaaa", "", "Kroak"));
        let one = tmp.write(
            "projects/kroak/tasks/one/TASK.md",
            task("taaaaa", "", "One"),
        );
        assert!(tracker.poll());
        assert!(!tracker.poll(), "nothing changed");
        assert_eq!(tracker.projects()[0].doc.title, "Kroak");
        assert!(tracker.projects()[0].has_file);
        assert_eq!(titles(&tracker.projects()[0].tasks), ["One"]);

        fs::write(&one, task("taaaaa", "", "One, renamed")).unwrap();
        assert!(tracker.poll());
        assert_eq!(titles(&tracker.projects()[0].tasks), ["One, renamed"]);

        // Temporary files and stray entries are not tasks.
        tmp.write("projects/kroak/tasks/one/.wi-x.tmp", "---\n---\n# Tmp\n");
        tmp.write("projects/kroak/tasks/notes.md", "# Stray\n");
        tmp.write("projects/empty/notes.md", "# Stray\n");
        assert!(!tracker.poll());

        fs::remove_dir_all(one.parent().unwrap()).unwrap();
        assert!(tracker.poll());
        assert!(tracker.projects()[0].tasks.is_empty());

        fs::remove_dir_all(tmp.0.join("projects")).unwrap();
        assert!(tracker.poll());
        assert!(tracker.projects().is_empty());
    }

    #[test]
    fn tasks_without_a_project_file_show_under_the_folder_name() {
        let tmp = TempDir::new();
        tmp.write("projects/bare/tasks/one/TASK.md", "no heading\n");
        let mut tracker = Tracker::new(&tmp.0);
        assert!(tracker.poll());
        let project = &tracker.projects()[0];
        assert!(!project.has_file);
        assert_eq!(project.doc.title, "bare");
        assert_eq!(project.doc.id, None);
        assert_eq!(titles(&project.tasks), ["one"]);
        assert!(!project.path.exists(), "no PROJECT.md is made up");
    }

    #[test]
    fn sorted_by_priority_then_title_with_none_last() {
        let tmp = TempDir::new();
        for (slug, id, priority, title) in [
            ("a", "taaaaa", "", "Alpha, no priority"),
            ("b", "tbbbbb", "priority: 2\n", "Two"),
            ("c", "tccccc", "priority: 0\n", "zulu"),
            ("d", "tddddd", "priority: 0\n", "Mike"),
            ("e", "teeeee", "priority: soon\n", "beta, bad priority"),
        ] {
            tmp.write(
                &format!("projects/p/tasks/{slug}/TASK.md"),
                task(id, priority, title),
            );
        }
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();
        assert_eq!(
            titles(&tracker.projects()[0].tasks),
            [
                "Mike",
                "zulu",
                "Two",
                "Alpha, no priority",
                "beta, bad priority"
            ]
        );
    }

    #[test]
    fn malformed_files_are_listed_and_left_alone() {
        let tmp = TempDir::new();
        let unclosed = tmp.write("projects/p/tasks/a/TASK.md", "---\nid: taaaaa\n# Half\n");
        let binary = tmp.write("projects/p/tasks/b/TASK.md", [0xff, 0xfe, b'#', 0]);
        let mut tracker = Tracker::new(&tmp.0);
        assert!(tracker.poll());
        // "a" has its heading for a title, "b" (not text) its folder name.
        assert_eq!(titles(&tracker.projects()[0].tasks), ["b", "Half"]);
        assert_eq!(fs::read(&unclosed).unwrap(), b"---\nid: taaaaa\n# Half\n");
        assert_eq!(fs::read(&binary).unwrap(), [0xff, 0xfe, b'#', 0]);
        assert!(!tracker.poll(), "failing again is not a change");

        // Once it is well formed it is taken in.
        fs::write(&unclosed, "---\nid: taaaaa\n---\n# Whole\n").unwrap();
        assert!(tracker.poll());
        assert_eq!(titles(&tracker.projects()[0].tasks), ["b", "Whole"]);
    }

    #[test]
    fn an_unreadable_file_keeps_its_content_and_is_retried() {
        let tmp = TempDir::new();
        let path = tmp.write("projects/p/tasks/a/TASK.md", task("taaaaa", "", "Good"));
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();

        // A read that fails: here, because the file has gone since it was listed.
        fs::remove_file(&path).unwrap();
        assert!(!tracker.refresh(&path, None), "kept");
        assert_eq!(tracker.files[&path].doc.title, "Good");
        assert_eq!(tracker.files[&path].stamp, None, "to be read again");

        fs::write(&path, task("taaaaa", "", "Better")).unwrap();
        tracker.poll();
        assert_eq!(titles(&tracker.projects()[0].tasks), ["Better"]);
    }

    #[test]
    fn missing_ids_are_assigned_and_read_back() {
        let tmp = TempDir::new();
        let project = tmp.write("projects/p/PROJECT.md", "# P\n");
        let one = tmp.write("projects/p/tasks/a/TASK.md", "---\r\nid:\r\n---\r\n# A\r\n");
        let mut tracker = Tracker::new(&tmp.0);
        assert!(tracker.poll());

        let p = tracker.projects()[0].doc.id.clone().unwrap();
        let a = tracker.projects()[0].tasks[0].doc.id.clone().unwrap();
        assert!(is_id(&p) && is_id(&a), "{p} {a}");
        assert_ne!(p, a);
        assert_eq!(
            fs::read_to_string(&project).unwrap(),
            format!("---\nid: {p}\n---\n# P\n")
        );
        assert_eq!(
            fs::read_to_string(&one).unwrap(),
            format!("---\r\nid: {a}\r\n---\r\n# A\r\n")
        );
        assert!(!tracker.poll());
    }

    #[test]
    fn of_two_files_with_one_id_the_first_path_keeps_it() {
        let tmp = TempDir::new();
        let copy = tmp.write(
            "projects/p/tasks/a-copy/TASK.md",
            task("tsame1", "", "Copy"),
        );
        let original = tmp.write("projects/p/tasks/a/TASK.md", task("tsame1", "", "A"));
        let project = tmp.write("projects/p/PROJECT.md", task("tsame1", "", "P"));
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();

        // Unique across projects and tasks: PROJECT.md sorts before the tasks.
        assert_eq!(tracker.projects()[0].doc.id.as_deref(), Some("tsame1"));
        let ids: HashSet<String> = tracker.projects()[0]
            .tasks
            .iter()
            .map(|t| t.doc.id.clone().unwrap())
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(!ids.contains("tsame1"));
        assert_eq!(
            fs::read_to_string(project).unwrap(),
            task("tsame1", "", "P")
        );
        for path in [original, copy] {
            assert!(!fs::read_to_string(path).unwrap().contains("tsame1"));
        }
    }

    #[test]
    fn a_duplicate_that_cant_be_replaced_is_not_shown_twice() {
        let tmp = TempDir::new();
        tmp.write("projects/p/tasks/a/TASK.md", task("tsame1", "", "A"));
        let locked = tmp.write("projects/p/tasks/b/TASK.md", task("tsame1", "", "B"));
        let mut permissions = fs::metadata(&locked).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&locked, permissions.clone()).unwrap();

        let mut tracker = Tracker::new(&tmp.0);
        assert!(tracker.poll());
        assert_eq!(tracker.projects()[0].tasks[1].doc.id, None);
        assert!(!tracker.poll());

        #[allow(clippy::permissions_set_readonly_false)] // Only so the folder can be removed.
        permissions.set_readonly(false);
        fs::set_permissions(&locked, permissions).unwrap();
        assert!(tracker.poll(), "given an id once it can be");
        assert!(tracker.projects()[0].tasks[1].doc.id.is_some());
    }

    #[test]
    fn new_ids_have_the_shape_and_differ() {
        let mut taken = HashSet::new();
        for _ in 0..500 {
            let id = new_id(&taken);
            assert!(is_id(&id), "{id}");
            assert!(taken.insert(id));
        }
    }
}
