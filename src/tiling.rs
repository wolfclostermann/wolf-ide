//! Where the panes of a workspace's main area go (SPEC §4.2 "Tiling the main area"), and which of
//! them lies in a direction. Pure: the same area, panes, focus history and minimum always give the
//! same layout, so a window that shrinks and grows again is back where it was.

use std::cmp::Reverse;
use std::sync::atomic::{AtomicU64, Ordering};

use ratatui::layout::Rect;
use ratatui::widgets::Block;

/// The fewest rows an open pane keeps when the collapsed ones want the rest: its border and a line.
const LEAST_HEIGHT: u16 = 3;

/// Tells panes apart for as long as `wi` runs, whatever workspace and place they are in. They are in the
/// order the panes were opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneId(u64);

impl PaneId {
    /// An id no other pane has.
    pub fn next() -> PaneId {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        PaneId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A pane to be laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub id: PaneId,
    /// Higher for one focused later. The highest is the focused one.
    pub focused_at: u64,
}

/// The smallest a pane is made to fit others in, border included. The width counts only for panes
/// side by side: one above another is as wide as it would be alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Min {
    pub width: u16,
    pub height: u16,
}

/// Where a pane is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    pub id: PaneId,
    /// Open, or collapsed to a one-line row.
    pub open: bool,
    /// Its border included. Empty for a row there is no room for.
    pub area: Rect,
}

impl Tile {
    /// Its content area: what its program gets as its screen.
    pub fn inner(&self) -> Rect {
        if self.open {
            Block::bordered().inner(self.area)
        } else {
            self.area
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Down,
    Up,
    Right,
}

/// Lay out `slots` in `area`: the open panes in their order, in at most two rows, then the
/// collapsed ones in theirs, a line each at the bottom.
///
/// As many are open as fit at `min`, and always at least one; those focused longest ago
/// collapse. With `zoomed` there is only the focused one, over the whole area.
pub fn tile(area: Rect, slots: &[Slot], min: Min, zoomed: bool) -> Vec<Tile> {
    let mut latest: Vec<&Slot> = slots.iter().collect();
    latest.sort_by_key(|s| Reverse(s.focused_at));
    let Some(focused) = latest.first() else {
        return Vec::new();
    };
    if zoomed {
        return vec![Tile {
            id: focused.id,
            open: true,
            area,
        }];
    }

    let rows_for = |open: usize| {
        let room = area.height.saturating_sub(LEAST_HEIGHT);
        u16::try_from(slots.len() - open).map_or(room, |rows| rows.min(room))
    };
    let body_for = |open: usize| Rect {
        height: area.height - rows_for(open),
        ..area
    };
    let (open, columns) = (2..=slots.len())
        .rev()
        .find_map(|open| Some((open, columns(open, body_for(open), min)?)))
        .unwrap_or((1, vec![1]));
    latest.truncate(open);

    let areas = grid(body_for(open), &columns);
    let (opened, collapsed): (Vec<&Slot>, Vec<&Slot>) =
        slots.iter().partition(|s| latest.contains(s));
    let first_row = area.bottom() - rows_for(open);
    let row = |i: usize| match u16::try_from(i) {
        Ok(i) if i < rows_for(open) => Rect::new(area.x, first_row + i, area.width, 1),
        _ => Rect::ZERO,
    };
    let open = opened.iter().zip(areas).map(|(slot, area)| Tile {
        id: slot.id,
        open: true,
        area,
    });
    let rows = collapsed.iter().enumerate().map(|(i, slot)| Tile {
        id: slot.id,
        open: false,
        area: row(i),
    });
    open.chain(rows).collect()
}

/// How many panes go in each row of the grid for `panes` in `area`, or `None` if they don't fit.
/// Two go side by side if they can; more in two rows if they can, the upper one with the odd one.
fn columns(panes: usize, area: Rect, min: Min) -> Option<Vec<usize>> {
    let one = vec![panes];
    let two = vec![panes.div_ceil(2), panes / 2];
    let fits = |grid: &Vec<usize>| {
        let least = if grid[0] > 1 { min.width } else { 0 };
        let min_width = usize::from(least.max(LEAST_HEIGHT));
        let min_height = usize::from(min.height.max(LEAST_HEIGHT));
        usize::from(area.width) / grid[0] >= min_width
            && usize::from(area.height) / grid.len() >= min_height
    };
    let preferred = if panes <= 2 { [one, two] } else { [two, one] };
    preferred.into_iter().find(fits)
}

/// Divide `area` evenly into a row for each of `columns`, with that many panes in it.
fn grid(area: Rect, columns: &[usize]) -> Vec<Rect> {
    let mut areas = Vec::new();
    for (row, (y, height)) in split(area.height, columns.len()).enumerate() {
        for (x, width) in split(area.width, columns[row]) {
            areas.push(Rect::new(area.x + x, area.y + y, width, height));
        }
    }
    areas
}

/// `len` cells in `parts` as equal as can be, the first ones getting what is left over: where each
/// starts and how long it is. No more than `len` parts, or a single one.
fn split(len: u16, parts: usize) -> impl Iterator<Item = (u16, u16)> {
    let parts = u16::try_from(parts).unwrap_or(u16::MAX).max(1);
    let (each, over) = (len / parts, len % parts);
    (0..parts).map(move |i| (i * each + i.min(over), each + u16::from(i < over)))
}

/// The pane to go to from the focused one, laid out as `tiles`: the nearest open one that lies
/// beside it in that direction, and of several the one focused last. Down from the lowest goes to
/// the collapsed ones, to the next in the order of `slots`, so that going on reaches each of them
/// in turn.
pub fn towards(tiles: &[Tile], slots: &[Slot], direction: Direction) -> Option<PaneId> {
    let focused = slots.iter().max_by_key(|s| s.focused_at)?;
    let from = tiles.iter().find(|t| t.id == focused.id && t.open)?.area;
    let focused_at = |id| slots.iter().find(|s| s.id == id).map(|s| s.focused_at);
    // How far away it is, if it lies that way.
    let distance = |to: Rect| {
        let beside = to.top() < from.bottom() && from.top() < to.bottom();
        let above = to.left() < from.right() && from.left() < to.right();
        match direction {
            Direction::Left if beside => from.left().checked_sub(to.right()),
            Direction::Right if beside => to.left().checked_sub(from.right()),
            Direction::Up if above => from.top().checked_sub(to.bottom()),
            Direction::Down if above => to.top().checked_sub(from.bottom()),
            _ => None,
        }
    };
    let open = tiles.iter().filter(|t| t.open);
    let nearest = open
        .filter_map(|t| Some((distance(t.area)?, Reverse(focused_at(t.id)), t.id)))
        .min_by_key(|&(distance, latest, _)| (distance, latest));
    if let Some((_, _, id)) = nearest {
        return Some(id);
    }
    if direction != Direction::Down {
        return None;
    }
    let start = slots.iter().position(|s| s.id == focused.id)?;
    let collapsed = |id| tiles.iter().any(|t| t.id == id && !t.open);
    let mut after = slots.iter().cycle().skip(start + 1).take(slots.len());
    after.find(|s| collapsed(s.id)).map(|s| s.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Direction::{Down, Left, Right, Up};

    const MIN: Min = Min {
        width: 80,
        height: 12,
    };

    /// Panes in order, focused last at these times.
    fn slots(focused_at: &[u64]) -> Vec<Slot> {
        let slot = |(i, &focused_at)| Slot {
            id: PaneId(i as u64),
            focused_at,
        };
        focused_at.iter().enumerate().map(slot).collect()
    }

    fn area(width: u16, height: u16) -> Rect {
        Rect::new(24, 0, width, height)
    }

    /// The tiles as `(pane, open, x, y, width, height)`, for an area at 0, 0.
    fn layout(width: u16, height: u16, focused_at: &[u64]) -> Vec<(u64, bool, [u16; 4])> {
        let area = Rect::new(0, 0, width, height);
        let tiles = tile(area, &slots(focused_at), MIN, false);
        let all = tiles.iter().map(|t| {
            let a = t.area;
            (t.id.0, t.open, [a.x, a.y, a.width, a.height])
        });
        all.collect()
    }

    fn open_ids(tiles: &[Tile]) -> Vec<u64> {
        tiles.iter().filter(|t| t.open).map(|t| t.id.0).collect()
    }

    #[test]
    fn one_pane_fills_the_area_whatever_its_size() {
        for (w, h) in [(200, 60), (80, 12), (79, 11), (10, 3), (1, 1), (0, 0)] {
            assert_eq!(layout(w, h, &[1]), [(0, true, [0, 0, w, h])]);
        }
        assert_eq!(tile(area(100, 30), &[], MIN, false), []);
        assert_eq!(tile(area(100, 30), &[], MIN, true), []);
    }

    #[test]
    fn two_go_side_by_side_else_one_above_the_other_else_one_collapses() {
        let two = &[1, 2];
        assert_eq!(
            layout(161, 30, two),
            [(0, true, [0, 0, 81, 30]), (1, true, [81, 0, 80, 30])]
        );
        assert_eq!(
            layout(159, 25, two),
            [(0, true, [0, 0, 159, 13]), (1, true, [0, 13, 159, 12])]
        );
        // Narrower than the minimum, neither would be wider alone.
        assert_eq!(
            layout(50, 24, two),
            [(0, true, [0, 0, 50, 12]), (1, true, [0, 12, 50, 12])]
        );
        // Too low for two.
        for (w, h) in [(159, 23), (50, 23)] {
            assert_eq!(
                layout(w, h, two),
                [(1, true, [0, 0, w, h - 1]), (0, false, [0, h - 1, w, 1])]
            );
        }
    }

    #[test]
    fn more_go_in_two_rows_and_never_more() {
        assert_eq!(
            layout(160, 24, &[1, 2, 3]),
            [
                (0, true, [0, 0, 80, 12]),
                (1, true, [80, 0, 80, 12]),
                (2, true, [0, 12, 160, 12])
            ]
        );
        assert_eq!(
            layout(160, 24, &[1, 2, 3, 4]),
            [
                (0, true, [0, 0, 80, 12]),
                (1, true, [80, 0, 80, 12]),
                (2, true, [0, 12, 80, 12]),
                (3, true, [80, 12, 80, 12])
            ]
        );
        // Low and wide: one row.
        let row = layout(240, 20, &[1, 2, 3]);
        assert!(row.iter().all(|t| t.1 && t.2[1] == 0 && t.2[2] == 80));
        // High and narrow: still two rows, the others collapse.
        let high = layout(100, 200, &[1, 2, 3, 4]);
        assert_eq!(high.iter().filter(|t| t.1).count(), 2);
    }

    #[test]
    fn those_focused_longest_ago_collapse_and_the_rows_cost_height() {
        // A 2x2 grid needs 24 lines, and the fifth pane another.
        assert_eq!(
            layout(160, 25, &[5, 1, 4, 2, 3]),
            [
                (0, true, [0, 0, 80, 12]),
                (2, true, [80, 0, 80, 12]),
                (3, true, [0, 12, 80, 12]),
                (4, true, [80, 12, 80, 12]),
                (1, false, [0, 24, 160, 1])
            ]
        );
        // With 24 there is one row of two, and three collapsed.
        assert_eq!(
            layout(160, 24, &[5, 1, 4, 2, 3]),
            [
                (0, true, [0, 0, 80, 21]),
                (2, true, [80, 0, 80, 21]),
                (1, false, [0, 21, 160, 1]),
                (3, false, [0, 22, 160, 1]),
                (4, false, [0, 23, 160, 1])
            ]
        );
    }

    #[test]
    fn the_open_pane_keeps_a_line_when_there_is_no_room_for_the_rows() {
        assert_eq!(
            layout(20, 5, &[1, 4, 2, 3]),
            [
                (1, true, [0, 0, 20, 3]),
                (0, false, [0, 3, 20, 1]),
                (2, false, [0, 4, 20, 1]),
                (3, false, [0, 0, 0, 0])
            ]
        );
        assert_eq!(layout(20, 2, &[1, 2])[0], (1, true, [0, 0, 20, 2]));
    }

    #[test]
    fn a_tiny_minimum_still_leaves_every_pane_a_line() {
        let min = Min {
            width: 1,
            height: 1,
        };
        for (w, h) in [(9, 9), (40, 7), (3, 40)] {
            let tiles = tile(area(w, h), &slots(&[1, 2, 3, 4, 5, 6, 7, 8]), min, false);
            for t in tiles.iter().filter(|t| t.open) {
                assert!(!t.inner().is_empty(), "{w}x{h}: {t:?}");
            }
        }
    }

    #[test]
    fn zoomed_the_focused_pane_has_the_whole_area() {
        let area = area(200, 50);
        let focused = Tile {
            id: PaneId(1),
            open: true,
            area,
        };
        assert_eq!(tile(area, &slots(&[1, 9, 3]), MIN, true), [focused]);
        assert_eq!(towards(&[focused], &slots(&[1, 9, 3]), Down), None);
        assert_eq!(towards(&[focused], &slots(&[1, 9, 3]), Left), None);
    }

    /// Whatever the size and number: every pane is there once, the open ones and the rows cover
    /// the area without overlapping, no pane is below the minimum unless it is the only one open
    /// or as wide as the area, the focused one is open, and a bigger area never opens fewer.
    #[test]
    fn every_size_and_number_keeps_the_rules() {
        let count = |tiles: &[Tile]| tiles.iter().filter(|t| t.open).count();
        for n in 1..=7u64 {
            // Pane 0 is the oldest, except that the focus went back to the middle one.
            let mut focused_at: Vec<u64> = (0..n).collect();
            focused_at[n as usize / 2] = n;
            let slots = slots(&focused_at);
            for w in (0..=420).step_by(7) {
                for h in 0..=70 {
                    let area = area(w, h);
                    let tiles = tile(area, &slots, MIN, false);
                    assert_eq!(tiles.len() as u64, n);
                    assert!(open_ids(&tiles).contains(&(n / 2)));
                    let covered: u32 = tiles.iter().map(|t| t.area.area()).sum();
                    assert_eq!(covered, area.area(), "{n} in {w}x{h}: {tiles:?}");
                    for (i, a) in tiles.iter().enumerate() {
                        assert_eq!(a.area.intersection(area).area(), a.area.area());
                        for b in &tiles[i + 1..] {
                            assert!(a.area.intersection(b.area).is_empty());
                        }
                        if a.open && count(&tiles) > 1 {
                            assert!(a.area.width >= MIN.width || a.area.width == w);
                            assert!(a.area.height >= MIN.height);
                        }
                    }
                    let taller = tile(Rect::new(24, 0, w, h + 1), &slots, MIN, false);
                    let wider = tile(Rect::new(24, 0, w + 7, h), &slots, MIN, false);
                    assert!(count(&taller) >= count(&tiles) && count(&wider) >= count(&tiles));
                }
            }
        }
    }

    #[test]
    fn focus_moving_among_the_open_panes_moves_none_of_them() {
        for (w, h) in [(160, 26), (100, 30), (240, 13)] {
            let mut slots = slots(&[1, 2, 3, 4, 5]);
            let before = tile(area(w, h), &slots, MIN, false);
            let ids = open_ids(&before);
            for (step, &id) in ids.iter().chain(ids.iter().rev()).enumerate() {
                slots[id as usize].focused_at = 10 + step as u64;
                assert_eq!(tile(area(w, h), &slots, MIN, false), before);
            }
        }
    }

    /// Focus panes the way the keys do, and say where that ends up.
    fn walk(area: Rect, slots: &mut [Slot], keys: &[Direction]) -> Vec<Option<u64>> {
        let step = |&key: &Direction| {
            let tiles = tile(area, slots, MIN, false);
            let to = towards(&tiles, slots, key);
            if let Some(to) = to {
                let now = slots.iter().map(|s| s.focused_at).max().unwrap() + 1;
                slots[to.0 as usize].focused_at = now;
            }
            to.map(|id| id.0)
        };
        keys.iter().map(step).collect()
    }

    #[test]
    fn directions_go_to_the_pane_there() {
        // 0 1
        // 2 3, with 0 focused.
        let four = &[4, 1, 2, 3];
        let walked = walk(
            area(160, 24),
            &mut slots(four),
            &[Left, Up, Right, Right, Down, Down, Left, Up, Left],
        );
        assert_eq!(
            walked,
            [
                None,
                None,
                Some(1),
                None,
                Some(3),
                None,
                Some(2),
                Some(0),
                None
            ]
        );
        // The nearest in a row of three.
        let mut three = slots(&[1, 2, 3]);
        let walked = walk(area(240, 13), &mut three, &[Left, Left, Right, Right]);
        assert_eq!(walked, [Some(1), Some(0), Some(1), Some(2)]);
    }

    /// Two above one: up goes back to the one the focus came from.
    #[test]
    fn of_several_that_way_the_one_focused_last_is_chosen() {
        for from in [0, 1] {
            let mut slots = slots(&[1, 1, 0]);
            slots[from].focused_at = 2;
            let walked = walk(area(160, 24), &mut slots, &[Down, Up]);
            assert_eq!(walked, [Some(2), Some(from as u64)]);
        }
    }

    #[test]
    fn going_down_opens_each_collapsed_pane_in_turn() {
        // One fits: each opens the next, and round again.
        let walked = walk(area(79, 20), &mut slots(&[4, 1, 2, 3]), &[Down; 5]);
        assert_eq!(walked, [Some(1), Some(2), Some(3), Some(0), Some(1)]);
        // Two side by side.
        let mut four = slots(&[4, 3, 1, 2]);
        let walked = walk(area(160, 14), &mut four, &[Down; 4]);
        assert_eq!(walked, [Some(2), Some(3), Some(0), Some(1)]);
        // One there is no room to draw is reached too.
        let walked = walk(area(20, 4), &mut slots(&[3, 1, 2]), &[Down; 3]);
        assert_eq!(walked, [Some(1), Some(2), Some(0)]);
    }
}
