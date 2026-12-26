//! New projects and tasks, in the format of SPEC §3.1. Each gets its own new folder; nothing
//! existing is written to.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::edit::{TempFile, item_text};
use super::parse::Repo;
use super::{PROJECT_FILE, TASK_FILE, Tracker, new_id};

/// Longest slug, in characters.
const SLUG_MAX: usize = 40;

/// What was just created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    /// The new folder's name.
    pub slug: String,
    pub id: String,
    /// The new PROJECT.md or TASK.md.
    pub path: PathBuf,
}

impl Tracker {
    /// Create a project; its repos are `name: path`. [`Tracker::projects`] has it on return.
    pub fn create_project(
        &mut self,
        title: &str,
        summary: &str,
        repos: &[Repo],
    ) -> Result<Created> {
        let title = heading(title)?;
        let repos = list(repos)?;
        self.poll();
        let id = self.unused_id();
        let content = format!(
            "---\nid: {id}\n{repos}---\n# {title}\n\n## Summary\n{}## Notes\n",
            section(summary)
        );
        let parent = self.dir.join("projects");
        let (slug, path) = create(&parent, &slug(&title, "project"), PROJECT_FILE, &content)?;
        self.poll();
        Ok(Created { slug, id, path })
    }

    /// Create a task in the project `project` (its slug), after the project's other tasks; its
    /// repos are names. [`Tracker::projects`] has it on return.
    pub fn create_task(
        &mut self,
        project: &str,
        title: &str,
        summary: &str,
        repos: &[String],
    ) -> Result<Created> {
        let title = heading(title)?;
        let repos: Vec<Repo> = repos
            .iter()
            .map(|name| Repo {
                name: name.clone(),
                path: None,
            })
            .collect();
        let repos = list(&repos)?;
        self.poll();
        let found = self.projects.iter().find(|p| p.slug == project);
        // A project folder just made by hand may hold neither file nor task, so isn't listed.
        let folder = self.dir.join("projects").join(project);
        if found.is_none() && !(is_folder_name(project) && folder.is_dir()) {
            bail!("no project {project:?} in {}", self.dir.display());
        }
        let priority = found
            .into_iter()
            .flat_map(|p| &p.tasks)
            .filter_map(|t| t.doc.priority)
            .max()
            .map_or(0, |p| p.saturating_add(1));
        let id = self.unused_id();
        let content = format!(
            "---\nid: {id}\npriority: {priority}\n{repos}---\n# {title}\n\n\
             ## Summary\n{}## Progress\n## Notes\n",
            section(summary)
        );
        let parent = folder.join("tasks");
        let (slug, path) = create(&parent, &slug(&title, "task"), TASK_FILE, &content)?;
        self.poll();
        Ok(Created { slug, id, path })
    }

    fn unused_id(&self) -> String {
        new_id(&self.ids())
    }
}

fn is_folder_name(name: &str) -> bool {
    Path::new(name).file_name().is_some_and(|n| n == name)
}

/// Make a new folder in `parent` named after `base`, holding `file` with `content`.
fn create(parent: &Path, base: &str, file: &str, content: &str) -> Result<(String, PathBuf)> {
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    for n in 1u32.. {
        let slug = numbered(base, n);
        if is_reserved(&slug) {
            continue;
        }
        let folder = parent.join(&slug);
        // `create_dir` fails if it exists, so two instances can't take the same slug.
        match fs::create_dir(&folder) {
            Ok(()) => {
                let path = folder.join(file);
                if let Err(e) = write_new(&path, content.as_bytes()) {
                    // Only if still empty.
                    let _ = fs::remove_dir(&folder);
                    return Err(e);
                }
                return Ok((slug, path));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("creating {}", folder.display())),
        }
    }
    bail!("no free folder name in {}", parent.display())
}

/// Write a file that must not exist, so that another instance never sees it half written.
fn write_new(path: &Path, content: &[u8]) -> Result<()> {
    let context = || format!("writing {}", path.display());
    let tmp = TempFile::write(path, content)?;
    match fs::hard_link(&tmp.0, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e).with_context(context),
        Err(_) => move_new(&tmp.0, path).with_context(context),
    }
}

/// Move `tmp` to `path`, on a file system without hard links. Nobody else has reason to write a
/// file into the folder just made, so looking first is enough.
fn move_new(tmp: &Path, path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(tmp, path)
}

/// Lower-case ASCII letters, digits and `-`, at most [`SLUG_MAX`]; `empty` if nothing is left.
fn slug(title: &str, empty: &str) -> String {
    let words: Vec<String> = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut slug = words.join("-");
    slug.truncate(SLUG_MAX);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { empty } else { slug }.to_string()
}

/// The `n`th name to try: `base`, `base-2`, `base-3`…
fn numbered(base: &str, n: u32) -> String {
    if n < 2 {
        return base.to_string();
    }
    let suffix = format!("-{n}");
    let keep = base.len().min(SLUG_MAX - suffix.len());
    format!("{}{suffix}", base[..keep].trim_end_matches('-'))
}

/// A Windows device name, which can't be a folder or, on some versions, a file with an extension.
pub(super) fn is_reserved(slug: &str) -> bool {
    matches!(slug, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|p| {
            slug.strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        })
}

/// The title on one line.
fn heading(title: &str) -> Result<String> {
    let words: Vec<&str> = title
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        bail!("a title is needed");
    }
    Ok(words.join(" "))
}

/// The summary as the text of its section: empty, or lines ending with a blank one. Lines that
/// would start a heading or a code block are escaped.
fn section(summary: &str) -> String {
    let summary = summary.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    for line in summary.trim().lines() {
        let line: String = line
            .chars()
            .filter(|&c| c == '\t' || !c.is_control())
            .collect();
        let start = line.len() - line.trim_start().len();
        let (indent, rest) = line.split_at(start);
        out.push_str(indent);
        if is_heading(rest) || rest.starts_with("```") || rest.starts_with("~~~") {
            out.push('\\');
        }
        out.push_str(rest);
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Whether Markdown takes `line` as a heading: one to six `#`, then a space or nothing. `#123` isn't.
fn is_heading(line: &str) -> bool {
    let rest = line.trim_start_matches('#');
    (1..=6).contains(&(line.len() - rest.len()))
        && (rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// The `repos` field's lines.
fn list(repos: &[Repo]) -> Result<String> {
    if repos.is_empty() {
        return Ok("repos: []\n".to_string());
    }
    let mut out = "repos:\n".to_string();
    for repo in repos {
        out.push_str(&format!("  - {}\n", item_text(repo)?));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::TempDir;
    use super::super::parse::Doc;
    use super::*;

    #[test]
    fn only_real_headings_in_a_summary_are_escaped() {
        assert_eq!(
            section("#123 is broken\n#tag\n####### seven\n# one\n  ## two\n###"),
            "#123 is broken\n#tag\n####### seven\n\\# one\n  \\## two\n\\###\n\n"
        );
    }

    #[test]
    fn slugs() {
        for (title, want) in [
            ("Fix the Thing!", "fix-the-thing"),
            ("  --a__b--  ", "a-b"),
            ("Café ünd ../..\\x", "caf-nd-x"),
            ("", "task"),
            ("日本語 …", "task"),
        ] {
            assert_eq!(slug(title, "task"), want, "{title}");
        }
        assert_eq!(slug(&"a".repeat(60), "task"), "a".repeat(40));
        assert_eq!(
            slug(&format!("{} b", "a".repeat(39)), "task"),
            "a".repeat(39)
        );
        assert_eq!(
            numbered(&"a".repeat(40), 12),
            format!("{}-12", "a".repeat(37))
        );
        for name in ["con", "nul", "aux", "prn", "com1", "lpt9"] {
            assert!(is_reserved(name), "{name}");
        }
        for name in ["cone", "com", "com10", "con-2"] {
            assert!(!is_reserved(name), "{name}");
        }
    }

    #[test]
    fn a_project_and_its_tasks() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(tmp.0.join("tracker"));
        let repos = [Repo {
            name: "a".into(),
            path: Some("~/Projects/a".into()),
        }];
        let project = tracker.create_project("Kroak", "Frogs.", &repos).unwrap();
        assert_eq!(project.slug, "kroak");
        assert_eq!(
            fs::read_to_string(&project.path).unwrap(),
            format!(
                "---\nid: {}\nrepos:\n  - a: ~/Projects/a\n---\n# Kroak\n\n\
                 ## Summary\nFrogs.\n\n## Notes\n",
                project.id
            )
        );
        let first = tracker
            .create_task("kroak", "Do it", "", &["a".to_string()])
            .unwrap();
        let second = tracker.create_task("kroak", "Do it", "", &[]).unwrap();
        assert_eq!(
            (first.slug.as_str(), second.slug.as_str()),
            ("do-it", "do-it-2")
        );
        assert_ne!(first.id, second.id);
        assert_eq!(
            fs::read_to_string(&first.path).unwrap(),
            format!(
                "---\nid: {}\npriority: 0\nrepos:\n  - a\n---\n# Do it\n\n\
                 ## Summary\n## Progress\n## Notes\n",
                first.id
            )
        );
        let shown = &tracker.projects()[0];
        assert_eq!(shown.doc.repos, repos);
        let tasks: Vec<_> = shown
            .tasks
            .iter()
            .map(|t| (t.doc.id.clone().unwrap(), t.doc.priority))
            .collect();
        assert_eq!(tasks, [(first.id, Some(0)), (second.id, Some(1))]);
        assert!(!tracker.poll(), "already up to date");
        // Only the files themselves were left.
        for folder in [project.path.parent(), second.path.parent()] {
            assert!(
                fs::read_dir(folder.unwrap()).unwrap().all(|e| !e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp"))
            );
        }

        let again = tracker.create_project("Kroak", "", &[]).unwrap();
        assert_eq!(again.slug, "kroak-2");
        assert_eq!(
            tracker.create_project("CON", "", &[]).unwrap().slug,
            "con-2"
        );
    }

    #[test]
    fn an_existing_folder_is_not_written_into() {
        let tmp = TempDir::new();
        let old = tmp.write("projects/kroak/tasks/do-it/notes.md", "mine");
        let mut tracker = Tracker::new(&tmp.0);
        let task = tracker.create_task("kroak", "Do it", "", &[]).unwrap();
        assert_eq!(task.slug, "do-it-2");
        assert_eq!(fs::read_to_string(old).unwrap(), "mine");
        assert!(write_new(&task.path, b"other").is_err());
        assert!(fs::read_to_string(&task.path).unwrap().contains("# Do it"));
    }

    #[test]
    fn without_hard_links_a_new_file_is_moved_into_place() {
        let tmp = TempDir::new();
        let path = tmp.0.join("TASK.md");
        let content = TempFile::write(&path, b"new").unwrap();
        move_new(&content.0, &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let other = TempFile::write(&path, b"other").unwrap();
        assert!(move_new(&other.0, &path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn titles_and_summaries_cant_break_the_format() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(&tmp.0);
        let title = " # Ti\r\n---\nid: evil\n\t## Progress ";
        let summary = "---\r\nid: evil\r# Other\n## Progress\n- [x] no\n```\n  ~~~\0\n---";
        let project = tracker.create_project(title, summary, &[]).unwrap();
        let task = tracker
            .create_task(&project.slug, title, summary, &[])
            .unwrap();
        let doc = Doc::parse(&fs::read(&task.path).unwrap());
        assert_eq!(doc.id, Some(task.id));
        assert_eq!(doc.title, "# Ti --- id: evil ## Progress");
        assert_eq!(doc.progress.total, 0);
        assert_eq!(
            doc.summary,
            "---\nid: evil\n\\# Other\n\\## Progress\n- [x] no\n\\```\n  \\~~~\n---"
        );
        assert!(doc.body.ends_with("## Progress\n## Notes\n"));
    }

    #[test]
    fn what_cant_be_written_creates_nothing() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(&tmp.0);
        let bad = [Repo {
            name: "a\n---".into(),
            path: None,
        }];
        assert!(tracker.create_project("T", "", &bad).is_err());
        assert!(tracker.create_project(" \n ", "", &[]).is_err());
        for project in ["none", "..", "a/b", ""] {
            assert!(
                tracker.create_task(project, "T", "", &[]).is_err(),
                "{project}"
            );
        }
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 0);
    }
}
