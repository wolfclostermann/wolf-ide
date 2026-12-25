//! Reading subagent transcripts (SPEC §5.1, §5.5): polling a session's `subagents/` folder, reading
//! each `agent-<id>.jsonl` incrementally from its last byte offset, parsing complete lines into
//! events, and reading the sibling `.meta.json`.
//!
//! Three layers, each usable on its own:
//! - [`Tail`]: one file, appended bytes only, complete lines only, reset on truncation/replacement.
//! - [`parse_line`]: one JSONL line into zero or more [`Record`]s. Never fails: unknown or
//!   malformed lines give no records.
//! - [`SessionWatcher`]: one `subagents/` folder; [`SessionWatcher::poll`] does the work and
//!   queues [`Update`]s for the model (`crate::subagent::Column`).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Most result-body lines kept per tool result (the renderer clips further to fit).
pub const BODY_MAX_LINES: usize = 20;
/// Longest single line kept in a summary, target or body line, in chars.
pub const LINE_MAX_CHARS: usize = 300;
/// Bytes from the start of a file remembered to notice it being replaced by another file.
const HEAD_LEN: usize = 256;
/// The folder listing is refreshed at least every this many polls, even if its mtime is unchanged.
const RESCAN_EVERY: u32 = 10;

// ---------------------------------------------------------------------------------------------
// Tail
// ---------------------------------------------------------------------------------------------

/// What one [`Tail::poll`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TailRead {
    /// The file was truncated, replaced or removed: everything read before is void, and `lines`
    /// (if any) start from the beginning of the new file.
    pub reset: bool,
    /// Complete, non-blank lines appended since the last poll, without the line ending.
    pub lines: Vec<String>,
}

/// Incremental reader for one append-only file.
///
/// Remembers the byte offset read so far and keeps an incomplete trailing line until its newline
/// arrives. A poll with unchanged length and mtime costs one `stat`.
#[derive(Debug)]
pub struct Tail {
    path: PathBuf,
    /// Bytes consumed from the file (complete lines plus `partial`).
    offset: u64,
    /// `(len, mtime)` at the last successful read; equal metadata means nothing to do.
    seen: Option<(u64, Option<SystemTime>)>,
    /// `file[0..min(offset, HEAD_LEN)]`, compared on change to detect a replaced file.
    head: Vec<u8>,
    /// Bytes after the last newline, waiting for the rest of their line.
    partial: Vec<u8>,
    /// What was read before is void, but no poll has succeeded in saying so yet.
    reset_due: bool,
}

impl Tail {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            offset: 0,
            seen: None,
            head: Vec::new(),
            partial: Vec::new(),
            reset_due: false,
        }
    }

    #[allow(dead_code)] // Diagnostics (later milestones).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bytes consumed so far.
    #[allow(dead_code)] // Diagnostics (later milestones).
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Reads whatever was appended since the last poll.
    pub fn poll(&mut self) -> io::Result<TailRead> {
        let md = match fs::metadata(&self.path) {
            Ok(md) => md,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.void();
                return Ok(TailRead {
                    reset: std::mem::take(&mut self.reset_due),
                    lines: Vec::new(),
                });
            }
            Err(e) => return Err(e),
        };
        let len = md.len();
        let mtime = md.modified().ok();
        if self.seen == Some((len, mtime)) {
            return Ok(TailRead::default());
        }

        self.read_from(&mut File::open(&self.path)?, len, mtime)
    }

    /// Reads what `file`, now `len` bytes long, holds past the offset. After an error the next
    /// call picks up where this one failed, a reset still to be reported included.
    fn read_from(
        &mut self,
        file: &mut (impl Read + Seek),
        len: u64,
        mtime: Option<SystemTime>,
    ) -> io::Result<TailRead> {
        let mut lines = Vec::new();
        if len < self.offset || !self.head_matches(file)? {
            self.void();
        }
        if len > self.offset {
            file.seek(SeekFrom::Start(self.offset))?;
            let mut buf = Vec::with_capacity((len - self.offset) as usize);
            file.take(len - self.offset).read_to_end(&mut buf)?;
            if self.head.len() < HEAD_LEN && self.head.len() as u64 == self.offset {
                let want = (HEAD_LEN - self.head.len()).min(buf.len());
                self.head.extend_from_slice(&buf[..want]);
            }
            self.offset += buf.len() as u64;
            self.partial.extend_from_slice(&buf);
            lines = self.take_complete_lines();
        }
        self.seen = Some((len, mtime));
        Ok(TailRead {
            reset: std::mem::take(&mut self.reset_due),
            lines,
        })
    }

    fn head_matches(&self, file: &mut (impl Read + Seek)) -> io::Result<bool> {
        if self.head.is_empty() {
            return Ok(true);
        }
        let mut now = vec![0; self.head.len()];
        file.seek(SeekFrom::Start(0))?;
        match file.read_exact(&mut now) {
            Ok(()) => Ok(now == self.head),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn take_complete_lines(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(pos) = self.partial[start..].iter().position(|&b| b == b'\n') {
            let mut line = &self.partial[start..start + pos];
            if let [rest @ .., b'\r'] = line {
                line = rest;
            }
            if !line.iter().all(u8::is_ascii_whitespace) {
                lines.push(String::from_utf8_lossy(line).into_owned());
            }
            start += pos + 1;
        }
        self.partial.drain(..start);
        lines
    }

    /// Starts again from the beginning, with a reset to report if anything had been read.
    fn void(&mut self) {
        self.reset_due |= self.offset > 0;
        self.offset = 0;
        self.seen = None;
        self.head.clear();
        self.partial.clear();
    }
}

// ---------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------

/// One thing a subagent pane shows, parsed from a transcript line.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A user-role text message: the subagent's prompt (always the first line), or a later
    /// message sent to it (`SendMessage`). System notifications (`isMeta`) are not included.
    User { text: String },
    /// Assistant text.
    Text { text: String },
    /// A thinking block. Its text is recorded empty, so there is nothing to show but the marker.
    Thinking,
    /// A tool call. `target` is the short argument shown as `● Tool(target)`.
    ToolCall {
        id: String,
        name: String,
        target: String,
    },
    /// The result of the call whose `tool_use` id is `id`.
    ToolResult { id: String, result: ToolResult },
    /// `[Request interrupted by user]`: the turn was cut off (Esc, or the parent was stopped).
    Interrupted,
    /// A synthetic assistant message reporting an API error.
    ApiError { text: String },
    /// The conversation was compacted here (earlier context summarised).
    Compacted,
}

/// A tool result as the renderer needs it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolResult {
    pub is_error: bool,
    /// One line for `⎿ …`: `Read 214 lines`, `+12 −2`, the first output line, the error message.
    pub summary: String,
    /// The first [`BODY_MAX_LINES`] lines of the body for full mode (a diff for edits).
    pub body: Vec<String>,
    /// Body lines left out after `body`.
    pub body_more: usize,
}

/// An event with the time its line was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub at: Option<SystemTime>,
    pub event: Event,
}

/// Parses one transcript line. Unknown line types, unknown blocks and malformed JSON give no
/// records; this never panics.
pub fn parse_line(line: &str) -> Vec<Record> {
    if skipped_by_prefix(line) {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let events = match v.get("type").and_then(Value::as_str) {
        Some("assistant") => assistant_events(&v),
        Some("user") => user_events(&v),
        Some("system") if str_at(&v, "subtype") == Some("compact_boundary") => {
            vec![Event::Compacted]
        }
        _ => Vec::new(),
    };
    let at = str_at(&v, "timestamp").and_then(parse_timestamp);
    events
        .into_iter()
        .map(|event| Record { at, event })
        .collect()
}

/// Most of a transcript's bytes are bookkeeping lines (`api-request`, `api-request-blob`,
/// `data-flow-records`, …) that start with their `type`. Skip those without parsing them.
fn skipped_by_prefix(line: &str) -> bool {
    let Some(rest) = line.strip_prefix(r#"{"type":""#) else {
        return false;
    };
    let kind = rest.split('"').next().unwrap_or("");
    !matches!(kind, "user" | "assistant" | "system")
}

fn assistant_events(v: &Value) -> Vec<Event> {
    let content = v.pointer("/message/content");
    if v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true) {
        let text = content.map(content_text).unwrap_or_default();
        return vec![Event::ApiError {
            text: first_line(&text).unwrap_or("API error").to_owned(),
        }];
    }
    let cwd = str_at(v, "cwd");
    let mut events = Vec::new();
    match content {
        Some(Value::String(s)) => push_text(&mut events, s),
        Some(Value::Array(blocks)) => {
            for b in blocks {
                match str_at(b, "type") {
                    Some("text") => push_text(&mut events, str_at(b, "text").unwrap_or("")),
                    Some("thinking" | "redacted_thinking") => events.push(Event::Thinking),
                    Some("tool_use") => {
                        let name = str_at(b, "name").unwrap_or("?").to_owned();
                        let input = b.get("input").unwrap_or(&Value::Null);
                        events.push(Event::ToolCall {
                            id: str_at(b, "id").unwrap_or("").to_owned(),
                            target: tool_target(&name, input, cwd),
                            name,
                        });
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    events
}

fn push_text(events: &mut Vec<Event>, text: &str) {
    if !text.trim().is_empty() {
        events.push(Event::Text {
            text: text.trim_end().to_owned(),
        });
    }
}

fn user_events(v: &Value) -> Vec<Event> {
    let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    // Notifications and coordinator messages are meta; the compaction summary is shown as the
    // `compact_boundary` marker instead.
    if flag("isMeta") || flag("isCompactSummary") {
        return Vec::new();
    }
    let mut events = Vec::new();
    match v.pointer("/message/content") {
        Some(Value::String(s)) => push_user_text(&mut events, s),
        Some(Value::Array(blocks)) => {
            for b in blocks {
                match str_at(b, "type") {
                    Some("text") => push_user_text(&mut events, str_at(b, "text").unwrap_or("")),
                    Some("tool_result") => events.push(Event::ToolResult {
                        id: str_at(b, "tool_use_id").unwrap_or("").to_owned(),
                        result: tool_result(b, v.get("toolUseResult")),
                    }),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    events
}

fn push_user_text(events: &mut Vec<Event>, text: &str) {
    if text.starts_with("[Request interrupted by user") {
        events.push(Event::Interrupted);
    } else if !text.trim().is_empty() {
        events.push(Event::User {
            text: text.trim_end().to_owned(),
        });
    }
}

/// The short argument shown in `● Tool(target)`.
fn tool_target(name: &str, input: &Value, cwd: Option<&str>) -> String {
    let field = |k: &str| str_at(input, k);
    let path = |k: &str| field(k).map(|p| relative_to(p, cwd));
    let target = match name {
        "Read" | "Write" | "Edit" | "MultiEdit" => path("file_path"),
        "NotebookEdit" => path("notebook_path"),
        "Bash" | "PowerShell" => field("command").map(str::to_owned),
        "Grep" | "Glob" => field("pattern").map(str::to_owned),
        "WebFetch" => field("url").map(str::to_owned),
        "WebSearch" | "ToolSearch" => field("query").map(str::to_owned),
        "Agent" | "Task" => field("description").map(str::to_owned),
        "Skill" => field("skill").map(str::to_owned),
        _ => None,
    };
    let target = target.or_else(|| {
        [
            "file_path",
            "path",
            "command",
            "pattern",
            "url",
            "query",
            "description",
            "task_id",
        ]
        .iter()
        .find_map(|k| field(k).map(str::to_owned))
    });
    target
        .as_deref()
        .and_then(first_line)
        .map(clip)
        .unwrap_or_default()
}

/// `path` relative to `cwd` when it lies inside it (either separator, ASCII case-insensitive, as
/// Windows paths compare).
fn relative_to(path: &str, cwd: Option<&str>) -> String {
    if let Some(cwd) = cwd.map(|c| c.trim_end_matches(['/', '\\']))
        && !cwd.is_empty()
        && path.len() > cwd.len() + 1
        && path.is_char_boundary(cwd.len())
        && same_path_text(&path[..cwd.len()], cwd)
        && path[cwd.len()..].starts_with(['/', '\\'])
    {
        return path[cwd.len() + 1..].to_owned();
    }
    path.to_owned()
}

/// Equal ignoring ASCII case and treating `/` and `\` as the same separator.
fn same_path_text(a: &str, b: &str) -> bool {
    let norm = |c: u8| match c {
        b'\\' => b'/',
        c => c.to_ascii_lowercase(),
    };
    a.len() == b.len() && a.bytes().zip(b.bytes()).all(|(x, y)| norm(x) == norm(y))
}

/// Builds a [`ToolResult`] from a `tool_result` block and the line's `toolUseResult`, whose shape
/// depends on the tool (see SPEC §5.5).
fn tool_result(block: &Value, tur: Option<&Value>) -> ToolResult {
    let is_error = block.get("is_error").and_then(Value::as_bool) == Some(true);
    let text = block.get("content").map(content_text).unwrap_or_default();
    let tur = tur.filter(|t| t.is_object());

    if is_error {
        let cleaned = text
            .replace("<tool_use_error>", "")
            .replace("</tool_use_error>", "");
        // The first line is the summary, so the body starts after it.
        let (body, body_more) = clip_lines(after_first_line(&cleaned));
        return ToolResult {
            is_error,
            summary: first_line(&cleaned).map(clip).unwrap_or("Error".into()),
            body,
            body_more,
        };
    }

    // Edits and overwrites: a diff.
    if let Some(patch) = tur
        .and_then(|t| t.get("structuredPatch"))
        .and_then(Value::as_array)
        && !patch.is_empty()
    {
        let lines: Vec<&str> = patch
            .iter()
            .filter_map(|h| h.get("lines").and_then(Value::as_array))
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let added = lines.iter().filter(|l| l.starts_with('+')).count();
        let removed = lines.iter().filter(|l| l.starts_with('-')).count();
        let (body, body_more) = clip_lines(lines.iter().map(|l| (*l).to_owned()));
        return ToolResult {
            is_error,
            summary: format!("+{added} \u{2212}{removed}"),
            body,
            body_more,
        };
    }

    let shaped = tur.and_then(summary_from_shape);
    // A summary taken from the text is not repeated as the first body line.
    let from_text = shaped.is_none() && !text.trim().is_empty();
    let summary = shaped.or_else(|| first_line(&text).filter(|_| from_text).map(clip));
    let (body, body_more) = if from_text {
        clip_lines(after_first_line(&text))
    } else {
        clip_lines(text.lines().map(str::to_owned))
    };
    ToolResult {
        is_error,
        summary: summary.unwrap_or_else(|| "Done".into()),
        body,
        body_more,
    }
}

/// A summary read off the structured `toolUseResult`, for the shapes that have one.
fn summary_from_shape(t: &Value) -> Option<String> {
    let num = |k: &str| t.get(k).and_then(Value::as_u64);
    let flag = |k: &str| t.get(k).and_then(Value::as_bool) == Some(true);

    if let Some(file) = t.get("file") {
        if let Some(n) = file.get("numLines").and_then(Value::as_u64) {
            return Some(format!("Read {}", plural(n, "line")));
        }
        if file.get("base64").is_some() {
            return Some("Read image".into());
        }
    }
    if str_at(t, "type") == Some("create")
        && let Some(content) = str_at(t, "content")
    {
        return Some(format!(
            "Wrote {}",
            plural(content.lines().count() as u64, "line")
        ));
    }
    if t.get("stdout").is_some() || t.get("stderr").is_some() {
        if flag("interrupted") {
            return Some("Interrupted".into());
        }
        if t.get("backgroundTaskId").is_some() {
            return Some("Running in background".into());
        }
        let out = [str_at(t, "stdout"), str_at(t, "stderr")]
            .into_iter()
            .flatten()
            .find_map(first_line);
        return Some(out.map(clip).unwrap_or_else(|| "(No output)".into()));
    }
    if let Some(mode) = str_at(t, "mode") {
        return Some(match mode {
            "content" => format!("Found {}", plural(num("numLines").unwrap_or(0), "line")),
            "count" => format!("Found {}", plural(num("numMatches").unwrap_or(0), "match")),
            _ => format!("Found {}", plural(num("numFiles").unwrap_or(0), "file")),
        });
    }
    if let Some(n) = num("numFiles") {
        return Some(format!("Found {}", plural(n, "file")));
    }
    if let (Some(code), Some(bytes)) = (num("code"), num("bytes")) {
        let text = str_at(t, "codeText").unwrap_or("");
        return Some(format!("Received {} ({code} {text})", size(bytes)).replace(" )", ")"));
    }
    if t.get("agentId").is_some() {
        return Some(match str_at(t, "status") {
            Some("async_launched") => "Launched in background".into(),
            Some("completed") | None => "Done".into(),
            Some(other) => other.replace('_', " "),
        });
    }
    // e.g. TaskStop: `{"message": "Successfully stopped task …", …}`.
    str_at(t, "message").and_then(first_line).map(clip)
}

/// The readable text of a `content` value: a string, or the text of its blocks.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            let mut tools = 0;
            for b in blocks {
                match str_at(b, "type") {
                    Some("text") => parts.push(str_at(b, "text").unwrap_or("").to_owned()),
                    Some("image") => parts.push("[image]".into()),
                    Some("tool_reference") => tools += 1,
                    _ => {}
                }
            }
            if tools > 0 {
                parts.push(format!("Loaded {}", plural(tools, "tool")));
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn clip_lines(lines: impl Iterator<Item = String>) -> (Vec<String>, usize) {
    let mut kept = Vec::new();
    let mut more = 0;
    for line in lines {
        if kept.len() < BODY_MAX_LINES {
            kept.push(clip(&line));
        } else {
            more += 1;
        }
    }
    while kept.last().is_some_and(|l| l.trim().is_empty()) && more == 0 {
        kept.pop();
    }
    (kept, more)
}

fn clip(s: &str) -> String {
    let s = s.trim_end();
    match s.char_indices().nth(LINE_MAX_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

fn first_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).find(|l| !l.is_empty())
}

/// The lines of `s` after its first non-blank line (the one [`first_line`] returns).
fn after_first_line(s: &str) -> impl Iterator<Item = String> + '_ {
    s.lines()
        .skip_while(|l| l.trim().is_empty())
        .skip(1)
        .map(str::to_owned)
}

fn plural(n: u64, word: &str) -> String {
    match (n, word) {
        (1, _) => format!("1 {word}"),
        (_, "match") => format!("{n} matches"),
        _ => format!("{n} {word}s"),
    }
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// Parses the transcripts' UTC timestamps, `2026-12-21T20:50:12.345Z` (fraction optional).
pub fn parse_timestamp(s: &str) -> Option<SystemTime> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<u64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1970..10000).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    if h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let rest = &s[19..];
    let (frac, tz) = match rest.strip_prefix('.') {
        Some(r) => {
            let digits = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
            (&r[..digits], &r[digits..])
        }
        None => ("", rest),
    };
    if tz != "Z" && tz != "+00:00" {
        return None;
    }
    let nanos = if frac.is_empty() {
        0
    } else {
        let f = &frac[..frac.len().min(9)];
        f.parse::<u32>().ok()? * 10u32.pow(9 - f.len() as u32)
    };
    // Days since the epoch for a proleptic Gregorian date (Howard Hinnant's algorithm).
    let (y, mo) = if mo <= 2 {
        (y - 1, mo + 9)
    } else {
        (y, mo - 3)
    };
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * mo + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

// ---------------------------------------------------------------------------------------------
// Meta
// ---------------------------------------------------------------------------------------------

/// `agent-<id>.meta.json`. Missing fields take defaults; unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    /// `subagent_type` it was spawned as, e.g. `architect`, `general-purpose`.
    pub agent_type: String,
    /// The short description the parent gave the `Agent` call.
    pub description: String,
    /// Full model id, e.g. `claude-opus-5-5`; see [`Meta::model_short`].
    pub model: String,
    /// 1 for a subagent of the orchestrator, 2 for one of a subagent's, …
    pub spawn_depth: u32,
    /// Written as `true` once the subagent has returned; absent while it runs.
    pub finished: bool,
    /// Id of the `Agent` tool call that spawned it, in the parent's transcript.
    pub tool_use_id: String,
    pub worktree_path: Option<String>,
    pub worktree_branch: Option<String>,
}

impl Default for Meta {
    fn default() -> Self {
        Self {
            agent_type: String::new(),
            description: String::new(),
            model: String::new(),
            spawn_depth: 1,
            finished: false,
            tool_use_id: String::new(),
            worktree_path: None,
            worktree_branch: None,
        }
    }
}

impl Meta {
    /// Parses `meta.json`; `None` unless it is a JSON object (e.g. caught mid-write).
    pub fn parse(json: &str) -> Option<Meta> {
        let v: Value = serde_json::from_str(json).ok()?;
        if !v.is_object() {
            return None;
        }
        let s = |k: &str| str_at(&v, k).unwrap_or("").to_owned();
        let opt = |k: &str| str_at(&v, k).map(str::to_owned);
        Some(Meta {
            agent_type: s("agentType"),
            description: s("description"),
            model: s("model"),
            spawn_depth: v
                .get("spawnDepth")
                .and_then(Value::as_u64)
                .and_then(|d| u32::try_from(d).ok())
                .unwrap_or(1),
            finished: v.get("finished").and_then(Value::as_bool) == Some(true),
            tool_use_id: s("toolUseId"),
            worktree_path: opt("worktreePath"),
            worktree_branch: opt("worktreeBranch"),
        })
    }

    /// `opus` / `sonnet` / `haiku` / `fable` for Claude models, else the id without `claude-`.
    pub fn model_short(&self) -> &str {
        ["opus", "sonnet", "haiku", "fable"]
            .into_iter()
            .find(|f| self.model.contains(f))
            .unwrap_or_else(|| self.model.strip_prefix("claude-").unwrap_or(&self.model))
    }
}

// ---------------------------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------------------------

/// A change found by [`SessionWatcher::poll`], for `crate::subagent::Column::apply`.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// The agent's `meta.json` was (re)read.
    Meta { agent_id: String, meta: Meta },
    /// New records from the agent's transcript, in file order.
    Records {
        agent_id: String,
        records: Vec<Record>,
    },
    /// The transcript was truncated or replaced: drop what was shown for this agent. Any records
    /// from the new file follow in a later `Records`.
    Reset { agent_id: String },
}

#[derive(Debug)]
struct Watched {
    tail: Tail,
    meta_path: PathBuf,
    meta_seen: Option<(u64, Option<SystemTime>)>,
}

/// Watches one session's `subagents/` folder. Call [`poll`](Self::poll) on a timer (≈500 ms while
/// the orchestrator works, 2 s idle; the caller picks), then [`take_updates`](Self::take_updates).
///
/// Idle cost: one `stat` per transcript and per meta file, plus one for the folder; the folder is
/// listed only when its mtime changes (and every few polls as a fallback). No threads.
#[derive(Debug)]
pub struct SessionWatcher {
    dir: PathBuf,
    dir_mtime: Option<SystemTime>,
    polls_since_scan: u32,
    agents: BTreeMap<String, Watched>,
    updates: Vec<Update>,
}

impl SessionWatcher {
    /// `dir` is `<projects>/<cwd-slug>/<session-id>/subagents`; it need not exist yet.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            dir_mtime: None,
            polls_since_scan: 0,
            agents: BTreeMap::new(),
            updates: Vec::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Ids (`agent-<id>.jsonl` → `<id>`) of the transcripts found so far.
    #[allow(dead_code)] // Diagnostics (later milestones).
    pub fn agent_ids(&self) -> impl Iterator<Item = &str> {
        self.agents.keys().map(String::as_str)
    }

    /// Looks for new transcripts, new lines and changed meta files. Returns whether anything
    /// changed; the changes wait in [`take_updates`](Self::take_updates).
    pub fn poll(&mut self) -> bool {
        self.scan_if_needed();
        let before = self.updates.len();
        for (id, w) in &mut self.agents {
            if let Some(meta) = poll_meta(w) {
                self.updates.push(Update::Meta {
                    agent_id: id.clone(),
                    meta,
                });
            }
            // An unreadable file (e.g. a transient sharing error) is retried next poll.
            let Ok(read) = w.tail.poll() else { continue };
            if read.reset {
                self.updates.push(Update::Reset {
                    agent_id: id.clone(),
                });
            }
            let records: Vec<Record> = read.lines.iter().flat_map(|l| parse_line(l)).collect();
            if !records.is_empty() {
                self.updates.push(Update::Records {
                    agent_id: id.clone(),
                    records,
                });
            }
        }
        self.updates.len() > before
    }

    /// Takes the updates queued by [`poll`](Self::poll).
    pub fn take_updates(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.updates)
    }

    fn scan_if_needed(&mut self) {
        self.polls_since_scan += 1;
        let Ok(md) = fs::metadata(&self.dir) else {
            return;
        };
        let mtime = md.modified().ok();
        if mtime == self.dir_mtime
            && self.dir_mtime.is_some()
            && self.polls_since_scan < RESCAN_EVERY
        {
            return;
        }
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        self.dir_mtime = mtime;
        self.polls_since_scan = 0;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|n| n.strip_prefix("agent-"))
                .and_then(|n| n.strip_suffix(".jsonl"))
            else {
                continue;
            };
            if !self.agents.contains_key(id) {
                self.agents.insert(
                    id.to_owned(),
                    Watched {
                        tail: Tail::new(entry.path()),
                        meta_path: self.dir.join(format!("agent-{id}.meta.json")),
                        meta_seen: None,
                    },
                );
            }
        }
    }
}

/// Re-reads `meta.json` if its length or mtime changed. A file that doesn't parse (caught
/// mid-write) is retried on the next poll.
fn poll_meta(w: &mut Watched) -> Option<Meta> {
    let md = fs::metadata(&w.meta_path).ok()?;
    let seen = Some((md.len(), md.modified().ok()));
    if seen == w.meta_seen {
        return None;
    }
    let meta = Meta::parse(&fs::read_to_string(&w.meta_path).ok()?)?;
    w.meta_seen = seen;
    Some(meta)
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A fresh, empty folder under the target dir's temp area, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("wi-test-{tag}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn append(path: &Path, s: &str) {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(s.as_bytes()).unwrap();
    }

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        fs::read_to_string(path).unwrap()
    }

    fn events(line: &str) -> Vec<Event> {
        parse_line(line).into_iter().map(|r| r.event).collect()
    }

    // --- Tail ---

    #[test]
    fn tail_reads_only_complete_lines_across_partial_writes() {
        let dir = TempDir::new("tail");
        let path = dir.0.join("t.jsonl");
        let mut tail = Tail::new(&path);
        assert_eq!(tail.poll().unwrap(), TailRead::default(), "missing file");

        append(&path, "one\ntw");
        assert_eq!(tail.poll().unwrap().lines, vec!["one"]);
        append(&path, "o\r\n\nthr");
        assert_eq!(tail.poll().unwrap().lines, vec!["two"]);
        assert!(tail.poll().unwrap().lines.is_empty(), "nothing new");
        append(&path, "ee\n");
        let read = tail.poll().unwrap();
        assert_eq!(read.lines, vec!["three"]);
        assert!(!read.reset);
        assert_eq!(tail.offset(), fs::metadata(&path).unwrap().len());
    }

    #[test]
    fn tail_keeps_multibyte_chars_split_across_reads() {
        let dir = TempDir::new("utf8");
        let path = dir.0.join("t.jsonl");
        let mut tail = Tail::new(&path);
        let bytes = "a−b\n".as_bytes();
        fs::write(&path, &bytes[..2]).unwrap(); // cuts '−' (3 bytes) in half
        assert!(tail.poll().unwrap().lines.is_empty());
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&bytes[2..]).unwrap();
        assert_eq!(tail.poll().unwrap().lines, vec!["a−b"]);
    }

    #[test]
    fn tail_resets_on_truncation() {
        let dir = TempDir::new("trunc");
        let path = dir.0.join("t.jsonl");
        let mut tail = Tail::new(&path);
        append(&path, "first line\nsecond line\n");
        assert_eq!(tail.poll().unwrap().lines.len(), 2);

        fs::write(&path, "new\n").unwrap();
        let read = tail.poll().unwrap();
        assert!(read.reset);
        assert_eq!(read.lines, vec!["new"]);
    }

    #[test]
    fn tail_resets_when_replaced_by_a_longer_file() {
        let dir = TempDir::new("replace");
        let path = dir.0.join("t.jsonl");
        let mut tail = Tail::new(&path);
        append(&path, "aaaa\n");
        assert_eq!(tail.poll().unwrap().lines, vec!["aaaa"]);

        fs::write(&path, "bbbb\ncccc\n").unwrap();
        let read = tail.poll().unwrap();
        assert!(read.reset);
        assert_eq!(read.lines, vec!["bbbb", "cccc"]);
    }

    /// Reads fail until told otherwise, after `ok_reads` that work.
    struct Flaky {
        inner: io::Cursor<Vec<u8>>,
        ok_reads: usize,
    }

    impl Read for Flaky {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.ok_reads == 0 {
                return Err(io::Error::other("sharing violation"));
            }
            self.ok_reads -= 1;
            self.inner.read(buf)
        }
    }

    impl Seek for Flaky {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn tail_reports_a_reset_even_if_the_read_after_it_fails() {
        let file = |text: &str, ok_reads| Flaky {
            inner: io::Cursor::new(text.as_bytes().to_vec()),
            ok_reads,
        };
        let mut tail = Tail::new("unused");
        let first = tail.read_from(&mut file("old\n", 99), 4, None).unwrap();
        assert_eq!((first.reset, first.lines.len()), (false, 1));
        // Replaced: the head is read and differs, then reading the content fails.
        let new = "new one\nnew two\n";
        let len = new.len() as u64;
        assert!(tail.read_from(&mut file(new, 1), len, None).is_err());
        let read = tail.read_from(&mut file(new, 99), len, None).unwrap();
        assert!(read.reset, "the old lines are void");
        assert_eq!(read.lines, ["new one", "new two"]);
        // Reported once.
        let len = len + 6;
        let more = format!("{new}three\n");
        let read = tail.read_from(&mut file(&more, 99), len, None).unwrap();
        assert!(!read.reset);
        assert_eq!(read.lines, ["three"]);
    }

    #[test]
    fn tail_resets_when_file_removed() {
        let dir = TempDir::new("rm");
        let path = dir.0.join("t.jsonl");
        let mut tail = Tail::new(&path);
        append(&path, "x\n");
        tail.poll().unwrap();
        fs::remove_file(&path).unwrap();
        assert!(tail.poll().unwrap().reset);
        assert!(!tail.poll().unwrap().reset, "only once");
    }

    // --- Parsing ---

    #[test]
    fn parses_each_event_kind_from_the_fixture() {
        let all: Vec<Event> = fixture("subagent-basic.jsonl")
            .lines()
            .flat_map(events)
            .collect();
        let tr = |summary: &str| ToolResult {
            is_error: false,
            summary: summary.into(),
            ..Default::default()
        };
        // Compare without bodies first: kinds, targets, summaries.
        let shape: Vec<Event> = all
            .iter()
            .cloned()
            .map(|e| match e {
                Event::ToolResult { id, result } => Event::ToolResult {
                    id,
                    result: ToolResult {
                        body: vec![],
                        body_more: 0,
                        ..result
                    },
                },
                e => e,
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                Event::User {
                    text: "Fix the parser.".into()
                },
                Event::Thinking,
                Event::ToolCall {
                    id: "toolu_read".into(),
                    name: "Read".into(),
                    target: "src\\parser.rs".into()
                },
                Event::ToolResult {
                    id: "toolu_read".into(),
                    result: tr("Read 3 lines")
                },
                Event::ToolCall {
                    id: "toolu_edit".into(),
                    name: "Edit".into(),
                    target: "src/parser.rs".into()
                },
                Event::ToolResult {
                    id: "toolu_edit".into(),
                    result: tr("+2 \u{2212}1")
                },
                Event::ToolCall {
                    id: "toolu_bash".into(),
                    name: "Bash".into(),
                    target: "cargo test".into()
                },
                Event::ToolResult {
                    id: "toolu_bash".into(),
                    result: ToolResult {
                        is_error: true,
                        summary: "Exit code 101".into(),
                        ..Default::default()
                    }
                },
                Event::ToolCall {
                    id: "toolu_grep".into(),
                    name: "Grep".into(),
                    target: "fn parse".into()
                },
                Event::ToolResult {
                    id: "toolu_grep".into(),
                    result: tr("Found 4 lines")
                },
                Event::ToolCall {
                    id: "toolu_write".into(),
                    name: "Write".into(),
                    target: "C:\\elsewhere\\notes.md".into()
                },
                Event::ToolResult {
                    id: "toolu_write".into(),
                    result: tr("Wrote 2 lines")
                },
                Event::ToolCall {
                    id: "toolu_ps".into(),
                    name: "PowerShell".into(),
                    target: "Get-ChildItem".into()
                },
                Event::ToolResult {
                    id: "toolu_ps".into(),
                    result: tr("first output line")
                },
                Event::ToolCall {
                    id: "toolu_mcp".into(),
                    name: "mcp__thing__do".into(),
                    target: "".into()
                },
                Event::ToolResult {
                    id: "toolu_mcp".into(),
                    result: tr("plain result")
                },
                Event::Compacted,
                Event::Text {
                    text: "Fixed and tested.".into()
                },
            ]
        );
        // Bodies: the diff for the edit, the error text without its tags.
        let body = |id: &str| {
            all.iter()
                .find_map(|e| match e {
                    Event::ToolResult { id: i, result } if i == id => Some(result.clone()),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            body("toolu_edit").body,
            vec![" keep", "-old", "+new", "+newer"]
        );
        assert_eq!(body("toolu_bash").body, vec!["error: it broke"]);
    }

    #[test]
    fn records_carry_timestamps() {
        let line = r#"{"type":"assistant","timestamp":"1970-01-02T00:00:01.5Z","message":{"content":[{"type":"text","text":"hi"}]}}"#;
        let recs = parse_line(line);
        assert_eq!(recs.len(), 1);
        assert_eq!(
            recs[0].at,
            Some(UNIX_EPOCH + Duration::from_millis(86_401_500))
        );
    }

    #[test]
    fn interruption_and_api_errors() {
        let interrupted = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#;
        assert_eq!(events(interrupted), vec![Event::Interrupted]);
        let api = r#"{"type":"assistant","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"API Error: 529 overloaded"}]}}"#;
        assert_eq!(
            events(api),
            vec![Event::ApiError {
                text: "API Error: 529 overloaded".into()
            }]
        );
    }

    #[test]
    fn meta_and_bookkeeping_lines_are_ignored() {
        for line in [
            r#"{"type":"user","isMeta":true,"message":{"content":"[SYSTEM NOTIFICATION] task done"}}"#,
            r#"{"type":"user","isCompactSummary":true,"message":{"content":"This session is being continued"}}"#,
            r#"{"type":"attachment","attachment":{"type":"hook_success"}}"#,
            r#"{"type":"api-request","params":{"messages":[{"role":"user","content":"x"}]}}"#,
            r#"{"type":"api-request-blob","message":{"role":"assistant","content":[{"type":"text","text":"dup"}]}}"#,
            r#"{"type":"data-flow-records","records":[]}"#,
            r#"{"type":"system","subtype":"something_new"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"   "}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"server_tool_use","id":"x"}]}}"#,
        ] {
            assert_eq!(events(line), vec![], "{line}");
        }
    }

    #[test]
    fn malformed_lines_give_nothing_and_never_panic() {
        for line in [
            "",
            "not json",
            "{",
            r#"{"type":"#,
            r#"{"type":"user"}"#,
            r#"{"type":"user","message":null}"#,
            r#"{"type":"user","message":{"content":42}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":"oops"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":7}]},"toolUseResult":[1,2]}"#,
            r#"[1,2,3]"#,
            r#"{"type":"assistant","timestamp":"garbage","message":{"content":"plain string"}}"#,
        ] {
            let _ = parse_line(line);
        }
        // Defaults fill in what is missing.
        assert_eq!(
            events(
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":"oops"}]}}"#
            ),
            vec![Event::ToolCall {
                id: "".into(),
                name: "Read".into(),
                target: "".into()
            }]
        );
        assert_eq!(
            events(
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":7}]},"toolUseResult":[1,2]}"#
            ),
            vec![Event::ToolResult {
                id: "t".into(),
                result: ToolResult {
                    summary: "Done".into(),
                    ..Default::default()
                }
            }]
        );
    }

    #[test]
    fn summary_line_is_not_repeated_in_body() {
        let result = |content: &str, is_error: bool| {
            let line = format!(
                r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t","is_error":{is_error},"content":"{content}"}}]}}}}"#
            );
            match events(&line).pop() {
                Some(Event::ToolResult { result, .. }) => result,
                other => panic!("{other:?}"),
            }
        };
        let ok = result("alpha\\nbeta\\ngamma", false);
        assert_eq!(ok.summary, "alpha");
        assert_eq!(ok.body, vec!["beta", "gamma"]);
        let err = result("<tool_use_error>boom</tool_use_error>\\nmore detail", true);
        assert_eq!(err.summary, "boom");
        assert_eq!(err.body, vec!["more detail"]);
        // A single-line result leaves no body at all.
        assert!(result("only", false).body.is_empty());
    }

    #[test]
    fn result_summaries_by_shape() {
        let result = |content: &str, tur: &str| {
            let line = format!(
                r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t","content":{content}}}]}},"toolUseResult":{tur}}}"#
            );
            match events(&line).pop() {
                Some(Event::ToolResult { result, .. }) => result.summary,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            result(r#""x""#, r#"{"file":{"numLines":1}}"#),
            "Read 1 line"
        );
        assert_eq!(
            result(
                r#"[{"type":"image"}]"#,
                r#"{"type":"image","file":{"base64":"AA"}}"#
            ),
            "Read image"
        );
        assert_eq!(
            result(r#""""#, r#"{"stdout":"","stderr":"","interrupted":false}"#),
            "(No output)"
        );
        assert_eq!(
            result(r#""""#, r#"{"stdout":"","stderr":"warn: x\n"}"#),
            "warn: x"
        );
        assert_eq!(
            result(r#""""#, r#"{"stdout":"","backgroundTaskId":"b1"}"#),
            "Running in background"
        );
        assert_eq!(
            result(r#""""#, r#"{"mode":"files_with_matches","numFiles":2}"#),
            "Found 2 files"
        );
        assert_eq!(
            result(r#""""#, r#"{"mode":"count","numMatches":1}"#),
            "Found 1 match"
        );
        assert_eq!(
            result(r#""""#, r#"{"filenames":[],"numFiles":0}"#),
            "Found 0 files"
        );
        assert_eq!(
            result(r#""""#, r#"{"bytes":2048,"code":200,"codeText":"OK"}"#),
            "Received 2.0 KB (200 OK)"
        );
        assert_eq!(
            result(r#""ok""#, r#"{"agentId":"a1","status":"async_launched"}"#),
            "Launched in background"
        );
        assert_eq!(
            result(
                r#"[{"type":"tool_reference","tool_name":"A"},{"type":"tool_reference","tool_name":"B"}]"#,
                r#"{"matches":["A","B"]}"#
            ),
            "Loaded 2 tools"
        );
        assert_eq!(
            result(
                r#""{\"x\":1}""#,
                r#"{"task_id":"b1","message":"Stopped b1"}"#
            ),
            "Stopped b1"
        );
        assert_eq!(result(r#""\n\n  hello\nworld""#, r#""a string""#), "hello");
    }

    #[test]
    fn long_bodies_are_clipped() {
        let content: Vec<String> = (0..50).map(|i| format!("line {i}")).collect();
        let line = format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t","content":{}}}]}}}}"#,
            serde_json::to_string(&content.join("\n")).unwrap()
        );
        let Some(Event::ToolResult { result, .. }) = events(&line).pop() else {
            panic!()
        };
        assert_eq!(result.body.len(), BODY_MAX_LINES);
        // The first line is the summary, so 49 lines remain for the body.
        assert_eq!(result.body_more, 49 - BODY_MAX_LINES);
        assert_eq!(result.summary, "line 0");

        let long = "x".repeat(LINE_MAX_CHARS + 10);
        assert_eq!(clip(&long).chars().count(), LINE_MAX_CHARS + 1);
    }

    #[test]
    fn targets_are_relative_to_cwd_and_one_line() {
        assert_eq!(relative_to("C:\\p\\src\\a.rs", Some("C:\\p")), "src\\a.rs");
        assert_eq!(
            relative_to("c:\\P\\src\\a.rs", Some("C:\\p\\")),
            "src\\a.rs"
        );
        assert_eq!(relative_to("/home/u/p/a.rs", Some("/home/u/p")), "a.rs");
        assert_eq!(
            relative_to("/home/u/pq/a.rs", Some("/home/u/p")),
            "/home/u/pq/a.rs"
        );
        assert_eq!(relative_to("/x", None), "/x");
        let input = serde_json::json!({"command": "\n  cargo build\n  && cargo test"});
        assert_eq!(tool_target("Bash", &input, None), "cargo build");
        let input = serde_json::json!({"description": "Explore", "prompt": "long"});
        assert_eq!(tool_target("Agent", &input, None), "Explore");
        let input = serde_json::json!({"task_id": "b7"});
        assert_eq!(tool_target("TaskStop", &input, None), "b7");
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(UNIX_EPOCH));
        assert_eq!(
            parse_timestamp("2000-03-01T00:00:00.000Z"),
            Some(UNIX_EPOCH + Duration::from_secs(951_868_800))
        );
        assert_eq!(
            parse_timestamp("2026-12-21T20:50:12.345Z"),
            Some(UNIX_EPOCH + Duration::from_millis(1_797_886_212_345))
        );
        for bad in [
            "",
            "2026-12-21",
            "2026-13-01T00:00:00Z",
            "2026-12-21T20:50:12+01:00",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }

    // --- Meta ---

    #[test]
    fn meta_parses_known_fields_and_tolerates_the_rest() {
        let m = Meta::parse(&fixture("agent-meta.json")).unwrap();
        assert_eq!(
            m,
            Meta {
                agent_type: "architect".into(),
                description: "Design the parser".into(),
                model: "claude-opus-5-5".into(),
                spawn_depth: 1,
                finished: true,
                tool_use_id: "toolu_parent".into(),
                worktree_path: Some("C:\\w\\wt".into()),
                worktree_branch: Some("wt-branch".into()),
            }
        );
        assert_eq!(m.model_short(), "opus");

        let running = Meta::parse(r#"{"agentType":"scout","spawnDepth":2,"model":"x-1"}"#).unwrap();
        assert!(!running.finished);
        assert_eq!(running.spawn_depth, 2);
        assert_eq!(running.model_short(), "x-1");
        assert_eq!(Meta::parse("{}").unwrap(), Meta::default());
        assert_eq!(
            Meta::parse(r#"{"spawnDepth":"two","finished":"yes"}"#).unwrap(),
            Meta::default()
        );
        assert_eq!(Meta::parse(r#"{"agentType":"#), None);
        assert_eq!(Meta::parse("[]"), None);
    }

    // --- Watcher ---

    #[test]
    fn watcher_discovers_tails_and_rereads_meta() {
        let tmp = TempDir::new("watch");
        let dir = tmp.0.join("subagents");
        let mut w = SessionWatcher::new(&dir);
        assert!(!w.poll(), "folder doesn't exist yet");

        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("notes.txt"), "ignored").unwrap();
        let jsonl = dir.join("agent-a1.jsonl");
        let meta = dir.join("agent-a1.meta.json");
        fs::write(&meta, r#"{"agentType":"scout","spawnDepth":1}"#).unwrap();
        append(
            &jsonl,
            r#"{"type":"user","message":{"content":"Go"}}
{"type":"assistant","message":{"content":[{"type":"te"#,
        );
        assert!(w.poll());
        let ups = w.take_updates();
        assert_eq!(ups.len(), 2, "{ups:?}");
        assert!(
            matches!(&ups[0], Update::Meta { agent_id, meta } if agent_id == "a1" && meta.agent_type == "scout")
        );
        assert!(
            matches!(&ups[1], Update::Records { records, .. } if records.len() == 1 && records[0].event == Event::User { text: "Go".into() })
        );
        assert_eq!(w.agent_ids().collect::<Vec<_>>(), vec!["a1"]);

        assert!(!w.poll(), "idle poll changes nothing");
        assert!(w.take_updates().is_empty());

        append(&jsonl, "xt\",\"text\":\"Done.\"}]}}\n");
        // Make sure the meta write is seen as a change even on coarse-mtime file systems: its
        // length changes too.
        fs::write(
            &meta,
            r#"{"agentType":"scout","spawnDepth":1,"finished":true}"#,
        )
        .unwrap();
        assert!(w.poll());
        let ups = w.take_updates();
        assert!(
            ups.iter()
                .any(|u| matches!(u, Update::Meta { meta, .. } if meta.finished))
        );
        assert!(ups.iter().any(|u| matches!(u, Update::Records { records, .. } if records[0].event == Event::Text { text: "Done.".into() })));

        // A second agent appears.
        append(
            &dir.join("agent-b2.jsonl"),
            "{\"type\":\"user\",\"message\":{\"content\":\"Hi\"}}\n",
        );
        for _ in 0..RESCAN_EVERY {
            if w.poll() {
                break;
            }
        }
        assert_eq!(w.agent_ids().collect::<Vec<_>>(), vec!["a1", "b2"]);

        // Truncation is reported as a reset.
        fs::write(&jsonl, "").unwrap();
        assert!(w.poll());
        assert!(
            w.take_updates()
                .iter()
                .any(|u| matches!(u, Update::Reset { agent_id } if agent_id == "a1"))
        );
    }

    /// Runs the watcher over a real session folder and prints event counts by kind.
    /// `WI_SUBAGENTS_DIR=<…>/subagents cargo test real_session -- --ignored --nocapture`
    #[test]
    #[ignore = "reads a real ~/.claude session folder named by WI_SUBAGENTS_DIR"]
    fn real_session() {
        let dir = std::env::var("WI_SUBAGENTS_DIR").expect("set WI_SUBAGENTS_DIR");
        let mut w = SessionWatcher::new(dir);
        let started = std::time::Instant::now();
        w.poll();
        let first = started.elapsed();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut metas = 0;
        for u in w.take_updates() {
            match u {
                Update::Meta { .. } => metas += 1,
                Update::Reset { .. } => *counts.entry("reset").or_default() += 1,
                Update::Records { records, .. } => {
                    for r in records {
                        if std::env::var_os("WI_VERBOSE").is_some() {
                            println!("{:?}", r.event);
                        }
                        let kind = match r.event {
                            Event::User { .. } => "user",
                            Event::Text { .. } => "text",
                            Event::Thinking => "thinking",
                            Event::ToolCall { .. } => "tool_call",
                            Event::ToolResult { ref result, .. } if result.is_error => {
                                "tool_result(error)"
                            }
                            Event::ToolResult { .. } => "tool_result",
                            Event::Interrupted => "interrupted",
                            Event::ApiError { .. } => "api_error",
                            Event::Compacted => "compacted",
                        };
                        *counts.entry(kind).or_default() += 1;
                    }
                }
            }
        }
        let started = std::time::Instant::now();
        let changed = w.poll();
        println!(
            "agents {} metas {metas} first poll {first:?}; idle poll {:?} (changed: {changed})",
            w.agent_ids().count(),
            started.elapsed()
        );
        println!("{counts:#?}");
    }
}
