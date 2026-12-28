//! One repo of a task: what is there now, and making its worktree.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::command::{Failure, ask, git, git_remote, ssh_command};
use super::{How, Limits, Names, Worktree};

/// The pause between two looks at something another instance is busy with.
const PAUSE: Duration = Duration::from_millis(100);

/// The lock that `wi` instances take on a repo while making a worktree, in its git folder.
const LOCK_FILE: &str = "wi-worktrees.lock";

/// A repo's main checkout, and where the task's worktree of it goes.
pub(super) struct Repo<'a> {
    checkout: &'a Path,
    /// The git folder all of the repo's worktrees share.
    common: PathBuf,
    target: PathBuf,
    limits: &'a Limits,
}

/// What is at the worktree's path.
pub(super) enum Place {
    /// Nothing, or an empty folder.
    Free,
    /// A worktree of this repo.
    Worktree {
        /// `None` with a detached HEAD.
        branch: Option<String>,
        /// The worktree's own part of the git folder.
        git_dir: PathBuf,
    },
}

/// A worktree git has on record, whether or not its folder still exists.
struct Entry {
    path: PathBuf,
    head: String,
    branch: Option<String>,
}

/// The state of a repo, as far as it matters to one task.
pub(super) struct State {
    pub(super) place: Place,
    /// Where each branch is checked out, other than at the task's own path.
    in_use: Vec<(String, PathBuf)>,
    /// Git's record of a worktree at the task's own path.
    own: Option<Entry>,
    /// The repo's branches named after the task's id.
    branches: Vec<String>,
    /// The same on `origin`, as last fetched.
    pushed: Vec<String>,
}

impl State {
    /// Why the task can't have its branch `name` here; `None` if it can, be it a new branch or the
    /// task's own from before.
    pub(super) fn taken(&self, name: &str) -> Option<String> {
        if let Some((_, path)) = self.in_use.iter().find(|(b, _)| b == name) {
            return Some(format!("checked out in {}", path.display()));
        }
        let below = format!("{name}/");
        self.branches
            .iter()
            // Names that differ in case only are one file on Windows and macOS.
            .find(|b| b.starts_with(&below) || (*b != name && b.eq_ignore_ascii_case(name)))
            .map(|b| format!("in the way of {b}"))
    }
}

impl<'a> Repo<'a> {
    /// Check that `checkout` is the top of a git repo.
    pub(super) fn open(
        checkout: &'a Path,
        target: PathBuf,
        limits: &'a Limits,
    ) -> Result<Repo<'a>, String> {
        let shown = checkout.display();
        if !checkout.is_absolute() {
            return Err(format!(
                "the path of its main checkout, {shown}, isn't a full path"
            ));
        }
        if !checkout.is_dir() {
            return Err(format!("its main checkout {shown} doesn't exist"));
        }
        let answer = git(
            checkout,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
                "--show-prefix",
            ],
            limits.query,
        )
        .map_err(|e| format!("its main checkout {shown} can't be used: {e}"))?;
        let mut lines = answer.lines();
        let common = canonical(Path::new(lines.next().unwrap_or_default()));
        // A folder without a repo of its own, inside another repo (a versioned home folder, say).
        if lines.next().is_some_and(|prefix| !prefix.is_empty()) {
            return Err(format!(
                "its main checkout {shown} isn't the top folder of a git repo"
            ));
        }
        Ok(Repo {
            checkout,
            common,
            target,
            limits,
        })
    }

    /// What is there now. An error means the task can't have a worktree here.
    pub(super) fn look(&self, names: &Names) -> Result<State, String> {
        let place = self.place()?;
        let mut own = None;
        let mut in_use = Vec::new();
        for entry in self.entries().map_err(|e| e.to_string())? {
            if same_path(&entry.path, &self.target) {
                own = Some(entry);
            } else if let Some(branch) = entry.branch {
                in_use.push((branch, entry.path));
            }
        }
        // The user is working on the task there: starting it afresh would miss that work.
        if matches!(place, Place::Free)
            && let Some((branch, _)) = in_use
                .iter()
                .find(|(b, path)| names.is_numbered(b) && same_path(path, self.checkout))
        {
            return Err(format!(
                "the task's branch {branch} is checked out in its main checkout {}. Switch that to \
                 another branch, then open the task again",
                self.checkout.display()
            ));
        }
        const LOCAL: &str = "refs/heads/";
        const PUSHED: &str = "refs/remotes/origin/";
        let patterns = [LOCAL, PUSHED].map(|space| format!("{space}{}", names.family));
        let args = [
            "for-each-ref",
            "--format=%(refname)",
            &patterns[0],
            &patterns[1],
        ];
        let refs = git(self.checkout, &args, self.limits.query).map_err(|e| e.to_string())?;
        let refs_in = |space: &str| {
            refs.lines()
                .filter_map(|line| line.strip_prefix(space))
                .map(str::to_string)
                .collect()
        };
        Ok(State {
            place,
            in_use,
            own,
            branches: refs_in(LOCAL),
            pushed: refs_in(PUSHED),
        })
    }

    fn place(&self) -> Result<Place, String> {
        let shown = self.target.display();
        let in_the_way = |what: &str| Err(format!("{shown} is in the way: {what}"));
        let is_folder = match fs::symlink_metadata(&self.target) {
            Ok(meta) => meta.is_dir(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Place::Free),
            Err(e) => return Err(format!("{shown} can't be read: {e}")),
        };
        if is_folder {
            match fs::read_dir(&self.target).map(|mut entries| entries.next().is_none()) {
                Ok(true) => return Ok(Place::Free),
                Ok(false) => {}
                Err(e) => return Err(format!("{shown} can't be read: {e}")),
            }
        } else if !self.target.is_dir() {
            return in_the_way("it isn't a folder");
        }
        let answer = git(
            &self.target,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
                "--git-dir",
                "--show-prefix",
            ],
            self.limits.query,
        );
        let answer = match answer {
            Ok(answer) => answer,
            Err(e @ Failure::Git(..)) if self.target.join(".git").exists() => {
                return Err(format!(
                    "{shown} looks like a worktree, but git can't use it ({e}). If the main \
                     checkout was moved, run `git worktree repair` there"
                ));
            }
            Err(Failure::Git(..)) => return in_the_way("it isn't a git worktree"),
            Err(e) => return Err(e.to_string()),
        };
        let mut lines = answer.lines();
        let common = canonical(Path::new(lines.next().unwrap_or_default()));
        let git_dir = canonical(Path::new(lines.next().unwrap_or_default()));
        if lines.next().is_some_and(|prefix| !prefix.is_empty()) {
            return in_the_way("it isn't a git worktree");
        }
        if common != self.common {
            return in_the_way("it belongs to another repo");
        }
        if git_dir == common {
            return in_the_way("it is the main checkout itself");
        }
        let branch = ask(
            &self.target,
            &["symbolic-ref", "--quiet", "HEAD"],
            self.limits.query,
        )
        .map_err(|e| e.to_string())?
        .map(|head| short(&head));
        Ok(Place::Worktree { branch, git_dir })
    }

    fn entries(&self) -> Result<Vec<Entry>, Failure> {
        let list = git(
            self.checkout,
            &["worktree", "list", "--porcelain", "-z"],
            self.limits.query,
        )?;
        Ok(list
            .split("\0\0")
            .filter_map(|record| {
                let field = |name: &str| record.split('\0').find_map(|l| l.strip_prefix(name));
                Some(Entry {
                    path: PathBuf::from(field("worktree ")?),
                    head: field("HEAD ").unwrap_or_default().to_string(),
                    branch: field("branch ").map(short),
                })
            })
            .collect())
    }

    /// Make the worktree on the branch `chosen`, or use the one that is there: `before` is what
    /// [`Repo::look`] found when the branch was chosen.
    pub(super) fn ensure(
        &self,
        names: &Names,
        chosen: &str,
        before: &State,
    ) -> Result<Worktree, String> {
        // One already there needs no lock.
        if let Place::Worktree { git_dir, .. } = &before.place {
            return self.reuse(git_dir);
        }
        let _lock = self.lock()?;
        let state = self.look(names)?;
        if let Place::Worktree { git_dir, .. } = &state.place {
            return self.reuse(git_dir);
        }
        if let Some(why) = state.taken(chosen) {
            return Err(format!(
                "the branch {chosen} was just taken ({why}); try again"
            ));
        }
        self.create(names, chosen, &state)
    }

    fn create(&self, names: &Names, chosen: &str, state: &State) -> Result<Worktree, String> {
        let mut notes = Vec::new();
        if chosen != names.base
            && let Some(why) = state.taken(&names.base)
        {
            notes.push(format!(
                "the branch {} is {why}, so the task is on {chosen}",
                names.base
            ));
        }
        // Before touching git's records: this fails if the drive isn't there.
        if let Some(parent) = self.target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("{} can't be created: {e}", parent.display()))?;
        }
        if let Some(stale) = &state.own {
            self.forget(stale)?;
        }

        let ssh = ssh_command(self.checkout, self.limits.query);
        let ssh = ssh.as_deref();
        let target = self.target.to_string_lossy();
        let upstream = format!("refs/remotes/origin/{chosen}");
        let start;
        let mut args = vec!["worktree", "add", "--quiet"];
        let how = if state.branches.iter().any(|b| b == chosen) {
            args.extend([&*target, chosen]);
            notes.push(format!("picked up the task's earlier branch {chosen}"));
            How::PickedUp
        } else if state.pushed.iter().any(|b| b == chosen) {
            args.extend(["--track", "-b", chosen, &*target, &upstream]);
            notes.push(format!("picked up {chosen} from origin, as last fetched"));
            How::PickedUp
        } else {
            start = self.start(ssh, chosen, &mut notes)?;
            args.extend(["--no-track", "-b", chosen, &*target, &start]);
            let others: Vec<&str> = state
                .branches
                .iter()
                .map(String::as_str)
                .filter(|b| *b != chosen && !(chosen != names.base && *b == names.base))
                .collect();
            if !others.is_empty() {
                notes.push(format!(
                    "{chosen} is new; the task also has {}",
                    others.join(", ")
                ));
            }
            How::Created
        };

        if let Err(e) = git_remote(self.checkout, ssh, &args, self.limits.create) {
            // Another program may have made it meanwhile, or only a hook failed after the fact.
            return match self.place() {
                Ok(Place::Worktree { git_dir, .. }) => {
                    let mut found = self.reuse(&git_dir)?;
                    found.notes.push(format!("git reported a problem: {e}"));
                    Ok(found)
                }
                _ => Err(format!("its worktree couldn't be created: {e}")),
            };
        }
        Ok(Worktree {
            path: self.target.clone(),
            branch: Some(chosen.to_string()),
            how,
            notes,
        })
    }

    /// Use the worktree that is there, on whatever branch it is, once it is complete.
    fn reuse(&self, git_dir: &Path) -> Result<Worktree, String> {
        // Git locks a worktree while it fills it, and writes the index at the end. (The lock's
        // reason would say so too, but it is translated.)
        let filling = || git_dir.join("locked").exists() && !git_dir.join("index").exists();
        let start = Instant::now();
        while filling() {
            if start.elapsed() >= self.limits.wait {
                return Err(format!(
                    "{path} is unfinished: git is still filling it, or was interrupted. If no git \
                     is running, run `git worktree remove -f -f {path}` in {} and try again",
                    self.checkout.display(),
                    path = self.target.display(),
                ));
            }
            std::thread::sleep(PAUSE);
        }
        let Place::Worktree { branch, .. } = self.place()? else {
            return Err(format!(
                "{} was just removed; try again",
                self.target.display()
            ));
        };
        Ok(Worktree {
            path: self.target.clone(),
            branch,
            how: How::Reused,
            notes: Vec::new(),
        })
    }

    /// Drop git's record of a worktree at the task's path whose folder was deleted; git makes no
    /// new one there otherwise.
    fn forget(&self, stale: &Entry) -> Result<(), String> {
        if stale.branch.is_none() {
            // The record may be all that still leads to commits made on a detached HEAD.
            let contains = ["for-each-ref", "--count=1", "--contains", &stale.head];
            let held = git(self.checkout, &contains, self.limits.query)
                .is_ok_and(|refs| !refs.trim().is_empty());
            if !held {
                return Err(format!(
                    "its worktree was deleted while on the commit {}, which is on no branch. Give \
                     it a branch, or run `git worktree prune` in {}",
                    stale.head,
                    self.checkout.display()
                ));
            }
        }
        // Git takes a folder without its `.git` for a damaged worktree. This removes it only if
        // it is empty.
        let _ = fs::remove_dir(&self.target);
        let path = stale.path.to_string_lossy();
        git(
            self.checkout,
            &["worktree", "remove", &path],
            self.limits.query,
        )
        .map(drop)
        .map_err(|e| format!("git still has a record of a deleted worktree there: {e}"))
    }

    /// The commit a new branch starts from: the remote's default branch, fetched just now if
    /// possible.
    fn start(
        &self,
        ssh: Option<&str>,
        branch: &str,
        notes: &mut Vec<String>,
    ) -> Result<String, String> {
        let query =
            |args: &[&str]| ask(self.checkout, args, self.limits.query).map_err(|e| e.to_string());
        let has_origin = query(&["config", "--get", "remote.origin.url"])?.is_some();
        let default = query(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])?
            .and_then(|head| Some(head.strip_prefix("refs/remotes/origin/")?.to_string()))
            .unwrap_or_else(|| "main".to_string());
        let remote = format!("refs/remotes/origin/{default}");
        let local = format!("refs/heads/{default}");

        let mut failed = None;
        if has_origin {
            let refspec = format!("+{local}:{remote}");
            let fetch = [
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-prune",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "origin",
                &refspec,
            ];
            failed = match git_remote(self.checkout, ssh, &fetch, self.limits.fetch) {
                Ok(_) => None,
                Err(Failure::TimedOut(limit)) => Some(format!("no answer within {limit:?}")),
                Err(e) => Some(e.to_string()),
            };
        }
        let why = match &failed {
            Some(why) => format!("{default} couldn't be fetched ({why})"),
            None => "there is no remote called origin".to_string(),
        };
        for (candidate, from) in [
            (remote, format!("{default} as last fetched")),
            (local, format!("the local {default}")),
        ] {
            let commit = format!("{candidate}^{{commit}}");
            if query(&["rev-parse", "--verify", "--quiet", &commit])?.is_some() {
                if failed.is_some() || !has_origin {
                    notes.push(format!("{why}, so {branch} starts from {from}"));
                }
                return Ok(candidate);
            }
        }
        Err(format!(
            "there is no {default} branch to start from; {why}. If the default branch has another \
             name, run `git remote set-head origin -a` in {}",
            self.checkout.display()
        ))
    }

    /// Wait until no other `wi` is making a worktree in this repo. The lock goes when the file is
    /// closed, or `wi` ends.
    fn lock(&self) -> Result<Option<File>, String> {
        let path = self.common.join(LOCK_FILE);
        let Ok(file) = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
        else {
            // It only saves the instances from getting in each other's way; git still checks.
            return Ok(None);
        };
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(TryLockError::Error(_)) => return Ok(None),
                Err(TryLockError::WouldBlock) if start.elapsed() >= self.limits.create => {
                    return Err("another wi has been creating a worktree of it for too long".into());
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(PAUSE),
            }
        }
    }
}

/// The branch name of a full ref.
fn short(head: &str) -> String {
    head.strip_prefix("refs/heads/").unwrap_or(head).to_string()
}

/// `path` with links resolved, as far as it exists.
fn canonical(path: &Path) -> PathBuf {
    if let Ok(path) = fs::canonicalize(path) {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => canonical(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// Whether two paths name the same place. Case is ignored, as by the file systems of Windows and
/// macOS: the folder need not exist, so they can't be asked.
fn same_path(a: &Path, b: &Path) -> bool {
    let key = |path| canonical(path).to_string_lossy().to_lowercase();
    key(a) == key(b)
}
