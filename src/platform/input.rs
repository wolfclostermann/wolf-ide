//! Reading the real terminal's input (SPEC §2.1 "Terminal input").
//!
//! - **Unix:** crossterm's own reader.
//! - **Windows:** the console in VT input mode with win32-input-mode requested (`CSI ? 9001 h`),
//!   read as console records and decoded by [`super::vt_input`]. crossterm's Windows reader turns
//!   every record into a key and never reports a paste; this reports bracketed pastes, every key
//!   with its exact modifiers, releases and bare modifier presses.
//!
//! [`bare_modifiers`] says whether bare modifier presses and releases are reported, which
//! double-tap Ctrl needs (SPEC §4.4).

pub use imp::{
    bare_modifiers, describe, enable, enable_keyboard, poll, read, restore, set_mouse_capture,
};

/// Whether the terminal reports bare modifier presses and releases (double-tap Ctrl needs them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BareModifiers {
    /// Not known yet (Windows: no key has been pressed since start).
    Unknown,
    Reported,
    /// Not reported, and why, for the status-line notice.
    NotReported(&'static str),
}

#[cfg(unix)]
mod imp {
    use std::io;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::time::Duration;

    use ratatui::crossterm::event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    };
    use ratatui::crossterm::{execute, terminal};

    use super::BareModifiers;

    /// Opt-in to the kitty keyboard protocol (`1`), provisional (SPEC §2.1 "Double-tap Ctrl on
    /// macOS"): it makes bare Ctrl visible, but crossterm 0.29 can't read the text a key
    /// composes under it (macOS Option+key, dead keys), so that text is lost.
    pub const KITTY_ENV: &str = "WI_KITTY_KEYBOARD";

    /// The kitty flags: bare modifiers need "all keys as escape codes" and "event types";
    /// "alternate keys" folds Shift into the character (Shift+1 is `!`, not `1`).
    const KITTY_FLAGS: KeyboardEnhancementFlags =
        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            .union(KeyboardEnhancementFlags::REPORT_EVENT_TYPES)
            .union(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS)
            .union(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES);

    const KITTY_OFF: u8 = 0;
    const KITTY_PUSHED: u8 = 1;
    const KITTY_UNSUPPORTED: u8 = 2;
    /// What [`enable_keyboard`] did; [`restore`] pops the flags if they were pushed (an atomic,
    /// so the panic hook can).
    static KITTY: AtomicU8 = AtomicU8::new(KITTY_OFF);

    pub fn enable() -> io::Result<()> {
        Ok(())
    }

    /// With the opt-in, push the kitty keyboard flags if the terminal supports them. Call after
    /// entering the alternate screen: terminals keep one flag stack per screen.
    pub fn enable_keyboard() -> io::Result<()> {
        if std::env::var_os(KITTY_ENV).is_none_or(|v| v != "1") {
            return Ok(());
        }
        if terminal::supports_keyboard_enhancement().unwrap_or(false) {
            execute!(io::stdout(), PushKeyboardEnhancementFlags(KITTY_FLAGS))?;
            KITTY.store(KITTY_PUSHED, Ordering::SeqCst);
        } else {
            KITTY.store(KITTY_UNSUPPORTED, Ordering::SeqCst);
        }
        Ok(())
    }

    pub fn bare_modifiers() -> BareModifiers {
        match KITTY.load(Ordering::SeqCst) {
            KITTY_PUSHED => BareModifiers::Reported,
            KITTY_UNSUPPORTED => {
                BareModifiers::NotReported("this terminal has no kitty keyboard protocol")
            }
            _ => BareModifiers::NotReported("off here unless WI_KITTY_KEYBOARD=1"),
        }
    }

    /// Undo [`enable_keyboard`] and mouse capture. Safe to call twice and from a panic hook;
    /// call before leaving the alternate screen.
    pub fn restore() {
        if KITTY
            .compare_exchange(KITTY_PUSHED, KITTY_OFF, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        }
        let _ = set_mouse_capture(false);
    }

    pub fn set_mouse_capture(on: bool) -> io::Result<()> {
        if on {
            execute!(io::stdout(), EnableMouseCapture)
        } else {
            execute!(io::stdout(), DisableMouseCapture)
        }
    }

    pub fn poll(timeout: Duration) -> io::Result<bool> {
        event::poll(timeout)
    }

    pub fn read() -> io::Result<Event> {
        event::read()
    }

    #[allow(dead_code)] // for keyprobe
    pub fn describe() -> String {
        "crossterm".to_string()
    }
}

#[cfg(windows)]
mod imp {
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};

    use ratatui::crossterm::event::Event;
    use ratatui::crossterm::terminal;
    use windows_sys::Win32::Foundation::{
        GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        ENABLE_EXTENDED_FLAGS, ENABLE_INSERT_MODE, ENABLE_QUICK_EDIT_MODE,
        ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT,
        FOCUS_EVENT, GetConsoleMode, GetNumberOfConsoleInputEvents, INPUT_RECORD, KEY_EVENT,
        ReadConsoleInputW, SetConsoleMode, WINDOW_BUFFER_SIZE_EVENT,
    };
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

    use super::BareModifiers;
    use crate::platform::input_poll::{Reader, Source};
    use crate::platform::vt_input::{KeyRecord, Parser};

    /// win32-input-mode: the console reports every key event as `CSI Vk;Sc;Uc;Kd;Cs;Rc _`.
    const WIN32_INPUT_ON: &[u8] = b"\x1b[?9001h";
    const WIN32_INPUT_OFF: &[u8] = b"\x1b[?9001l";
    /// Button presses, drags and any motion, SGR-encoded (the same set crossterm enables).
    const MOUSE_ON: &[u8] = b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1015h\x1b[?1006h";
    const MOUSE_OFF: &[u8] = b"\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l";
    const RECORDS_PER_READ: usize = 128;

    /// Whether [`enable`] changed the console and [`restore`] still has to undo it. Atomics, not
    /// the reader's mutex, so the panic hook can restore without risking a deadlock.
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static MOUSE: AtomicBool = AtomicBool::new(false);
    static SAVED_MODE: AtomicU32 = AtomicU32::new(0);
    static READER: Mutex<Option<Reader>> = Mutex::new(None);

    /// The console input buffer (`CONIN$`, so a redirected stdin doesn't matter).
    fn conin() -> io::Result<HANDLE> {
        static CONIN: OnceLock<usize> = OnceLock::new();
        let h = *CONIN.get_or_init(|| {
            let name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
            // SAFETY: a valid NUL-terminated name; the handle lives as long as the process.
            let h = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if h == INVALID_HANDLE_VALUE {
                0
            } else {
                h as usize
            }
        });
        if h == 0 {
            Err(io::Error::other("no console input (CONIN$)"))
        } else {
            Ok(h as HANDLE)
        }
    }

    fn write_out(bytes: &[u8]) -> io::Result<()> {
        let mut out = io::stdout();
        out.write_all(bytes)?;
        out.flush()
    }

    /// Switch the console to VT input and ask for win32-input-mode. Call after raw mode is on.
    pub fn enable() -> io::Result<()> {
        let h = conin()?;
        let mut mode = 0;
        // SAFETY: a console handle and a valid out pointer.
        if unsafe { GetConsoleMode(h, &mut mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut new = ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT;
        if mode & ENABLE_EXTENDED_FLAGS != 0 {
            // Keep QuickEdit (selecting with the mouse in conhost) as the user has it.
            new |= ENABLE_EXTENDED_FLAGS | (mode & (ENABLE_QUICK_EDIT_MODE | ENABLE_INSERT_MODE));
        }
        if !ACTIVE.swap(true, Ordering::SeqCst) {
            SAVED_MODE.store(mode, Ordering::SeqCst);
        }
        // SAFETY: as above.
        if unsafe { SetConsoleMode(h, new) } == 0 {
            let err = io::Error::last_os_error();
            ACTIVE.store(false, Ordering::SeqCst);
            return Err(err);
        }
        // The mode request is VT output, so output must interpret VT (crossterm turns this on
        // lazily; make sure).
        enable_vt_output();
        write_out(WIN32_INPUT_ON)
    }

    fn enable_vt_output() {
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
        // SAFETY: plain console calls on the process's stdout handle.
        unsafe {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            let mut mode = 0;
            if GetConsoleMode(out, &mut mode) != 0 {
                SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
    }

    /// Undo [`enable`] (and mouse capture). Safe to call more than once and from a panic hook.
    pub fn restore() {
        if MOUSE.swap(false, Ordering::SeqCst) {
            let _ = write_out(MOUSE_OFF);
        }
        if !ACTIVE.swap(false, Ordering::SeqCst) {
            return;
        }
        let _ = write_out(WIN32_INPUT_OFF);
        if let Ok(h) = conin() {
            // SAFETY: a console handle.
            unsafe { SetConsoleMode(h, SAVED_MODE.load(Ordering::SeqCst)) };
        }
    }

    /// Mouse reporting through VT (crossterm's `EnableMouseCapture` would reset the console
    /// mode on Windows and lose VT input). Reports arrive as [`Event::Mouse`].
    pub fn set_mouse_capture(on: bool) -> io::Result<()> {
        MOUSE.store(on, Ordering::SeqCst);
        write_out(if on { MOUSE_ON } else { MOUSE_OFF })
    }

    fn reader() -> MutexGuard<'static, Option<Reader>> {
        READER.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new_reader() -> Reader {
        Reader::new(Instant::now())
    }

    pub fn poll(timeout: Duration) -> io::Result<bool> {
        let mut console = Console(conin()?);
        reader()
            .get_or_insert_with(new_reader)
            .poll(&mut console, timeout)
    }

    pub fn read() -> io::Result<Event> {
        let mut console = Console(conin()?);
        let mut guard = reader();
        let reader = guard.get_or_insert_with(new_reader);
        loop {
            if let Some(event) = reader.parser.next() {
                return Ok(event);
            }
            reader.poll(&mut console, Duration::from_secs(3600))?;
        }
    }

    /// Nothing more to do: [`enable`] asked for win32-input-mode, which reports bare modifiers.
    pub fn enable_keyboard() -> io::Result<()> {
        Ok(())
    }

    /// Reported once a win32-input sequence has arrived; not reported once a key press came
    /// without one (the console ignored `CSI ? 9001 h`, SPEC §2.1 "Fallback").
    pub fn bare_modifiers() -> BareModifiers {
        match reader().as_ref() {
            Some(r) if r.parser.win32_seen() => BareModifiers::Reported,
            Some(r) if r.parser.press_seen() => {
                BareModifiers::NotReported("this console has no win32-input-mode")
            }
            _ => BareModifiers::Unknown,
        }
    }

    #[allow(dead_code)] // for keyprobe
    pub fn describe() -> String {
        let seen = reader().as_ref().is_some_and(|r| r.parser.win32_seen());
        format!(
            "Windows console VT input, win32-input-mode requested; win32-input sequences seen: {}",
            if seen { "yes" } else { "not yet" }
        )
    }

    /// The console input buffer as an input [`Source`].
    struct Console(HANDLE);

    impl Console {
        fn queued(&self) -> io::Result<u32> {
            let mut queued = 0;
            // SAFETY: a console handle and a valid out pointer.
            if unsafe { GetNumberOfConsoleInputEvents(self.0, &mut queued) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(queued)
        }
    }

    impl Source for Console {
        fn now(&self) -> Instant {
            Instant::now()
        }

        /// Read every queued record, a batch at a time, without blocking.
        fn read_queued(&mut self, parser: &mut Parser) -> io::Result<usize> {
            let mut total = 0;
            while self.queued()? > 0 {
                // SAFETY: INPUT_RECORD is plain data; all zeroes is valid.
                let mut records: [INPUT_RECORD; RECORDS_PER_READ] = unsafe { std::mem::zeroed() };
                let mut read = 0;
                // SAFETY: the buffer holds RECORDS_PER_READ records; records are queued, so
                // this doesn't block.
                if unsafe {
                    ReadConsoleInputW(
                        self.0,
                        records.as_mut_ptr(),
                        RECORDS_PER_READ as u32,
                        &mut read,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if read == 0 {
                    break;
                }
                for r in &records[..read as usize] {
                    record(parser, r);
                }
                total += read as usize;
            }
            Ok(total)
        }

        fn wait(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            let ms = timeout.map_or(INFINITE, |w| {
                u32::try_from(w.as_nanos().div_ceil(1_000_000)).unwrap_or(INFINITE - 1)
            });
            // SAFETY: a console handle.
            match unsafe { WaitForSingleObject(self.0, ms) } {
                WAIT_OBJECT_0 => {
                    if self.queued()? == 0 {
                        // Signalled with nothing to read: don't spin.
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                }
                WAIT_TIMEOUT => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    fn record(parser: &mut Parser, r: &INPUT_RECORD) {
        match u32::from(r.EventType) {
            KEY_EVENT => {
                // SAFETY: the union member EventType names.
                let k = unsafe { r.Event.KeyEvent };
                // SAFETY: both union members are a u16 here.
                let ch = unsafe { k.uChar.UnicodeChar };
                if k.bKeyDown != 0 && ch != 0 {
                    // VT input: the characters of what was typed or sent.
                    for _ in 0..k.wRepeatCount.clamp(1, 32) {
                        parser.feed_unit(ch);
                    }
                } else {
                    // A record the console didn't translate: releases, bare modifiers.
                    parser.feed_record(KeyRecord {
                        vk: k.wVirtualKeyCode,
                        scan: k.wVirtualScanCode,
                        ch,
                        down: k.bKeyDown != 0,
                        state: k.dwControlKeyState,
                        repeat: k.wRepeatCount,
                    });
                }
            }
            WINDOW_BUFFER_SIZE_EVENT => {
                // SAFETY: the union member EventType names.
                let size = unsafe { r.Event.WindowBufferSizeEvent.dwSize };
                // The window, not the buffer, is what we draw in.
                let (cols, rows) =
                    terminal::size().unwrap_or((size.X.max(0) as u16, size.Y.max(0) as u16));
                parser.push(Event::Resize(cols, rows));
            }
            FOCUS_EVENT => {
                // SAFETY: the union member EventType names.
                let focus = unsafe { r.Event.FocusEvent.bSetFocus };
                parser.push(if focus != 0 {
                    Event::FocusGained
                } else {
                    Event::FocusLost
                });
            }
            _ => {}
        }
    }
}
