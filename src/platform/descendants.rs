//! Ending a pane's program together with what it started (SPEC §4.2 "Ending what a program started").
//!
//! What was started to outlive the program is left alone, going by what each platform has for that:
//!
//! - **Windows:** a job object. What a service started (such as WMI, by which Claude Code starts its
//!   background service) isn't in it. Asking to be outside it (`CREATE_BREAKAWAY_FROM_JOB`) is not
//!   enough: Git Bash asks that for everything it starts. A program with a window on the screen stays
//!   as well, with what it started: closing a terminal doesn't close the browser that was opened from
//!   it either.
//! - **Unix:** the session that the program leads, and those of the shells it started in sessions of
//!   their own, which is how Claude Code runs its commands. Any other program that made a session of
//!   its own (`setsid`), or was started by a service (`open`), isn't in them.
//!
//! `wi` crashing ends nothing here. The terminal goes with it, as it always did.

use portable_pty::Child;

#[allow(unused_imports)] // keyprobe has no panes.
pub use os::Descendants;

#[cfg(windows)]
mod os {
    use std::collections::{HashMap, HashSet};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{HWND, INVALID_HANDLE_VALUE, LPARAM};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows_sys::core::BOOL;

    use super::Child;
    use crate::platform::job::Job;

    /// How often to look again for processes that were being started while the others ended.
    const ROUNDS: u32 = 20;
    const PAUSE: Duration = Duration::from_millis(10);

    /// `None` if there is no job: then only the program itself is ended.
    pub struct Descendants(Option<Job>);

    impl Descendants {
        /// Of `child`, which was started just now: what it started before this isn't found.
        ///
        /// In a job that doesn't allow breaking away, a program that asks for it isn't started at
        /// all. So there is a second job within the one that counts, and that is the one a program
        /// breaks away from: it stays in the outer one.
        pub fn of(child: &dyn Child) -> Descendants {
            let job = || {
                let process = child.as_raw_handle()?;
                let job = Job::new().ok()?;
                job.assign(process).ok()?;
                // Its handle isn't needed any more: it lasts as long as a process is in it.
                let inner = Job::new().and_then(|inner| {
                    inner.allow_breakaway()?;
                    inner.assign(process)
                });
                if inner.is_err() {
                    // Rather a program that outlives this one than one that can't be started.
                    let _ = job.allow_breakaway();
                }
                Some(job)
            };
            Descendants(job())
        }

        /// End `child` and what it started, and drop `until_gone` once `child` is gone. Blocks for
        /// a moment.
        pub fn end(self, child: &mut dyn Child, until_gone: impl Send) {
            let program = child.process_id();
            if let Some(job) = &self.0 {
                end_round(job, program);
            }
            // In case it isn't in the job; harmless if it has ended.
            let _ = child.kill();
            let _ = child.wait();
            drop(until_gone);
            let Some(job) = &self.0 else { return };
            for _ in 0..ROUNDS {
                if !end_round(job, program) {
                    return;
                }
                std::thread::sleep(PAUSE);
            }
        }
    }

    /// End what is in the job, apart from what stays; whether there was anything to end.
    fn end_round(job: &Job, program: Option<u32>) -> bool {
        let Ok(pids) = job.pids() else {
            job.terminate();
            return false;
        };
        let stay = staying(&pids, program);
        if stay.is_empty() {
            // All at once, so none of them can start another meanwhile.
            job.terminate();
            return !pids.is_empty();
        }
        let ending: Vec<u32> = pids.into_iter().filter(|p| !stay.contains(p)).collect();
        for &pid in &ending {
            job.terminate_one(pid);
        }
        !ending.is_empty()
    }

    /// Which of `pids` stay: those with a window on the screen and what those started, but never
    /// the pane's own `program`.
    fn staying(pids: &[u32], program: Option<u32>) -> HashSet<u32> {
        let windows = with_windows();
        let has_window = |pid: &&u32| windows.contains(pid) && Some(**pid) != program;
        let mut stay: HashSet<u32> = pids.iter().filter(has_window).copied().collect();
        if stay.is_empty() {
            return stay;
        }
        let parents = parents();
        loop {
            let started = |pid: &&u32| {
                Some(**pid) != program
                    && !stay.contains(pid)
                    && parents.get(pid).is_some_and(|p| stay.contains(p))
            };
            let more: Vec<u32> = pids.iter().filter(started).copied().collect();
            if more.is_empty() {
                return stay;
            }
            stay.extend(more);
        }
    }

    /// The processes with a visible window.
    fn with_windows() -> HashSet<u32> {
        unsafe extern "system" fn add(window: HWND, found: LPARAM) -> BOOL {
            // SAFETY: `found` is the set below, which outlives the call; the window may have gone,
            // which these calls allow.
            unsafe {
                if IsWindowVisible(window) != 0 && !is_pseudo_console(window) {
                    let mut pid = 0;
                    GetWindowThreadProcessId(window, &mut pid);
                    (*(found as *mut HashSet<u32>)).insert(pid);
                }
            }
            1
        }
        let mut found = HashSet::new();
        // SAFETY: the callback only runs during the call.
        unsafe { EnumWindows(Some(add), (&raw mut found) as LPARAM) };
        found
    }

    /// Whether it is the stand-in window of a console without one, which counts as a pane's
    /// program's.
    fn is_pseudo_console(window: HWND) -> bool {
        let mut name = [0u16; 64];
        // SAFETY: the length given is the buffer's.
        let len = unsafe { GetClassNameW(window, name.as_mut_ptr(), name.len() as i32) };
        let len = usize::try_from(len).unwrap_or(0);
        String::from_utf16_lossy(&name[..len]) == "PseudoConsoleWindow"
    }

    /// The parent of each process.
    fn parents() -> HashMap<u32, u32> {
        let mut parents = HashMap::new();
        // SAFETY: the handle is checked, then owned; the entry has its size set.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return parents;
            }
            let snapshot = OwnedHandle::from_raw_handle(snapshot);
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
            while more != 0 {
                parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
            }
        }
        parents
    }
}

#[cfg(unix)]
mod os {
    use std::collections::HashMap;
    use std::io;
    use std::time::{Duration, Instant};

    use super::Child;

    /// How long programs have to tidy up after SIGHUP before they are killed. Claude Code begins
    /// with ending its own commands then, but may not be done in time.
    const GRACE: Duration = Duration::from_millis(250);
    const PAUSE: Duration = Duration::from_millis(10);
    /// How often to look again for processes that were being started while the others were killed.
    const ROUNDS: u32 = 20;

    /// The session that the program leads (portable-pty calls `setsid`), named by its pid.
    pub struct Descendants(Option<libc::pid_t>);

    impl Descendants {
        /// Of `child`, which was started on a PTY.
        pub fn of(child: &dyn Child) -> Descendants {
            let leader = child.process_id().and_then(|pid| pid.try_into().ok());
            Descendants(leader.filter(|&pid| pid > 1))
        }

        /// End `child` and what it started, and drop `until_gone` once `child` is gone. Blocks for
        /// as long as they take, [`GRACE`] and a moment at most.
        pub fn end(self, child: &mut dyn Child, until_gone: impl Send) {
            let Some(leader) = self.0 else {
                let _ = child.kill();
                let _ = child.wait();
                return;
            };
            let gone = |child: &mut dyn Child| matches!(child.try_wait(), Ok(Some(_)));
            // Once the program has been waited for, its pid is free for others, but not while its
            // session has anyone in it. So if there is a process with that pid now, the session has
            // ended, and one of that name is somebody else's.
            let ended = gone(child);
            // Now, as a process whose parent has ended can't be traced back to it.
            let mut sessions = match ended {
                true => Vec::new(),
                false => sessions_of_shells(leader),
            };
            if !(ended && exists(leader)) {
                sessions.push(leader);
            }
            let members = || members(&sessions);
            signal(&members(), libc::SIGHUP);
            let deadline = Instant::now() + GRACE;
            while !(gone(child) && members().is_empty()) && Instant::now() < deadline {
                std::thread::sleep(PAUSE);
            }
            signal(&members(), libc::SIGKILL);
            if !gone(child) {
                // Not waited for yet, so the pid is still its.
                signal(&[leader], libc::SIGKILL);
            }
            let _ = child.wait();
            drop(until_gone);
            for _ in 0..ROUNDS {
                let left = members();
                if left.is_empty() {
                    return;
                }
                signal(&left, libc::SIGKILL);
                std::thread::sleep(PAUSE);
            }
        }
    }

    fn signal(pids: &[libc::pid_t], signal: libc::c_int) {
        for &pid in pids.iter().filter(|&&pid| pid > 1) {
            // SAFETY: a plain system call. The pid was in the program's session just now.
            unsafe { libc::kill(pid, signal) };
        }
    }

    fn exists(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks.
        let found = unsafe { libc::kill(pid, 0) } == 0;
        found || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    /// The processes in these sessions, each named by the pid of the one that leads or led it.
    fn members(sessions: &[libc::pid_t]) -> Vec<libc::pid_t> {
        let mut pids = all_pids();
        pids.retain(|&pid| pid > 1 && sessions.contains(&session(pid)));
        pids
    }

    /// The session `pid` is in, or -1.
    fn session(pid: libc::pid_t) -> libc::pid_t {
        // SAFETY: a plain system call, which fails for a pid that has gone.
        unsafe { libc::getsid(pid) }
    }

    /// The sessions of their own that the program's shells lead, and those of what such a shell
    /// started. Claude Code runs each of its commands like that. Something else in a session of its
    /// own is left alone: an editor, or Claude Code's background service.
    fn sessions_of_shells(program: libc::pid_t) -> Vec<libc::pid_t> {
        let processes: HashMap<libc::pid_t, Process> = all_pids()
            .into_iter()
            .filter(|&pid| pid > 1)
            .filter_map(|pid| Some((pid, process(pid)?)))
            .collect();
        // Each with whether it is a shell in a session of its own, or comes from one.
        let mut found = vec![(program, false)];
        let mut next = 0;
        while let Some(&(parent, of_shell)) = found.get(next) {
            next += 1;
            for (&pid, process) in processes.iter().filter(|(_, p)| p.parent == parent) {
                let leads = session(pid) == pid;
                let of_shell = of_shell || (leads && is_shell(&process.name));
                // The list only grows by what isn't in it, so changing parents can't make it go on.
                if (of_shell || !leads) && !found.iter().any(|&(known, _)| known == pid) {
                    found.push((pid, of_shell));
                }
            }
        }
        let of_shells = found.iter().filter(|(_, of_shell)| *of_shell);
        let mut sessions: Vec<_> = of_shells.map(|&(pid, _)| session(pid)).collect();
        sessions.retain(|&session| session > 1);
        sessions.sort_unstable();
        sessions.dedup();
        sessions
    }

    struct Process {
        parent: libc::pid_t,
        /// The file name of the program, possibly cut off.
        name: String,
    }

    fn is_shell(name: &str) -> bool {
        ["sh", "bash", "zsh", "dash", "ksh", "fish"].contains(&name)
    }

    /// `None` if it has gone, or is another user's.
    #[cfg(target_vendor = "apple")]
    fn process(pid: libc::pid_t) -> Option<Process> {
        // SAFETY: all zeroes is a valid value of this struct of numbers.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of_val(&info) as libc::c_int;
        // SAFETY: the size given is the buffer's, which is what this flavour fills in.
        let filled = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        if filled != size {
            return None;
        }
        let name = info.pbi_comm.iter().map(|&c| c as u8);
        let name: Vec<u8> = name.take_while(|&c| c != 0).collect();
        Some(Process {
            parent: info.pbi_ppid.try_into().ok()?,
            name: String::from_utf8_lossy(&name).into_owned(),
        })
    }

    /// `None` if it has gone.
    #[cfg(not(target_vendor = "apple"))]
    fn process(pid: libc::pid_t) -> Option<Process> {
        // `pid (name) state parent …`, where the name can hold anything.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (start, rest) = stat.rsplit_once(')')?;
        Some(Process {
            parent: rest.split_whitespace().nth(1)?.parse().ok()?,
            name: start.split_once('(')?.1.to_string(),
        })
    }

    #[cfg(target_vendor = "apple")]
    fn all_pids() -> Vec<libc::pid_t> {
        // SAFETY: without a buffer it says how many there are.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        // Some more, as they may be increasing.
        let room = usize::try_from(count).unwrap_or(0) + 256;
        let mut pids: Vec<libc::pid_t> = vec![0; room];
        // SAFETY: the size given is the buffer's.
        let count = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                size_of_val(&pids[..]) as libc::c_int,
            )
        };
        pids.truncate(usize::try_from(count).unwrap_or(0));
        pids
    }

    #[cfg(not(target_vendor = "apple"))]
    fn all_pids() -> Vec<libc::pid_t> {
        let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        entries
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect()
    }
}

#[cfg(test)]
#[allow(dead_code)] // keyprobe's tests have no panes.
pub mod start;
