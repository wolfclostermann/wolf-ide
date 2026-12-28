//! Finding git repos for the new-task form (SPEC §4.4 "New-task form"), on threads of their own:
//! a walk of `projects_root`, and the check of a path typed by hand.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

/// Folders that are big and hold no checkouts of one's own. Folders starting with `.` are skipped
/// too.
const SKIPPED: [&str; 4] = ["target", "node_modules", "venv", "__pycache__"];

/// A walk under way. Dropping it stops the walk.
pub struct Scan {
    found: Receiver<PathBuf>,
    stop: Arc<AtomicBool>,
}

impl Scan {
    /// Look for repos in the folders up to `depth` levels below `root`. `root` itself isn't
    /// offered.
    pub fn spawn(root: PathBuf, depth: usize) -> io::Result<Scan> {
        let (send, found) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::Builder::new()
            .name("repo-scan".to_string())
            .spawn(move || walk(&root, depth, &stopped, &send))?;
        Ok(Scan { found, stop })
    }

    /// The repos found since the last call, and whether the walk is over.
    pub fn poll(&self) -> (Vec<PathBuf>, bool) {
        let mut found = Vec::new();
        loop {
            match self.found.try_recv() {
                Ok(path) => found.push(path),
                Err(TryRecvError::Empty) => return (found, false),
                Err(TryRecvError::Disconnected) => return (found, true),
            }
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn walk(dir: &Path, depth: usize, stop: &AtomicBool, found: &Sender<PathBuf>) {
    if depth == 0 || stop.load(Ordering::Relaxed) {
        return;
    }
    // A folder that can't be listed has nothing to offer.
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    // Links and junctions are not directories here, so they aren't followed.
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && !SKIPPED.iter().any(|s| name.eq_ignore_ascii_case(s))
        })
        .map(|e| e.path())
        .collect();
    folders.sort();
    for folder in folders {
        // A `.git` file is a linked worktree or a submodule: no main checkout to offer, and
        // nothing below it to look for.
        match fs::symlink_metadata(folder.join(".git")) {
            Ok(git) if git.is_dir() => {
                if found.send(folder).is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(_) => walk(&folder, depth - 1, stop, found),
        }
    }
}

/// Whether `path` is the top folder of a git repo, told on the channel returned.
pub fn check(path: PathBuf) -> Receiver<Result<PathBuf, String>> {
    let (send, answer) = mpsc::channel();
    // If no thread can be had, `send` is dropped and the channel closes.
    let _ = thread::Builder::new()
        .name("repo-check".to_string())
        .spawn(move || {
            let shown = path.display();
            let result = if !path.is_dir() {
                Err(format!("{shown} is not a folder"))
            } else if !path.join(".git").exists() {
                Err(format!("{shown} is not the top folder of a git repo"))
            } else {
                Ok(path)
            };
            let _ = send.send(result);
        });
    answer
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use uuid::Uuid;

    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Temp {
            let dir = std::env::temp_dir().join(format!("wi-test-scan-{}", Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }

        fn dir(&self, path: &str) -> PathBuf {
            let path = path.split('/').fold(self.0.clone(), |p, part| p.join(part));
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn all(scan: Scan) -> Vec<PathBuf> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut found = Vec::new();
        loop {
            let (more, done) = scan.poll();
            found.extend(more);
            if done {
                return found;
            }
            assert!(Instant::now() < deadline, "the scan didn't end");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    fn link_folder(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A junction: unlike a symbolic link, it needs no special rights.
    #[cfg(windows)]
    fn link_folder(target: &Path, link: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn repos_are_found_to_the_depth_and_not_inside_each_other_heavy_folders_or_links() {
        let tmp = Temp::new();
        tmp.dir("root/one/.git");
        tmp.dir("root/one/nested/.git");
        tmp.dir("root/group/two/.git");
        tmp.dir("root/group/more/deep/.git");
        tmp.dir("root/target/built/.git");
        tmp.dir("root/node_modules/dep/.git");
        tmp.dir("root/.hidden/x/.git");
        let worktree = tmp.dir("root/worktree");
        fs::write(worktree.join(".git"), "gitdir: elsewhere").unwrap();
        tmp.dir("outside/linked/.git");
        let root = tmp.dir("root");
        link_folder(&tmp.0.join("outside"), &root.join("link"));

        let found = all(Scan::spawn(root.clone(), 2).unwrap());
        assert_eq!(found, [root.join("group").join("two"), root.join("one")]);
        let found = all(Scan::spawn(root.clone(), 3).unwrap());
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(all(Scan::spawn(root.clone(), 0).unwrap()).is_empty());
        assert!(all(Scan::spawn(tmp.0.join("nowhere"), 3).unwrap()).is_empty());
    }

    #[test]
    fn a_typed_path_must_be_the_top_of_a_repo() {
        let tmp = Temp::new();
        let repo = tmp.dir("repo");
        tmp.dir("repo/.git");
        let inside = tmp.dir("repo/src");
        let answer = |p: &Path| {
            check(p.to_path_buf())
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
        };
        assert_eq!(answer(&repo), Ok(repo.clone()));
        assert!(answer(&inside).unwrap_err().contains("top folder"));
        assert!(
            answer(&tmp.0.join("no"))
                .unwrap_err()
                .contains("not a folder")
        );
    }
}
