//! What the mouse does (SPEC §4.4 "Mouse"). [`State::route`] decides, from where an event lands
//! and what the program there asked for, a list of [`Action`]s;
//! [`Workspace::handle_mouse`](super::Workspace::handle_mouse) carries them out. The decision is
//! kept apart so it can be tested without a PTY.

use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use vt100::MouseProtocolMode;

use crate::mouse::{self, Cell, WHEEL_LINES};
use crate::selection::Selection;
use crate::subagent_view::Region;
use crate::tiling::{PaneId, Tile};

/// Which pane a selection is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Pane(PaneId),
    Subagent(String),
}

/// What a pane's program wants from the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneMouse {
    pub mode: MouseProtocolMode,
    pub alternate_screen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Report the event to the pane's program at this cell of its screen.
    Forward(PaneId, Cell),
    /// Scroll the pane's view this many lines back (negative: forward).
    ScrollPane(PaneId, isize),
    /// Send arrow keys for the wheel (alternate screen without mouse reporting).
    WheelArrows { pane: PaneId, up: bool },
    /// Scroll a subagent pane this many lines (negative: up, to older lines).
    ScrollSubagent { id: String, delta: isize },
    /// A click in a pane of the main area: focus it, and back to INSERT.
    Insert(PaneId),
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

/// Buttons pressed on a pane's program: while any is down, drags, presses and releases follow them
/// there even outside the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Forwarding {
    pane: PaneId,
    /// Bits by [`button_bit`]; never 0.
    buttons: u8,
    /// The cell last forwarded.
    at: Cell,
}

/// There is one pointer, so at most one selection and one forwarded drag in all the panes.
#[derive(Debug, Default)]
pub struct State {
    /// The selection, while dragged and after (it stays highlighted until the next click or
    /// input to the pane).
    drag: Option<Drag>,
    /// The left button is down on a selection.
    selecting: bool,
    forwarding: Option<Forwarding>,
    /// The pane of the main area that the last button was pressed in, if any.
    pressed_in: Option<PaneId>,
}

/// What [`State::interrupt`] cut short.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Interrupted {
    /// A button was down, on a selection or on the program.
    pub held: bool,
    /// Releases a program is owed: the buttons pressed on it, at the cell it last heard of.
    pub releases: Vec<(PaneId, MouseButton, Cell)>,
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

    /// Whether a button pressed on a program is still down.
    pub fn forwarding(&self) -> bool {
        self.forwarding.is_some()
    }

    /// The pane a selection is being dragged in: what it shows stays still until the release.
    pub fn selecting(&self) -> Option<&Target> {
        self.drag
            .as_ref()
            .filter(|_| self.selecting)
            .map(|d| &d.target)
    }

    /// The pane of the main area that a drag is in, or that has the finished selection.
    pub fn pane(&self) -> Option<PaneId> {
        let selected = self.drag.as_ref().and_then(|d| match d.target {
            Target::Pane(id) => Some(id),
            Target::Subagent(_) => None,
        });
        self.forwarding.map(|f| f.pane).or(selected)
    }

    /// The pane that [`State::pane`] gives has its content area at `inner` now.
    pub fn pane_moved(&mut self, inner: Rect) {
        if let Some(d) = &mut self.drag
            && matches!(d.target, Target::Pane(_))
        {
            d.area = inner;
        }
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

    /// End a drag in progress, because its pane is no longer shown. A selection being dragged is
    /// dropped; a finished one stays.
    pub fn interrupt(&mut self) -> Interrupted {
        let held = self.selecting || self.forwarding.is_some();
        if self.selecting {
            self.clear_selection();
        }
        let mut releases = Vec::new();
        if let Some(f) = self.forwarding.take() {
            for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
                if f.buttons & button_bit(button) != 0 {
                    releases.push((f.pane, button, f.at));
                }
            }
        }
        Interrupted { held, releases }
    }

    /// Decide what `ev` does. `tiles` are the panes of the main area and `regions` the subagent
    /// column, as last drawn; `wants` says what a pane's program wants, if it has one.
    pub fn route(
        &mut self,
        ev: &MouseEvent,
        tiles: &[Tile],
        regions: &[Region],
        wants: impl Fn(PaneId) -> Option<PaneMouse>,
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

        if let Some(f) = &mut self.forwarding {
            let tile = tiles.iter().find(|t| t.id == f.pane);
            let inner = tile.map_or(Rect::ZERO, Tile::inner);
            let cell = mouse::clamped(inner, ev.column, ev.row);
            let forward = vec![Action::Forward(f.pane, cell)];
            match ev.kind {
                Drag(_) => {
                    f.at = cell;
                    return forward;
                }
                // Another button joins the drag; forwarding lasts until the last is released.
                Down(button) => {
                    f.buttons |= button_bit(button);
                    f.at = cell;
                    return forward;
                }
                Up(button) => {
                    f.buttons &= !button_bit(button);
                    if f.buttons == 0 {
                        self.forwarding = None;
                    }
                    return forward;
                }
                // The wheel is routed as usual, and the drag goes on.
                ScrollUp | ScrollDown | ScrollLeft | ScrollRight => {}
                // A move with no button down: a release was missed (outside the window).
                Moved => self.forwarding = None,
            }
        }

        let at = Position::new(ev.column, ev.row);
        let tile = tiles.iter().find(|t| t.area.contains(at));
        if matches!(ev.kind, Down(_)) {
            self.pressed_in = tile.map(|t| t.id);
            if self.drag.take().is_some() {
                actions.push(Action::Redraw);
            }
        }

        if let Some(tile) = tile {
            let pane = tile.id;
            let cell = mouse::relative(tile.inner(), ev.column, ev.row);
            if matches!(ev.kind, Down(_)) {
                actions.push(Action::Insert(pane));
            }
            if !tile.open {
                return actions;
            }
            // The rest of a drag begun in another pane is not this one's.
            if matches!(ev.kind, Drag(_) | Up(_)) && self.pressed_in.is_some_and(|p| p != pane) {
                return actions;
            }
            let program = wants(pane);
            // Shift takes the mouse back from the program, for selecting.
            if program.is_some_and(|p| p.mode != MouseProtocolMode::None)
                && !ev.modifiers.contains(KeyModifiers::SHIFT)
            {
                if let Some(cell) = cell {
                    if let Down(button) = ev.kind {
                        self.forwarding = Some(Forwarding {
                            pane,
                            buttons: button_bit(button),
                            at: cell,
                        });
                    }
                    actions.push(Action::Forward(pane, cell));
                }
                return actions;
            }
            let lines = WHEEL_LINES as isize;
            match ev.kind {
                ScrollUp | ScrollDown => {
                    let up = ev.kind == ScrollUp;
                    actions.push(if program.is_some_and(|p| p.alternate_screen) {
                        Action::WheelArrows { pane, up }
                    } else {
                        Action::ScrollPane(pane, if up { lines } else { -lines })
                    });
                }
                // Text is selected on a program's screen only.
                Down(MouseButton::Left) if program.is_some() => {
                    if let Some(cell) = cell {
                        self.start(Target::Pane(pane), tile.inner(), cell);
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

    /// The only pane.
    fn main() -> PaneId {
        static ID: std::sync::OnceLock<PaneId> = std::sync::OnceLock::new();
        *ID.get_or_init(PaneId::next)
    }

    fn forward(cell: Cell) -> Action {
        Action::Forward(main(), cell)
    }

    fn scroll(lines: isize) -> Action {
        Action::ScrollPane(main(), lines)
    }

    fn insert() -> Action {
        Action::Insert(main())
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
        let tile = Tile {
            id: main(),
            open: true,
            area: MAIN,
        };
        assert_eq!(tile.inner(), INNER);
        s.route(&e, &[tile], &regions(), |_| Some(pane))
    }

    fn cell(row: u16, col: u16) -> Cell {
        Cell { row, col }
    }

    #[test]
    fn wheel_scrolls_the_main_pane_or_sends_arrows_on_the_alternate_screen() {
        let mut s = State::default();
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 5, NONE), plain()),
            vec![scroll(3)]
        );
        assert_eq!(
            route(&mut s, ev(ScrollDown, 5, 5, NONE), plain()),
            vec![scroll(-3)]
        );
        let alt = PaneMouse {
            alternate_screen: true,
            ..plain()
        };
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 5, NONE), alt),
            vec![Action::WheelArrows {
                pane: main(),
                up: true
            }]
        );
    }

    #[test]
    fn a_program_that_asked_for_the_mouse_gets_it_in_pane_coordinates() {
        let mut s = State::default();
        assert_eq!(
            route(&mut s, ev(ScrollUp, 5, 3, NONE), mouse_mode()),
            vec![forward(cell(2, 4))]
        );
        // The border is not part of its screen.
        assert_eq!(
            route(&mut s, ev(ScrollUp, 0, 3, NONE), mouse_mode()),
            vec![]
        );
        // A press is followed by its drags and release, clamped, even outside the pane.
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 5, 3, NONE), mouse_mode()),
            vec![insert(), forward(cell(2, 4))]
        );
        assert_eq!(
            route(&mut s, ev(Drag(LEFT), 50, 3, NONE), mouse_mode()),
            vec![forward(cell(2, 37))]
        );
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 50, 30, NONE), mouse_mode()),
            vec![forward(cell(17, 37))]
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
            vec![forward(cell(2, 4))]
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
            vec![forward(cell(2, 37))]
        );
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 45, 3, NONE), mouse_mode()),
            vec![forward(cell(2, 37))]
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
            vec![forward(cell(2, 37))]
        );
        assert_eq!(
            route(&mut s, ev(Up(LEFT), 45, 3, NONE), mouse_mode()),
            vec![forward(cell(2, 37))]
        );
        // The right button is still down: its release goes to the program too.
        assert_eq!(
            route(&mut s, ev(Up(right), 45, 4, NONE), mouse_mode()),
            vec![forward(cell(3, 37))]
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
            vec![insert()]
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
                target: Target::Pane(main()),
                area: INNER,
                selection: sel
            }]
        );
        // It stays highlighted until the next click.
        assert_eq!(s.selection(), Some((INNER, sel)));
        assert_eq!(
            route(&mut s, ev(Down(LEFT), 3, 2, NONE), plain()),
            vec![Action::Redraw, insert()]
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

    /// Two panes one above the other, and a collapsed one.
    fn tiled() -> [Tile; 3] {
        let tile = |y, height, open| Tile {
            id: PaneId::next(),
            open,
            area: Rect::new(0, y, 40, height),
        };
        [tile(0, 10, true), tile(10, 9, true), tile(19, 1, false)]
    }

    #[test]
    fn events_go_to_the_pane_under_the_pointer() {
        let tiles = tiled();
        let [top, bottom, row] = tiles.map(|t| t.id);
        let mut s = State::default();
        // Only the lower one's program wants the mouse.
        let wants = |id| Some(if id == bottom { mouse_mode() } else { plain() });
        let mut route = |kind, y| s.route(&ev(kind, 5, y, NONE), &tiles, &regions(), wants);
        assert_eq!(route(ScrollUp, 3), [Action::ScrollPane(top, 3)]);
        assert_eq!(route(ScrollUp, 13), [Action::Forward(bottom, cell(2, 4))]);
        assert_eq!(route(ScrollUp, 19), [], "a row doesn't scroll");
        assert_eq!(route(Down(LEFT), 19), [Action::Insert(row)]);
        assert_eq!(route(Up(LEFT), 19), []);
        let forwarded = |y| Action::Forward(bottom, cell(y, 4));
        assert_eq!(
            route(Down(LEFT), 13),
            [Action::Insert(bottom), forwarded(2)]
        );
        // It stays with that pane, at its edge.
        assert_eq!(route(Drag(LEFT), 3), [forwarded(0)]);
        assert_eq!(route(Up(LEFT), 3), [forwarded(0)]);
    }

    #[test]
    fn a_drag_begun_in_one_pane_is_none_of_anothers() {
        let tiles = tiled();
        let [top, bottom, _] = tiles.map(|t| t.id);
        let mut s = State::default();
        let wants = |id| Some(if id == bottom { mouse_mode() } else { plain() });
        let route =
            |s: &mut State, kind, y| s.route(&ev(kind, 5, y, NONE), &tiles, &regions(), wants);
        // Selecting: clamped to the pane it began in.
        route(&mut s, Down(LEFT), 3);
        route(&mut s, Drag(LEFT), 15);
        let Some((area, selection)) = s.selection() else {
            panic!("no selection");
        };
        assert_eq!((area, selection.head), (tiles[0].inner(), cell(7, 4)));
        assert_eq!(s.pane(), Some(top));
        let out = route(&mut s, Up(LEFT), 15);
        assert!(matches!(out[..], [Action::Copy { .. }]), "{out:?}");
        // A press that selects nothing, on the border or with another button.
        for (button, y) in [(LEFT, 0), (MouseButton::Right, 3)] {
            route(&mut s, Down(button), y);
            assert_eq!(route(&mut s, Drag(button), 13), []);
            assert_eq!(route(&mut s, Up(button), 13), []);
        }
        // Without a program there is nothing to select or to report to.
        let mut route = |kind| s.route(&ev(kind, 5, 3, NONE), &tiles, &regions(), |_| None);
        assert_eq!(route(Down(LEFT)), [Action::Insert(top)]);
        assert_eq!(route(Drag(LEFT)), []);
        assert_eq!(route(ScrollDown), [Action::ScrollPane(top, -3)]);
        assert_eq!(s.selection(), None);
    }

    #[test]
    fn interrupting_a_drag_drops_its_selection_but_not_a_finished_one() {
        let mut s = State::default();
        route(&mut s, ev(Down(LEFT), 3, 2, NONE), plain());
        route(&mut s, ev(Drag(LEFT), 8, 2, NONE), plain());
        let held = Interrupted {
            held: true,
            releases: vec![],
        };
        assert_eq!(s.interrupt(), held);
        assert_eq!((s.selection(), s.selecting()), (None, None));

        route(&mut s, ev(Down(LEFT), 3, 2, NONE), plain());
        route(&mut s, ev(Drag(LEFT), 8, 2, NONE), plain());
        route(&mut s, ev(Up(LEFT), 8, 2, NONE), plain());
        assert_eq!(s.interrupt(), Interrupted::default());
        assert!(s.selection().is_some());
    }

    #[test]
    fn interrupting_a_forwarded_drag_owes_the_program_its_releases() {
        let mut s = State::default();
        route(&mut s, ev(Down(LEFT), 5, 3, NONE), mouse_mode());
        route(
            &mut s,
            ev(Down(MouseButton::Middle), 6, 3, NONE),
            mouse_mode(),
        );
        route(&mut s, ev(Drag(LEFT), 50, 4, NONE), mouse_mode());
        let owed = Interrupted {
            held: true,
            releases: vec![
                (main(), LEFT, cell(3, 37)),
                (main(), MouseButton::Middle, cell(3, 37)),
            ],
        };
        assert_eq!(s.interrupt(), owed);
        assert_eq!(s.interrupt(), Interrupted::default(), "owed once");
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
            vec![scroll(3)]
        );
    }
}
