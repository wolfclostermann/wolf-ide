//! A process on a PTY with a vt100 screen (clanker-wrangler §4.2, SPEC §2.1): spawning, the
//! reader thread, resizing, status inference from output, and killing on drop.
//!
//! Threads per `Term`:
//! - a **reader** that blocks on the PTY and feeds the parser. It holds only weak references, so
//!   dropping the `Term` frees the screen at once. It goes on reading until the reaper is done, as
//!   on macOS a program isn't gone until its output has been read; the thread exits on EOF / error,
//!   or after its next read from then on.
//! - a **writer** that owns the PTY input, fed over a channel, so a child that stops reading its
//!   input can't stall the UI. It exits when the `Term` drops the sender.
//! - on drop, a short-lived **reaper** that ends the child and what it started
//!   ([`Descendants`]), waits for it and only then closes the PTY (closing a ConPTY can block).
//!
//! Exit is noticed in two ways: the reader's EOF (Unix, once the slave side is closed) and
//! [`Term::poll_exit`], called every tick (ConPTY gives no EOF until the pseudoconsole is closed).

use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::platform::descendants::Descendants;

/// Output within this long counts as Working (clanker-wrangler §4.3).
pub const WORKING_WINDOW: Duration = Duration::from_millis(1500);
/// After a resize, output for this long is the program redrawing, not work (clanker-wrangler §4.2).
pub const RESIZE_GRACE: Duration = Duration::from_secs(1);

/// What Claude Code sets for the programs it starts. In a `wi` started from one, they would tell those in
/// its panes that they belong to that session. What the user sets for Claude Code isn't among them.
const OF_A_CLAUDE_SESSION: [&str; 11] = [
    "AI_AGENT",
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
    "CLAUDE_PID",
];

/// What a pane's process is doing, inferred from its output alone (clanker-wrangler §4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Working,
    Idle,
    Exited,
}

/// The status rule: Exited once the process is gone, Working if it produced output (outside a
/// resize grace window) within [`WORKING_WINDOW`] of `now`, otherwise Idle.
pub fn status_at(exited: bool, last_output: Option<Instant>, now: Instant) -> Status {
    if exited {
        return Status::Exited;
    }
    match last_output {
        Some(t) if now.saturating_duration_since(t) < WORKING_WINDOW => Status::Working,
        _ => Status::Idle,
    }
}

/// Shared between the `Term` and its reader thread.
#[derive(Debug, Default)]
pub struct Activity {
    /// Last output that counted as activity (not inside a resize grace window).
    pub last_output: Option<Instant>,
    /// Output received before this instant doesn't count as activity.
    pub grace_until: Option<Instant>,
    /// Bumped on every chunk of output; part of the frame key.
    pub output_seq: u64,
    pub exited: bool,
    /// The exit code, when the exit was seen through the child handle.
    pub exit_code: Option<u32>,
}

impl Activity {
    /// Record a chunk of output arriving at `now`.
    pub fn record_output(&mut self, now: Instant) {
        self.output_seq = self.output_seq.wrapping_add(1);
        if self.grace_until.is_none_or(|g| now >= g) {
            self.last_output = Some(now);
        }
    }
}

/// vt100 callbacks: window title, bell, OSC 52 clipboard writes and replies to terminal queries.
#[derive(Debug, Default)]
pub struct Events {
    pub title: Option<String>,
    pub bell: bool,
    /// Answers to the program's terminal queries, to be written to its input.
    pub replies: Vec<u8>,
    /// OSC 52 clipboard writes, as `(selector, base64 data)`, to forward to the real terminal.
    /// Clipboard reads (`?`) are not answered.
    pub clipboard: Vec<(Vec<u8>, Vec<u8>)>,
}

impl vt100::Callbacks for Events {
    /// Answer the queries a program may block on. ConPTY itself asks for the cursor position
    /// (`CSI 6 n`) at start and waits for the answer before running the child; a primary device
    /// attributes answer lets programs that probe for newer keyboard protocols fall back at once.
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if i1.is_some() {
            return;
        }
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (c, first) {
            ('n', 6) => {
                let (row, col) = screen.cursor_position();
                let reply = format!("\x1b[{};{}R", row + 1, col + 1);
                self.replies.extend_from_slice(reply.as_bytes());
            }
            ('n', 5) => self.replies.extend_from_slice(b"\x1b[0n"),
            ('c', 0) => self.replies.extend_from_slice(b"\x1b[?1;2c"),
            _ => {}
        }
    }

    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn visual_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let title = String::from_utf8_lossy(title).trim().to_string();
        self.title = (!title.is_empty()).then_some(title);
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8], data: &[u8]) {
        /// Writes beyond this are dropped rather than piling up between ticks.
        const MAX_PENDING: usize = 16;
        if self.clipboard.len() < MAX_PENDING {
            self.clipboard.push((ty.to_vec(), data.to_vec()));
        }
    }
}

pub type Parser = vt100::Parser<Events>;

/// Pane size in character cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

impl Size {
    fn clamped(self) -> Self {
        Size {
            rows: self.rows.max(1),
            cols: self.cols.max(1),
        }
    }

    fn pty(self) -> PtySize {
        PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

/// The parts that must outlive the `Term` long enough to be shut down off the UI thread.
struct Process {
    child: Box<dyn Child + Send + Sync>,
    descendants: Descendants,
    master: Box<dyn MasterPty + Send>,
    /// The reader goes on for as long as this is there.
    reading: Arc<()>,
}

pub struct Term {
    parser: Arc<Mutex<Parser>>,
    activity: Arc<Mutex<Activity>>,
    input: Sender<Vec<u8>>,
    size: Size,
    process: Option<Process>,
    /// How often the PTY was resized.
    #[cfg(test)]
    resizes: usize,
}

/// The environment of a pane's program: as in a new terminal, which this one is.
fn set_up_env(cmd: &mut CommandBuilder) {
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    for name in OF_A_CLAUDE_SESSION {
        cmd.env_remove(name);
    }
}

/// Lock, ignoring poisoning: a panicking reader thread must not take the UI down with it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Term {
    /// Spawn `command` (program and arguments) in `cwd` on a new PTY of `size`, with a screen
    /// keeping `scrollback` lines. `env` is added to the environment it inherits.
    pub fn spawn(
        cwd: &Path,
        command: &[String],
        env: &[(&str, &str)],
        size: Size,
        scrollback: usize,
    ) -> Result<Term> {
        let (program, args) = command
            .split_first()
            .ok_or_else(|| anyhow!("empty command"))?;
        let size = size.clamped();

        let pair = native_pty_system()
            .openpty(size.pty())
            .context("opening a PTY")?;

        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(cwd);
        set_up_env(&mut cmd);
        for (name, value) in env {
            cmd.env(name, value);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("starting {program}"))?;
        // At once, and on Windows before anything answers the query below that the console makes
        // before it lets the child run: until then it can't have started anything.
        let descendants = Descendants::of(&*child);
        // The child has its own handle to the slave; holding ours would keep the PTY open.
        drop(pair.slave);

        let reader = pair.master.try_clone_reader().context("PTY reader")?;
        let writer = pair.master.take_writer().context("PTY writer")?;

        let parser = Arc::new(Mutex::new(Parser::new_with_callbacks(
            size.rows,
            size.cols,
            scrollback,
            Events::default(),
        )));
        let activity = Arc::new(Mutex::new(Activity::default()));

        let reading = Arc::new(());
        let input = spawn_writer(writer)?;
        spawn_reader(
            reader,
            Arc::downgrade(&reading),
            Arc::downgrade(&parser),
            Arc::downgrade(&activity),
            input.clone(),
        )?;

        Ok(Term {
            parser,
            activity,
            input,
            size,
            process: Some(Process {
                child,
                descendants,
                master: pair.master,
                reading,
            }),
            #[cfg(test)]
            resizes: 0,
        })
    }

    /// The screen, locked for reading or rendering. Hold it briefly: the reader waits on it.
    pub fn parser(&self) -> MutexGuard<'_, Parser> {
        lock(&self.parser)
    }

    /// Send bytes to the program's input. Never blocks.
    pub fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            // Fails only once the writer has gone, i.e. the PTY is closed: nothing to do.
            let _ = self.input.send(bytes);
        }
    }

    /// Resize the screen and the PTY, opening the resize grace window.
    pub fn resize(&mut self, size: Size) {
        let size = size.clamped();
        if size == self.size {
            return;
        }
        self.size = size;
        #[cfg(test)]
        {
            self.resizes += 1;
        }
        lock(&self.activity).grace_until = Some(Instant::now() + RESIZE_GRACE);
        lock(&self.parser)
            .screen_mut()
            .set_size(size.rows, size.cols);
        if let Some(p) = &self.process {
            // A failed resize leaves the program drawing at the old size; not worth failing for.
            let _ = p.master.resize(size.pty());
        }
    }

    /// How often the PTY was resized, and the size it has.
    #[cfg(test)]
    pub fn resized(&self) -> (usize, (u16, u16)) {
        let master = &self.process.as_ref().unwrap().master;
        let size = master.get_size().unwrap();
        (self.resizes, (size.rows, size.cols))
    }

    /// Check (without blocking) whether the child has exited, and record it.
    pub fn poll_exit(&mut self) {
        let Some(p) = &mut self.process else { return };
        if lock(&self.activity).exit_code.is_some() {
            return;
        }
        if let Ok(Some(status)) = p.child.try_wait() {
            let mut a = lock(&self.activity);
            a.exited = true;
            a.exit_code = Some(status.exit_code());
        }
    }

    pub fn status(&self) -> Status {
        let a = lock(&self.activity);
        status_at(a.exited, a.last_output, Instant::now())
    }

    pub fn output_seq(&self) -> u64 {
        lock(&self.activity).output_seq
    }

    pub fn exit_code(&self) -> Option<u32> {
        lock(&self.activity).exit_code
    }

    /// The window title the program set, if any.
    pub fn title(&self) -> Option<String> {
        self.parser().callbacks().title.clone()
    }

    /// Scroll the view `delta` lines (positive: back into the scrollback), clamped to what the
    /// scrollback holds. While scrolled back, new output leaves the view where it is (vt100).
    pub fn scroll(&self, delta: isize) {
        let mut parser = self.parser();
        let offset = parser.screen().scrollback().saturating_add_signed(delta);
        parser.screen_mut().set_scrollback(offset);
    }

    /// Back to the live screen; whether the view was scrolled.
    pub fn scroll_to_live(&self) -> bool {
        let mut parser = self.parser();
        let scrolled = parser.screen().scrollback() > 0;
        if scrolled {
            parser.screen_mut().set_scrollback(0);
        }
        scrolled
    }

    /// The program's OSC 52 clipboard writes since the last call.
    pub fn take_clipboard(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        std::mem::take(&mut self.parser().callbacks_mut().clipboard)
    }

    /// Whether the program rang the bell since the last call (an attention signal).
    #[allow(dead_code)] // Attention flags come with more than one pane (milestone 4).
    pub fn take_bell(&self) -> bool {
        std::mem::take(&mut self.parser().callbacks_mut().bell)
    }

    /// End the child with what it started, also if it has exited itself, and close the PTY, on a
    /// background thread. Join the handle to be sure they are gone (e.g. before the app exits);
    /// dropping a `Term` does the same detached.
    /// `until_gone` is dropped once the child is gone.
    pub fn close(mut self, until_gone: impl Send + 'static) -> Option<JoinHandle<()>> {
        self.process.take().and_then(|p| reap(p, until_gone))
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        if let Some(p) = self.process.take() {
            reap(p, ());
        }
    }
}

/// End all, wait (no zombies), then close the PTY, all off the calling thread.
fn reap(p: Process, until_gone: impl Send + 'static) -> Option<JoinHandle<()>> {
    let Process {
        mut child,
        descendants,
        master,
        reading,
    } = p;
    thread::Builder::new()
        .name("pty-reaper".into())
        .spawn(move || {
            descendants.end(&mut *child, until_gone);
            drop(master);
            drop(reading);
        })
        .ok()
}

fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    reading: Weak<()>,
    parser: Weak<Mutex<Parser>>,
    activity: Weak<Mutex<Activity>>,
    replies: Sender<Vec<u8>>,
) -> Result<()> {
    thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        if let Some(a) = activity.upgrade() {
                            lock(&a).exited = true;
                        }
                        return;
                    }
                    Ok(n) => n,
                };
                let (Some(parser), Some(activity)) = (parser.upgrade(), activity.upgrade()) else {
                    // The pane is gone, but what ran in it may not be.
                    if reading.strong_count() == 0 {
                        return;
                    }
                    continue;
                };
                let reply = {
                    let mut parser = lock(&parser);
                    parser.process(&buf[..n]);
                    std::mem::take(&mut parser.callbacks_mut().replies)
                };
                if !reply.is_empty() {
                    let _ = replies.send(reply);
                }
                lock(&activity).record_output(Instant::now());
            }
        })
        .context("starting the PTY reader thread")?;
    Ok(())
}

fn spawn_writer(mut writer: Box<dyn Write + Send>) -> Result<Sender<Vec<u8>>> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || {
            for bytes in rx {
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    return;
                }
            }
        })
        .context("starting the PTY writer thread")?;
    Ok(tx)
}

#[cfg(test)]
pub mod tree_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::shell::command_line;

    #[test]
    fn status_rule() {
        let now = Instant::now();
        let ago = |ms| now.checked_sub(Duration::from_millis(ms)).unwrap();
        assert_eq!(status_at(false, None, now), Status::Idle);
        assert_eq!(status_at(false, Some(ago(100)), now), Status::Working);
        assert_eq!(status_at(false, Some(ago(1499)), now), Status::Working);
        assert_eq!(status_at(false, Some(ago(1500)), now), Status::Idle);
        assert_eq!(status_at(true, Some(now), now), Status::Exited);
    }

    #[test]
    fn a_program_is_not_told_of_the_claude_that_wi_runs_in() {
        let mut cmd = CommandBuilder::new("shell");
        for name in OF_A_CLAUDE_SESSION {
            cmd.env(name, "1");
        }
        // The user's own.
        for name in ["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CONFIG_DIR", "WI_TEST"] {
            cmd.env(name, "1");
        }
        set_up_env(&mut cmd);
        let left = |name: &&str| cmd.get_env(name).is_some();
        assert_eq!(OF_A_CLAUDE_SESSION.iter().filter(|n| left(n)).count(), 0);
        for name in [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CONFIG_DIR",
            "WI_TEST",
            "TERM",
        ] {
            assert!(left(&name), "{name}");
        }
    }

    #[test]
    fn output_in_grace_window_is_not_activity() {
        let now = Instant::now();
        let mut a = Activity {
            grace_until: Some(now + Duration::from_millis(500)),
            ..Activity::default()
        };
        a.record_output(now);
        assert_eq!(
            a.output_seq, 1,
            "output still bumps the sequence for redraws"
        );
        assert_eq!(a.last_output, None);
        a.record_output(now + Duration::from_millis(600));
        assert_eq!(a.output_seq, 2);
        assert!(a.last_output.is_some());
    }

    #[test]
    fn title_and_bell_callbacks() {
        let mut p = Parser::new_with_callbacks(5, 20, 0, Events::default());
        p.process(b"\x1b]2;hello title\x07x\x07");
        assert_eq!(p.callbacks().title.as_deref(), Some("hello title"));
        assert!(p.callbacks().bell);
    }

    #[test]
    fn clipboard_writes_are_collected_and_reads_ignored() {
        let mut p = Parser::new_with_callbacks(5, 20, 0, Events::default());
        p.process(b"\x1b]52;c;aGk=\x07\x1b]52;c;?\x07");
        assert_eq!(
            p.callbacks().clipboard,
            vec![(b"c".to_vec(), b"aGk=".to_vec())]
        );
    }

    #[test]
    fn scrolling_back_is_clamped_and_stays_put_under_output() {
        let mut p = Parser::new_with_callbacks(3, 10, 100, Events::default());
        for i in 0..10 {
            p.process(format!("line {i}\r\n").as_bytes());
        }
        // 10 lines and the empty cursor line on 3 rows: 8 in the scrollback.
        p.screen_mut().set_scrollback(1000);
        assert_eq!(p.screen().scrollback(), 8);
        p.screen_mut().set_scrollback(2);
        p.process(b"more\r\n");
        assert_eq!(p.screen().scrollback(), 3);
    }

    #[test]
    fn answers_cursor_position_and_device_attribute_queries() {
        let mut p = Parser::new_with_callbacks(5, 20, 0, Events::default());
        p.process(b"\x1b[3;7H\x1b[6n\x1b[5n\x1b[c\x1b[>c\x1b[?u");
        assert_eq!(
            std::mem::take(&mut p.callbacks_mut().replies),
            b"\x1b[3;7R\x1b[0n\x1b[?1;2c".to_vec()
        );
    }

    fn wait_for(term: &mut Term, what: &str, mut f: impl FnMut(&mut Term) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f(term) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: status {:?}, seq {}, screen {:?}",
                term.status(),
                term.output_seq(),
                term.parser().screen().contents()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn spawns_a_real_process_and_sees_output_and_exit() {
        let cwd = std::env::current_dir().unwrap();
        let size = Size { rows: 10, cols: 40 };
        // A variable given is there, beside the ones inherited.
        let line = if cfg!(windows) {
            "echo hi-from-%WI_TEST_VAR%"
        } else {
            "echo hi-from-$WI_TEST_VAR"
        };
        let env = [("WI_TEST_VAR", "pty")];
        let mut term = Term::spawn(&cwd, &command_line(line), &env, size, 100).unwrap();
        wait_for(&mut term, "output and exit", |term| {
            term.poll_exit();
            term.status() == Status::Exited
                && term.parser().screen().contents().contains("hi-from-pty")
        });
        assert!(term.output_seq() > 0);
        if let Some(h) = term.close(()) {
            h.join().unwrap();
        }
    }

    #[test]
    fn writes_reach_the_program_and_close_kills_it() {
        let cwd = std::env::current_dir().unwrap();
        let size = Size { rows: 10, cols: 60 };
        // A program that echoes its input until killed.
        let mut term = Term::spawn(
            &cwd,
            &crate::platform::shell::echoing_program(),
            &[],
            size,
            100,
        )
        .unwrap();
        term.write(b"ping-123\r".to_vec());
        wait_for(&mut term, "echoed input", |term| {
            term.parser().screen().contents().contains("ping-123")
        });
        term.resize(Size { rows: 12, cols: 70 });
        assert_eq!(term.parser().screen().size(), (12, 70));
        term.poll_exit();
        assert_ne!(term.status(), Status::Exited);
        let h = term.close(()).expect("a reaper thread");
        let start = Instant::now();
        h.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// On macOS a program isn't gone until what it wrote has been read, so someone has to go on
    /// reading after the pane has closed.
    #[test]
    fn a_program_that_is_still_writing_ends_when_its_pane_closes() {
        let cwd = std::env::current_dir().unwrap();
        let size = Size { rows: 10, cols: 40 };
        // It goes on through the hangup, so it has to be killed while writing.
        let line = if cfg!(windows) {
            "for /l %i in (0,0,1) do @echo output"
        } else {
            "trap '' HUP; while :; do echo output; done"
        };
        let mut term = Term::spawn(&cwd, &command_line(line), &[], size, 100).unwrap();
        wait_for(&mut term, "output", |term| {
            term.parser().screen().contents().contains("output")
        });
        let (done, closed) = mpsc::channel();
        let reaper = term.close(()).expect("a reaper thread");
        thread::spawn(move || done.send(reaper.join().is_ok()));
        let closed = closed.recv_timeout(Duration::from_secs(20));
        assert_eq!(closed, Ok(true), "still closing");
    }
}
