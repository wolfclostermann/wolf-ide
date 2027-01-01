//! Ending what a pane's program started, with this test program itself as the program and as what
//! that starts. Each process holds a lock on a file of its own, which the OS drops when the process
//! ends, however it does.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::{Size, Term};
use crate::platform::descendants::start::{self, Child};

const DIR: &str = "WI_TEST_TREE_DIR";
/// How the program is to start the other, or what the other is.
const ROLE: &str = "WI_TEST_TREE_ROLE";
const CHILD: &str = "child";
/// A child with a window on the screen.
const WINDOW: &str = "child with a window";

/// A folder for the lock files of one pane's processes.
pub struct Tree(PathBuf);

impl Tree {
    pub fn new() -> Tree {
        let dir = std::env::temp_dir().join(format!("wi-test-tree-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Tree(dir)
    }

    /// Start a program on a PTY that starts another as `role` says, and wait until both run.
    fn spawn_as(&self, role: &str, size: Size) -> Term {
        let exe = std::env::current_exe().unwrap().display().to_string();
        let name = "term::tree_tests::be_a_program_in_a_tree";
        let command = [&exe, name, "--exact"].map(str::to_string);
        let env = [(DIR, self.0.to_str().unwrap()), (ROLE, role)];
        let term = Term::spawn(&self.0, &command, &env, size, 100).unwrap();
        self.wait("both to run", || {
            self.0.join("ready").exists() && self.running("program") && self.running("child")
        });
        term
    }

    pub fn spawn(&self, child: Child, size: Size) -> Term {
        self.spawn_as(&format!("{child:?}"), size)
    }

    /// Whether the `program` or its `child` runs.
    pub fn running(&self, which: &str) -> bool {
        is_locked(&self.0.join(which))
    }

    /// Have the program end by itself, and leave its child.
    pub fn end_program(&self) {
        fs::write(self.0.join("stop program"), "").unwrap();
        self.wait("the program to end", || !self.running("program"));
    }

    /// Whether `which` has ended. The OS may take a moment to drop a lock.
    pub fn ended(&self, which: &str) -> bool {
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.running(which) {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    pub fn wait(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Tree {
    /// Ends what is left, which looks for this file.
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("stop"), "");
        let deadline = Instant::now() + Duration::from_secs(10);
        while (self.running("program") || self.running("child")) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        while fs::remove_dir_all(&self.0).is_err() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn is_locked(path: &Path) -> bool {
    File::open(path).is_ok_and(|file| file.try_lock_shared().is_err())
}

/// Not a test of its own: the processes of the others.
#[test]
fn be_a_program_in_a_tree() {
    let (Some(dir), Ok(role)) = (std::env::var_os(DIR), std::env::var(ROLE)) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let is_child = role == CHILD || role == WINDOW;
    let own = File::create(dir.join(if is_child { "child" } else { "program" })).unwrap();
    own.lock().unwrap();
    #[cfg(windows)]
    if role == WINDOW {
        start::show_a_window();
    }
    let mut child = None;
    if is_child {
        fs::write(dir.join("ready"), "").unwrap();
    } else {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(std::env::args_os().skip(1))
            .env(ROLE, if role == WINDOW_START { WINDOW } else { CHILD })
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let how = Child::named(&role).unwrap_or(Child::Hidden);
        child = Some(start::start(command, how));
    }
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end && !dir.join("stop").exists() {
        if !is_child && dir.join("stop program").exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(mut child) = child {
        let _ = child.wait();
    }
}

/// The role of a program whose child shows a window.
const WINDOW_START: &str = "Window";

const SIZE: Size = Size { rows: 10, cols: 60 };

fn close(term: Term, until_gone: impl Send + 'static) {
    let start = Instant::now();
    term.close(until_gone).unwrap().join().unwrap();
    let took = start.elapsed();
    assert!(took < Duration::from_secs(2), "{took:?}");
}

/// Whether the child of a program that is closed runs on afterwards.
fn outlives(role: &str) -> bool {
    let tree = Tree::new();
    let term = tree.spawn_as(role, SIZE);
    close(term, ());
    assert!(tree.ended("program"));
    !tree.ended("child")
}

#[test]
fn what_the_program_started_ends_with_it() {
    assert!(!outlives("Hidden"));
    #[cfg(windows)]
    assert!(!outlives("Detached"));
}

/// It can be started, and is ended nonetheless.
#[cfg(windows)]
#[test]
fn what_breaks_away_from_its_job_ends_too() {
    assert!(!outlives("Breakaway"));
}

#[test]
fn what_a_shell_started_in_the_background_ends_too() {
    #[cfg(windows)]
    if start::git_bash().is_none() {
        println!("skipped: Git Bash isn't installed");
        return;
    }
    assert!(!outlives("Shell"));
}

#[cfg(unix)]
#[test]
fn what_made_a_session_of_its_own_stays() {
    assert!(outlives("Session"));
}

/// Like the browser opened by following a link.
#[cfg(windows)]
#[test]
fn a_program_with_a_window_stays() {
    assert!(outlives(WINDOW_START));
}

#[test]
fn what_an_exited_program_left_ends_on_closing() {
    let tree = Tree::new();
    let mut term = tree.spawn(Child::Hidden, SIZE);
    tree.end_program();
    while term.exit_code().is_none() {
        std::thread::sleep(Duration::from_millis(10));
        term.poll_exit();
    }
    assert!(tree.running("child"));
    close(term, ());
    assert!(tree.ended("child"));
}

/// A task's lock is let go of once its program is gone, not before.
#[test]
fn until_gone_is_dropped_after_the_program() {
    struct Gone(Arc<Tree>, mpsc::Sender<bool>);
    impl Drop for Gone {
        fn drop(&mut self) {
            self.1.send(self.0.ended("program")).unwrap();
        }
    }
    let tree = Arc::new(Tree::new());
    let term = tree.spawn(Child::Hidden, SIZE);
    let (sender, ended) = mpsc::channel();
    close(term, Gone(tree.clone(), sender));
    assert!(ended.recv().unwrap());
}
