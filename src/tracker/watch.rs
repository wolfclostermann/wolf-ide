//! Polling the tracker off the UI thread: a poll takes tens of milliseconds with a few hundred
//! tasks (SPEC §3.1). One thread owns the [`Tracker`] and sends the projects when they change.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::{Project, Tracker};

/// How long between polls (SPEC §3.4).
pub const INTERVAL: Duration = Duration::from_secs(2);

/// The thread polling one tracker folder.
pub struct Watch {
    updates: Receiver<Vec<Project>>,
    /// Dropped to stop the thread.
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

impl Watch {
    /// Poll `dir` at once and then every `interval`. The folder need not exist, and isn't made.
    pub fn spawn(dir: PathBuf, interval: Duration) -> io::Result<Watch> {
        let (send, updates) = mpsc::channel();
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("tracker".to_string())
            .spawn(move || {
                let mut tracker = Tracker::new(dir);
                loop {
                    if tracker.poll() && send.send(tracker.projects().to_vec()).is_err() {
                        return;
                    }
                    if stopped.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
                        return;
                    }
                }
            })?;
        Ok(Watch {
            updates,
            stop,
            thread,
        })
    }

    /// The projects as of the latest change not yet taken.
    pub fn take(&self) -> Option<Vec<Project>> {
        self.updates.try_iter().last()
    }

    /// Stop polling. The handle finishes once a poll under way is done, so that no file is left
    /// half written.
    pub fn stop(self) -> JoinHandle<()> {
        drop(self.stop);
        self.thread
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::super::TempDir;
    use super::*;

    fn next(watch: &Watch) -> Vec<Project> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(projects) = watch.take() {
                return projects;
            }
            assert!(Instant::now() < deadline, "no update");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn changes_are_sent_and_a_missing_folder_is_not_made() {
        let temp = TempDir::new();
        let dir = temp.0.join("tracker");
        let watch = Watch::spawn(dir.clone(), Duration::from_millis(20)).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(watch.take().is_none(), "nothing to say");
        assert!(!dir.exists(), "polling made the folder");

        let project = dir.join("projects").join("one");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("PROJECT.md"), "---\nid: p1\n---\n# One\n").unwrap();
        // The file may be seen half written.
        while next(&watch).first().is_none_or(|p| p.doc.title != "One") {}
        watch.stop().join().unwrap();
    }
}
