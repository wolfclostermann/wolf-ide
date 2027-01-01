//! For tests: starting a program in each way that matters to ending it with its parent.

use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::{Child as Started, Command, Stdio};

/// How a program is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Child {
    /// Out of reach of the terminal closing: with a console of its own, or in another process
    /// group.
    Hidden,
    /// Without a console, as Claude Code starts its commands on Windows.
    #[cfg(windows)]
    Detached,
    /// Asking to be outside the job, as Git Bash does for what it starts.
    #[cfg(windows)]
    Breakaway,
    /// In a session of its own.
    #[cfg(unix)]
    Session,
    /// By a shell, in the background, as Claude Code's Bash tool does: Git Bash on Windows, a shell
    /// in a session of its own elsewhere.
    Shell,
}

impl Child {
    pub fn named(name: &str) -> Option<Child> {
        match name {
            "Hidden" => Some(Child::Hidden),
            #[cfg(windows)]
            "Detached" => Some(Child::Detached),
            #[cfg(windows)]
            "Breakaway" => Some(Child::Breakaway),
            #[cfg(unix)]
            "Session" => Some(Child::Session),
            "Shell" => Some(Child::Shell),
            _ => None,
        }
    }
}

/// `shell` starting `command` in the background and waiting for it.
fn through_shell(shell: &Path, command: &Command) -> Command {
    let mut through = Command::new(shell);
    through
        .args(["-c", "\"$@\" & wait", "shell"])
        .arg(command.get_program())
        .args(command.get_args())
        // So Git Bash passes on the arguments as they are.
        .env("MSYS_NO_PATHCONV", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => through.env(name, value),
            None => through.env_remove(name),
        };
    }
    through
}

/// Git's own, if it is installed: a `bash` on the path may be the one of WSL.
#[cfg(windows)]
pub fn git_bash() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let git = std::env::split_paths(&path).find(|dir| dir.join("git.exe").is_file())?;
    // In `cmd`, `bin` or `mingw64\bin`.
    let mut bash = git.ancestors().map(|dir| dir.join(r"bin\bash.exe"));
    bash.find(|bash| bash.is_file())
}

#[cfg(windows)]
pub fn start(mut command: Command, child: Child) -> Started {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, DETACHED_PROCESS,
    };
    let flags = match child {
        Child::Hidden => CREATE_NO_WINDOW,
        Child::Detached => DETACHED_PROCESS,
        Child::Breakaway => DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB,
        Child::Shell => {
            command = through_shell(&git_bash().unwrap(), &command);
            CREATE_NO_WINDOW
        }
    };
    command.creation_flags(flags).spawn().unwrap()
}

#[cfg(unix)]
pub fn start(mut command: Command, child: Child) -> Started {
    use std::os::unix::process::CommandExt;
    if child == Child::Shell {
        command = through_shell(Path::new("/bin/sh"), &command);
    }
    match child {
        Child::Hidden => {
            command.process_group(0);
        }
        // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
        Child::Session | Child::Shell => unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        },
    }
    command.spawn().unwrap()
}

/// Show a window of one pixel, far off the screen, that doesn't take the focus.
#[cfg(windows)]
pub fn show_a_window() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let null = std::ptr::null_mut();
    // SAFETY: the class is one of the system's, its name ends with a zero, and the rest is optional.
    let window = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP | WS_VISIBLE,
            -20000,
            -20000,
            1,
            1,
            null,
            null,
            null,
            std::ptr::null(),
        )
    };
    assert!(!window.is_null());
}
