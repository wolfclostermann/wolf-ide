//! Forgiving, line-based reading of PROJECT.md and TASK.md (SPEC §3.1): a front matter of
//! scalars and the `repos` list, then Markdown. Works on bytes, so that `edit` can keep every
//! byte of the lines it doesn't change.

use std::borrow::Cow;
use std::ops::Range;
use std::path::PathBuf;

/// One entry of `repos`: `name: path` in a project, `name` in a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    pub name: String,
    /// The main checkout, as written (see [`expand_path`]).
    pub path: Option<String>,
}

/// Checked and unchecked items under `## Progress`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

/// What a PROJECT.md or TASK.md says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Doc {
    /// Only an id that can be used (SPEC §3.1); any other counts as missing.
    pub id: Option<String>,
    pub priority: Option<u32>,
    pub repos: Vec<Repo>,
    pub build: Option<String>,
    pub completed: Option<String>,
    /// The first `# ` heading; empty if there is none.
    pub title: String,
    pub summary: String,
    pub progress: Progress,
    /// Everything after the front matter, with `\n` line ends.
    pub body: String,
}

impl Doc {
    pub fn parse(bytes: &[u8]) -> Doc {
        let (_, lines) = split(bytes);
        let texts: Vec<Cow<str>> = lines.iter().map(|l| text(l)).collect();
        let mut doc = Doc::default();
        let body_start = match front(&texts) {
            Front::Closed(close) => {
                let front = &texts[1..close];
                doc.id = id(front);
                doc.priority = scalar(front, "priority").and_then(|p| p.parse().ok());
                doc.build = scalar(front, "build");
                doc.completed = scalar(front, "completed");
                doc.repos = repos(front);
                close + 1
            }
            Front::Absent | Front::Unclosed => 0,
        };
        doc.body(&texts[body_start..]);
        doc
    }

    fn body(&mut self, lines: &[Cow<str>]) {
        let mut section = "";
        let mut summary = Vec::new();
        let mut fence: Option<Fence> = None;
        for line in lines {
            let line: &str = line;
            self.body.push_str(line);
            self.body.push('\n');
            let trimmed = line.trim_start();
            if let Some(open) = &fence {
                if open.closed_by(trimmed) {
                    fence = None;
                }
            } else if let Some(open) = Fence::opened_by(trimmed) {
                fence = Some(open);
            } else {
                if let Some(title) = line.strip_prefix("# ") {
                    if self.title.is_empty() {
                        self.title = title.trim().to_string();
                    }
                    section = "";
                    continue;
                }
                if let Some(heading) = line.strip_prefix("## ") {
                    section = heading.trim();
                    continue;
                }
                if section.eq_ignore_ascii_case("progress") {
                    let done = trimmed.starts_with("- [x]") || trimmed.starts_with("- [X]");
                    if done || trimmed.starts_with("- [ ]") {
                        self.progress.done += usize::from(done);
                        self.progress.total += 1;
                    }
                }
            }
            if section.eq_ignore_ascii_case("summary") {
                summary.push(line);
            }
        }
        self.summary = summary.join("\n").trim().to_string();
    }
}

/// The start of a code block: its character and how many of them.
struct Fence(char, usize);

impl Fence {
    fn opened_by(line: &str) -> Option<Fence> {
        let c = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = line.trim_start_matches(c);
        let count = line.len() - rest.len();
        // ```code``` within a line is not a block.
        (count >= 3 && !(c == '`' && rest.contains(c))).then_some(Fence(c, count))
    }

    fn closed_by(&self, line: &str) -> bool {
        let rest = line.trim_start_matches(self.0);
        line.len() - rest.len() >= self.1 && rest.trim().is_empty()
    }
}

/// `path` with a leading `~` replaced by the home folder.
pub fn expand_path(path: &str) -> PathBuf {
    let rest = if path == "~" {
        Some("")
    } else {
        path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"))
    };
    match (rest, directories::BaseDirs::new()) {
        (Some(""), Some(dirs)) => dirs.home_dir().to_path_buf(),
        (Some(rest), Some(dirs)) => dirs.home_dir().join(rest),
        _ => PathBuf::from(path),
    }
}

const BOM: &[u8] = b"\xef\xbb\xbf";

/// The byte order mark, if any, and the lines, each with its line end.
pub(super) fn split(bytes: &[u8]) -> (&[u8], Vec<&[u8]>) {
    let bom = if bytes.starts_with(BOM) { BOM.len() } else { 0 };
    let (bom, rest) = bytes.split_at(bom);
    (bom, rest.split_inclusive(|&b| b == b'\n').collect())
}

/// A line without its line end; bytes that aren't UTF-8 are replaced.
pub(super) fn text(line: &[u8]) -> Cow<'_, str> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    String::from_utf8_lossy(line)
}

/// Where the front matter is.
pub(super) enum Front {
    Absent,
    /// Opened by `---` and never closed: half written, so not to be edited.
    Unclosed,
    /// The index of the closing `---`; the opening one is line 0.
    Closed(usize),
}

pub(super) fn front(lines: &[Cow<str>]) -> Front {
    let is_fence = |l: &Cow<str>| l.trim_end() == "---";
    if !lines.first().is_some_and(is_fence) {
        return Front::Absent;
    }
    match lines.iter().skip(1).position(is_fence) {
        Some(i) => Front::Closed(i + 1),
        None => Front::Unclosed,
    }
}

/// A `key: value  # comment` line taken apart.
pub(super) struct Field<'a> {
    /// Up to and including the colon.
    pub head: &'a str,
    /// The space between the colon and the value.
    pub gap: &'a str,
    /// As written, quotes included.
    pub value: &'a str,
    /// The space and comment after the value.
    pub tail: &'a str,
}

/// `line` as the field `key`; only unindented lines count.
pub(super) fn field<'a>(line: &'a str, key: &str) -> Option<Field<'a>> {
    let after = line.strip_prefix(key)?.strip_prefix(':')?;
    let head = &line[..line.len() - after.len()];
    let gap = &after[..after.len() - after.trim_start().len()];
    let rest = &after[gap.len()..];
    let (value, tail) = rest.split_at(value_len(rest));
    Some(Field {
        head,
        gap,
        value,
        tail,
    })
}

/// How much of `rest`, which starts at the value, is the value and not a trailing comment. A `#`
/// inside quotes is part of the value.
fn value_len(rest: &str) -> usize {
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        let before = &rest[..i];
        // A quote opens at the start of the value, or of the path in `name: path`.
        let opens = i == 0 || before.ends_with(": ");
        if opens && (c == '"' || c == '\'') && rest[i + 1..].contains(c) {
            chars.find(|&(_, next)| next == c);
        } else if c == '#' && (i == 0 || before.ends_with([' ', '\t'])) {
            return before.trim_end().len();
        }
    }
    rest.trim_end().len()
}

fn unquote(value: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|&q| {
            value
                .strip_prefix(q)?
                .strip_suffix(q)
                .filter(|v| !v.contains(q))
        })
        .unwrap_or(value)
}

/// The first `key` in the front matter lines, if it has a value.
pub(super) fn scalar(front: &[Cow<str>], key: &str) -> Option<String> {
    let value = unquote(front.iter().find_map(|l| field(l, key))?.value);
    (!value.is_empty()).then(|| value.to_string())
}

/// The `id`, if it can be used in a branch name and a file name.
pub(super) fn id(front: &[Cow<str>]) -> Option<String> {
    scalar(front, "id").filter(|id| is_usable_id(id))
}

pub(super) fn is_usable_id(id: &str) -> bool {
    id.len() <= 32
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !super::create::is_reserved(&id.to_ascii_lowercase())
}

/// Where the `repos` list is among the front matter lines.
pub(super) struct RepoLines {
    /// The `repos:` line.
    pub key: usize,
    /// Each item: its `- ` line and the indented lines that belong to it.
    pub items: Vec<Range<usize>>,
}

pub(super) fn repo_lines(front: &[Cow<str>]) -> Option<RepoLines> {
    let key = front.iter().position(|l| field(l, "repos").is_some())?;
    let mut items: Vec<Range<usize>> = Vec::new();
    for (i, line) in front.iter().enumerate().skip(key + 1) {
        let trimmed = line.trim_start();
        let indented = trimmed.len() < line.len();
        if trimmed == "-" || trimmed.starts_with("- ") {
            items.push(i..i + 1);
        } else if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        } else if indented {
            if let Some(item) = items.last_mut()
                && item.end == i
            {
                item.end += 1;
            }
        } else {
            break;
        }
    }
    Some(RepoLines { key, items })
}

/// The `- ` line of an item; `None` for an empty one.
pub(super) fn repo(line: &str) -> Option<Repo> {
    let rest = line.trim_start().strip_prefix('-')?.trim_start();
    entry(rest[..value_len(rest)].trim_end())
}

fn entry(item: &str) -> Option<Repo> {
    let split = item
        .split_once(": ")
        .or_else(|| item.strip_suffix(':').map(|name| (name, "")));
    let (name, path) = match split {
        Some((name, path)) => (name, unquote(path.trim())),
        None => (item, ""),
    };
    let name = unquote(name.trim());
    (!name.is_empty()).then(|| Repo {
        name: name.to_string(),
        path: (!path.is_empty()).then(|| path.to_string()),
    })
}

/// The `repos` list of a whole file.
#[cfg(test)]
pub(super) fn repos_of(text: &str) -> Vec<Repo> {
    super::Doc::parse(text.as_bytes()).repos
}

/// The `repos` list, also accepted on one line as `[a, b]`.
pub(super) fn repos(front: &[Cow<str>]) -> Vec<Repo> {
    let Some(found) = repo_lines(front) else {
        return Vec::new();
    };
    let inline = field(&front[found.key], "repos").map_or("", |f| f.value);
    if is_open_list(inline) {
        return Vec::new();
    }
    if !inline.is_empty() {
        let list = inline
            .strip_prefix('[')
            .and_then(|l| l.strip_suffix(']'))
            .unwrap_or(inline);
        return split_list(list)
            .into_iter()
            .filter_map(|i| entry(i.trim()))
            .collect();
    }
    found
        .items
        .iter()
        .filter_map(|item| repo(&front[item.start]))
        .collect()
}

/// A `[` list that goes on over the next lines, which isn't read.
pub(super) fn is_open_list(inline: &str) -> bool {
    inline.starts_with('[') && !inline.ends_with(']')
}

/// `list` at its commas, those inside quotes left alone.
fn split_list(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote = None;
    for (i, c) in list.char_indices() {
        let before = list[start..i].trim_start();
        if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            }
        } else if matches!(c, '"' | '\'') && (before.is_empty() || before.ends_with(": ")) {
            quote = Some(c);
        } else if c == ',' {
            items.push(&list[start..i]);
            start = i + 1;
        }
    }
    items.push(&list[start..]);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples of SPEC §3.1.
    pub const PROJECT: &str = "\
---
id: p7k2qa
repos:                       # the project's repos: folder name → main checkout
  - kroak-time-pro: ~/Projects/kroak-time-pro
  - kroak-protocol: ~/Projects/kroak-protocol
build: ./scripts/check.ps1   # optional default for `wi run` suggestions
---
# Project title

## Summary
## Notes
";

    const TASK: &str = "\
---
id: k3f9x2
priority: 0
repos:                       # a subset of the project's repos (by name)
  - kroak-time-pro
completed: 2026-12-30        # set when archived
---
# Task title

## Summary
## Progress
- [ ] …
## Notes
";

    fn named(name: &str, path: Option<&str>) -> Repo {
        Repo {
            name: name.into(),
            path: path.map(String::from),
        }
    }

    #[test]
    fn the_spec_project() {
        let doc = Doc::parse(PROJECT.as_bytes());
        assert_eq!(doc.id.as_deref(), Some("p7k2qa"));
        assert_eq!(
            doc.repos,
            [
                named("kroak-time-pro", Some("~/Projects/kroak-time-pro")),
                named("kroak-protocol", Some("~/Projects/kroak-protocol")),
            ]
        );
        assert_eq!(doc.build.as_deref(), Some("./scripts/check.ps1"));
        assert_eq!(doc.priority, None);
        assert_eq!(doc.title, "Project title");
        assert_eq!(doc.summary, "");
        assert_eq!(doc.body, "# Project title\n\n## Summary\n## Notes\n");
    }

    #[test]
    fn the_spec_task_with_crlf_and_a_bom() {
        let crlf = format!("\u{feff}{}", TASK.replace('\n', "\r\n"));
        for text in [TASK.to_string(), crlf] {
            let doc = Doc::parse(text.as_bytes());
            assert_eq!(doc.id.as_deref(), Some("k3f9x2"));
            assert_eq!(doc.priority, Some(0));
            assert_eq!(doc.repos, [named("kroak-time-pro", None)]);
            assert_eq!(doc.completed.as_deref(), Some("2026-12-30"));
            assert_eq!(doc.title, "Task title");
            assert_eq!(doc.progress, Progress { done: 0, total: 1 });
            assert!(!doc.body.contains('\r'));
        }
    }

    #[test]
    fn summary_and_progress_come_from_their_sections_only() {
        let doc = Doc::parse(
            b"# T\n- [x] not progress\n## Summary\n\nOne.\n\n```\n## not a heading\n```\n\
              ## Progress\n- [x] a\n  - [X] b\n### Later\n- [ ] c\n## Notes\n- [ ] d\n# Other\n",
        );
        assert_eq!(doc.title, "T");
        assert_eq!(doc.summary, "One.\n\n```\n## not a heading\n```");
        assert_eq!(doc.progress, Progress { done: 2, total: 3 });
    }

    #[test]
    fn code_blocks_end_only_at_their_own_fence() {
        let doc = Doc::parse(
            b"## Progress\n````md\n```\n- [ ] no\n~~~\n````\n- [x] yes\n```a``` inline\n- [ ] yes\n\
              ~~~\n- [ ] no\n~~~ x\n- [ ] no\n",
        );
        assert_eq!(doc.progress, Progress { done: 1, total: 2 });
    }

    #[test]
    fn only_ids_fit_for_a_branch_and_a_file_name_count() {
        let id = |id: &str| Doc::parse(format!("---\nid: {id}\n---\n").as_bytes()).id;
        let longest = "a".repeat(32);
        for good in ["k3f9x2", "7", "GFS-12_b", "console", &longest] {
            assert_eq!(id(good).as_deref(), Some(good));
        }
        assert_eq!(id("'k3f9x2' # mine").as_deref(), Some("k3f9x2"));
        let long = "a".repeat(33);
        for bad in [
            "-a", "_a", "a b", "a/b", "a.b", "../a", "é1", "a:b", "\"\"", "con", "NUL", "Com1",
            &long,
        ] {
            assert_eq!(id(bad), None, "{bad}");
        }
    }

    #[test]
    fn quotes_around_parts_of_a_value_are_kept() {
        let build = |v: &str| Doc::parse(format!("---\nbuild: {v}\n---\n").as_bytes()).build;
        assert_eq!(build("'a # b' # c").as_deref(), Some("a # b"));
        assert_eq!(build("\"a b\" \"c\"").as_deref(), Some("\"a b\" \"c\""));
        assert_eq!(build("cargo test: x#y").as_deref(), Some("cargo test: x#y"));
    }

    #[test]
    fn lists_in_other_shapes() {
        let repos = |front: &str| Doc::parse(format!("---\n{front}\n---\n").as_bytes()).repos;
        assert_eq!(repos("repos: []"), []);
        assert_eq!(repos("repos:"), []);
        assert_eq!(repos("repos: [a, b]").len(), 2);
        assert_eq!(repos("repos: [\n  a,\n  b\n]"), []);
        assert_eq!(
            repos("repos: [a: 'C:\\x, y', \"b, c\", d's, e]"),
            [
                named("a", Some("C:\\x, y")),
                named("b, c", None),
                named("d's", None),
                named("e", None),
            ]
        );
        assert_eq!(
            repos("repos:\n# c\n- a\n\n- \"b c\": 'C:\\x #1' # d\n    extra: 1\n-\nid: x\n- z"),
            [named("a", None), named("b c", Some("C:\\x #1"))]
        );
    }

    #[test]
    fn bad_input_gives_what_it_can() {
        for bytes in [
            &b""[..],
            b"---",
            b"---\n",
            b"---\n---",
            b"\xff\xfe\0\0",
            b"---\nid\n: x\nrepos:\n  -\n  - :\n---\n",
            b"---\nid: \"\nbuild: '\n---\n```\n# inside\n",
        ] {
            Doc::parse(bytes);
        }
        let doc = Doc::parse(b"---\nid: abc\n# Half written\n");
        assert_eq!(doc.id, None);
        assert_eq!(doc.title, "Half written");
        let doc = Doc::parse(b"---\npriority: -1\nid:   # none\n---\n# caf\xe9\n");
        assert_eq!((doc.id, doc.priority), (None, None));
        assert_eq!(doc.title, "caf\u{fffd}");
    }

    #[test]
    fn the_home_folder_is_expanded_only_at_the_start() {
        let home = directories::BaseDirs::new()
            .unwrap()
            .home_dir()
            .to_path_buf();
        assert_eq!(expand_path("~"), home);
        assert_eq!(expand_path("~/a/b"), home.join("a/b"));
        assert_eq!(expand_path("/x/~/y"), PathBuf::from("/x/~/y"));
        assert_eq!(expand_path("~other"), PathBuf::from("~other"));
    }
}
