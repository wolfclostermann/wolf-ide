//! One pane of a workspace's main area (SPEC §4.2): what is in it, and what the mouse and the keys
//! do to that alone. Which pane gets them, and where each is drawn, is the
//! [`Workspace`](super::Workspace)'s business.

use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::mouse::PaneMouse;
use super::workspace::Scroll;
use crate::keys;
use crate::mouse::{self, Cell};
use crate::selection::{self, Selection};
use crate::term::{Size, Status, Term};
use crate::tiling::PaneId;
use crate::viewer::{Motion, Viewer};

/// A program that fails this soon after it was started didn't start properly: the user hasn't seen what it
/// said. Some take a second just to find that out.
const FAILED_START: Duration = Duration::from_secs(2);

/// What a pane shows. Not everything has a program on a PTY, so ask for [`Pane::term`].
pub enum Content {
    Term(Term),
    /// A file being read (SPEC §4.1 "Viewer panes"): there is no program.
    Viewer(Box<Viewer>),
}

/// What a frame shows of one pane that can change without user input.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PaneKey {
    pub id: PaneId,
    /// Bumped when its content changes, a viewer's also by scrolling; 0 while that isn't drawn.
    pub output_seq: u64,
    /// `None` without a program.
    pub status: Option<Status>,
    pub exit_code: Option<u32>,
}

/// What an editor pane that `e` opened is for.
pub struct Editing {
    /// By its full path.
    pub file: PathBuf,
    /// The title of the task or project whose file it is.
    pub owner: String,
}

pub struct Pane {
    id: PaneId,
    /// The start of its title, and what its row in the sidebar is called.
    name: String,
    /// Where its program was started. A shell opened from it starts there too.
    folder: PathBuf,
    content: Content,
    /// Set if its program is an editor.
    editing: Option<Editing>,
    /// When it was last focused among the panes of its workspace: higher is later.
    pub(super) focused_at: u64,
    /// The screen as it was when the drag selecting in it began.
    frozen: Option<vt100::Parser>,
    opened: Instant,
}

/// The size of a terminal filling `inner`.
pub fn size_of(inner: Rect) -> Size {
    Size {
        rows: inner.height,
        cols: inner.width,
    }
}

impl Pane {
    pub(super) fn new(
        id: PaneId,
        name: &str,
        folder: &Path,
        content: Content,
        focused_at: u64,
    ) -> Pane {
        Pane {
            id,
            name: name.to_string(),
            folder: folder.to_path_buf(),
            content,
            editing: None,
            focused_at,
            frozen: None,
            opened: Instant::now(),
        }
    }

    pub fn id(&self) -> PaneId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn editing(&self) -> Option<&Editing> {
        self.editing.as_ref()
    }

    pub(super) fn set_editing(&mut self, editing: Editing) {
        self.editing = Some(editing);
    }

    /// Whether it is an editor whose program runs: it may hold text that isn't saved.
    pub fn is_running_editor(&self) -> bool {
        self.editing.is_some() && self.term().is_some_and(|t| t.status() != Status::Exited)
    }

    /// Whether `x` hides it, for what runs in it to go on. Without a program it closes.
    pub fn can_hide(&self) -> bool {
        self.term().is_some()
    }

    /// Its program, if it is that kind of pane.
    pub fn term(&self) -> Option<&Term> {
        match &self.content {
            Content::Term(term) => Some(term),
            Content::Viewer(_) => None,
        }
    }

    /// The file it shows, if it is that kind of pane.
    pub fn viewer(&self) -> Option<&Viewer> {
        match &self.content {
            Content::Viewer(viewer) => Some(viewer),
            Content::Term(_) => None,
        }
    }

    pub fn viewer_mut(&mut self) -> Option<&mut Viewer> {
        match &mut self.content {
            Content::Viewer(viewer) => Some(viewer),
            Content::Term(_) => None,
        }
    }

    pub fn content(&self) -> &Content {
        &self.content
    }

    /// The screen to show instead of the live one, while a selection is dragged in it (SPEC §4.4
    /// "Selection").
    pub fn frozen_screen(&self) -> Option<&vt100::Screen> {
        self.frozen.as_ref().map(vt100::Parser::screen)
    }

    /// Its program's clipboard writes since the last call.
    pub fn take_clipboard(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.term().map_or_else(Vec::new, Term::take_clipboard)
    }

    /// Its part of the frame key, with its content `drawn` or not.
    pub fn key(&self, drawn: bool) -> PaneKey {
        let term = self.term();
        let seq = match &self.content {
            Content::Term(term) => term.output_seq(),
            Content::Viewer(viewer) => viewer.seq(),
        };
        PaneKey {
            id: self.id,
            output_seq: if drawn { seq } else { 0 },
            status: term.map(Term::status),
            exit_code: term.and_then(Term::exit_code),
        }
    }

    /// Fit it to the content area it is about to be drawn in.
    pub fn fit(&mut self, inner: Rect) {
        match &mut self.content {
            Content::Term(term) => term.resize(size_of(inner)),
            Content::Viewer(viewer) => {
                viewer.set_size(usize::from(inner.width), usize::from(inner.height));
            }
        }
    }

    /// Notice its program exiting.
    pub fn poll_exit(&mut self) {
        if let Content::Term(term) = &mut self.content {
            term.poll_exit();
        }
    }

    /// Whether its program has ended. One that has only just been started counts once its exit code is
    /// known too, as that says whether it failed: on macOS the end of its output can come first.
    pub fn has_ended(&self) -> bool {
        self.term().is_some_and(|term| {
            term.status() == Status::Exited
                && (term.exit_code().is_some() || self.opened.elapsed() > 2 * FAILED_START)
        })
    }

    /// What to say if its program failed as soon as it was started: what it wrote goes with the pane.
    pub fn failed_start(&self) -> Option<String> {
        let term = self.term()?;
        let code = term.exit_code().filter(|&code| code != 0)?;
        if self.opened.elapsed() > FAILED_START {
            return None;
        }
        let name = &self.name;
        let mut text =
            format!("\u{201c}{name}\u{201d} ended as soon as it started, with code {code}");
        let screen = term.parser().screen().contents();
        if let Some(said) = screen.lines().map(str::trim).find(|l| !l.is_empty()) {
            text.push_str(": ");
            text.push_str(said);
        }
        Some(text)
    }

    /// Hold still what is shown while a selection is dragged in it: `again` for a new drag.
    /// Else show it live.
    pub fn freeze(&mut self, selecting: bool, again: bool) {
        if !selecting {
            self.frozen = None;
        } else if (self.frozen.is_none() || again)
            && let Some(term) = self.term()
        {
            let frozen = selection::freeze(term.parser().screen());
            self.frozen = Some(frozen);
        }
    }

    /// The text of `selection`, as shown.
    pub fn text(&self, selection: &Selection) -> String {
        match (&self.frozen, self.term()) {
            (Some(frozen), _) => selection::screen_text(frozen.screen(), selection),
            (None, Some(term)) => selection::screen_text(term.parser().screen(), selection),
            (None, None) => String::new(),
        }
    }

    /// The bytes that `key` sends to its program: none for a bare Shift / Ctrl / Alt.
    pub fn encode_key(&self, key: &KeyEvent) -> Vec<u8> {
        self.term().map_or_else(Vec::new, |term| {
            let app_cursor = term.parser().screen().application_cursor();
            keys::encode_key(key, app_cursor)
        })
    }

    /// The bytes that pasting `text` sends to its program.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        self.term().map_or_else(Vec::new, |term| {
            let bracketed = term.parser().screen().bracketed_paste();
            keys::encode_paste(text, bracketed)
        })
    }

    /// Send input to its program, leaving the view as it is.
    pub fn write(&self, bytes: Vec<u8>) {
        if let Some(term) = self.term() {
            term.write(bytes);
        }
    }

    /// Back to the live screen; whether the view was scrolled.
    pub fn scroll_to_live(&self) -> bool {
        self.term().is_some_and(Term::scroll_to_live)
    }

    /// Scroll `lines` back, towards the start (negative: forward).
    pub fn scroll_lines(&mut self, lines: isize) {
        match &mut self.content {
            Content::Term(term) => term.scroll(lines),
            Content::Viewer(viewer) => viewer.motion(Motion::Lines(-lines)),
        }
    }

    /// Whether its program draws on the alternate screen, which has no scrollback.
    pub fn full_screen(&self) -> bool {
        self.term()
            .is_some_and(|term| term.parser().screen().alternate_screen())
    }

    /// Scroll by a key, with the pane `height` lines high inside its border. Whether that moved
    /// anything.
    pub fn scroll(&mut self, scroll: Scroll, height: u16) -> bool {
        if let Content::Viewer(viewer) = &mut self.content {
            let before = viewer.seq();
            viewer.motion(match scroll {
                Scroll::HalfUp => Motion::HalfUp,
                Scroll::HalfDown => Motion::HalfDown,
                Scroll::Top => Motion::Top,
                Scroll::Follow => Motion::Bottom,
            });
            return viewer.seq() != before;
        }
        let Some(term) = self.term() else {
            return false;
        };
        if self.full_screen() {
            return false;
        }
        let half = (height as isize / 2).max(1);
        let offset = || term.parser().screen().scrollback();
        let before = offset();
        match scroll {
            Scroll::HalfUp => term.scroll(half),
            Scroll::HalfDown => term.scroll(-half),
            Scroll::Top => term.scroll(isize::MAX),
            Scroll::Follow => {
                term.scroll_to_live();
            }
        }
        offset() != before
    }

    /// What its program wants from the mouse; `None` if it has none.
    pub fn mouse(&self) -> Option<PaneMouse> {
        let parser = self.term()?.parser();
        let screen = parser.screen();
        Some(PaneMouse {
            mode: screen.mouse_protocol_mode(),
            alternate_screen: screen.alternate_screen(),
        })
    }

    /// Report `ev` at `cell` to its program, if that wants it. Whether the view was scrolled and
    /// is live again.
    pub fn forward_mouse(&self, ev: &MouseEvent, cell: Cell) -> bool {
        let Some(bytes) = self.encode_mouse(ev, cell) else {
            return false;
        };
        let scrolled = self.scroll_to_live();
        self.write(bytes);
        scrolled
    }

    /// Send the arrow keys that the wheel stands for on the alternate screen.
    pub fn wheel_arrows(&self, up: bool) {
        if let Some(term) = self.term() {
            let app_cursor = term.parser().screen().application_cursor();
            term.write(mouse::wheel_arrows(up, app_cursor));
        }
    }

    /// Tell its program that a button pressed on it is up again, though it isn't: the rest of the
    /// drag won't reach it.
    pub fn release(&self, button: MouseButton, cell: Cell) {
        let release = MouseEvent {
            kind: MouseEventKind::Up(button),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        if let Some(bytes) = self.encode_mouse(&release, cell) {
            self.write(bytes);
        }
    }

    /// `ev` at `cell` as its program wants it reported, if it does.
    fn encode_mouse(&self, ev: &MouseEvent, cell: Cell) -> Option<Vec<u8>> {
        let parser = self.term()?.parser();
        let screen = parser.screen();
        mouse::encode(
            ev,
            cell,
            screen.mouse_protocol_mode(),
            screen.mouse_protocol_encoding(),
        )
    }

    /// End its program, with what that started, off the UI thread; the returned handle finishes once that is gone, and
    /// `until_gone` is dropped then.
    pub fn close(self, until_gone: impl Send + 'static) -> Option<JoinHandle<()>> {
        match self.content {
            Content::Term(term) => term.close(until_gone),
            Content::Viewer(_) => None,
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
