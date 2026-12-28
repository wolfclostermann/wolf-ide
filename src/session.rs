//! Claude Code sessions (SPEC §5.1, §7): chosen session ids, the `~/.claude/projects/<cwd-slug>/`
//! folder for a working directory, and the orchestrator command line.

use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

/// The program the orchestrator runs.
pub const CLAUDE: &str = "claude";

/// Environment variable that replaces the orchestrator command (split on whitespace), so a shell
/// can stand in for `claude` when testing.
pub const COMMAND_ENV: &str = "WI_COMMAND";

/// How to start one orchestrator (SPEC §7.1). The prompt joins this struct later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// The Claude Code session id, chosen by us so the session's transcripts can be found at
    /// `~/.claude/projects/<cwd-slug>/<session-id>/` before Claude writes anything.
    pub session_id: Uuid,
    /// Resume that session instead of starting it.
    pub resume: bool,
    /// Further folders for `--add-dir`, as full paths (`crate::brief`).
    pub add_dirs: Vec<PathBuf>,
    /// The file for `--append-system-prompt-file` (`crate::brief`).
    pub brief_file: Option<PathBuf>,
}

impl Launch {
    /// A launch for a new session with a fresh random id.
    pub fn new_session() -> Self {
        Launch {
            session_id: Uuid::new_v4(),
            resume: false,
            add_dirs: Vec::new(),
            brief_file: None,
        }
    }

    /// A launch that resumes the session `session_id`.
    pub fn resume(session_id: Uuid) -> Self {
        Launch {
            session_id,
            resume: true,
            add_dirs: Vec::new(),
            brief_file: None,
        }
    }
}

/// The command that replaces the orchestrator's, if `command_override` holds one.
pub fn override_command(command_override: Option<&str>) -> Option<Vec<String>> {
    let argv: Vec<String> = command_override?
        .split_whitespace()
        .map(str::to_string)
        .collect();
    (!argv.is_empty()).then_some(argv)
}

/// The orchestrator's argv: `<program> [--add-dir <dir>]... [--append-system-prompt-file <file>]
/// (--session-id | --resume) <uuid> [--settings <file>]`.
pub fn orchestrator_command(
    program: &[String],
    launch: &Launch,
    settings: Option<&Path>,
) -> Vec<String> {
    let id = if launch.resume {
        "--resume"
    } else {
        "--session-id"
    };
    let mut argv = program.to_vec();
    // `--add-dir` takes every argument up to the next option, so an option must follow it.
    for dir in &launch.add_dirs {
        argv.push("--add-dir".to_string());
        argv.push(dir.to_string_lossy().into_owned());
    }
    if let Some(file) = &launch.brief_file {
        argv.push("--append-system-prompt-file".to_string());
        argv.push(file.to_string_lossy().into_owned());
    }
    argv.push(id.to_string());
    argv.push(launch.session_id.to_string());
    if let Some(file) = settings {
        argv.push("--settings".to_string());
        argv.push(file.to_string_lossy().into_owned());
    }
    argv
}

// --- Where Claude Code keeps a session's files (SPEC §5.5) -------------------------------------

/// The folder name Claude Code uses for a working directory under `~/.claude/projects/`: every
/// UTF-16 code unit that isn't an ASCII letter or digit becomes `-`, so
/// `C:\Users\wolf\Projects\wolf-ide` → `C--Users-wolf-Projects-wolf-ide`.
///
/// Pass the directory as Claude sees it (its process cwd), not a canonicalised path; a Windows
/// verbatim prefix (`\\?\`) is stripped. Very long paths (over 200 chars) are shortened by Claude
/// Code with a hash suffix that isn't reproduced here: use [`find_session_dir`] for those.
pub fn cwd_slug(cwd: &Path) -> String {
    let s = cwd.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.encode_utf16()
        .map(|u| match u8::try_from(u) {
            Ok(b) if b.is_ascii_alphanumeric() => char::from(b),
            _ => '-',
        })
        .collect()
}

/// `~/.claude/projects`, or `$CLAUDE_CONFIG_DIR/projects` when that is set.
pub fn claude_projects_root() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = tests::PROJECTS.take() {
        tests::PROJECTS.set(Some(dir.clone()));
        return Some(dir);
    }
    let config = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => directories::BaseDirs::new()?.home_dir().join(".claude"),
    };
    Some(config.join("projects"))
}

/// `~/.claude/projects/<cwd-slug>`: where sessions started in `cwd` keep their transcripts.
pub fn projects_dir_for(cwd: &Path) -> Option<PathBuf> {
    Some(claude_projects_root()?.join(cwd_slug(cwd)))
}

/// `~/.claude/projects/<cwd-slug>/<session-id>/subagents`: the folder of one session's subagent
/// transcripts. It doesn't exist until the session spawns its first subagent.
pub fn subagents_dir(cwd: &Path, session_id: &str) -> Option<PathBuf> {
    Some(projects_dir_for(cwd)?.join(session_id).join("subagents"))
}

/// Whether Claude has a transcript of the session, in any project: without one it can't be resumed.
pub fn has_transcript(session_id: &str) -> bool {
    claude_projects_root().is_some_and(|root| has_transcript_in(&root, session_id))
}

fn has_transcript_in(root: &Path, session_id: &str) -> bool {
    let name = format!("{session_id}.jsonl");
    fs::read_dir(root).is_ok_and(|folders| {
        folders
            .flatten()
            .any(|folder| folder.path().join(&name).is_file())
    })
}

/// Finds `<projects>/<any>/<session-id>/` by scanning the project folders (one listing, one
/// `stat` per folder): the fallback when [`cwd_slug`] can't predict the folder name.
pub fn find_session_dir(session_id: &str) -> Option<PathBuf> {
    find_session_dir_in(&claude_projects_root()?, session_id)
}

fn find_session_dir_in(root: &Path, session_id: &str) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join(session_id))
        .find(|p| p.is_dir())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// Stands in for Claude's projects folder on the thread of a test that sets it.
        pub(crate) static PROJECTS: std::cell::Cell<Option<PathBuf>> =
            const { std::cell::Cell::new(None) };
    }

    fn claude() -> Vec<String> {
        vec![CLAUDE.to_string()]
    }

    #[test]
    fn claude_with_a_chosen_session_id() {
        let launch = Launch::new_session();
        assert_eq!(launch.session_id.get_version_num(), 4);
        assert_eq!(
            orchestrator_command(&claude(), &launch, None),
            ["claude", "--session-id", &launch.session_id.to_string()]
        );
    }

    #[test]
    fn claude_resuming_a_session_with_hook_settings() {
        let launch = Launch::resume(Uuid::new_v4());
        assert_eq!(
            orchestrator_command(&claude(), &launch, Some(Path::new("s.json"))),
            [
                "claude",
                "--resume",
                &launch.session_id.to_string(),
                "--settings",
                "s.json"
            ]
        );
    }

    #[test]
    fn added_folders_and_the_brief_come_before_the_session() {
        let mut launch = Launch::resume(Uuid::new_v4());
        launch.add_dirs = vec!["/a b".into(), "/c".into()];
        launch.brief_file = Some("/k.brief.md".into());
        assert_eq!(
            orchestrator_command(&claude(), &launch, None),
            [
                "claude",
                "--add-dir",
                "/a b",
                "--add-dir",
                "/c",
                "--append-system-prompt-file",
                "/k.brief.md",
                "--resume",
                &launch.session_id.to_string(),
            ]
        );
    }

    #[test]
    fn override_replaces_the_command() {
        assert_eq!(
            override_command(Some("pwsh -NoLogo")).unwrap(),
            ["pwsh", "-NoLogo"]
        );
        assert_eq!(override_command(Some("  ")), None);
        assert_eq!(override_command(None), None);
    }

    #[test]
    fn slug_matches_claude_code_folder_names() {
        // Real folder names seen in ~/.claude/projects on Windows.
        assert_eq!(
            cwd_slug(Path::new(r"C:\Users\wolf\Projects\wolf-ide")),
            "C--Users-wolf-Projects-wolf-ide"
        );
        assert_eq!(cwd_slug(Path::new(r"C:\Users\wolf")), "C--Users-wolf");
        assert_eq!(
            cwd_slug(Path::new(r"\\?\C:\Users\wolf\Projects\kroak-time-pro")),
            "C--Users-wolf-Projects-kroak-time-pro"
        );
        // Every other character, including `.`, `_` and space, becomes `-`.
        assert_eq!(
            cwd_slug(Path::new(r"C:\w\.claude\my_repo v2")),
            "C--w--claude-my-repo-v2"
        );
        assert_eq!(
            cwd_slug(Path::new("/Users/wolf/dev/app")),
            "-Users-wolf-dev-app"
        );
        // Non-ASCII: one `-` per UTF-16 unit (é is one unit, 😀 two).
        assert_eq!(cwd_slug(Path::new("/tmp/café😀")), "-tmp-caf---");
    }

    #[test]
    fn session_paths() {
        let dir = subagents_dir(Path::new("/p/x"), "abc").unwrap();
        assert!(dir.ends_with(Path::new("projects/-p-x/abc/subagents")));
    }

    #[test]
    fn finds_a_session_folder_by_id() {
        let root = std::env::temp_dir().join(format!("wi-test-proj-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("some-slug").join("sess-1")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        fs::write(root.join("stray-file"), "").unwrap();
        assert_eq!(
            find_session_dir_in(&root, "sess-1"),
            Some(root.join("some-slug").join("sess-1"))
        );
        assert_eq!(find_session_dir_in(&root, "nope"), None);
        // The folder holds only the subagents; the transcript is a file beside it.
        assert!(!has_transcript_in(&root, "sess-1"));
        fs::write(root.join("some-slug").join("sess-1.jsonl"), "").unwrap();
        assert!(has_transcript_in(&root, "sess-1"));
        let _ = fs::remove_dir_all(&root);
    }
}
