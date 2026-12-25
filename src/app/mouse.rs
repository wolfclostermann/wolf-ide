//! What the mouse does (SPEC §4.4 "Mouse"). [`State::route`] decides, from where an event lands
//! and what the orchestrator's program asked for, a list of [`Action`]s; [`App::handle_mouse`]
//! carries them out. The decision is kept apart so it can be tested without a PTY.

use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use vt100::MouseProtocolMode;

use std::time::Instant;

use super::{App, FLASH, Mode};
use crate::clipboard;
use crate::mouse::{self, Cell, WHEEL_LINES};
use crate::notice;
use crate::selection::{self, Selection};
use crate::subagent_view::{self, Region};

/// Which pane a selection is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Main,
    Subagent(String),
}

/// What the orchestrator's screen wants from the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneMouse {
    pub mode: MouseProtocolMode,
    pub alternate_screen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Report the event to the orchestrator's program at this cell of its screen.
    Forward(Cell),
    /// Scroll the orchestrator's view this many lines back (negative: forward).
    ScrollMain(isize),
    /// Send arrow keys for the wheel (alternate screen without mouse reporting).
    WheelArrows { up: bool },
    /// Scroll a subagent pane this many lines (negative: up, to older lines).
    ScrollSubagent { id: String, delta: isize },
    /// A click in the main pane: back to INSERT.
    Insert,
    /// A click on a subagent pane or row.
    Focus(String),
    /// The selection changed shape or went away.
    Redraw,
    /// A drag ended: copy what it selected.
    Copy {
        target: Target,
        area: Rect,
        selection: Selection,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Drag {
    target: Target,
    /// The content area the selection lies in.
    area: Rect,
    selection: Selection,
}

#[derive(Debug, Default)]
pub struct State {
    /// The selection, while dragged and after (it stays highlighted until the next click or
    /// input to the pane).
    drag: Option<Drag>,
    /// The left button is down on a selection.
    selecting: bool,
    /// Buttons pressed on the program (bits by [`button_bit`]): while any is down, drags,
    /// presses and releases follow them there even outside the pane.
    forwarding: u8,
}

fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
    }
}

impl State {
    pub fn selection(&self) -> Option<(Rect, Selection)> {
        self.drag.as_ref().map(|d| (d.area, d.selection))
    }

    /// The pane a selection is being dragged in: what it shows stays still until the release.
    pub fn selecting(&self) -> Option<&Target> {
        self.drag
            .as_ref()
            .filter(|_| self.selecting)
            .map(|d| &d.target)
    }

    /// Drop a selection in a subagent pane, when the panes themselves go away.
    pub fn clear_subagent_selection(&mut self) {
        if matches!(&self.drag, Some(d) if matches!(d.target, Target::Subagent(_))) {
            self.clear_selection();
        }
    }

    /// Drop the selection; whether there was one.
    pub fn clear_selection(&mut self) -> bool {
        self.selecting = false;
        self.drag.take().is_some()
    }

    /// Decide what `ev` does. `main` is the orchestrator pane with its border, `main_inner` its
    /// screen, `regions` the subagent column as last drawn.
    pub fn route(
        &mut self,
        ev: &MouseEvent,
        main: Rect,
        main_inner: Rect,
        regions: &[Region],
        pane: PaneMouse,
    ) -> Vec<Action> {
        use MouseEventKind::*;
        let mut actions = Vec::new();

        if self.selecting {
            match ev.kind {
                Drag(MouseButton::Left) => {
                    if let Some(d) = &mut self.drag {
                        let head = mouse::clamped(d.area, ev.column, ev.row);
                        if head != d.selection.head {
                            d.selection.head = head;
                            actions.push(Action::Redraw);
                        }
                    }
                    return actions;
                }
                // A plain move or another press means the release was missed (outside the
                // window): finish the selection there.
                Up(_) | Moved | Down(_) => {
                    self.selecting = false;
                    if let Some(d) = &self.drag {
                        if d.selection.is_empty() {
                            self.drag = None;
                            actions.push(Action::Redraw);
                        } else {
                            actions.push(Action::Copy {
                                target: d.target.clone(),
                                area: d.area,
                                selection: d.selection,
                            });
                        }
                    }
                    if !matches!(ev.kind, Down(_)) {
                        return actions;
                    }
                }
                _ => return actions,
            }
        }

        if self.forwarding != 0 {
            let clamped = || {
                vec![Action::Forward(mouse::clamped(
                    main_inner, ev.column, ev.row,
                ))]
            };
            match ev.kind {
                Drag(_) => return clamped(),
                // Another button joins the drag; forwarding lasts until the last is released.
                Down(button) => {
                    self.forwarding |= button_bit(button);
                    return clamped();
                }
                Up(button) => {
                    self.forwarding &= !button_bit(button);
                    return clamped();
                }
                // The wheel is routed as usual, and the drag goes on.
                ScrollUp | ScrollDown | ScrollLeft | ScrollRight => {}
                // A move with no button down: a release was missed (outside the window).
                Moved => self.forwarding = 0,
            }
        }

        if matches!(ev.kind, Down(_)) && self.drag.take().is_some() {
            actions.push(Action::Redraw);
        }

        let at = Position::new(ev.column, ev.row);
        if main.contains(at) {
            let cell = mouse::relative(main_inner, ev.column, ev.row);
            if matches!(ev.kind, Down(_)) {
                actions.push(Action::Insert);
            }
            // Shift takes the mouse back from the program, for selecting.
            let program =
                pane.mode != MouseProtocolMode::None && !ev.modifiers.contains(KeyModifiers::SHIFT);
            if program {
                if let Some(cell) = cell {
                    if let Down(button) = ev.kind {
                        self.forwarding |= button_bit(button);
                    }
                    actions.push(Action::Forward(cell));
                }
                return actions;
            }
            let lines = WHEEL_LINES as isize;
            match ev.kind {
                ScrollUp | ScrollDown => {
                    let up = ev.kind == ScrollUp;
                    actions.push(if pane.alternate_screen {
                        Action::WheelArrows { up }
                    } else {
                        Action::ScrollMain(if up { lines } else { -lines })
                    });
                }
                Down(MouseButton::Left) => {
                    if let Some(cell) = cell {
                        self.start(Target::Main, main_inner, cell);
                    }
                }
                _ => {}
            }
        } else if let Some(region) = regions.iter().find(|r| r.area.contains(at)) {
            let lines = WHEEL_LINES as isize;
            match ev.kind {
                Down(button) => {
                    actions.push(Action::Focus(region.id.clone()));
                    let inner = region.inner();
                    if button == MouseButton::Left
                        && region.pane
                        && let Some(cell) = mouse::relative(inner, ev.column, ev.row)
                    {
                        self.start(Target::Subagent(region.id.clone()), inner, cell);
                    }
                }
                ScrollUp | ScrollDown if region.pane => {
                    let delta = if ev.kind == ScrollUp { -lines } else { lines };
                    actions.push(Action::ScrollSubagent {
                        id: region.id.clone(),
                        delta,
                    });
                }
                _ => {}
            }
        }
        actions
    }

    fn start(&mut self, target: Target, area: Rect, cell: Cell) {
        self.selecting = true;
        self.drag = Some(Drag {
            target,
            area,
            selection: Selection::at(cell),
        });
    }
}

impl App {
    pub(super) fn handle_mouse(&mut self, ev: MouseEvent, now: Instant) {
        let Some(areas) = self.areas else { return };
        let pane = {
            let parser = self.term.parser();
            let screen = parser.screen();
            PaneMouse {
                mode: screen.mouse_protocol_mode(),
                alternate_screen: screen.alternate_screen(),
            }
        };
        let actions = self
            .mouse
            .route(&ev, areas.main, areas.main_inner(), &self.regions, pane);
        for action in actions {
            self.apply(&ev, action, now);
        }
        // After the actions: a copy reads the screen its drag froze, and the press that ends
        // one drag may start another.
        if self.mouse.selecting() != Some(&Target::Main) {
            self.frozen = None;
        } else if self.frozen.is_none() || matches!(ev.kind, MouseEventKind::Down(_)) {
            self.frozen = Some(selection::freeze(self.term.parser().screen()));
        }
    }

    fn apply(&mut self, ev: &MouseEvent, action: Action, now: Instant) {
        match action {
            Action::Forward(cell) => {
                let bytes = {
                    let parser = self.term.parser();
                    let screen = parser.screen();
                    mouse::encode(
                        ev,
                        cell,
                        screen.mouse_protocol_mode(),
                        screen.mouse_protocol_encoding(),
                    )
                };
                if let Some(bytes) = bytes {
                    if self.term.scroll_to_live() {
                        self.view_seq += 1;
                    }
                    self.term.write(bytes);
                }
            }
            Action::ScrollMain(delta) => {
                self.term.scroll(delta);
                self.view_seq += 1;
            }
            Action::WheelArrows { up } => {
                let app_cursor = self.term.parser().screen().application_cursor();
                self.term.write(mouse::wheel_arrows(up, app_cursor));
            }
            Action::ScrollSubagent { id, delta } => {
                let Some(region) = self.regions.iter().find(|r| r.id == id) else {
                    return;
                };
                let inner = region.inner();
                let Some(agent) = self.column.get(&id) else {
                    return;
                };
                let total = subagent_view::content_len(agent, inner.width);
                let top = mouse::scroll_top(agent.scroll, delta, total, inner.height as usize);
                if top != agent.scroll {
                    self.column.set_scroll(&id, top);
                    self.column_seq += 1;
                }
            }
            Action::Insert => self.mode = Mode::Insert,
            Action::Focus(id) => {
                self.column.set_focus(Some(&id));
                self.column_seq += 1;
            }
            Action::Redraw => self.view_seq += 1,
            Action::Copy {
                target,
                area,
                selection,
            } => {
                let text = match target {
                    Target::Main => match &self.frozen {
                        Some(frozen) => selection::screen_text(frozen.screen(), &selection),
                        None => selection::screen_text(self.term.parser().screen(), &selection),
                    },
                    Target::Subagent(id) => match self.column.get(&id) {
                        Some(agent) => selection::lines_text(
                            &subagent_view::shown_text(agent, area),
                            &selection,
                        ),
                        None => String::new(),
                    },
                };
                if let Some(message) = notice::copied(&text) {
                    self.to_terminal.extend(clipboard::osc52(&text));
                    self.notices.show(message, now);
                    self.flash_until = Some(now + FLASH);
                }
                self.view_seq += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MouseEventKind::*;

    const MAIN: Rect = Rect::new(0, 0, 40, 20);
    const INNER: Rect = Rect::new(1, 1, 38, 18);
    const NONE: KeyModifiers = KeyModifiers::NONE;
    const LEFT: MouseButton = MouseButton::Left;

    fn ev(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }
    }

    fn regions() -> Vec<Region> {
        vec![
            Region {
                id: "a".into(),
                pane: true,
                area: Rect::new(40, 0, 20, 10),
            },
            Region {
                id: "b".into(),
                pane: false,
                area: Rect::new(40, 10, 20, 1),
            },
        ]
    }

    fn plain() -> PaneMouse {
        PaneMouse {
            mode: MouseProtocolMode::None,
            alternate_screen: false,
        }
    }

    fn mouse_mode() -> PaneMouse {
        PaneMouse {
            mode: MouseProtocolMode::ButtonMotion,
            alternate_screen: false,
        }
    }

    fn route(s: &mut State, e: MouseEvent, pane: PaneMouse) -> Vec<Action> {
        s.route(&e, MAIN, INNER, &regions(), pane)
    }

    fn cell(row: u16, col: u16) -> Cell {
        Cell { row, col }
    }

    #[test]
    fn wheel_scrolls_the_main_pane_or_sends_arrows_on_the_alternate_screen() {
        let mut s = State::default();
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 5, NONE), plain()),
            vec![Action::ScrollMain(3)]
        );
        assert_eq!(
            route(&mut s, ev(ScrollDown, 5, 5, NONE), plain()),
            vec![Action::ScrollMain(-3)]
        );
        let alt = PaneMouse {
            alternate_screen: true,
            ..plain()
        };
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 5, NONE), alt),
            vec![Action::WheelArrows { up: true }]
        );
    }

    #[test]
    fn a_program_that_asked_for_the_mouse_gets_it_in_pane_coordinates() {
        let mut s = State::default();
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 3, NONE), mouse_mode()),
            vec![Action::Forward(cell(2, 4))]
        );
        // The border is not part of its screen.
        assert_eq!(
            route(&mut s, ev(ScrollUp, 0, 3, NONE), mouse_mode()),
            vec![]
        );
        // A press is followed by its drags and release, clamped, even outside the pane.
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 5, 3, NONE), mouse_mode()),
            vec![Action::Insert, Action::Forward(cell(2, 4))]
        );
        assert_eq!(
            route(&mut s, ev(Drag(LEFT), 50, 3, NONE), mouse_mode()),
            vec![Action::Forward(cell(2, 37))]
        );
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 50, 30, NONE), mouse_mode()),
            vec![Action::Forward(cell(17, 37))]
        );
        // Over the column the mouse is wi's again.
        assert_eq!(
            route(&mut s, ev(ScrollUp, 45, 3, NONE), mouse_mode()),
            vec![Action::ScrollSubagent {
                id: "a".into(),
                delta: -3
            }]
        );
    }

    #[test]
    fn the_wheel_during_a_forwarded_drag_keeps_the_release_with_the_program() {
        let mut s = State::default();
        route(&mut s, ev(Down(LEFT), 5, 3, NONE), mouse_mode());
        // The wheel over the pane goes to the program, over the column to wi, as usual.
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 3, NONE), mouse_mode()),
            vec![Action::Forward(cell(2, 4))]
        );
        assert_eq!(
            route(&mut s, ev(ScrollUp, 45, 3, NONE), mouse_mode()),
            vec![Action::ScrollSubagent {
                id: "a".into(),
                delta: -3
            }]
        );
        // The drag and its release outside the pane still reach the program.
        assert_eq!(
            route(&mut s, ev(Drag(LEFT), 45, 3, NONE), mouse_mode()),
            vec![Action::Forward(cell(2, 37))]
        );
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 45, 3, NONE), mouse_mode()),
            vec![Action::Forward(cell(2, 37))]
        );
        // Then the column is wi's again.
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 45, 3, NONE), mouse_mode()),
            vec![Action::Focus("a".into())]
        );
    }

    #[test]
    fn forwarding_lasts_until_the_last_button_is_released() {
        let mut s = State::default();
        let right = MouseButton::Right;
        route(&mut s, ev(Down(LEFT), 5, 3, NONE), mouse_mode());
        // A second press outside the pane joins the drag.
        assert_eq!(
            route(&mut s, ev(Down(right), 45, 3, NONE), mouse_mode()),
            vec![Action::Forward(cell(2, 37))]
        );
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 45, 3, NONE), mouse_mode()),
            vec![Action::Forward(cell(2, 37))]
        );
        // The right button is still down: its release goes to the program too.
        assert_eq!(
            route(&mut s, ev(Up(right), 45, 4, NONE), mouse_mode()),
            vec![Action::Forward(cell(3, 37))]
        );
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 45, 3, NONE), mouse_mode()),
            vec![Action::Focus("a".into())]
        );
    }

    #[test]
    fn a_move_with_no_button_ends_forwarding() {
        let mut s = State::default();
        route(&mut s, ev(Down(LEFT), 5, 3, NONE), mouse_mode());
        // The release was missed; a plain move over the column is wi's.
        assert_eq!(route(&mut s, ev(Moved, 45, 3, NONE), mouse_mode()), vec![]);
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 45, 3, NONE), mouse_mode()),
            vec![Action::Focus("a".into())]
        );
    }

    #[test]
    fn dragging_selects_and_release_copies() {
        let mut s = State::default();
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 3, 2, NONE), plain()),
            vec![Action::Insert]
        );
        assert_eq!(s.selection(), Some((INNER, Selection::at(cell(1, 2)))));
        assert_eq!(
            route(&mut s, ev(Drag(LEFT), 10, 4, NONE), plain()),
            vec![Action::Redraw]
        );
        assert_eq!(route(&mut s, ev(Drag(LEFT), 10, 4, NONE), plain()), vec![]);
        let sel = Selection {
            anchor: cell(1, 2),
            head: cell(3, 9),
        };
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 10, 4, NONE), plain()),
            vec![Action::Copy {
                target: Target::Main,
                area: INNER,
                selection: sel
            }]
        );
        // It stays highlighted until the next click.
        assert_eq!(s.selection(), Some((INNER, sel)));
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 3, 2, NONE), plain()),
            vec![Action::Redraw, Action::Insert]
        );
    }

    #[test]
    fn a_click_without_a_drag_copies_nothing() {
        let mut s = State::default();
        route(&mut s, ev(Down(LEFT), 3, 2, NONE), plain());
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 3, 2, NONE), plain()),
            vec![Action::Redraw]
        );
        assert_eq!(s.selection(), None);
    }

    #[test]
    fn shift_selects_even_when_the_program_has_the_mouse() {
        let mut s = State::default();
        let shift = KeyModifiers::SHIFT;
        route(&mut s, ev(Down(LEFT), 3, 2, shift), mouse_mode());
        assert!(s.selection().is_some());
        route(&mut s, ev(Drag(LEFT), 6, 2, shift), mouse_mode());
        let out = route(&mut s, ev(Up(LEFT), 6, 2, shift), mouse_mode());
        assert!(matches!(out[..], [Action::Copy { .. }]), "{out:?}");
    }

    #[test]
    fn subagent_panes_scroll_focus_and_select() {
        let mut s = State::default();
        assert_eq!(
            route(&mut s, ev(ScrollDown, 45, 3, NONE), plain()),
            vec![Action::ScrollSubagent {
                id: "a".into(),
                delta: 3
            }]
        );
        // Rows don't scroll; clicking one focuses it.
        assert_eq!(route(&mut s, ev(ScrollDown, 45, 10, NONE), plain()), vec![]);
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 45, 10, NONE), plain()),
            vec![Action::Focus("b".into())]
        );
        assert_eq!(s.selection(), None);
        // In a pane a click focuses and starts a selection in its content area.
        route(&mut s, ev(Up(LEFT), 45, 10, NONE), plain());
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 45, 3, NONE), plain()),
            vec![Action::Focus("a".into())]
        );
        let inner = Rect::new(41, 1, 18, 8);
        assert_eq!(s.selection(), Some((inner, Selection::at(cell(2, 4)))));
        route(&mut s, ev(Drag(LEFT), 0, 0, NONE), plain());
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 0, 0, NONE), plain()),
            vec![Action::Copy {
                target: Target::Subagent("a".into()),
                area: inner,
                selection: Selection {
                    anchor: cell(2, 4),
                    head: cell(0, 0)
                }
            }]
        );
    }

    #[test]
    fn a_missed_release_ends_the_selection_on_the_next_event() {
        let mut s = State::default();
        route(&mut s, ev(Down(LEFT), 3, 2, NONE), plain());
        route(&mut s, ev(Drag(LEFT), 8, 2, NONE), plain());
        let out = route(&mut s, ev(Moved, 9, 9, NONE), plain());
        assert!(matches!(out[..], [Action::Copy { .. }]), "{out:?}");
        // Wheel works again afterwards.
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 5, NONE), plain()),
            vec![Action::ScrollMain(3)]
        );
    }
}
