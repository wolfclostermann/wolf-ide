//! Claude Code sessions (SPEC §5.1, §7): chosen session ids, the `~/.claude/projects/<cwd-slug>/`
//! folder for a working directory, and the orchestrator command line.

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
}
