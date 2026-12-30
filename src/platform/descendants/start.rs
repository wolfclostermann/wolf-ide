//! For tests: starting a program in each way that matters to ending it with its parent.

use std::process::{Child as Started, Command};

/// How a program is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Child {
    /// Out of reach of the terminal closing: with a console of its own, or in another process
    /// group.
    Hidden,
    /// Without a console, as Claude Code starts its commands on Windows.
    #[cfg(windows)]
    Detached,
    /// To outlive its parent: outside the job, or in a session of its own.
    Outside,
}

impl Child {
    pub fn named(name: &str) -> Option<Child> {
        match name {
            "Hidden" => Some(Child::Hidden),
            #[cfg(windows)]
            "Detached" => Some(Child::Detached),
            "Outside" => Some(Child::Outside),
            _ => None,
        }
    }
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
        Child::Outside => DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB,
    };
    command.creation_flags(flags).spawn().unwrap()
}

#[cfg(unix)]
pub fn start(mut command: Command, child: Child) -> Started {
    use std::os::unix::process::CommandExt;
    match child {
        Child::Hidden => {
            command.process_group(0);
        }
        // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
        Child::Outside => unsafe {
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
