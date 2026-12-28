//! The tracker (SPEC §3.1, §3.4): `projects/<slug>/PROJECT.md` and
//! `projects/<slug>/tasks/<slug>/TASK.md`, plain Markdown shared with people, agents and other
//! `wi` instances.
//!
//! - `parse`: one file's bytes into a [`Doc`]. Never fails.
//! - `edit`: an [`Edit`] to named lines of a file as it is now ([`apply`]).
//! - `create`: new projects and tasks.
//! - `save`: a new task, with its project if that is new too.
//! - [`Tracker`] (here): the projects and tasks, kept up to date by [`Tracker::poll`], which also
//!   gives ids to files that lack one.

mod create;
mod edit;
mod parse;
mod save;
pub mod watch;

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use uuid::Uuid;

pub use create::{Created, is_reserved};
pub use edit::{Edit, Outcome, apply};
pub use parse::{Doc, Progress, Repo, expand_path, is_usable_id};
pub use save::{Failed, NewTask, Saved, Target, same_title, save};

const PROJECT_FILE: &str = "PROJECT.md";
const TASK_FILE: &str = "TASK.md";

/// How long a file must have been left alone before its stamp is trusted and it may be given an
/// id. Two writes in quick succession can leave the same mtime (it moves in ticks, of 2 s on FAT),
/// and a file just touched may be in the middle of a save: replacing it then would lose what the
/// other program has yet to write.
const SETTLE: Duration = Duration::from_secs(3);

/// How long to wait before trying again to give an id to a file that refused one.
const RETRY: Duration = Duration::from_secs(10);

/// The most ids given in one poll. Each costs some 30 ms on Windows, and the caller waits.
const IDS_PER_POLL: usize = 5;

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

/// `project` and `task` as their files are now, since a poll may be 2 s old. A file that can't be
/// read, or no longer has the same id (it may be in the middle of a save), keeps what was last
/// read. `None` if the task's file isn't there any more.
pub fn reread(project: &Project, task: &Task) -> Option<(Project, Task)> {
    let (mut project, mut task) = (project.clone(), task.clone());
    let now = |path: &Path, last: &Doc| match fs::read(path) {
        Ok(bytes) => {
            let doc = Doc::parse(&bytes);
            Some(if doc.id == last.id { doc } else { last.clone() })
        }
        Err(e) if is_absent(&e) => None,
        Err(_) => Some(last.clone()),
    };
    task.doc = now(&task.path, &task.doc)?;
    if let Some(doc) = now(&project.path, &project.doc) {
        project.doc = doc;
    }
    Some((project, task))
}

/// A file's length and modification time.
type Stamp = (u64, Option<SystemTime>);

/// What is remembered about one file.
#[derive(Debug, Default)]
struct Cached {
    /// The stamp of the content in `doc`; `None` if the file has to be read again.
    stamp: Option<Stamp>,
    /// Whether the file had been left alone for [`SETTLE`] when it was read. If not, it is read
    /// again at the next poll, whatever its stamp.
    settled: bool,
    /// Not to be given an id before this.
    retry: Option<Instant>,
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

fn stamp(md: &fs::Metadata) -> Stamp {
    (md.len(), md.modified().ok())
}

/// Whether a file with this stamp has been left alone for [`SETTLE`]. An mtime well in the future
/// counts as left alone, since the next write will change it.
fn is_settled(stamp: Option<Stamp>) -> bool {
    let now = SystemTime::now();
    stamp.and_then(|(_, modified)| modified).is_some_and(|m| {
        let apart = now.duration_since(m).unwrap_or_else(|e| e.duration());
        apart >= SETTLE
    })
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
                Ok(entry) => {
                    // The type comes with the listing; only a link needs another look.
                    let path = entry.path();
                    if entry
                        .file_type()
                        .is_ok_and(|t| t.is_dir() || (t.is_symlink() && path.is_dir()))
                    {
                        folders.push(path);
                    }
                }
                Err(_) => self.unlisted.push(dir.to_path_buf()),
            }
        }
        folders
    }

    fn file(&mut self, path: PathBuf) {
        match fs::metadata(&path) {
            Ok(md) if md.is_file() => {
                self.files.insert(path, Some(stamp(&md)));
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
    /// mtime or length changed, or that changed a moment ago. True if [`Tracker::projects`] changed.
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
        if stamp.is_some() && cached.stamp == stamp && cached.settled {
            return false;
        }
        let settled = is_settled(stamp);
        let Ok(bytes) = fs::read(path) else {
            // Retried at the next poll; the last good content stays.
            cached.stamp = None;
            return new;
        };
        let doc = Doc::parse(&bytes);
        if cached.stamp != stamp {
            cached.retry = None;
        }
        cached.stamp = stamp;
        cached.settled = settled;
        let changed = new || doc != cached.doc;
        cached.doc = doc;
        changed
    }

    /// Give an id to each file without one, and a new one to each file whose id belongs to a
    /// path sorting before it. True if any file's content changed.
    fn assign_ids(&mut self) -> bool {
        let mut taken = self.ids();
        let mut owners: HashMap<String, &Path> = HashMap::new();
        let mut needy = Vec::new();
        for (path, cached) in &self.files {
            let owner = cached
                .doc
                .id
                .as_ref()
                .and_then(|id| match owners.entry(id_key(id)) {
                    Entry::Occupied(owner) => Some(owner.get().to_path_buf()),
                    Entry::Vacant(free) => {
                        free.insert(path);
                        None
                    }
                });
            let owns = cached.doc.id.is_some() && owner.is_none();
            // A file that can't be read now, or may be in the middle of a save, is left alone.
            let ready = cached.stamp.is_some()
                && cached.settled
                && cached.retry.is_none_or(|at| at <= Instant::now());
            if !owns && ready {
                needy.push((path.clone(), cached.doc.id.clone(), owner));
            }
        }
        let mut changed = false;
        for (path, seen, owner) in needy.into_iter().take(IDS_PER_POLL) {
            let Some(cached) = self.files.get_mut(&path) else {
                continue;
            };
            // Tried again later if this fails; forgotten once the file changes.
            cached.retry = Some(Instant::now() + RETRY);
            // One file reached by two paths, through a link: a new id would be the other's too.
            let same_file = |owner: PathBuf| matches!((fs::canonicalize(owner), fs::canonicalize(&path)), (Ok(a), Ok(b)) if a == b);
            if owner.is_some_and(same_file) {
                continue;
            }
            // Touched since it was read: left to the next poll.
            if fs::metadata(&path).ok().map(|md| stamp(&md)) != cached.stamp {
                continue;
            }
            let new = new_id(&taken);
            taken.insert(new.clone());
            // Another instance may have got there first: what the file says now is what counts.
            if apply(&path, &Edit::Id { seen, new }).is_ok() {
                cached.settled = false;
                let stamp = fs::metadata(&path).ok().map(|md| stamp(&md));
                changed |= self.refresh(&path, stamp);
            }
        }
        changed
    }

    /// Every id in use, as [`id_key`].
    fn ids(&self) -> HashSet<String> {
        self.files
            .values()
            .filter_map(|c| c.doc.id.as_deref().map(id_key))
            .collect()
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
            if doc.id.as_ref().is_some_and(|id| !owned.insert(id_key(id))) {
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

/// What two ids are compared by: they name files, and Windows ignores case there.
fn id_key(id: &str) -> String {
    id.to_ascii_lowercase()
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

    /// A file last written an hour ago.
    fn write(&self, path: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        set_age(&path, Duration::from_secs(3600));
        path
    }
}

#[cfg(test)]
fn set_age(path: &Path, age: Duration) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - age).unwrap();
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

    /// A file that is there but can't be opened, until this is dropped.
    struct Unreadable {
        #[cfg(windows)]
        _open: fs::File,
        #[cfg(unix)]
        path: PathBuf,
    }

    #[cfg(windows)]
    impl Unreadable {
        fn new(path: &Path) -> Unreadable {
            use std::os::windows::fs::OpenOptionsExt;
            let mut options = fs::OpenOptions::new();
            Unreadable {
                _open: options.read(true).share_mode(0).open(path).unwrap(),
            }
        }
    }

    #[cfg(unix)]
    impl Unreadable {
        fn new(path: &Path) -> Unreadable {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            Unreadable { path: path.into() }
        }
    }

    #[cfg(unix)]
    impl Drop for Unreadable {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }

    #[cfg(unix)]
    fn link_folder(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A junction: unlike a symbolic link, it needs no special rights.
    #[cfg(windows)]
    fn link_folder(target: &Path, link: &Path) {
        let plain = |p: &Path| p.to_string_lossy().replace('/', "\\");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", &plain(link), &plain(target)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn a_file_in_the_middle_of_a_save_is_not_given_an_id() {
        let tmp = TempDir::new();
        let path = tmp.write("projects/p/tasks/a/TASK.md", "# Old\n");
        // Another program has emptied the file and not yet written the new text.
        let mut open = fs::File::create(&path).unwrap();
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();
        let text = "---\npriority: 1\n---\n# Precious\n";
        io::Write::write_all(&mut open, text.as_bytes()).unwrap();
        drop(open);
        tracker.poll();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);

        // Once it has been left alone, it gets one.
        set_age(&path, SETTLE);
        assert!(tracker.poll());
        assert!(tracker.projects()[0].tasks[0].doc.id.is_some());
        assert!(fs::read_to_string(&path).unwrap().contains("# Precious"));
    }

    #[test]
    fn a_file_changed_after_it_was_read_waits_for_its_id() {
        let tmp = TempDir::new();
        let path = tmp.write("projects/p/tasks/a/TASK.md", "# Old\n");
        let mut tracker = Tracker::new(&tmp.0);
        let listing = tracker.list();
        tracker.refresh(&path, listing.files[&path]);
        fs::write(&path, "").unwrap();
        assert!(!tracker.assign_ids());
        assert_eq!(fs::read(&path).unwrap(), b"");
    }

    #[test]
    fn a_change_within_the_same_tick_is_seen() {
        let tmp = TempDir::new();
        let path = tmp.write("projects/p/tasks/a/TASK.md", task("taaaaa", "", "One"));
        let now = SystemTime::now();
        let touch = || {
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(now).unwrap();
        };
        touch();
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();
        // Same length, same mtime: another instance's id over this one's, say.
        fs::write(&path, task("tbbbbb", "", "Two")).unwrap();
        touch();
        assert!(tracker.poll());
        let shown = &tracker.projects()[0].tasks[0].doc;
        assert_eq!(
            (shown.id.as_deref(), &*shown.title),
            (Some("tbbbbb"), "Two")
        );
    }

    #[test]
    fn a_settled_file_is_not_read_again() {
        let tmp = TempDir::new();
        let path = tmp.write("projects/p/tasks/a/TASK.md", task("taaaaa", "", "One"));
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();
        // Seen only if it is read: the stamp says nothing changed.
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, task("taaaaa", "", "Two")).unwrap();
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        assert!(!tracker.poll());
    }

    #[test]
    fn a_linked_folder_shares_its_id_and_is_not_rewritten() {
        let tmp = TempDir::new();
        let path = tmp.write("projects/p/tasks/a/TASK.md", "# A\n");
        let tasks = tmp.0.join("projects").join("p").join("tasks");
        link_folder(&tasks.join("a"), &tasks.join("b"));
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();
        let first = fs::read(&path).unwrap();
        for _ in 0..3 {
            for cached in tracker.files.values_mut() {
                cached.retry = None;
            }
            set_age(&path, SETTLE);
            tracker.poll();
            assert_eq!(fs::read(&path).unwrap(), first);
        }
        let tasks = &tracker.projects()[0].tasks;
        assert_eq!(tasks.len(), 2);
        assert!(tasks[0].doc.id.is_some());
        assert_eq!(tasks[1].doc.id, None);
    }

    #[test]
    fn ids_that_differ_only_in_case_are_duplicates() {
        let tmp = TempDir::new();
        tmp.write("projects/p/tasks/a/TASK.md", task("My-Task", "", "A"));
        let later = tmp.write("projects/p/tasks/b/TASK.md", task("my-task", "", "B"));
        let mut tracker = Tracker::new(&tmp.0);
        tracker.poll();
        let tasks = &tracker.projects()[0].tasks;
        assert_eq!(tasks[0].doc.id.as_deref(), Some("My-Task"));
        assert!(is_id(tasks[1].doc.id.as_deref().unwrap()));
        assert!(!fs::read_to_string(later).unwrap().contains("my-task"));
    }

    #[test]
    fn an_id_that_cant_name_a_branch_is_replaced() {
        let tmp = TempDir::new();
        let path = tmp.write(
            "projects/p/tasks/a/TASK.md",
            task("../x y  # mine", "", "A"),
        );
        let mut tracker = Tracker::new(&tmp.0);
        assert!(tracker.poll());
        let id = tracker.projects()[0].tasks[0].doc.id.clone().unwrap();
        assert!(is_id(&id), "{id}");
        let want = task(&format!("{id}  # mine"), "", "A");
        assert_eq!(fs::read_to_string(path).unwrap(), want);
    }

    #[test]
    fn many_ids_are_given_over_several_polls() {
        let tmp = TempDir::new();
        for n in 0..IDS_PER_POLL + 1 {
            tmp.write(&format!("projects/p/tasks/t{n}/TASK.md"), "# T\n");
        }
        let mut tracker = Tracker::new(&tmp.0);
        let missing = |t: &Tracker| {
            let tasks = &t.projects()[0].tasks;
            tasks.iter().filter(|t| t.doc.id.is_none()).count()
        };
        tracker.poll();
        assert_eq!(missing(&tracker), 1);
        tracker.poll();
        assert_eq!(missing(&tracker), 0);
    }

    #[test]
    fn instances_giving_ids_at_once_agree_and_then_leave_the_files_alone() {
        let tmp = TempDir::new();
        let same = task("tsame1", "", "T");
        let paths: Vec<PathBuf> = (0..4)
            .map(|n| {
                let text = if n < 2 { &same } else { "# T\r\nbody" };
                tmp.write(&format!("projects/p/tasks/t{n}/TASK.md"), text)
            })
            .collect();
        let mut trackers: Vec<Tracker> = (0..4).map(|_| Tracker::new(&tmp.0)).collect();
        let start = std::sync::Barrier::new(trackers.len());
        std::thread::scope(|scope| {
            for tracker in &mut trackers {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..3 {
                        tracker.poll();
                    }
                });
            }
        });
        let settle = |trackers: &mut [Tracker]| {
            for path in &paths {
                set_age(path, SETTLE);
            }
            for tracker in trackers {
                for cached in tracker.files.values_mut() {
                    cached.retry = None;
                }
                tracker.poll();
            }
        };
        settle(&mut trackers);
        settle(&mut trackers);
        let read = || -> Vec<String> {
            let read = |p| fs::read_to_string(p).unwrap();
            paths.iter().map(read).collect()
        };
        let before = read();
        settle(&mut trackers);
        assert_eq!(read(), before);
        assert_eq!(before[0], same);
        for (n, text) in before.iter().enumerate() {
            assert_eq!(text.matches("id: ").count(), 1, "{text}");
            assert!(text.ends_with(if n < 2 { "# T\n" } else { "# T\r\nbody" }));
        }
        for tracker in &trackers {
            assert_eq!(tracker.projects(), trackers[0].projects());
            assert_eq!(tracker.ids().len(), 4);
        }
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

        fs::write(&path, task("taaaaa", "", "Better")).unwrap();
        let closed = Unreadable::new(&path);
        assert!(!tracker.poll(), "kept");
        assert_eq!(titles(&tracker.projects()[0].tasks), ["Good"]);
        drop(closed);
        assert!(tracker.poll());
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
        assert!(!tracker.poll(), "not tried again at every poll");
        tracker.files.get_mut(&locked).unwrap().retry = Some(Instant::now());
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
