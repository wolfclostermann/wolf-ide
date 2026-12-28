//! A task's worktrees (SPEC §3.2): one per repo, together in the task's folder, created when first
//! needed and reused after that.
//!
//! - [`Request`]: which worktrees a task needs.
//! - [`Job`]: makes sure of them on a background thread; the event loop polls it.
//! - `repo`: one repo, from looking at what is there to creating the worktree.
//! - `command`: running git so that it can't prompt, hang or touch the terminal.
//!
//! Nothing here deletes files, forces git, or writes to a remote.

mod command;
mod repo;
#[cfg(test)]
pub(crate) mod tests;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

use crate::tracker::{Project, Task, expand_path, is_reserved};
use repo::{Place, Repo, State};

/// The worktrees a task needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// `worktrees.root` of the config.
    pub root: PathBuf,
    /// `worktrees.branch_prefix` of the config, such as `wolf/`.
    pub branch_prefix: String,
    /// The project's slug.
    pub project: String,
    pub task_id: String,
    /// The task's slug.
    pub task: String,
    pub repos: Vec<RepoSource>,
}

/// One repo of a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoSource {
    /// Also the name of the worktree's folder.
    pub name: String,
    /// The main checkout; `None` if the project doesn't say.
    pub checkout: Option<PathBuf>,
}

impl Request {
    /// The worktrees of `task`, whose repos are looked up in `project`. `None` while the task has
    /// no id (SPEC §3.1).
    pub fn new(root: &Path, branch_prefix: &str, project: &Project, task: &Task) -> Option<Self> {
        let mut repos: Vec<RepoSource> = Vec::new();
        for repo in &task.doc.repos {
            if repos.iter().any(|r| r.name == repo.name) {
                continue;
            }
            let listed = project.doc.repos.iter().find(|r| r.name == repo.name);
            repos.push(RepoSource {
                name: repo.name.clone(),
                checkout: listed.and_then(|r| r.path.as_deref()).map(expand_path),
            });
        }
        Some(Request {
            root: root.to_path_buf(),
            branch_prefix: branch_prefix.to_string(),
            project: project.slug.clone(),
            task_id: task.doc.id.clone()?,
            task: task.slug.clone(),
            repos,
        })
    }

    /// The folder that holds the task's worktrees.
    pub fn folder(&self) -> PathBuf {
        self.root.join(&self.project).join(&self.task)
    }
}

/// How one repo went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The repo's name.
    pub repo: String,
    /// The worktree, or why there is none.
    pub result: Result<Worktree, String>,
}

impl Outcome {
    /// What the user should know, each a line for the status line. Empty if all went as usual.
    pub fn notices(&self) -> Vec<String> {
        let texts = match &self.result {
            Ok(worktree) => &worktree.notes[..],
            Err(why) => std::slice::from_ref(why),
        };
        texts
            .iter()
            .map(|text| format!("{}: {text}", self.repo))
            .collect()
    }
}

/// A worktree ready for use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// The branch it is on, which the user may have switched; `None` with a detached HEAD.
    pub branch: Option<String>,
    pub how: How,
    /// Anything out of the ordinary, without the repo's name (see [`Outcome::notices`]).
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// It was there.
    Reused,
    /// New, on a new branch.
    Created,
    /// New, on a branch the task had before.
    PickedUp,
}

/// Making sure of a task's worktrees, in the background. Dropping it doesn't stop the work.
///
/// If `wi` quits meanwhile, a git command under way still runs to its end, so that no worktree is
/// left half checked out; nothing further is started, and the next time the rest is created.
#[derive(Debug)]
pub struct Job {
    names: Vec<String>,
    outcomes: Vec<Option<Outcome>>,
    results: Receiver<(usize, Outcome)>,
}

impl Job {
    pub fn start(request: Request) -> Job {
        Job::with_limits(request, Limits::default())
    }

    fn with_limits(request: Request, limits: Limits) -> Job {
        let names: Vec<String> = request.repos.iter().map(|r| r.name.clone()).collect();
        let (send, results) = mpsc::channel();
        // If the thread can't be started, `send` is dropped with it, and `poll` says so.
        let _ = thread::Builder::new()
            .name("worktrees".to_string())
            .spawn(move || {
                ensure(&request, &limits, &|i, result| {
                    let repo = request.repos[i].name.clone();
                    // Nobody may be listening any more.
                    let _ = send.send((i, Outcome { repo, result }));
                });
            });
        Job {
            outcomes: names.iter().map(|_| None).collect(),
            names,
            results,
        }
    }

    /// Take in what has finished; true if anything has since the last call. Never blocks.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.results.try_recv() {
                Ok((i, outcome)) => {
                    self.outcomes[i] = Some(outcome);
                    changed = true;
                }
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        for (slot, name) in self.outcomes.iter_mut().zip(&self.names) {
            if slot.is_none() {
                *slot = Some(Outcome {
                    repo: name.clone(),
                    result: Err("creating its worktree stopped on an internal error".to_string()),
                });
                changed = true;
            }
        }
        changed
    }

    /// Whether every repo has its outcome.
    pub fn is_done(&self) -> bool {
        self.outcomes.iter().all(Option::is_some)
    }

    /// How many repos have their outcome, and how many there are.
    pub fn progress(&self) -> (usize, usize) {
        (self.outcomes().count(), self.outcomes.len())
    }

    /// The outcomes so far, in the order of the request's repos.
    pub fn outcomes(&self) -> impl Iterator<Item = &Outcome> {
        self.outcomes.iter().flatten()
    }
}

/// How long the steps may take.
#[derive(Clone, Debug)]
struct Limits {
    /// Fetching the default branch (SPEC §3.2).
    fetch: Duration,
    /// Checking out a new worktree, or another instance's work on the same repo. Only a last
    /// resort: a big repo may take minutes.
    create: Duration,
    /// Anything else asked of git, which answers at once.
    query: Duration,
    /// For a worktree being filled by a git that isn't ours, or that was interrupted.
    wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            fetch: Duration::from_secs(15),
            create: Duration::from_secs(15 * 60),
            query: Duration::from_secs(30),
            wait: Duration::from_secs(30),
        }
    }
}

/// The branch names a task may use.
struct Names {
    /// `<prefix><task-id>/`, which all of them start with.
    family: String,
    /// `<prefix><task-id>/<task-slug>`.
    base: String,
}

impl Names {
    fn new(request: &Request) -> Names {
        let family = format!("{}{}/", request.branch_prefix, request.task_id);
        let base = format!("{family}{}", branch_part(&request.task));
        Names { family, base }
    }

    /// The `n`th name to try: the base name, then `-2`, `-3`…
    fn numbered(&self, n: u32) -> String {
        match n {
            0 | 1 => self.base.clone(),
            n => format!("{}-{n}", self.base),
        }
    }

    /// Whether `branch` is one of [`Names::numbered`].
    fn is_numbered(&self, branch: &str) -> bool {
        let Some(rest) = branch.strip_prefix(&self.base) else {
            return false;
        };
        let number = rest.strip_prefix('-').and_then(|n| n.parse().ok());
        rest.is_empty() || number.is_some_and(|n: u32| n > 1 && self.numbered(n) == branch)
    }

    /// The branch for the repos that need a new worktree: the same in all of them, so a name taken
    /// in one is not used in the others either. One the task's other worktrees are on comes first.
    fn choose(&self, states: &[&State]) -> String {
        let mut candidates = Vec::new();
        let mut missing = Vec::new();
        for state in states {
            match &state.place {
                Place::Free => missing.push(state),
                Place::Worktree { branch, .. } => {
                    candidates.extend(branch.clone().filter(|b| self.is_numbered(b)));
                }
            }
        }
        candidates
            .into_iter()
            .chain((1..).map(|n| self.numbered(n)))
            .find(|name| missing.iter().all(|state| state.taken(name).is_none()))
            .unwrap_or_else(|| self.base.clone())
    }
}

/// `slug` as part of a branch name. Slugs `wi` makes stay as they are; a folder made by hand can
/// have any name.
fn branch_part(slug: &str) -> String {
    let mut out = String::new();
    for c in slug.chars() {
        let bad = c.is_whitespace() || c.is_control() || "~^:?*[\\{/".contains(c);
        match if bad { '-' } else { c } {
            '.' if out.ends_with('.') => {}
            c => out.push(c),
        }
    }
    let mut out = out.trim_matches(['.', '-']).to_string();
    if out.to_ascii_lowercase().ends_with(".lock") {
        out.replace_range(out.len() - 5..out.len() - 4, "-");
    }
    if out.is_empty() { "task".into() } else { out }
}

/// Whether `name` can be one folder, on every OS. Names come from files edited by hand, and must
/// not lead out of the task's folder.
pub fn is_folder_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    !name.is_empty()
        && !name.contains(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c))
        && !name.ends_with(['.', ' '])
        && !name.eq_ignore_ascii_case(".git")
        && !is_reserved(&stem.trim_end().to_ascii_lowercase())
}

/// Make sure of every worktree of `request`, telling `report` how each repo went, by its index.
/// A repo that fails changes nothing for the others.
fn ensure(
    request: &Request,
    limits: &Limits,
    report: &(dyn Fn(usize, Result<Worktree, String>) + Sync),
) {
    if request.repos.is_empty() {
        return;
    }
    let names = Names::new(request);
    if let Err(why) = check(request, &names, limits) {
        for i in 0..request.repos.len() {
            report(i, Err(why.clone()));
        }
        return;
    }

    // All repos are looked at before anything is created: the branch name depends on them all.
    let found = in_parallel(&request.repos, |source| {
        if !is_folder_name(&source.name) {
            return Err(format!("{:?} can't be the name of a folder", source.name));
        }
        let Some(checkout) = &source.checkout else {
            return Err("PROJECT.md gives no path for it under repos".to_string());
        };
        let target = request.folder().join(&source.name);
        let repo = Repo::open(checkout, target, limits)?;
        let state = repo.look(&names)?;
        Ok((repo, state))
    });
    let states: Vec<&State> = found.iter().flatten().map(|(_, state)| state).collect();
    let chosen = names.choose(&states);

    let numbered: Vec<_> = found.iter().enumerate().collect();
    in_parallel(&numbered, |(i, found)| {
        let result = match found {
            Ok((repo, before)) => repo.ensure(&names, &chosen, before),
            Err(why) => Err(why.clone()),
        };
        report(*i, result);
    });
}

/// What would fail for every repo.
fn check(request: &Request, names: &Names, limits: &Limits) -> Result<(), String> {
    let root = request.root.display();
    if !request.root.is_absolute() {
        return Err(format!("the worktrees root {root} isn't a full path"));
    }
    for name in [&request.project, &request.task] {
        if !is_folder_name(name) {
            return Err(format!("{name:?} can't be the name of a folder"));
        }
    }
    let args = ["check-ref-format", "--branch", &names.base];
    command::git(&std::env::temp_dir(), &args, limits.query)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// `f` of every item, each on its own thread, in the items' order.
fn in_parallel<'a, T: Sync, R: Send>(items: &'a [T], f: impl Fn(&'a T) -> R + Sync) -> Vec<R> {
    thread::scope(|scope| {
        let threads: Vec<_> = items.iter().map(|item| scope.spawn(|| f(item))).collect();
        threads
            .into_iter()
            .map(|t| {
                t.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}
