//! The subagent column (SPEC §5.2–5.3): the model behind the read-only subagent panes. Per
//! subagent: its meta, the items a pane shows, status and timing. For the column: which
//! subagents get full panes and which collapse to rows, focus, and each pane's mode.
//!
//! No drawing here: a renderer asks [`Column::layout`] what to draw and reads [`Subagent`]s.
//! Time is always passed in (`now`), so the rules are testable without a clock.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use crate::transcript::{Event, Meta, Record, SessionWatcher, ToolResult, Update};

/// `[subagents]` config (SPEC §5.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// How many subagents get full panes; the rest are one-line rows.
    pub max_panes: usize,
    /// A finished subagent collapses to a row this long after its last activity.
    pub collapse_finished_after: Duration,
    /// Mode of a new pane.
    pub default_mode: PaneMode,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_panes: 3,
            collapse_finished_after: Duration::from_secs(60),
            default_mode: PaneMode::Full,
        }
    }
}

/// What a pane shows (`f` toggles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaneMode {
    /// Everything: messages, thinking markers, tool calls with result lines and bodies.
    #[default]
    Full,
    /// Only messages ([`Item::is_message`]).
    MessagesOnly,
}

impl PaneMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::Full => Self::MessagesOnly,
            Self::MessagesOnly => Self::Full,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    /// `meta.json` says `finished` and the last turn wasn't cut off.
    Done,
    /// The last thing in the transcript is an interruption or an API error.
    Failed,
}

/// One entry of a subagent pane, in transcript order.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// A message to the subagent: its prompt first, later `SendMessage`s.
    User(String),
    /// Assistant text.
    Text(String),
    /// `✻ Thinking…` (consecutive thinking blocks are merged).
    Thinking,
    /// `● Tool(target)` and, once it arrives, its `⎿ result`.
    Tool(ToolCall),
    /// The turn was interrupted.
    Interrupted,
    /// An API error ended the turn.
    ApiError(String),
    /// The conversation was compacted here.
    Compacted,
}

impl Item {
    /// Shown in messages-only mode: what was said, not what was done.
    pub fn is_message(&self) -> bool {
        matches!(
            self,
            Item::User(_) | Item::Text(_) | Item::Interrupted | Item::ApiError(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub target: String,
    /// `None` while the tool runs.
    pub result: Option<ToolResult>,
}

impl ToolCall {
    /// An `Agent`/`Task` call: it spawned a nested subagent whose `meta.toolUseId` is `id`.
    #[allow(dead_code)] // Used when panes link to their parent call (later milestones).
    pub fn spawns_agent(&self) -> bool {
        matches!(self.name.as_str(), "Agent" | "Task")
    }
}

/// One subagent: what its pane shows.
#[derive(Debug, Clone)]
pub struct Subagent {
    /// `<id>` of `agent-<id>.jsonl`.
    pub id: String,
    pub meta: Meta,
    pub items: Vec<Item>,
    /// Time of its first transcript line.
    pub started: Option<SystemTime>,
    /// Time of its latest transcript line.
    pub last_activity: Option<SystemTime>,
    pub mode: PaneMode,
    /// The pane's first shown line when scrolled back with the wheel; `None` follows the tail.
    /// Anchored at the top so new lines don't move what is being read.
    pub scroll: Option<usize>,
    /// Tool-use id → index of its `Item::Tool` in `items`.
    calls: HashMap<String, usize>,
    /// Order of discovery, to keep ties stable.
    seq: usize,
}

impl Subagent {
    fn new(id: String, mode: PaneMode, seq: usize) -> Self {
        Self {
            id,
            meta: Meta::default(),
            items: Vec::new(),
            started: None,
            last_activity: None,
            mode,
            scroll: None,
            calls: HashMap::new(),
            seq,
        }
    }

    pub fn status(&self) -> Status {
        match self.items.last() {
            Some(Item::Interrupted | Item::ApiError(_)) => Status::Failed,
            _ if self.meta.finished => Status::Done,
            _ => Status::Running,
        }
    }

    /// Running: since it started. Finished: from start to its last activity.
    pub fn elapsed(&self, now: SystemTime) -> Duration {
        let Some(start) = self.started else {
            return Duration::ZERO;
        };
        let end = match self.status() {
            Status::Running => now,
            _ => self.last_activity.unwrap_or(now),
        };
        end.duration_since(start).unwrap_or_default()
    }

    /// The items its pane shows in its current mode.
    pub fn visible_items(&self) -> impl Iterator<Item = &Item> {
        let all = self.mode == PaneMode::Full;
        self.items.iter().filter(move |i| all || i.is_message())
    }

    /// The prompt it was given (its first user message).
    #[allow(dead_code)] // Used by the swap-pane view (later milestones).
    pub fn prompt(&self) -> Option<&str> {
        self.items.iter().find_map(|i| match i {
            Item::User(t) => Some(t.as_str()),
            _ => None,
        })
    }

    fn is_finished(&self) -> bool {
        self.status() != Status::Running
    }

    fn push(&mut self, record: Record, now: SystemTime) {
        let at = record.at.unwrap_or(now);
        self.started.get_or_insert(at);
        self.last_activity = Some(self.last_activity.map_or(at, |t| t.max(at)));
        let item = match record.event {
            Event::User { text } => Item::User(text),
            Event::Text { text } => Item::Text(text),
            Event::Thinking if self.items.last() == Some(&Item::Thinking) => return,
            Event::Thinking => Item::Thinking,
            Event::ToolCall { id, name, target } => {
                self.calls.insert(id.clone(), self.items.len());
                Item::Tool(ToolCall {
                    id,
                    name,
                    target,
                    result: None,
                })
            }
            Event::ToolResult { id, result } => {
                // A result whose call isn't in this transcript has nothing to attach to.
                if let Some(Item::Tool(call)) =
                    self.calls.get(&id).and_then(|&i| self.items.get_mut(i))
                {
                    call.result = Some(result);
                }
                return;
            }
            Event::Interrupted => Item::Interrupted,
            Event::ApiError { text } => Item::ApiError(text),
            Event::Compacted => Item::Compacted,
        };
        self.items.push(item);
    }

    fn reset(&mut self) {
        self.items.clear();
        self.calls.clear();
        self.started = None;
        self.last_activity = None;
    }
}

/// A subagent's place in the column.
#[derive(Debug, Clone)]
pub struct Slot<'a> {
    pub agent: &'a Subagent,
    /// Nesting level for indentation: 0 for the orchestrator's own subagents.
    pub depth: usize,
    /// What the user knows it by, see [`Placed::number`].
    pub number: String,
    pub focused: bool,
}

/// A subagent's position in the column order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    /// Index into [`Column::agents`].
    pub index: usize,
    /// Nesting level for indentation.
    pub depth: usize,
    /// `1`, `2`, … for top-level subagents in column order; nested ones `2.1`, `2.1.1` under
    /// their parent. One whose parent isn't found counts as top level, whatever its indent.
    pub number: String,
}

/// What to draw: full panes top to bottom, then one-line rows at the bottom of the column. Both
/// lists are in column order (spawn order, nested subagents right after their parent).
#[derive(Debug, Clone, Default)]
pub struct Layout<'a> {
    pub panes: Vec<Slot<'a>>,
    pub rows: Vec<Slot<'a>>,
}

/// The subagent column of one task.
#[derive(Debug, Clone, Default)]
pub struct Column {
    config: Config,
    agents: Vec<Subagent>,
    focus: Option<String>,
    /// The subagent focused last, which `l` returns to after `h`.
    last_focus: Option<String>,
}

impl Column {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            agents: Vec::new(),
            focus: None,
            last_focus: None,
        }
    }

    #[allow(dead_code)] // Read by the config UI and swap-pane (later milestones).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Polls `watcher` and applies what it found. Returns whether anything changed (redraw).
    pub fn sync(&mut self, watcher: &mut SessionWatcher, now: SystemTime) -> bool {
        watcher.poll() && self.apply(watcher.take_updates(), now)
    }

    /// Applies watcher updates; `now` stands in for records without a timestamp.
    pub fn apply(&mut self, updates: Vec<Update>, now: SystemTime) -> bool {
        let changed = !updates.is_empty();
        for update in updates {
            match update {
                Update::Meta { agent_id, meta } => self.agent_mut(agent_id).meta = meta,
                Update::Records { agent_id, records } => {
                    let agent = self.agent_mut(agent_id);
                    for r in records {
                        agent.push(r, now);
                    }
                }
                Update::Reset { agent_id } => self.agent_mut(agent_id).reset(),
            }
        }
        changed
    }

    fn agent_mut(&mut self, id: String) -> &mut Subagent {
        let i = match self.agents.iter().position(|a| a.id == id) {
            Some(i) => i,
            None => {
                let seq = self.agents.len();
                self.agents
                    .push(Subagent::new(id, self.config.default_mode, seq));
                seq
            }
        };
        &mut self.agents[i]
    }

    /// All subagents in discovery order.
    pub fn agents(&self) -> &[Subagent] {
        &self.agents
    }

    pub fn get(&self, id: &str) -> Option<&Subagent> {
        self.agents.iter().find(|a| a.id == id)
    }

    /// Whether any subagent is still running (the caller may poll faster).
    pub fn any_running(&self) -> bool {
        self.agents.iter().any(|a| a.status() == Status::Running)
    }

    /// The subagent whose `Agent` call spawned `id`, if that call is in one of the transcripts.
    /// The orchestrator's own subagents have none: their spawning call is in the main session
    /// transcript, which isn't read.
    pub fn parent_of(&self, id: &str) -> Option<&str> {
        let tool_use_id = &self.get(id)?.meta.tool_use_id;
        if tool_use_id.is_empty() {
            return None;
        }
        self.agents
            .iter()
            .find(|a| a.id != id && a.calls.contains_key(tool_use_id))
            .map(|a| a.id.as_str())
    }

    /// Column order: top-level subagents by start time, each followed by its nested ones
    /// (depth-first). The numbers depend only on this order and the parent links, not on focus,
    /// activity or whether one is shown as a pane or a row.
    pub fn order(&self) -> Vec<Placed> {
        let key = |i: &usize| {
            (
                self.agents[*i].started.is_none(),
                self.agents[*i].started,
                self.agents[*i].seq,
            )
        };
        let parents: Vec<Option<usize>> = (0..self.agents.len())
            .map(|i| {
                let p = self.parent_of(&self.agents[i].id)?;
                self.agents.iter().position(|a| a.id == p)
            })
            .collect();
        let mut roots: Vec<usize> = (0..self.agents.len())
            .filter(|&i| parents[i].is_none())
            .collect();
        roots.sort_by_key(key);

        let mut out = Vec::with_capacity(self.agents.len());
        let mut seen = HashSet::new();
        let mut top_level = roots.len();
        let mut stack: Vec<(usize, usize, String)> = roots
            .into_iter()
            .enumerate()
            .rev()
            .map(|(n, i)| (i, 0, (n + 1).to_string()))
            .collect();
        while let Some((i, tree_depth, number)) = stack.pop() {
            if !seen.insert(i) {
                continue;
            }
            // With no parent found, fall back on spawnDepth for the indent.
            let depth = if parents[i].is_some() {
                tree_depth
            } else {
                self.agents[i].meta.spawn_depth.saturating_sub(1) as usize
            };
            let mut children: Vec<usize> = (0..self.agents.len())
                .filter(|&c| parents[c] == Some(i))
                .collect();
            children.sort_by_key(key);
            stack.extend(
                children
                    .into_iter()
                    .enumerate()
                    .rev()
                    .map(|(n, c)| (c, depth + 1, format!("{number}.{}", n + 1))),
            );
            out.push(Placed {
                index: i,
                depth,
                number,
            });
        }
        // A parent cycle (malformed data) leaves agents unvisited: show them anyway.
        for (i, agent) in self.agents.iter().enumerate() {
            if !seen.contains(&i) {
                top_level += 1;
                out.push(Placed {
                    index: i,
                    depth: agent.meta.spawn_depth.saturating_sub(1) as usize,
                    number: top_level.to_string(),
                });
            }
        }
        out
    }

    /// Which subagents get full panes (SPEC §5.3):
    /// - finished ones collapse once `collapse_finished_after` has passed since their last
    ///   activity;
    /// - of the rest, the `max_panes` most recently active get panes;
    /// - the focused one always gets a pane, taking the place of the least recently active.
    pub fn layout(&self, now: SystemTime) -> Layout<'_> {
        let collapsed = |a: &Subagent| {
            a.is_finished()
                && a.last_activity
                    .and_then(|t| now.duration_since(t).ok())
                    .is_none_or(|age| age >= self.config.collapse_finished_after)
        };
        let mut candidates: Vec<usize> = (0..self.agents.len())
            .filter(|&i| !collapsed(&self.agents[i]))
            .collect();
        candidates.sort_by_key(|&i| (Reverse(self.agents[i].last_activity), self.agents[i].seq));
        candidates.truncate(self.config.max_panes);

        if let Some(f) = self.focused_index()
            && self.config.max_panes > 0
            && !candidates.contains(&f)
        {
            if candidates.len() == self.config.max_panes {
                candidates.pop();
            }
            candidates.push(f);
        }

        let mut layout = Layout::default();
        let focused = self.focused_index();
        for Placed {
            index: i,
            depth,
            number,
        } in self.order()
        {
            let slot = Slot {
                agent: &self.agents[i],
                depth,
                number,
                focused: focused == Some(i),
            };
            if candidates.contains(&i) {
                layout.panes.push(slot);
            } else {
                layout.rows.push(slot);
            }
        }
        layout
    }

    #[allow(dead_code)] // The sidebar and `Z` swap need it (later milestones).
    pub fn focused(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    fn focused_index(&self) -> Option<usize> {
        let f = self.focus.as_deref()?;
        self.agents.iter().position(|a| a.id == f)
    }

    /// Focuses a subagent by id, or clears focus (e.g. when focus leaves the column).
    pub fn set_focus(&mut self, id: Option<&str>) {
        self.focus = id.filter(|id| self.get(id).is_some()).map(str::to_owned);
        if self.focus.is_some() {
            self.last_focus.clone_from(&self.focus);
        }
    }

    /// `l`: focus the subagent focused last, else the first in column order.
    pub fn focus_last(&mut self) {
        match self.last_focus.clone().filter(|id| self.get(id).is_some()) {
            Some(id) => self.set_focus(Some(&id)),
            None => {
                self.set_focus(None);
                self.focus_next();
            }
        }
    }

    /// Scroll subagent `id`'s pane: its first shown line, or `None` to follow the tail.
    pub fn set_scroll(&mut self, id: &str, top: Option<usize>) {
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == id) {
            a.scroll = top;
        }
    }

    /// `s`: the next subagent in column order (panes and rows alike), wrapping.
    pub fn focus_next(&mut self) {
        self.step_focus(1);
    }

    /// `S`: the previous subagent in column order, wrapping.
    pub fn focus_prev(&mut self) {
        self.step_focus(-1);
    }

    fn step_focus(&mut self, step: isize) {
        let order: Vec<usize> = self.order().into_iter().map(|p| p.index).collect();
        if order.is_empty() {
            return;
        }
        let n = order.len() as isize;
        let next = match self
            .focused_index()
            .and_then(|f| order.iter().position(|&i| i == f))
        {
            Some(pos) => (pos as isize + step).rem_euclid(n),
            None if step > 0 => 0,
            None => n - 1,
        };
        let id = self.agents[order[next as usize]].id.clone();
        self.set_focus(Some(&id));
    }

    /// `f`: toggles the focused pane between full and messages only.
    pub fn toggle_focused_mode(&mut self) {
        if let Some(i) = self.focused_index() {
            let a = &mut self.agents[i];
            a.mode = a.mode.toggled();
            // Its lines change, so a scroll position no longer means anything.
            a.scroll = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn t(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)
    }

    fn rec(at: u64, event: Event) -> Record {
        Record {
            at: Some(t(at)),
            event,
        }
    }

    fn text(s: &str) -> Event {
        Event::Text { text: s.into() }
    }

    fn records(id: &str, recs: Vec<Record>) -> Update {
        Update::Records {
            agent_id: id.into(),
            records: recs,
        }
    }

    fn meta(id: &str, finished: bool, depth: u32, tool_use_id: &str) -> Update {
        Update::Meta {
            agent_id: id.into(),
            meta: Meta {
                agent_type: "builder".into(),
                spawn_depth: depth,
                finished,
                tool_use_id: tool_use_id.into(),
                ..Meta::default()
            },
        }
    }

    /// An agent active at `start` and last at `last`.
    fn active(id: &str, start: u64, last: u64) -> Vec<Update> {
        vec![
            meta(id, false, 1, &format!("toolu_{id}")),
            records(
                id,
                vec![
                    rec(start, Event::User { text: "go".into() }),
                    rec(last, text("…")),
                ],
            ),
        ]
    }

    fn ids(slots: &[Slot]) -> Vec<String> {
        slots.iter().map(|s| s.agent.id.clone()).collect()
    }

    #[test]
    fn items_link_results_to_calls_and_merge_thinking() {
        let mut col = Column::default();
        col.apply(
            vec![records(
                "a",
                vec![
                    rec(
                        0,
                        Event::User {
                            text: "Do it".into(),
                        },
                    ),
                    rec(1, Event::Thinking),
                    rec(1, Event::Thinking),
                    rec(
                        2,
                        Event::ToolCall {
                            id: "t1".into(),
                            name: "Read".into(),
                            target: "x.rs".into(),
                        },
                    ),
                    rec(
                        3,
                        Event::ToolCall {
                            id: "t2".into(),
                            name: "Bash".into(),
                            target: "ls".into(),
                        },
                    ),
                    rec(
                        4,
                        Event::ToolResult {
                            id: "t1".into(),
                            result: ToolResult {
                                summary: "Read 2 lines".into(),
                                ..Default::default()
                            },
                        },
                    ),
                    rec(
                        5,
                        Event::ToolResult {
                            id: "nope".into(),
                            result: ToolResult::default(),
                        },
                    ),
                    rec(6, text("Done")),
                ],
            )],
            t(100),
        );
        let a = col.get("a").unwrap();
        assert_eq!(a.items.len(), 5);
        assert_eq!(a.prompt(), Some("Do it"));
        let Item::Tool(read) = &a.items[2] else {
            panic!()
        };
        assert_eq!(read.result.as_ref().unwrap().summary, "Read 2 lines");
        let Item::Tool(bash) = &a.items[3] else {
            panic!()
        };
        assert_eq!(bash.result, None, "still running");
        assert_eq!(a.started, Some(t(0)));
        assert_eq!(a.last_activity, Some(t(6)));
    }

    #[test]
    fn status_and_elapsed() {
        let mut col = Column::default();
        col.apply(active("a", 10, 40), t(0));
        let a = col.get("a").unwrap();
        assert_eq!(a.status(), Status::Running);
        assert_eq!(a.elapsed(t(100)), Duration::from_secs(90));
        assert!(col.any_running());

        col.apply(vec![meta("a", true, 1, "x")], t(0));
        let a = col.get("a").unwrap();
        assert_eq!(a.status(), Status::Done);
        assert_eq!(a.elapsed(t(100)), Duration::from_secs(30));
        assert!(!col.any_running());

        col.apply(
            vec![records(
                "b",
                vec![rec(0, text("hi")), rec(5, Event::Interrupted)],
            )],
            t(0),
        );
        assert_eq!(col.get("b").unwrap().status(), Status::Failed);
        col.apply(
            vec![records(
                "c",
                vec![rec(0, Event::ApiError { text: "529".into() })],
            )],
            t(0),
        );
        assert_eq!(col.get("c").unwrap().status(), Status::Failed);
        // Resumed after the interruption: running again.
        col.apply(
            vec![records(
                "b",
                vec![rec(
                    9,
                    Event::User {
                        text: "carry on".into(),
                    },
                )],
            )],
            t(0),
        );
        assert_eq!(col.get("b").unwrap().status(), Status::Running);
    }

    #[test]
    fn records_without_time_use_now_and_reset_clears() {
        let mut col = Column::default();
        col.apply(
            vec![records(
                "a",
                vec![Record {
                    at: None,
                    event: text("x"),
                }],
            )],
            t(7),
        );
        assert_eq!(col.get("a").unwrap().started, Some(t(7)));
        col.apply(
            vec![Update::Reset {
                agent_id: "a".into(),
            }],
            t(8),
        );
        let a = col.get("a").unwrap();
        assert!(a.items.is_empty());
        assert_eq!(a.started, None);
    }

    #[test]
    fn three_most_recently_active_get_panes() {
        let mut col = Column::default();
        for (id, start, last) in [("a", 0, 50), ("b", 1, 10), ("c", 2, 40), ("d", 3, 30)] {
            col.apply(active(id, start, last), t(0));
        }
        let l = col.layout(t(60));
        // Panes in column (start) order, not activity order.
        assert_eq!(ids(&l.panes), vec!["a", "c", "d"]);
        assert_eq!(ids(&l.rows), vec!["b"]);

        // b becomes the most recent: d (least recent) drops to a row.
        col.apply(vec![records("b", vec![rec(55, text("…"))])], t(0));
        let l = col.layout(t(60));
        assert_eq!(ids(&l.panes), vec!["a", "b", "c"]);
        assert_eq!(ids(&l.rows), vec!["d"]);
    }

    #[test]
    fn finished_collapses_after_the_delay() {
        let mut col = Column::default();
        col.apply(active("a", 0, 100), t(0));
        col.apply(vec![meta("a", true, 1, "x")], t(0));
        assert_eq!(ids(&col.layout(t(159)).panes), vec!["a"]);
        let l = col.layout(t(160));
        assert!(l.panes.is_empty());
        assert_eq!(ids(&l.rows), vec!["a"]);

        // A collapsed finished one doesn't take a pane from a running one, even if more recent.
        col.apply(active("b", 0, 10), t(0));
        assert_eq!(ids(&col.layout(t(500)).panes), vec!["b"]);
    }

    #[test]
    fn focus_swaps_a_row_into_a_pane() {
        let mut col = Column::default();
        for (id, start, last) in [("a", 0, 50), ("b", 1, 10), ("c", 2, 40), ("d", 3, 30)] {
            col.apply(active(id, start, last), t(0));
        }
        col.set_focus(Some("b"));
        let l = col.layout(t(60));
        assert_eq!(
            ids(&l.panes),
            vec!["a", "b", "c"],
            "d (least recent) gives way"
        );
        assert!(l.panes[1].focused);
        assert_eq!(ids(&l.rows), vec!["d"]);

        // A collapsed finished one expands when focused.
        col.apply(vec![meta("d", true, 1, "x")], t(0));
        col.set_focus(Some("d"));
        let l = col.layout(t(1000));
        assert!(ids(&l.panes).contains(&"d".to_string()));
        assert_eq!(l.panes.len(), 3);

        // max_panes 0: nothing gets a pane.
        let mut none = Column::new(Config {
            max_panes: 0,
            ..Config::default()
        });
        none.apply(active("a", 0, 1), t(0));
        none.set_focus(Some("a"));
        assert!(none.layout(t(2)).panes.is_empty());
    }

    #[test]
    fn focus_cycles_in_column_order_and_toggles_mode() {
        let mut col = Column::default();
        col.focus_next();
        assert_eq!(col.focused(), None, "empty column");
        for (id, start) in [("b", 5), ("a", 1), ("c", 9)] {
            col.apply(active(id, start, start), t(0));
        }
        col.focus_next();
        assert_eq!(col.focused(), Some("a"));
        col.focus_next();
        assert_eq!(col.focused(), Some("b"));
        col.focus_prev();
        col.focus_prev();
        assert_eq!(col.focused(), Some("c"), "wraps");
        col.set_focus(Some("missing"));
        assert_eq!(col.focused(), None);
        col.focus_prev();
        assert_eq!(col.focused(), Some("c"));

        let c = col.get("c").unwrap();
        assert_eq!(c.mode, PaneMode::Full);
        assert_eq!(c.visible_items().count(), 2);
        col.apply(vec![records("c", vec![rec(10, Event::Thinking)])], t(0));
        assert_eq!(col.get("c").unwrap().visible_items().count(), 3);
        col.toggle_focused_mode();
        let c = col.get("c").unwrap();
        assert_eq!(c.mode, PaneMode::MessagesOnly);
        assert_eq!(c.visible_items().count(), 2, "thinking hidden");
    }

    #[test]
    fn default_mode_comes_from_config() {
        let mut col = Column::new(Config {
            default_mode: PaneMode::MessagesOnly,
            ..Config::default()
        });
        col.apply(active("a", 0, 1), t(0));
        assert_eq!(col.get("a").unwrap().mode, PaneMode::MessagesOnly);
    }

    #[test]
    fn nested_subagents_follow_their_parent() {
        let mut col = Column::new(Config {
            max_panes: 10,
            ..Config::default()
        });
        // p spawns n through an Agent call; n's meta points at that call.
        col.apply(active("p", 0, 5), t(0));
        col.apply(active("q", 1, 6), t(0));
        col.apply(
            vec![records(
                "p",
                vec![rec(
                    7,
                    Event::ToolCall {
                        id: "toolu_spawn".into(),
                        name: "Agent".into(),
                        target: "dig".into(),
                    },
                )],
            )],
            t(0),
        );
        col.apply(
            vec![
                meta("n", false, 2, "toolu_spawn"),
                records("n", vec![rec(8, text("…"))]),
            ],
            t(0),
        );
        // An orphan at depth 2 (parent's call not found) keeps its spawnDepth indent.
        col.apply(
            vec![
                meta("o", false, 2, "toolu_elsewhere"),
                records("o", vec![rec(3, text("…"))]),
            ],
            t(0),
        );
        assert_eq!(col.parent_of("n"), Some("p"));
        assert_eq!(col.parent_of("p"), None);
        let Item::Tool(call) = &col.get("p").unwrap().items[2] else {
            panic!()
        };
        assert!(call.spawns_agent());

        let l = col.layout(t(10));
        let order: Vec<(String, usize)> = l
            .panes
            .iter()
            .map(|s| (s.agent.id.clone(), s.depth))
            .collect();
        assert_eq!(
            order,
            vec![
                ("p".into(), 0),
                ("n".into(), 1),
                ("q".into(), 0),
                ("o".into(), 1)
            ]
        );
        // The orphan is numbered as a top-level one.
        assert_eq!(numbers(&col), ["1=p", "1.1=n", "2=q", "3=o"]);
    }

    /// `number=id` in column order.
    fn numbers(col: &Column) -> Vec<String> {
        col.order()
            .into_iter()
            .map(|p| format!("{}={}", p.number, col.agents()[p.index].id))
            .collect()
    }

    /// The number each pane and row of the layout carries.
    fn slot_numbers(col: &Column, now: u64) -> Vec<String> {
        let l = col.layout(t(now));
        let mut out: Vec<String> = l
            .panes
            .iter()
            .chain(&l.rows)
            .map(|s| format!("{}={}", s.number, s.agent.id))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn numbers_follow_start_order_whatever_is_focused_or_active() {
        let mut col = Column::default();
        // Discovered out of start order.
        for (id, start, last) in [("c", 2, 40), ("a", 0, 50), ("d", 3, 30), ("b", 1, 10)] {
            col.apply(active(id, start, last), t(0));
        }
        let all = ["1=a", "2=b", "3=c", "4=d"];
        assert_eq!(numbers(&col), all);
        assert_eq!(ids(&col.layout(t(60)).rows), ["b"]);
        assert_eq!(slot_numbers(&col, 60), all);

        // A row moves up into a pane and back.
        col.set_focus(Some("b"));
        assert_eq!(ids(&col.layout(t(60)).rows), ["d"]);
        assert_eq!(slot_numbers(&col, 60), all);
        col.set_focus(None);
        assert_eq!(slot_numbers(&col, 60), all);

        // Activity, finishing and collapsing leave them too.
        col.apply(vec![records("b", vec![rec(70, text("…"))])], t(0));
        col.apply(vec![meta("a", true, 1, "x")], t(0));
        assert_eq!(slot_numbers(&col, 1000), all);

        // Stepping visits them in order.
        for n in ["a", "b", "c", "d", "a"] {
            col.focus_next();
            assert_eq!(col.focused(), Some(n));
        }
    }

    #[test]
    fn nested_numbers_hang_off_their_parent() {
        let spawn = |col: &mut Column, parent: &str, child: &str, at: u64| {
            let call = Event::ToolCall {
                id: format!("toolu_{child}"),
                name: "Agent".into(),
                target: "dig".into(),
            };
            col.apply(vec![records(parent, vec![rec(at, call)])], t(0));
            col.apply(active(child, at, at), t(0));
        };
        let mut col = Column::default();
        col.apply(active("p", 0, 5), t(0));
        col.apply(active("q", 1, 6), t(0));
        spawn(&mut col, "q", "n", 10);
        assert_eq!(numbers(&col), ["1=p", "2=q", "2.1=n"]);
        // Later nested ones don't renumber the others, also under an earlier parent.
        spawn(&mut col, "q", "m", 11);
        spawn(&mut col, "n", "deep", 12);
        spawn(&mut col, "p", "late", 13);
        assert_eq!(
            numbers(&col),
            ["1=p", "1.1=late", "2=q", "2.1=n", "2.1.1=deep", "2.2=m"]
        );
    }

    #[test]
    fn a_parent_cycle_is_still_numbered() {
        let mut col = Column::default();
        for (id, other, at) in [("a", "b", 1), ("b", "a", 2)] {
            col.apply(active(id, at, at), t(0));
            let call = Event::ToolCall {
                id: format!("toolu_{other}"),
                name: "Agent".into(),
                target: "loop".into(),
            };
            col.apply(vec![records(id, vec![rec(at, call)])], t(0));
        }
        assert_eq!(numbers(&col), ["1=a", "2=b"]);
    }

    #[test]
    fn sync_reads_a_watched_folder() {
        let dir = std::env::temp_dir().join(format!("wi-test-col-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent-x.jsonl"),
            "{\"type\":\"user\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{\"content\":\"Go\"}}\n",
        )
        .unwrap();
        std::fs::write(dir.join("agent-x.meta.json"), r#"{"agentType":"scout"}"#).unwrap();
        let mut w = SessionWatcher::new(&dir);
        let mut col = Column::default();
        assert!(col.sync(&mut w, t(0)));
        assert!(!col.sync(&mut w, t(1)));
        let x = col.get("x").unwrap();
        assert_eq!(x.meta.agent_type, "scout");
        assert_eq!(x.prompt(), Some("Go"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
