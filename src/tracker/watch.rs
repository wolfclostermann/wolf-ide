//! The tracker's thread: polling it takes tens of milliseconds with a few hundred tasks (SPEC
//! §3.1) and writing to it can be slow, so both happen off the UI thread. One thread owns the
//! [`Tracker`], sends the projects when they change, and creates what it is asked to.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{Failed, NewTask, Project, Saved, Tracker, save};

/// How long between polls (SPEC §3.4).
pub const INTERVAL: Duration = Duration::from_secs(2);

/// What [`Watch::create`] answers with.
pub type Reply = Result<Saved, Failed>;

/// The thread owning one tracker folder.
pub struct Watch {
    updates: Receiver<Vec<Project>>,
    /// Dropped to stop the thread.
    requests: Sender<(NewTask, Sender<Reply>)>,
    thread: JoinHandle<()>,
}

impl Watch {
    /// Poll `dir` at once and then every `interval`. The folder need not exist, and is only made
    /// by [`Watch::create`].
    pub fn spawn(dir: PathBuf, interval: Duration) -> io::Result<Watch> {
        let (send, updates) = mpsc::channel();
        let (requests, asked) = mpsc::channel::<(NewTask, Sender<Reply>)>();
        let thread = thread::Builder::new()
            .name("tracker".to_string())
            .spawn(move || {
                let mut tracker = Tracker::new(dir);
                let mut due = Instant::now();
                loop {
                    if Instant::now() >= due {
                        if tracker.poll() && send.send(tracker.projects().to_vec()).is_err() {
                            return;
                        }
                        due = Instant::now() + interval;
                    }
                    match asked.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Ok((new, reply)) => {
                            let result = save(&mut tracker, &new);
                            // Before the reply, so that whoever gets that finds them here.
                            if send.send(tracker.projects().to_vec()).is_err() {
                                return;
                            }
                            let _ = reply.send(result);
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            })?;
        Ok(Watch {
            updates,
            requests,
            thread,
        })
    }

    /// The projects as of the latest change not yet taken.
    pub fn take(&self) -> Option<Vec<Project>> {
        self.updates.try_iter().last()
    }

    /// Create a task; the answer comes on the channel returned, which closes without one if the
    /// thread has died.
    pub fn create(&self, new: NewTask) -> Receiver<Reply> {
        let (reply, answer) = mpsc::channel();
        // If the thread is gone, `reply` is dropped with the request.
        let _ = self.requests.send((new, reply));
        answer
    }

    /// Stop polling. The handle finishes once what is under way or asked for is done, so that no
    /// file is left half written.
    pub fn stop(self) -> JoinHandle<()> {
        drop(self.requests);
        self.thread
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::{Target, TempDir};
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

    #[test]
    fn a_task_is_created_on_request_and_the_projects_are_there_with_the_reply() {
        let temp = TempDir::new();
        let watch = Watch::spawn(temp.0.join("tracker"), Duration::from_secs(3600)).unwrap();
        let reply = watch.create(NewTask {
            project: Target::New {
                title: "Pond".into(),
                repos: Vec::new(),
            },
            title: "Dig".into(),
            summary: String::new(),
            repos: Vec::new(),
        });
        let saved = reply
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        let projects = watch.take().expect("sent before the reply");
        assert_eq!(
            projects[0].tasks[0].doc.id.as_deref(),
            Some(saved.task_id.as_str())
        );
        watch.stop().join().unwrap();
    }
}
