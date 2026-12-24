//! Claude Code sessions (SPEC §5.1, §7): chosen session ids, the `~/.claude/projects/<cwd-slug>/`
//! folder for a working directory, and the orchestrator command line.

// Not wired into `main` until the UI lands (milestone 1).
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

/// The program the orchestrator runs.
pub const CLAUDE: &str = "claude";

/// Environment variable that replaces the orchestrator command (split on whitespace), so a shell
/// can stand in for `claude` when testing.
pub const COMMAND_ENV: &str = "WI_COMMAND";

/// How to start one orchestrator (SPEC §7.1). Milestone 1 always starts a new session with a
/// chosen id; the prompt, `--add-dir`, the brief, `--resume` and the `SessionStart` hook settings
/// join this struct later.
#[derive(Clone, Debug)]
pub struct Launch {
    /// The Claude Code session id, chosen by us so the session's transcripts can be found at
    /// `~/.claude/projects/<cwd-slug>/<session-id>/` before Claude writes anything.
    pub session_id: Uuid,
}

impl Launch {
    /// A launch for a new session with a fresh random id.
    pub fn new_session() -> Self {
        Launch {
            session_id: Uuid::new_v4(),
        }
    }
}

/// The orchestrator's argv: `claude --session-id <uuid>`, or the override when one is given.
pub fn orchestrator_command(launch: &Launch, command_override: Option<&str>) -> Vec<String> {
    if let Some(cmd) = command_override {
        let argv: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
        if !argv.is_empty() {
            return argv;
        }
    }
    vec![
        CLAUDE.to_string(),
        "--session-id".to_string(),
        launch.session_id.to_string(),
    ]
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
mod tests {
    use super::*;

    #[test]
    fn claude_with_a_chosen_session_id() {
        let launch = Launch::new_session();
        assert_eq!(launch.session_id.get_version_num(), 4);
        assert_eq!(
            orchestrator_command(&launch, None),
            ["claude", "--session-id", &launch.session_id.to_string()]
        );
    }

    #[test]
    fn override_replaces_the_command() {
        let launch = Launch::new_session();
        assert_eq!(
            orchestrator_command(&launch, Some("pwsh -NoLogo")),
            ["pwsh", "-NoLogo"]
        );
        assert_eq!(orchestrator_command(&launch, Some("  "))[0], "claude");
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
        let _ = fs::remove_dir_all(&root);
    }
}
