//! Reading the real terminal's input (SPEC §2.1 "Terminal input").
//!
//! - **Unix:** crossterm's own reader.
//! - **Windows:** the console in VT input mode with win32-input-mode requested (`CSI ? 9001 h`),
//!   read as console records and decoded by [`super::vt_input`]. crossterm's Windows reader turns
//!   every record into a key and never reports a paste; this reports bracketed pastes, every key
//!   with its exact modifiers, releases and bare modifier presses.

pub use imp::{describe, enable, poll, read, restore, set_mouse_capture};

#[cfg(unix)]
mod imp {
    use std::io;
    use std::time::Duration;

    use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
    use ratatui::crossterm::execute;

    pub fn enable() -> io::Result<()> {
        Ok(())
    }

    pub fn restore() {
        let _ = set_mouse_capture(false);
    }

    #[allow(dead_code)] // wi turns mouse capture on with the mouse work (clanker-wrangler §4.4)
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
    #[allow(dead_code)] // wi turns mouse capture on with the mouse work (clanker-wrangler §4.4)
    pub fn set_mouse_capture(on: bool) -> io::Result<()> {
        MOUSE.store(on, Ordering::SeqCst);
        write_out(if on { MOUSE_ON } else { MOUSE_OFF })
    }

    fn reader() -> MutexGuard<'static, Option<Reader>> {
        READER.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn poll(timeout: Duration) -> io::Result<bool> {
        reader().get_or_insert_with(Reader::new).poll(timeout)
    }

    pub fn read() -> io::Result<Event> {
        let mut guard = reader();
        let reader = guard.get_or_insert_with(Reader::new);
        loop {
            if let Some(event) = reader.parser.next() {
                return Ok(event);
            }
            reader.poll(Duration::from_secs(3600))?;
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

    struct Reader {
        parser: Parser,
        /// When input last arrived, for settling a lone ESC or an unfinished paste.
        last_input: Instant,
    }

    impl Reader {
        fn new() -> Reader {
            Reader {
                parser: Parser::new(),
                last_input: Instant::now(),
            }
        }

        fn poll(&mut self, timeout: Duration) -> io::Result<bool> {
            let h = conin()?;
            let deadline = Instant::now().checked_add(timeout);
            loop {
                if self.parser.has_event() {
                    return Ok(true);
                }
                let now = Instant::now();
                let due = self.parser.timeout().map(|t| self.last_input + t);
                if due.is_some_and(|d| now >= d) {
                    self.parser.expire();
                    continue;
                }
                if deadline.is_some_and(|d| now >= d) {
                    return Ok(false);
                }
                let wait = [deadline, due]
                    .into_iter()
                    .flatten()
                    .min()
                    .map(|until| until - now);
                let ms = wait.map_or(INFINITE, |w| {
                    u32::try_from(w.as_nanos().div_ceil(1_000_000)).unwrap_or(INFINITE - 1)
                });
                // SAFETY: a console handle.
                match unsafe { WaitForSingleObject(h, ms) } {
                    WAIT_OBJECT_0 => {
                        if self.read_records(h)? == 0 {
                            // Signalled with nothing to read: don't spin.
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                    WAIT_TIMEOUT => {}
                    _ => return Err(io::Error::last_os_error()),
                }
            }
        }

        /// Read what is queued, without blocking. Returns the number of records read.
        fn read_records(&mut self, h: HANDLE) -> io::Result<usize> {
            let mut queued = 0;
            // SAFETY: a console handle and a valid out pointer.
            if unsafe { GetNumberOfConsoleInputEvents(h, &mut queued) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if queued == 0 {
                return Ok(0);
            }
            // SAFETY: INPUT_RECORD is plain data; all zeroes is valid.
            let mut records: [INPUT_RECORD; RECORDS_PER_READ] = unsafe { std::mem::zeroed() };
            let mut read = 0;
            // SAFETY: the buffer holds RECORDS_PER_READ records; records are queued, so this
            // doesn't block.
            if unsafe {
                ReadConsoleInputW(h, records.as_mut_ptr(), RECORDS_PER_READ as u32, &mut read)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            for record in &records[..read as usize] {
                self.record(record);
            }
            self.last_input = Instant::now();
            Ok(read as usize)
        }

        fn record(&mut self, r: &INPUT_RECORD) {
            match u32::from(r.EventType) {
                KEY_EVENT => {
                    // SAFETY: the union member EventType names.
                    let k = unsafe { r.Event.KeyEvent };
                    // SAFETY: both union members are a u16 here.
                    let ch = unsafe { k.uChar.UnicodeChar };
                    if k.bKeyDown != 0 && ch != 0 {
                        // VT input: the characters of what was typed or sent.
                        for _ in 0..k.wRepeatCount.clamp(1, 32) {
                            self.parser.feed_unit(ch);
                        }
                    } else {
                        // A record the console didn't translate: releases, bare modifiers.
                        self.parser.feed_record(KeyRecord {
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
                    self.parser.push(Event::Resize(cols, rows));
                }
                FOCUS_EVENT => {
                    // SAFETY: the union member EventType names.
                    let focus = unsafe { r.Event.FocusEvent.bSetFocus };
                    self.parser.push(if focus != 0 {
                        Event::FocusGained
                    } else {
                        Event::FocusLost
                    });
                }
                _ => {}
            }
        }
    }
}
