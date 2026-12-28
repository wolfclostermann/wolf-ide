//! Writing (SPEC §3.4): an edit is an operation on named lines, applied to the file as it is now
//! if those lines still say what the user saw. Every other byte is kept.

use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use super::parse::{self, Front, Repo};

/// How often to start again when the file changes while it is being edited.
const ATTEMPTS: u32 = 3;

/// One change, with the value the user saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Id { seen: Option<String>, new: String },
    Priority { seen: Option<u32>, new: u32 },
    Completed { seen: Option<String>, new: String },
    Repos { seen: Vec<Repo>, new: Vec<Repo> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Written,
    /// The file already says so; nothing written.
    AlreadySo,
    /// The lines aren't what the user saw; nothing written.
    Conflict,
}

/// Apply `edit` to the file at `path`.
pub fn apply(path: &Path, edit: &Edit) -> Result<Outcome> {
    apply_checking(path, edit, &mut || {})
}

/// [`apply`], with `before_check` run between writing the temporary file and checking the
/// original, for tests.
fn apply_checking(path: &Path, edit: &Edit, before_check: &mut dyn FnMut()) -> Result<Outcome> {
    // Renaming over a link would replace the link, not the file.
    let path = if fs::symlink_metadata(path).is_ok_and(|md| md.is_symlink()) {
        fs::canonicalize(path).with_context(|| format!("resolving {}", path.display()))?
    } else {
        path.to_path_buf()
    };
    let read = || fs::read(&path).with_context(|| format!("reading {}", path.display()));
    for _ in 0..ATTEMPTS {
        let old = read()?;
        let new = match edited(&old, edit).with_context(|| format!("editing {}", path.display()))? {
            Change::New(bytes) => bytes,
            Change::Not(outcome) => return Ok(outcome),
        };
        let permissions = fs::metadata(&path)
            .with_context(|| format!("reading {}", path.display()))?
            .permissions();
        if permissions.readonly() {
            bail!("{} is read-only", path.display());
        }
        let tmp = TempFile::write(&path, &new)?;
        fs::set_permissions(&tmp.0, permissions)
            .with_context(|| format!("setting up {}", tmp.0.display()))?;
        before_check();
        if read()? != old {
            continue;
        }
        fs::rename(&tmp.0, &path).with_context(|| format!("replacing {}", path.display()))?;
        return Ok(Outcome::Written);
    }
    bail!("{} keeps changing; not written", path.display())
}

/// A file next to the one being written, under a name the poll ignores. Removed on drop, which
/// does nothing once it has been renamed away.
pub(super) struct TempFile(pub PathBuf);

impl TempFile {
    pub(super) fn write(target: &Path, bytes: &[u8]) -> Result<TempFile> {
        let path = target.with_file_name(format!(".wi-{}.tmp", Uuid::new_v4().simple()));
        let context = || format!("writing {}", path.display());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(context)?;
        let tmp = TempFile(path.clone());
        file.write_all(bytes).with_context(context)?;
        // Else a power cut after the rename could leave the name with no content behind it.
        file.sync_all().with_context(context)?;
        Ok(tmp)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

enum Change {
    New(Vec<u8>),
    Not(Outcome),
}

/// What `edit` makes of the content `old`.
fn edited(old: &[u8], edit: &Edit) -> Result<Change> {
    if old.starts_with(b"\xff\xfe") || old.starts_with(b"\xfe\xff") || old.contains(&0) {
        bail!("not a UTF-8 text file");
    }
    let (bom, lines) = parse::split(old);
    let texts: Vec<Cow<str>> = lines.iter().map(|l| parse::text(l)).collect();
    let close = match parse::front(&texts) {
        Front::Closed(close) => Some(close),
        Front::Absent => None,
        Front::Unclosed => bail!("the front matter has no closing ---"),
    };
    let front: &[Cow<str>] = close.map_or(&[], |close| &texts[1..close]);

    let number = |p: &u32| p.to_string();
    let (same, seen) = match edit {
        Edit::Id { seen, new } => {
            let now = parse::id(front);
            (now.as_ref() == Some(new), now == *seen)
        }
        Edit::Priority { seen, new } => {
            let now = parse::scalar(front, "priority");
            let now: Option<u32> = now.and_then(|p| p.parse().ok());
            (now == Some(*new), now == *seen)
        }
        Edit::Completed { seen, new } => {
            let now = parse::scalar(front, "completed");
            (now.as_ref() == Some(new), now == *seen)
        }
        Edit::Repos { seen, new } => {
            let list = front.iter().find_map(|l| parse::field(l, "repos"));
            if list.is_some_and(|f| parse::is_open_list(f.value)) {
                bail!("`repos` is a [ ] list over several lines");
            }
            let now = parse::repos(front);
            (now == *new, now == *seen)
        }
    };
    if same {
        return Ok(Change::Not(Outcome::AlreadySo));
    }
    if !seen {
        return Ok(Change::Not(Outcome::Conflict));
    }

    let eol = if lines.first().is_some_and(|l| l.ends_with(b"\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    let mut out: Vec<Vec<u8>> = lines.iter().map(|l| l.to_vec()).collect();
    let close = match close {
        Some(close) => close,
        None => {
            let fence = format!("---{eol}").into_bytes();
            out.splice(0..0, [fence.clone(), fence]);
            1
        }
    };
    match edit {
        Edit::Id { new, .. } => set(&mut out, front, "id", &quoted(new)?, 1, eol),
        Edit::Priority { new, .. } => set(&mut out, front, "priority", &number(new), close, eol),
        Edit::Completed { new, .. } => set(&mut out, front, "completed", &quoted(new)?, close, eol),
        Edit::Repos { new, .. } => set_repos(&mut out, front, new, close, eol)?,
    }
    let mut bytes = bom.to_vec();
    bytes.extend(out.concat());
    Ok(Change::New(bytes))
}

/// Replace the value of `key`, or insert the field at line `insert` of the file.
fn set(
    out: &mut Vec<Vec<u8>>,
    front: &[Cow<str>],
    key: &str,
    value: &str,
    insert: usize,
    eol: &str,
) {
    let found = front
        .iter()
        .enumerate()
        .find_map(|(i, line)| Some((i + 1, parse::field(line, key)?)));
    match found {
        Some((at, field)) => {
            set_value(&mut out[at], &field, value);
        }
        None => out.insert(insert, format!("{key}: {value}{eol}").into_bytes()),
    }
}

/// Give the `field` of `line` another value, keeping its spacing, its comment and the line end.
fn set_value(line: &mut Vec<u8>, field: &parse::Field, value: &str) {
    let parse::Field {
        head,
        gap,
        value: old,
        tail,
    } = field;
    let start = if old.is_empty() && !tail.is_empty() {
        format!("{head} {value}  ")
    } else if value.is_empty() {
        head.to_string()
    } else {
        let gap = if gap.is_empty() { " " } else { gap };
        format!("{head}{gap}{value}")
    };
    let end = raw_len(line, head.len() + gap.len() + old.len());
    line.splice(..end, start.into_bytes());
}

/// How many bytes of `line` the first `len` bytes of its text ([`parse::text`]) stand for: a
/// sequence that isn't UTF-8 has become one U+FFFD there.
fn raw_len(line: &[u8], mut len: usize) -> usize {
    let mut raw = 0;
    for chunk in line.utf8_chunks() {
        let valid = chunk.valid().len();
        if len <= valid {
            break;
        }
        raw += valid + chunk.invalid().len();
        len = len.saturating_sub(valid + char::REPLACEMENT_CHARACTER.len_utf8());
    }
    raw + len
}

/// Replace the items of `repos`. An entry that stays keeps its line, comment and all; comment and
/// blank lines between the items stay where they are.
fn set_repos(
    out: &mut Vec<Vec<u8>>,
    front: &[Cow<str>],
    new: &[Repo],
    close: usize,
    eol: &str,
) -> Result<()> {
    let found = parse::repo_lines(front);
    let items = found.as_ref().map_or(&[][..], |f| &f.items);
    let indent = items.first().map_or("  ", |item| {
        let line = &front[item.start];
        &line[..line.len() - line.trim_start().len()]
    });
    let mut chunks = Vec::new();
    let mut unused: Vec<_> = items.iter().collect();
    for repo in new {
        let kept = unused
            .iter()
            .position(|item| parse::repo(&front[item.start]).as_ref() == Some(repo))
            .map(|n| unused.remove(n));
        chunks.push(match kept {
            // Line 0 of the file is the opening fence.
            Some(item) => out[item.start + 1..item.end + 1].concat(),
            None => format!("{indent}- {}{eol}", item_text(repo)?).into_bytes(),
        });
    }

    let empty = if new.is_empty() { "[]" } else { "" };
    let Some(found) = &found else {
        let head = match empty {
            "" => format!("repos:{eol}"),
            _ => format!("repos: []{eol}"),
        };
        out.splice(close..close, [head.into_bytes()].into_iter().chain(chunks));
        return Ok(());
    };

    // From the last item up, so that the earlier indices stay right. Each old item takes the
    // new entry of the same position; the last also takes those left over.
    let mut rest = if chunks.len() > items.len() {
        chunks.split_off(items.len())
    } else {
        Vec::new()
    };
    if items.is_empty() {
        out.splice(found.key + 2..found.key + 2, rest.drain(..));
    }
    for (n, item) in items.iter().enumerate().rev() {
        let mut with: Vec<Vec<u8>> = chunks.get(n).cloned().into_iter().collect();
        with.append(&mut rest);
        out.splice(item.start + 1..item.end + 1, with);
    }
    if let Some(field) = parse::field(&front[found.key], "repos") {
        // `repos: []` or `[a]` is rewritten; a plain `repos:` only if the list is now empty.
        if !field.value.is_empty() || !empty.is_empty() {
            set_value(&mut out[found.key + 1], &field, empty);
        }
    }
    Ok(())
}

/// `name` or `name: path`.
pub(super) fn item_text(repo: &Repo) -> Result<String> {
    if repo.name.trim().is_empty() || repo.name.contains(':') {
        bail!("not a repo name: {:?}", repo.name);
    }
    let name = quoted(&repo.name)?;
    Ok(match &repo.path {
        Some(path) => format!("{name}: {}", quoted(path)?),
        None => name,
    })
}

/// `value` as it has to be written for it to be read back.
fn quoted(value: &str) -> Result<String> {
    if value.is_empty() || value.chars().any(char::is_control) {
        bail!("can't be written on a line: {value:?}");
    }
    let plain =
        value.trim() == value && !value.starts_with(['"', '\'', '#', '[']) && !value.contains(" #");
    if plain {
        return Ok(value.to_string());
    }
    // In YAML a backslash (a Windows path) is itself only within single quotes.
    let quotes = if value.contains('\\') {
        ['\'', '"']
    } else {
        ['"', '\'']
    };
    match quotes.into_iter().find(|&q| !value.contains(q)) {
        Some(q) => Ok(format!("{q}{value}{q}")),
        None => bail!("has both kinds of quote: {value:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::TempDir;
    use super::*;

    fn repo(name: &str, path: Option<&str>) -> Repo {
        Repo {
            name: name.into(),
            path: path.map(String::from),
        }
    }

    fn priority(seen: Option<u32>, new: u32) -> Edit {
        Edit::Priority { seen, new }
    }

    /// Apply `edit` to a file holding `before`: the outcome and what the file then holds. No
    /// temporary file may be left.
    fn run(before: &[u8], edit: &Edit) -> (Outcome, String) {
        let tmp = TempDir::new();
        let path = tmp.write("TASK.md", before);
        let outcome = apply(&path, edit).unwrap();
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
        (outcome, String::from_utf8(fs::read(path).unwrap()).unwrap())
    }

    fn written(before: &str, edit: &Edit) -> String {
        let (outcome, after) = run(before.as_bytes(), edit);
        assert_eq!(outcome, Outcome::Written);
        after
    }

    #[test]
    fn only_the_value_changes() {
        let before = "---\nid: k3f9x2\nmystery:   yes\npriority:  2   # soon\n# note\n---\n\
                      # T \n\n\ttext  \npriority: 2\n";
        let after = before.replace("priority:  2   #", "priority:  1   #");
        let edit = priority(Some(2), 1);
        for (before, after) in [
            (before.to_string(), after.clone()),
            (before.replace('\n', "\r\n"), after.replace('\n', "\r\n")),
            (before.trim_end().to_string(), after.trim_end().to_string()),
            (format!("\u{feff}{before}"), format!("\u{feff}{after}")),
        ] {
            assert_eq!(written(&before, &edit), after);
        }
    }

    #[test]
    fn bytes_that_arent_utf8_are_kept() {
        let tmp = TempDir::new();
        let path = tmp.write("TASK.md", b"---\npriority: 1\n---\n# caf\xe9\n");
        apply(&path, &priority(Some(1), 2)).unwrap();
        assert_eq!(
            fs::read(path).unwrap(),
            b"---\npriority: 2\n---\n# caf\xe9\n"
        );

        // Also on the line that is edited, before and after the value's end.
        let path = tmp.write(
            "TASK.md",
            b"---\ncompleted: \xe9\xffx\xe9  # caf\xe9\r\n---\n",
        );
        let edit = Edit::Completed {
            seen: Some("\u{fffd}\u{fffd}x\u{fffd}".into()),
            new: "now".into(),
        };
        assert_eq!(apply(&path, &edit).unwrap(), Outcome::Written);
        assert_eq!(
            fs::read(path).unwrap(),
            b"---\ncompleted: now  # caf\xe9\r\n---\n"
        );
    }

    #[test]
    fn mixed_line_ends_are_kept() {
        assert_eq!(
            written(
                "---\r\npriority: 2\nid: a\r\n---\n# T\r\n\n---\npriority: 2",
                &priority(Some(2), 1)
            ),
            "---\r\npriority: 1\nid: a\r\n---\n# T\r\n\n---\npriority: 2"
        );
    }

    /// Every short name and path made of the characters that mean something is read back as it
    /// was written, or refused.
    #[test]
    fn values_are_read_back_as_written() {
        let mut values = vec![String::new()];
        let mut from = 0;
        for _ in 0..4 {
            let to = values.len();
            for n in from..to {
                for c in " \"'#:[],-\\a".chars() {
                    values.push(format!("{}{c}", values[n]));
                }
            }
            from = to;
        }
        let mut written = 0;
        for value in &values {
            for repo in [
                repo(value, None),
                repo(value, Some("C:\\a b")),
                repo("a", Some(value)),
            ] {
                if let Ok(text) = item_text(&repo) {
                    let doc = format!("---\nrepos:\n  - {text}\n---\n");
                    assert_eq!(super::parse::repos_of(&doc), [repo], "{doc}");
                    written += 1;
                }
            }
            if let Ok(text) = quoted(value) {
                let doc = parse::Doc::parse(format!("---\ncompleted: {text} # c\n---").as_bytes());
                assert_eq!(doc.completed.as_ref(), Some(value));
                written += 1;
            }
            // Whatever a file says, reading and editing it doesn't panic.
            for field in ["repos", "priority", "completed"] {
                let old = format!("---\n{field}:{value}\n- {value}\n---\n");
                let doc = parse::Doc::parse(old.as_bytes());
                let _ = edited(old.as_bytes(), &priority(doc.priority, 7));
                let edit = Edit::Repos {
                    seen: doc.repos,
                    new: vec![super::tests::repo("z", None)],
                };
                let _ = edited(old.as_bytes(), &edit);
            }
        }
        assert!(written > values.len());
        assert_eq!(quoted(r"C:\my #1").unwrap(), r"'C:\my #1'");
    }

    #[test]
    fn a_repo_listed_twice_keeps_both_lines() {
        let before = "---\nrepos:\n  - a # one\n  - a # two\n---\n";
        let a = repo("a", None);
        let edit = Edit::Repos {
            seen: vec![a.clone(), a.clone()],
            new: vec![a.clone(), a, repo("b", None)],
        };
        assert_eq!(
            written(before, &edit),
            before.replace("two\n", "two\n  - b\n")
        );
    }

    /// On Windows, a program can hold a file open in a way that forbids replacing it.
    #[cfg(windows)]
    #[test]
    fn a_file_held_open_is_an_error_and_untouched() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 1 | 2;
        let tmp = TempDir::new();
        let path = tmp.write("TASK.md", "---\npriority: 2\n---\n");
        let mut options = OpenOptions::new();
        let open = options.read(true).share_mode(SHARE_READ_WRITE).open(&path);
        assert!(apply(&path, &priority(Some(2), 1)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"---\npriority: 2\n---\n");
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
        drop(open);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link() {
        let tmp = TempDir::new();
        let real = tmp.write("real/TASK.md", "---\npriority: 2\n---\n");
        let link = tmp.0.join("TASK.md");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        apply(&link, &priority(Some(2), 1)).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"---\npriority: 1\n---\n");
    }

    #[test]
    fn a_missing_field_is_inserted() {
        let id = Edit::Id {
            seen: None,
            new: "kaaaaa".into(),
        };
        let done = Edit::Completed {
            seen: None,
            new: "2026-12-30".into(),
        };
        let before = "---\r\npriority: 0\r\n---";
        assert_eq!(
            written(before, &id),
            "---\r\nid: kaaaaa\r\npriority: 0\r\n---"
        );
        assert_eq!(
            written(before, &done),
            "---\r\npriority: 0\r\ncompleted: 2026-12-30\r\n---"
        );
        assert_eq!(written("", &id), "---\nid: kaaaaa\n---\n");
        assert_eq!(written("# T", &id), "---\nid: kaaaaa\n---\n# T");
        assert_eq!(
            written("\u{feff}# T\r\n", &priority(None, 3)),
            "\u{feff}---\r\npriority: 3\r\n---\r\n# T\r\n"
        );
        // An empty value is filled in, not doubled.
        assert_eq!(written("---\nid:\n---\n", &id), "---\nid: kaaaaa\n---\n");
        assert_eq!(
            written("---\nid:   # none yet\n---\n", &id),
            "---\nid: kaaaaa  # none yet\n---\n"
        );
    }

    #[test]
    fn the_repos_list_is_replaced() {
        let before = "---\nid: p\nrepos:   # all\n# first\n    - a: ~/a   # keep\n    - b: ~/b\n\
                      build: x\n---\n# T\n";
        let a = repo("a", Some("~/a"));
        let seen = vec![a.clone(), repo("b", Some("~/b"))];
        let edit = |new: Vec<Repo>| Edit::Repos {
            seen: seen.clone(),
            new,
        };
        let c = repo("c", Some("~/my #1"));
        assert_eq!(
            written(before, &edit(vec![c.clone(), a.clone()])),
            before
                .replace("    - a: ~/a   # keep\n", "    - c: \"~/my #1\"\n")
                .replace("    - b: ~/b\n", "    - a: ~/a   # keep\n")
        );
        assert_eq!(
            written(before, &edit(vec![a.clone(), seen[1].clone(), c.clone()])),
            before.replace("- b: ~/b\n", "- b: ~/b\n    - c: \"~/my #1\"\n")
        );
        assert_eq!(
            written(before, &edit(vec![a])),
            before.replace("    - b: ~/b\n", "")
        );
        let empty = before
            .replace("    - a: ~/a   # keep\n    - b: ~/b\n", "")
            .replace("repos:   # all", "repos:   [] # all");
        let after = written(before, &edit(Vec::new()));
        assert_eq!(super::parse::repos_of(&after), []);
        assert_eq!(after.lines().count(), empty.lines().count());
        assert!(after.contains("# all\n# first\nbuild: x\n"), "{after}");
    }

    #[test]
    fn the_repos_list_is_added_to_or_made() {
        let new = vec![repo("a", None), repo("b", None)];
        let edit = Edit::Repos {
            seen: Vec::new(),
            new,
        };
        for before in [
            "---\nid: t\n---\n",
            "---\nid: t\nrepos: []\n---\n",
            "---\nid: t\nrepos:\n---\n",
        ] {
            assert_eq!(
                written(before, &edit),
                "---\nid: t\nrepos:\n  - a\n  - b\n---\n",
                "{before}"
            );
        }
    }

    #[test]
    fn a_change_to_another_line_is_kept_and_one_to_the_same_line_is_refused() {
        // The user saw priority 2; the file has since changed.
        let other = "---\npriority: 2\n---\n# Renamed\n";
        let (outcome, after) = run(other.as_bytes(), &priority(Some(2), 1));
        assert_eq!(outcome, Outcome::Written);
        assert_eq!(after, "---\npriority: 1\n---\n# Renamed\n");

        let same = "---\npriority: 5\n---\n";
        let (outcome, after) = run(same.as_bytes(), &priority(Some(2), 1));
        assert_eq!((outcome, after.as_str()), (Outcome::Conflict, same));

        let (outcome, after) = run(same.as_bytes(), &priority(Some(2), 5));
        assert_eq!((outcome, after.as_str()), (Outcome::AlreadySo, same));
    }

    #[test]
    fn a_change_during_the_write_is_read_again() {
        let tmp = TempDir::new();
        let path = tmp.write("TASK.md", "---\npriority: 2\n---\n");
        let edit = priority(Some(2), 1);
        let during = |content: &str| {
            let (path, content) = (path.clone(), content.to_string());
            let mut once = Some(content);
            move || {
                if let Some(content) = once.take() {
                    fs::write(&path, content).unwrap();
                }
            }
        };

        let other = "---\npriority: 2\n---\n# Added\n";
        let outcome = apply_checking(&path, &edit, &mut during(other)).unwrap();
        assert_eq!(outcome, Outcome::Written);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "---\npriority: 1\n---\n# Added\n"
        );

        fs::write(&path, "---\npriority: 2\n---\n").unwrap();
        let same = "---\npriority: 7\n---\n";
        let outcome = apply_checking(&path, &edit, &mut during(same)).unwrap();
        assert_eq!(outcome, Outcome::Conflict);
        assert_eq!(fs::read_to_string(&path).unwrap(), same);
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
    }

    #[test]
    fn a_file_that_keeps_changing_is_an_error() {
        let tmp = TempDir::new();
        let path = tmp.write("TASK.md", "---\npriority: 2\n---\n");
        let mut tries = 0;
        let result = apply_checking(&path, &priority(Some(2), 1), &mut || {
            tries += 1;
            let text = fs::read_to_string(&path).unwrap() + "more\n";
            fs::write(&path, text).unwrap();
        });
        assert!(result.is_err());
        assert_eq!(tries, ATTEMPTS);
        assert!(fs::read_to_string(&path).unwrap().contains("priority: 2"));
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
    }

    #[test]
    fn what_cant_be_edited_is_an_error_and_untouched() {
        let tmp = TempDir::new();
        for content in [&b"---\nid: x\n"[..], b"\xff\xfe#\0"] {
            let path = tmp.write("TASK.md", content);
            assert!(apply(&path, &priority(None, 1)).is_err());
            assert_eq!(fs::read(&path).unwrap(), content);
        }
        let content = "---\nrepos: [\n  a\n]\n---\n";
        let path = tmp.write("TASK.md", content);
        let repos = Edit::Repos {
            seen: Vec::new(),
            new: vec![repo("b", None)],
        };
        assert!(apply(&path, &repos).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        let path = tmp.write("TASK.md", "---\n---\n");
        let newline = Edit::Completed {
            seen: None,
            new: "a\n---".into(),
        };
        assert!(apply(&path, &newline).is_err());
        assert!(apply(&tmp.0.join("gone.md"), &priority(None, 1)).is_err());
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
    }
}
