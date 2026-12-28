//! Running a program in the background, away from `wi`'s terminal, for at most a given time
//! (SPEC §3.2 "Running git").
//!
//! - **No terminal:** on Windows the program gets its own hidden console, on Unix its own session,
//!   so neither it nor what it starts can prompt on `wi`'s terminal or write to it.
//! - **The time limit ends everything it started:** on Windows through a job object, on Unix
//!   through its process group.
//! - **`wi` quitting doesn't end it:** a worktree half checked out is worse than one finished late.

use std::io::{self, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long to go on reading after the program has ended. Something it left running (an SSH
/// connection kept open, say) may hold the pipes, so their end can't be waited for.
const DRAIN: Duration = Duration::from_millis(500);

/// The longest pause between two looks at whether the program has ended.
const MAX_PAUSE: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Run `command` to its end; `None` if it took longer than `limit` and was ended, with everything
/// it started. Blocks: not for the UI thread.
pub fn run(mut command: Command, limit: Duration) -> io::Result<Option<Finished>> {
    let start = Instant::now();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, tree) = tree::spawn(&mut command)?;
    let (done, drained) = mpsc::channel();
    let stdout = collect(child.stdout.take(), done.clone());
    let stderr = collect(child.stderr.take(), done);

    let mut pause = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let left = limit.saturating_sub(start.elapsed());
        if left.is_zero() {
            tree.kill(&mut child);
            child.wait()?;
            return Ok(None);
        }
        // Its pipes close as it ends, so this usually wakes up at once.
        if let Err(RecvTimeoutError::Disconnected) = drained.recv_timeout(pause.min(left)) {
            std::thread::sleep(Duration::from_millis(1));
        }
        pause = (pause * 2).min(MAX_PAUSE);
    };

    // Both readers drop their sender at the end of their pipe.
    let end = Instant::now() + DRAIN;
    while let Ok(()) | Err(RecvTimeoutError::Timeout) =
        drained.recv_timeout(end.saturating_duration_since(Instant::now()))
    {
        if Instant::now() >= end {
            break;
        }
    }
    let take = |out: Arc<Mutex<Vec<u8>>>| {
        std::mem::take(&mut *out.lock().unwrap_or_else(|e| e.into_inner()))
    };
    Ok(Some(Finished {
        status,
        stdout: take(stdout),
        stderr: take(stderr),
    }))
}

/// Read `pipe` to its end on a thread, which then drops `done`.
fn collect(
    pipe: Option<impl Read + Send + 'static>,
    done: mpsc::Sender<()>,
) -> Arc<Mutex<Vec<u8>>> {
    let out = Arc::new(Mutex::new(Vec::new()));
    let Some(mut pipe) = pipe else { return out };
    let sink = Arc::clone(&out);
    std::thread::spawn(move || {
        let _done = done;
        let mut buf = [0; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    out
}

#[cfg(windows)]
mod tree {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};

    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    /// The job the program and everything it starts are in. Closing the handle doesn't end them.
    pub struct Tree(OwnedHandle);

    /// The program is put in its job right after it was created, long before it has loaded and can
    /// start anything. (Creating it suspended would leave no gap at all, but if `wi` quits before
    /// resuming it, it stays suspended for ever. Creating it in the job needs an unstable std API.)
    pub fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
        let job = job()?;
        let child = command.creation_flags(CREATE_NO_WINDOW).spawn()?;
        // Fails if the program has ended already. Otherwise `kill` still ends the program itself.
        // SAFETY: both handles are open.
        unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
        Ok((child, Tree(job)))
    }

    impl Tree {
        pub fn kill(&self, child: &mut Child) {
            // SAFETY: the job handle is open.
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
            // In case it isn't in the job; harmless if it has ended.
            let _ = child.kill();
        }
    }

    fn job() -> io::Result<OwnedHandle> {
        // SAFETY: no attributes and no name are allowed; the handle is checked, then owned.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(OwnedHandle::from_raw_handle(job))
        }
    }
}

#[cfg(unix)]
mod tree {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::time::Duration;

    /// How long a program has to tidy up (git removes its lock files) before it is killed.
    const GRACE: Duration = Duration::from_millis(200);

    /// The process group the program leads, named by its pid.
    pub struct Tree(libc::pid_t);

    pub fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
        // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        let group = child.id() as libc::pid_t;
        Ok((child, Tree(group)))
    }

    impl Tree {
        /// The child hasn't been waited for yet, so its pid, and with it the group, can't have
        /// been given to anything else.
        pub fn kill(&self, _child: &mut Child) {
            // SAFETY: signals to the group this process started.
            unsafe { libc::kill(-self.0, libc::SIGTERM) };
            std::thread::sleep(GRACE);
            // SAFETY: as above.
            unsafe { libc::kill(-self.0, libc::SIGKILL) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::shell::command_line;

    fn command(line: &str) -> Command {
        let argv = command_line(line);
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        command
    }

    #[test]
    fn output_and_exit_code_are_collected() {
        let done = run(
            command("echo out&& echo err>&2&& exit 3"),
            Duration::from_secs(30),
        )
        .unwrap()
        .unwrap();
        assert_eq!(done.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&done.stdout).trim(), "out");
        assert_eq!(String::from_utf8_lossy(&done.stderr).trim(), "err");
    }

    #[test]
    fn a_missing_program_is_an_error() {
        let command = Command::new("wi-test-no-such-program");
        let error = run(command, Duration::from_secs(5)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
