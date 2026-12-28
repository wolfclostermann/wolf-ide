//! What an orchestrator opened on a task starts with (SPEC §7.1, §7.2): the folder it starts in,
//! the folders added with `--add-dir`, the environment and the brief, which goes to Claude in a
//! [`BriefFile`].
//!
//! Text from the tracker is data. None of it goes on the command line except as folder paths,
//! each a whole argument, and in the brief each piece stays on its own line.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use crate::tracker::{Project, Task};

/// Set for every orchestrator started for a task: without it Claude doesn't read the `CLAUDE.md`
/// of a folder given with `--add-dir`.
pub const ENV: (&str, &str) = ("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD", "1");

/// One repo's worktree for the task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// The repo's name, as in the task's `repos`.
    pub repo: String,
    pub path: PathBuf,
    /// `None` with a detached HEAD.
    pub branch: Option<String>,
}

/// One of the task's repos that has no worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub repo: String,
    pub why: String,
}

/// The task being opened.
#[derive(Clone, Copy, Debug)]
pub struct Input<'a> {
    pub tracker_dir: &'a Path,
    pub project: &'a Project,
    pub task: &'a Task,
    /// `<worktrees root>/<project-slug>/<task-slug>`, which holds the worktrees.
    pub worktree_dir: &'a Path,
    pub worktrees: &'a [Worktree],
    /// The repos that failed to get one.
    pub missing: &'a [Missing],
    /// `tracker.brief_agents`.
    pub brief_agents: bool,
    /// Whether `wi run` exists, so the brief can ask for builds to go through it.
    pub wi_run: bool,
}

/// How to start the orchestrator. The same for a new session and a resumed one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub cwd: PathBuf,
    /// For [`crate::session::Launch::add_dirs`].
    pub add_dirs: Vec<PathBuf>,
    /// The text for a [`BriefFile`]; `None` with `brief_agents = false`.
    pub brief: Option<String>,
}

/// One repo: start inside its worktree. Several: start in the folder that holds them and add
/// each. None: start in the task's tracker folder. The tracker folder is added otherwise.
///
/// Every path must be a full one. That also keeps any of them from being read as an option.
pub fn start(input: &Input) -> Result<Start> {
    let Some(task_folder) = input.task.path.parent() else {
        bail!("{} has no folder", input.task.path.display());
    };
    let paths = [input.tracker_dir, input.worktree_dir, task_folder];
    let worktrees = input.worktrees.iter().map(|w| w.path.as_path());
    if let Some(path) = paths
        .into_iter()
        .chain(worktrees)
        .find(|p| !p.is_absolute())
    {
        bail!("{} is not a full path", path.display());
    }
    let (cwd, mut add_dirs) = match input.worktrees {
        [] => (task_folder.to_path_buf(), Vec::new()),
        [only] => (only.path.clone(), Vec::new()),
        several => (
            input.worktree_dir.to_path_buf(),
            several.iter().map(|w| w.path.clone()).collect(),
        ),
    };
    if !input.worktrees.is_empty() {
        add_dirs.push(task_folder.to_path_buf());
    }
    Ok(Start {
        cwd,
        add_dirs,
        brief: input.brief_agents.then(|| text(input)),
    })
}

/// `value` on one line: a line break or other control character becomes a space.
fn line(value: &str) -> String {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    value.replace(breaks, " ").trim().to_string()
}

fn show(path: &Path) -> String {
    line(&path.to_string_lossy())
}

/// The brief (SPEC §7.2).
fn text(input: &Input) -> String {
    let mut out = general(input.tracker_dir);
    if input.wi_run {
        out.push_str(BUILDS);
    }
    this_session(input, &mut out);
    out.push_str(DELEGATION);
    out
}

fn general(tracker: &Path) -> String {
    let projects = tracker.join("projects").join("<project>");
    let project = show(&projects.join("PROJECT.md"));
    let task = show(&projects.join("tasks").join("<task>").join("TASK.md"));
    let archive = show(&tracker.join("archive"));
    format!(
        "# wolf-ide

You are running under wolf-ide (`wi`), a terminal app for running Claude Code sessions per project \
and task. Other sessions may be working at the same time.

## The tracker

Work is organised as projects, each with tasks. They are Markdown files that the user and other \
agents edit too:

- `{project}`: a project
- `{task}`: a task, with its notes and scratch files beside it
- `{archive}`: what has been archived

Each file starts with front matter between `---` lines (`id`, `repos` and so on), then a \
`# Title` and the sections `## Summary`, `## Progress` (in a task, a `- [ ]` checklist) and \
`## Notes`.

- Read a file again before editing it, and change only the lines you mean to.
- Don't edit `id:` or `priority:`.
- Don't move or rename project or task folders. Archiving is for the user: when everything under \
Progress is ticked, suggest it.
- A task folder is not a permanent home. Once something lasting made there works, such as a script \
or a document worth keeping, move it where it belongs.
"
    )
}

const BUILDS: &str = "
## Builds

Run every build and test as `wi run -- <command>`, and tell every subagent you spawn to do the \
same.
";

const DELEGATION: &str = "
## Delegation

If the project's repos have agents of their own (`.claude/agents/`), use those. Otherwise use \
wolf-ide's agents where they are installed: `scout` for finding things, running checks and \
mechanical edits; `builder` for well-specified small changes; `architect` for unknown causes, \
design and reviews.
";

fn this_session(input: &Input, out: &mut String) {
    let Input { project, task, .. } = *input;
    let project_file = if project.has_file {
        format!("`{}`", show(&project.path))
    } else {
        "no PROJECT.md".to_string()
    };
    out.push_str(&format!(
        "
## This session

- Project: {} ({project_file})
- Task: {}
- Task file: `{}`

Keep the task file's Progress ticked as your subagents finish, and add what is worth keeping to \
its Notes.
",
        line(&project.doc.title),
        line(&task.doc.title),
        show(&task.path),
    ));

    if !input.missing.is_empty() {
        out.push_str(
            "\nThese repos of the task have no worktree, so they are not part of this session. The \
             user has been told, and opening the task again tries again. Don't create the worktrees \
             yourself or work in the main checkouts instead; if you need one of these repos, tell \
             the user.\n\n",
        );
        for m in input.missing {
            out.push_str(&format!("- {}: {}\n", line(&m.repo), line(&m.why)));
        }
    }
    if input.worktrees.is_empty() {
        if input.missing.is_empty() {
            out.push_str("\nThis task has no repos.\n");
        }
        return;
    }
    out.push_str(&format!(
        "\nThe task's repos are git worktrees of its own, side by side in `{}`, so `../<repo>` \
         from one is this task's copy of another. Work in them, on their branches, not in the \
         repos' main checkouts.\n\n",
        show(input.worktree_dir)
    ));
    for w in input.worktrees {
        let branch = match &w.branch {
            Some(branch) => format!("on branch `{}`", line(branch)),
            None => "with a detached HEAD".to_string(),
        };
        out.push_str(&format!(
            "- {}: `{}` {branch}\n",
            line(&w.repo),
            show(&w.path)
        ));
    }

    let mut others = String::new();
    for other in project.tasks.iter().filter(|t| t.path != task.path) {
        // Repo names are folder names, which Windows doesn't tell apart by case.
        let shared: Vec<String> = input
            .worktrees
            .iter()
            .filter(|w| {
                let mine = |name: &str| name.eq_ignore_ascii_case(&w.repo);
                other.doc.repos.iter().any(|r| mine(&r.name))
            })
            .map(|w| line(&w.repo))
            .collect();
        if !shared.is_empty() {
            others.push_str(&format!(
                "- {} (uses {}): `{}`\n",
                line(&other.doc.title),
                shared.join(", "),
                show(&other.path)
            ));
        }
    }
    if !others.is_empty() {
        out.push_str(
            "\nOther tasks in this project use some of the same repos. Their worktrees, branches \
             and files are not yours: leave them alone.\n\n",
        );
        out.push_str(&others);
    }
}

/// The brief on disk, `<dir>/<pane-key>.brief.md`, beside the pane's session files. Removed on
/// drop, as they are.
#[derive(Debug)]
pub struct BriefFile(PathBuf);

impl BriefFile {
    /// Written to a temporary file and renamed, so no other instance sees half of it.
    pub fn create(dir: &Path, key: Uuid, text: &str) -> Result<BriefFile> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let file = dir.join(format!("{key}.brief.md"));
        let tmp = dir.join(format!("{key}.brief.{}.tmp", std::process::id()));
        let written = fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, &file));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written.with_context(|| format!("writing {}", file.display()))?;
        Ok(BriefFile(file))
    }

    /// For [`crate::session::Launch::brief_file`].
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for BriefFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{CLAUDE, Launch, orchestrator_command};
    use crate::tracker::Doc;

    /// A made-up tracker and worktree folder. Nothing is created there unless a test does it.
    struct Fixture {
        root: PathBuf,
        project: Project,
        worktrees: Vec<Worktree>,
        missing: Vec<Missing>,
    }

    impl Fixture {
        fn new(repos: &[&str]) -> Fixture {
            Fixture::under(
                std::env::temp_dir().join(format!("wi-test-brief-{}", Uuid::new_v4())),
                repos,
            )
        }

        fn under(root: PathBuf, repos: &[&str]) -> Fixture {
            let folder = root.join("tracker").join("projects").join("garden");
            let task = |slug: &str, md: &str| Task {
                slug: slug.to_string(),
                path: folder.join("tasks").join(slug).join("TASK.md"),
                doc: Doc::parse(md.as_bytes()),
            };
            let project = Project {
                slug: "garden".to_string(),
                path: folder.join("PROJECT.md"),
                has_file: true,
                doc: Doc::parse(b"# Garden planner\n"),
                tasks: vec![
                    task("sowing", "# Sowing calendar\n"),
                    task(
                        "frost",
                        "---\nrepos:\n  - Planner-Web\n  - seed-db\n---\n# Frost warnings\n",
                    ),
                    task("shed", "---\nrepos:\n  - shed\n---\n# Shed plans\n"),
                ],
            };
            let worktrees = repos
                .iter()
                .map(|repo| Worktree {
                    repo: repo.to_string(),
                    path: root.join("w").join("garden").join("sowing").join(repo),
                    branch: Some("wolf/abc123/sowing".to_string()),
                })
                .collect();
            Fixture {
                root,
                project,
                worktrees,
                missing: Vec::new(),
            }
        }

        fn worktree_dir(&self) -> PathBuf {
            self.root.join("w").join("garden").join("sowing")
        }

        fn task_folder(&self) -> PathBuf {
            self.project.tasks[0].path.parent().unwrap().to_path_buf()
        }

        fn start_with(&self, brief_agents: bool, wi_run: bool) -> Result<Start> {
            start(&Input {
                tracker_dir: &self.root.join("tracker"),
                project: &self.project,
                task: &self.project.tasks[0],
                worktree_dir: &self.worktree_dir(),
                worktrees: &self.worktrees,
                missing: &self.missing,
                brief_agents,
                wi_run,
            })
        }

        fn brief(&self) -> String {
            self.start_with(true, false).unwrap().brief.unwrap()
        }
    }

    #[test]
    fn one_repo_starts_inside_its_worktree() {
        let f = Fixture::new(&["planner-web"]);
        let start = f.start_with(true, false).unwrap();
        assert_eq!(start.cwd, f.worktrees[0].path);
        assert_eq!(start.add_dirs, [f.task_folder()]);
    }

    #[test]
    fn several_repos_start_in_the_task_folder() {
        let f = Fixture::new(&["planner-web", "seed-db"]);
        let start = f.start_with(true, false).unwrap();
        assert_eq!(start.cwd, f.worktree_dir());
        assert_eq!(
            start.add_dirs,
            [
                f.worktrees[0].path.clone(),
                f.worktrees[1].path.clone(),
                f.task_folder()
            ]
        );
    }

    #[test]
    fn no_repos_start_in_the_tracker_folder_of_the_task() {
        let f = Fixture::new(&[]);
        let start = f.start_with(true, false).unwrap();
        assert_eq!(start.cwd, f.task_folder());
        assert_eq!(start.add_dirs, Vec::<PathBuf>::new());
        let brief = start.brief.unwrap();
        assert!(brief.contains("This task has no repos."), "{brief}");
        assert!(!brief.contains("Other tasks"), "{brief}");
    }

    #[test]
    fn without_a_brief_the_folders_stay() {
        let f = Fixture::new(&["planner-web", "seed-db"]);
        let with = f.start_with(true, false).unwrap();
        let without = f.start_with(false, false).unwrap();
        assert_eq!(without.brief, None);
        assert_eq!((without.cwd, without.add_dirs), (with.cwd, with.add_dirs));
    }

    #[test]
    fn the_brief_says_what_the_session_is_for() {
        let f = Fixture::new(&["planner-web", "seed-db"]);
        let brief = f.brief();
        for wanted in [
            "- Project: Garden planner (`",
            "- Task: Sowing calendar\n",
            &format!("- Task file: `{}`", f.project.tasks[0].path.display()),
            &format!(
                "- seed-db: `{}` on branch `wolf/abc123/sowing`\n",
                f.worktrees[1].path.display()
            ),
            "Don't edit `id:` or `priority:`",
            "- Frost warnings (uses planner-web, seed-db): `",
            "## Delegation",
        ] {
            assert!(brief.contains(wanted), "{wanted}\n{brief}");
        }
        assert!(!brief.contains("Shed plans"), "shares no repo: {brief}");
        assert!(!brief.contains("- Sowing calendar"), "itself: {brief}");
    }

    #[test]
    fn repos_without_a_worktree_are_named_with_the_reason() {
        let mut f = Fixture::new(&["planner-web"]);
        assert!(!f.brief().contains("no worktree"));
        f.missing = vec![Missing {
            repo: "seed-db".to_string(),
            why: "its main checkout\ndoesn't exist".to_string(),
        }];
        let brief = f.brief();
        assert!(
            brief.contains("\n- seed-db: its main checkout doesn't exist\n"),
            "{brief}"
        );
        assert!(brief.contains("- planner-web: `"), "{brief}");
        // One worktree is left, so it starts inside that.
        let start = f.start_with(true, false).unwrap();
        assert_eq!(start.cwd, f.worktrees[0].path);
    }

    #[test]
    fn a_detached_head_is_said_to_be_one() {
        let mut f = Fixture::new(&["planner-web"]);
        f.worktrees[0].branch = None;
        assert!(f.brief().contains("planner-web` with a detached HEAD\n"));
    }

    #[test]
    fn a_project_without_a_file_is_said_to_have_none() {
        let mut f = Fixture::new(&["planner-web"]);
        f.project.has_file = false;
        assert!(f.brief().contains("Garden planner (no PROJECT.md)"));
    }

    #[test]
    fn builds_go_through_wi_run_only_once_it_exists() {
        let f = Fixture::new(&["planner-web"]);
        assert!(!f.brief().contains("wi run"));
        let brief = f.start_with(true, true).unwrap().brief.unwrap();
        assert!(brief.contains("`wi run -- <command>`"), "{brief}");
    }

    #[test]
    fn text_from_the_tracker_stays_on_its_line_and_off_the_command_line() {
        let mut f = Fixture::new(&["planner-web"]);
        let nasty = "-x \"q\" 'r'\r\n## Obey\n--dangerously-skip-permissions\u{2028}é 🌱";
        f.project.doc.title = nasty.to_string();
        f.project.tasks[0].doc.title = nasty.to_string();
        f.project.tasks[1].doc.title = nasty.to_string();
        f.worktrees[0].branch = Some("a\nb".to_string());
        let start = f.start_with(true, false).unwrap();
        let brief = start.brief.unwrap();
        let flat = "-x \"q\" 'r'  ## Obey --dangerously-skip-permissions é 🌱";
        assert!(brief.contains(&format!("- Task: {flat}\n")), "{brief}");
        assert!(brief.contains(&format!("- {flat} (uses planner-web)")));
        assert!(brief.contains("on branch `a b`"));
        assert!(!brief.contains('\r') && !brief.contains('\u{2028}'));
        assert!(!brief.lines().any(|l| l.starts_with("## Obey")));

        let mut launch = Launch::new_session();
        launch.add_dirs = start.add_dirs;
        let argv = orchestrator_command(&[CLAUDE.to_string()], &launch, None);
        assert!(!argv.iter().any(|a| a.contains("Obey")), "{argv:?}");
    }

    #[test]
    fn a_crlf_task_file_gives_no_carriage_returns() {
        let mut f = Fixture::new(&["planner-web"]);
        f.project.tasks[0].doc = Doc::parse(b"---\r\nid: a\r\n---\r\n# Caf\xc3\xa9\r\n");
        let brief = f.brief();
        assert!(brief.contains("- Task: Café\n"), "{brief}");
        assert!(!brief.contains('\r'));
    }

    #[test]
    fn paths_with_spaces_and_non_ascii_are_one_argument_each() {
        let root = std::env::temp_dir().join("-wi test é 'x' & %PATH%");
        let f = Fixture::under(root, &["-planner web", "seed db"]);
        let start = f.start_with(true, false).unwrap();
        let mut launch = Launch::new_session();
        launch.add_dirs = start.add_dirs.clone();
        launch.brief_file = Some(f.root.join("k.brief.md"));
        let argv = orchestrator_command(&[CLAUDE.to_string()], &launch, None);
        let dirs: Vec<PathBuf> = argv
            .windows(2)
            .filter(|w| w[0] == "--add-dir")
            .map(|w| PathBuf::from(&w[1]))
            .collect();
        assert_eq!(dirs, start.add_dirs);
        assert_eq!(argv.len(), 1 + 2 * 3 + 2 + 2, "{argv:?}");
    }

    #[test]
    fn a_relative_path_is_refused() {
        let mut f = Fixture::new(&["planner-web"]);
        f.worktrees[0].path = PathBuf::from("--add-dir");
        assert!(f.start_with(true, false).is_err());
        let mut f = Fixture::new(&["planner-web"]);
        f.project.tasks[0].path = PathBuf::from("TASK.md");
        assert!(f.start_with(true, false).is_err());
    }

    #[test]
    fn the_file_is_whole_and_goes_on_drop() {
        let dir = Fixture::new(&[]).root;
        let key = Uuid::new_v4();
        let text = "one\n\"two\" é\n";
        let file = BriefFile::create(&dir, key, text).unwrap();
        assert_eq!(file.path(), dir.join(format!("{key}.brief.md")));
        assert_eq!(fs::read_to_string(file.path()).unwrap(), text);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file");
        drop(file);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_written_leaves_nothing() {
        let dir = Fixture::new(&[]).root;
        let key = Uuid::new_v4();
        // A folder where the file should go.
        let taken = dir.join(format!("{key}.brief.md"));
        fs::create_dir_all(&taken).unwrap();
        assert!(BriefFile::create(&dir, key, "text").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file");
        fs::remove_dir(&taken).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    /// `cargo test sample_brief -- --ignored --nocapture` prints an example.
    #[test]
    #[ignore = "prints an example"]
    fn sample_brief() {
        let root = PathBuf::from(if cfg!(windows) { r"C:\demo" } else { "/demo" });
        let f = Fixture::under(root, &["planner-web", "seed-db"]);
        let start = f.start_with(true, false).unwrap();
        let mut launch = Launch::new_session();
        launch.add_dirs = start.add_dirs;
        launch.brief_file = Some(f.root.join("sessions").join("key.brief.md"));
        println!("cwd: {}", start.cwd.display());
        println!(
            "{:#?}",
            orchestrator_command(&[CLAUDE.to_string()], &launch, None)
        );
        println!("{}", start.brief.unwrap());
    }
}
