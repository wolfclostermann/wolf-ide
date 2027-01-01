//! One pane of a workspace's main area (SPEC §4.2): what is in it, and what the mouse and the keys
//! do to that alone. Which pane gets them, and where each is drawn, is the
//! [`Workspace`](super::Workspace)'s business.

use std::thread::JoinHandle;

use ratatui::crossterm::event::{KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::mouse::PaneMouse;
use super::workspace::Scroll;
use crate::keys;
use crate::mouse::{self, Cell};
use crate::selection::{self, Selection};
use crate::term::{Size, Status, Term};
use crate::tiling::PaneId;

/// What a pane shows. Not everything has a program on a PTY, so ask for [`Pane::term`].
pub enum Content {
    Term(Term),
    /// A pane without a program.
    #[cfg(test)]
    Text(&'static str),
}

/// What a frame shows of one pane that can change without user input.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PaneKey {
    pub id: PaneId,
    /// Bumped when its content changes; 0 while that isn't drawn.
    pub output_seq: u64,
    /// `None` without a program.
    pub status: Option<Status>,
    pub exit_code: Option<u32>,
}

pub struct Pane {
    id: PaneId,
    /// The start of its title.
    name: String,
    content: Content,
    /// When it was last focused among the panes of its workspace: higher is later.
    pub(super) focused_at: u64,
    /// The screen as it was when the drag selecting in it began.
    frozen: Option<vt100::Parser>,
}

/// The size of a terminal filling `inner`.
pub fn size_of(inner: Rect) -> Size {
    Size {
        rows: inner.height,
        cols: inner.width,
    }
}

impl Pane {
    pub(super) fn new(id: PaneId, name: &str, content: Content, focused_at: u64) -> Pane {
        Pane {
            id,
            name: name.to_string(),
            content,
            focused_at,
            frozen: None,
        }
    }

    pub fn id(&self) -> PaneId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its program, if it is that kind of pane.
    pub fn term(&self) -> Option<&Term> {
        match &self.content {
            Content::Term(term) => Some(term),
            #[cfg(test)]
            Content::Text(_) => None,
        }
    }

    fn term_mut(&mut self) -> Option<&mut Term> {
        match &mut self.content {
            Content::Term(term) => Some(term),
            #[cfg(test)]
            Content::Text(_) => None,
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
        PaneKey {
            id: self.id,
            output_seq: term.filter(|_| drawn).map_or(0, Term::output_seq),
            status: term.map(Term::status),
            exit_code: term.and_then(Term::exit_code),
        }
    }

    /// Fit it to the content area it is about to be drawn in.
    pub fn fit(&mut self, inner: Rect) {
        if let Some(term) = self.term_mut() {
            term.resize(size_of(inner));
        }
    }

    /// Notice its program exiting.
    pub fn poll_exit(&mut self) {
        if let Some(term) = self.term_mut() {
            term.poll_exit();
        }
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

    /// Scroll `lines` back (negative: forward).
    pub fn scroll_lines(&self, lines: isize) {
        if let Some(term) = self.term() {
            term.scroll(lines);
        }
    }

    /// Whether its program draws on the alternate screen, which has no scrollback.
    pub fn full_screen(&self) -> bool {
        self.term()
            .is_some_and(|term| term.parser().screen().alternate_screen())
    }

    /// Scroll by a key, with the pane `height` lines high inside its border. Whether that moved
    /// anything.
    pub fn scroll(&self, scroll: Scroll, height: u16) -> bool {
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
            #[cfg(test)]
            Content::Text(_) => None,
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
