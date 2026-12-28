//! Which `wi` has a task open (SPEC §3.4): each holds an OS lock on
//! `<data>/open/<task-id>.<instance-id>.lock` for as long as it does. The OS drops the lock with
//! the process, so a file that can be locked is left over from a crash, and is deleted.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use crate::tracker::is_usable_id;

/// The folder of the lock files, in the data folder.
pub const DIR: &str = "open";

/// How often to try for our own file, which only another instance looking at it, or our own last
/// lock on the task, can be holding, both for a moment.
const TRIES: u32 = 50;
const PAUSE: Duration = Duration::from_millis(10);

/// A task open in this instance. The file goes on drop.
#[derive(Debug)]
pub struct TaskLock {
    task: String,
    instance: Uuid,
    path: PathBuf,
    /// Holds the OS lock.
    _file: File,
}

impl TaskLock {
    /// Lock `task` for `instance`, whether or not another instance has it too: that is what
    /// [`TaskLock::elsewhere`] says. Locking comes first, so of two instances opening a task at
    /// once at least one sees the other.
    pub fn take(dir: &Path, task: &str, instance: Uuid) -> Result<TaskLock> {
        if !is_usable_id(task) {
            bail!("{task:?} is no task id");
        }
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!("{task}.{instance}.lock"));
        let locking = || format!("locking {}", path.display());
        for _ in 0..TRIES {
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .with_context(locking)?;
            match file.try_lock() {
                // Before it was locked, another instance may have taken it for a leftover and
                // deleted it. It does that with the file locked, so not after this.
                Ok(()) if path.exists() => {
                    return Ok(TaskLock {
                        task: task.to_string(),
                        instance,
                        path,
                        _file: file,
                    });
                }
                Ok(()) | Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => return Err(e).with_context(locking),
            }
            drop(file);
            std::thread::sleep(PAUSE);
        }
        bail!("{} is in use", path.display())
    }

    /// Whether another instance has the task open. Deletes the files that crashed ones left, for
    /// any task.
    pub fn elsewhere(&self) -> Result<bool> {
        let dir = self.path.parent().unwrap_or(Path::new(""));
        let mut found = false;
        for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
            let name = entry.file_name();
            let Some((task, instance)) = name.to_str().and_then(parse_name) else {
                continue;
            };
            if instance == self.instance || !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            // Ids that differ only in case are the same (SPEC §3.1).
            let ours = task.eq_ignore_ascii_case(&self.task);
            match is_held(&entry.path()) {
                Ok(held) => found |= held && ours,
                Err(e) if ours => {
                    return Err(e).with_context(|| format!("reading {}", entry.path().display()));
                }
                Err(_) => {}
            }
        }
        Ok(found)
    }
}

impl Drop for TaskLock {
    fn drop(&mut self) {
        // While still locked, so that this can't be a file made since.
        let _ = fs::remove_file(&self.path);
    }
}

/// The task and instance a lock file is named after; `None` if it isn't one.
fn parse_name(name: &str) -> Option<(&str, Uuid)> {
    let (task, instance) = name.strip_suffix(".lock")?.split_once('.')?;
    let id = Uuid::parse_str(instance).ok()?;
    (is_usable_id(task) && id.to_string() == instance).then_some((task, id))
}

/// Whether a running instance holds the lock file at `path`. If none does it is deleted.
fn is_held(path: &Path) -> io::Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    // Shared, so that two instances looking at once don't take each other for the owner.
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = fs::remove_file(path);
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::Instant;

    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Temp {
            let dir = std::env::temp_dir().join(format!("wi-test-lock-{}", Uuid::new_v4()));
            Temp(dir)
        }

        fn names(&self) -> Vec<String> {
            let entries = fs::read_dir(&self.0).unwrap().flatten();
            let mut names: Vec<_> = entries
                .map(|e| e.file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn two_instances_see_each_other_until_one_lets_go() {
        let temp = Temp::new();
        let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
        let a = TaskLock::take(&temp.0, "k3f9x2", one).unwrap();
        assert!(!a.elsewhere().unwrap());
        assert_eq!(temp.names(), [format!("k3f9x2.{one}.lock")]);

        let other_task = TaskLock::take(&temp.0, "other", two).unwrap();
        assert!(!other_task.elsewhere().unwrap());
        let b = TaskLock::take(&temp.0, "K3F9X2", two).unwrap();
        assert!(a.elsewhere().unwrap() && b.elsewhere().unwrap());
        drop(a);
        assert!(!b.elsewhere().unwrap());
        drop((b, other_task));
        assert_eq!(temp.names(), [""; 0]);
    }

    #[test]
    fn only_leftover_lock_files_are_deleted() {
        let temp = Temp::new();
        let lock = TaskLock::take(&temp.0, "k3f9x2", Uuid::new_v4()).unwrap();
        let id = Uuid::new_v4();
        let stay = [
            "notes.lock".to_string(),
            format!("{id}.lock"),
            format!("a.{id}.lock.txt"),
            format!("a.b.{id}.lock"),
            format!("-a.{id}.lock"),
            format!("a.{}.lock", id.simple()),
        ];
        for name in &stay {
            fs::write(temp.0.join(name), "").unwrap();
        }
        let folder = temp.0.join(format!("a.{}.lock", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        for task in ["k3f9x2", "gone"] {
            fs::write(temp.0.join(format!("{task}.{id}.lock")), "").unwrap();
        }
        assert!(!lock.elsewhere().unwrap());
        assert_eq!(temp.names().len(), 1 + stay.len() + 1, "{:?}", temp.names());
        assert!(stay.iter().all(|name| temp.0.join(name).exists()));
        assert!(folder.exists());
    }

    /// As when a task is closed and opened again at once: its old lock goes only once Claude is
    /// gone.
    #[test]
    fn taking_a_lock_again_waits_for_the_old_one() {
        let temp = Temp::new();
        let id = Uuid::new_v4();
        let old = TaskLock::take(&temp.0, "a", id).unwrap();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(old);
        });
        let new = TaskLock::take(&temp.0, "a", id).unwrap();
        thread.join().unwrap();
        assert_eq!(temp.names(), [format!("a.{id}.lock")]);
        assert!(!new.elsewhere().unwrap());
    }

    /// Instances looking at each other all the time never delete a lock that is held.
    #[test]
    fn a_lock_being_taken_is_not_mistaken_for_a_leftover() {
        let temp = Temp::new();
        std::thread::scope(|scope| {
            for task in ["a", "b", "c", "d"] {
                scope.spawn(|| {
                    for _ in 0..50 {
                        let lock = TaskLock::take(&temp.0, task, Uuid::new_v4()).unwrap();
                        assert!(!lock.elsewhere().unwrap());
                        assert!(lock.path.exists());
                    }
                });
            }
        });
        assert_eq!(temp.names(), [""; 0]);
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_an_error() {
        let temp = Temp::new();
        fs::write(&temp.0, "a file").unwrap();
        assert!(TaskLock::take(&temp.0, "a", Uuid::new_v4()).is_err());
        assert!(TaskLock::take(Path::new("x"), "../a", Uuid::new_v4()).is_err());
        fs::remove_file(&temp.0).unwrap();
    }

    const HOLD_IN: &str = "WI_TEST_HOLD_LOCK_IN";

    /// Not a test of its own: the other process of the next one.
    #[test]
    fn hold_a_lock_for_another_process() {
        let Some(dir) = std::env::var_os(HOLD_IN) else {
            return;
        };
        let _lock = TaskLock::take(Path::new(&dir), "k3f9x2", Uuid::new_v4()).unwrap();
        fs::write(Path::new(&dir).join("ready"), "").unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn another_process_holds_its_lock_until_it_is_killed() {
        let temp = Temp::new();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "task_lock::tests::hold_a_lock_for_another_process",
                "--exact",
            ])
            .env(HOLD_IN, &temp.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ready = temp.0.join("ready");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let started = ready.exists();
        let lock = TaskLock::take(&temp.0, "k3f9x2", Uuid::new_v4());
        let seen = lock.as_ref().map(|l| l.elsewhere());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(started, "the other process didn't start");
        assert!(seen.unwrap().unwrap(), "its lock is seen");
        fs::remove_file(&ready).unwrap();
        assert_eq!(temp.names().len(), 2, "killed, so its file stays");
        assert!(!lock.unwrap().elsewhere().unwrap());
        assert_eq!(temp.names(), [""; 0]);
    }
}
