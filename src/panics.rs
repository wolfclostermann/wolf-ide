//! Panics (SPEC §2.1 "Panics"). One on the main thread ends `wi`: the terminal is put back, then
//! the message prints as usual. One on another thread (a pane's PTY reader, say) leaves the UI
//! running, so the terminal must stay as it is and nothing may be printed over it: the message is
//! kept, the UI shows a notice, and it is printed once the terminal is back.

use std::sync::{Mutex, MutexGuard};
use std::thread;

static BACKGROUND: Log = Log::new();

/// Install the panic hook. Call on the main thread; `restore` puts the terminal back.
pub fn install(restore: fn()) {
    let main = thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = thread::current();
        if thread.id() == main {
            restore();
            print_background();
            previous(info);
        } else {
            BACKGROUND.record(thread.name(), &info.to_string());
        }
    }));
}

/// The name of a background thread that panicked since the last call.
pub fn take_new() -> Option<String> {
    BACKGROUND.take_new()
}

/// Print the background panics to stderr. Only once the terminal is back.
pub fn print_background() {
    for message in BACKGROUND.drain() {
        eprintln!("{message}");
    }
}

struct Log(Mutex<Entries>);

struct Entries {
    messages: Vec<String>,
    /// The last thread to panic, until the UI has been told.
    new: Option<String>,
}

impl Log {
    const fn new() -> Self {
        Log(Mutex::new(Entries {
            messages: Vec::new(),
            new: None,
        }))
    }

    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, thread: Option<&str>, info: &str) {
        let name = thread.unwrap_or("<unnamed>");
        let mut entries = self.entries();
        entries.messages.push(format!("thread '{name}' {info}"));
        entries.new = Some(name.to_string());
    }

    fn take_new(&self) -> Option<String> {
        self.entries().new.take()
    }

    fn drain(&self) -> Vec<String> {
        std::mem::take(&mut self.entries().messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_panics_are_announced_once_and_kept_for_printing() {
        let log = Log::new();
        assert_eq!(log.take_new(), None);
        log.record(Some("pty-reader"), "panicked at src/x.rs:1:2:\nboom");
        assert_eq!(log.take_new().as_deref(), Some("pty-reader"));
        assert_eq!(log.take_new(), None, "announced once");
        log.record(None, "panicked at src/y.rs:1:2:\nbang");
        assert_eq!(
            log.drain(),
            [
                "thread 'pty-reader' panicked at src/x.rs:1:2:\nboom",
                "thread '<unnamed>' panicked at src/y.rs:1:2:\nbang",
            ]
        );
        assert!(log.drain().is_empty(), "printed once");
    }
}
