//! Where the panes of a workspace's main area go (SPEC §4.2 "Tiling the main area").

use std::sync::atomic::{AtomicU64, Ordering};

use ratatui::layout::Rect;
use ratatui::widgets::Block;

/// Tells panes apart for as long as `wi` runs, whatever workspace and place they are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PaneId(u64);

impl PaneId {
    /// An id no other pane has.
    pub fn next() -> PaneId {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        PaneId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Where a pane is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    pub id: PaneId,
    /// Its border included.
    pub area: Rect,
}

impl Tile {
    /// Its content area: what its program gets as its screen.
    pub fn inner(&self) -> Rect {
        Block::bordered().inner(self.area)
    }
}
