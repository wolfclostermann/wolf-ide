//! Running `git` so that it can't prompt, touch `wi`'s terminal or run for ever (SPEC §3.2
//! "Running git").

use std::fmt;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::platform::process;

/// Variables that point git at a particular repo. `wi` may have been started from a git hook or
/// alias, which sets them.
const REPO_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// The longest part of git's own message that is passed on.
const MESSAGE_MAX: usize = 200;

/// Why a git command gave no result.
#[derive(Debug)]
pub(super) enum Failure {
    TimedOut(Duration),
    /// Git's exit code and what it said, on one line.
    Git(Option<i32>, String),
    Start(io::Error),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::TimedOut(limit) => write!(f, "git took longer than {limit:?}"),
            Failure::Git(_, message) => f.write_str(message),
            Failure::Start(e) if e.kind() == io::ErrorKind::NotFound => {
                f.write_str("git isn't installed, or not on the PATH")
            }
            Failure::Start(e) => write!(f, "git couldn't be started: {e}"),
        }
    }
}

/// Run git in `dir`; its output if it succeeded.
pub(super) fn git(dir: &Path, args: &[&str], limit: Duration) -> Result<String, Failure> {
    run(command(dir, args), limit)
}

/// Run git in `dir` with a question it answers with exit code 1 for "no": `None` then.
pub(super) fn ask(dir: &Path, args: &[&str], limit: Duration) -> Result<Option<String>, Failure> {
    match git(dir, args, limit) {
        Ok(answer) => Ok(Some(answer.trim_end_matches(['\r', '\n']).to_string())),
        Err(Failure::Git(Some(1), _)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Run git in `dir` for something that may talk to a remote, where `ssh` is the SSH command from
/// [`ssh_command`].
pub(super) fn git_remote(
    dir: &Path,
    ssh: Option<&str>,
    args: &[&str],
    limit: Duration,
) -> Result<String, Failure> {
    let mut command = command(dir, args);
    if let Some(ssh) = ssh {
        command.env("GIT_SSH_COMMAND", ssh);
    }
    run(command, limit)
}

/// The SSH command for the repo in `dir`: the user's own, told never to ask anything. `None`
/// leaves git's choice alone: it isn't OpenSSH, so its options aren't known. Without a terminal it
/// can't ask either, only wait until the time limit.
pub(super) fn ssh_command(dir: &Path, limit: Duration) -> Option<String> {
    let own = std::env::var("GIT_SSH_COMMAND").ok().or_else(|| {
        ask(dir, &["config", "--get", "core.sshCommand"], limit)
            .ok()
            .flatten()
    });
    match own {
        Some(own) => never_asking(&own),
        None if std::env::var_os("GIT_SSH").is_some() => None,
        None => never_asking("ssh"),
    }
}

/// `ssh` with batch mode on, if it is OpenSSH: no passphrase, password or host key questions.
fn never_asking(ssh: &str) -> Option<String> {
    let ssh = ssh.trim();
    let program = match ssh.chars().next()? {
        quote @ ('"' | '\'') => ssh[1..].split(quote).next()?,
        _ => ssh.split_whitespace().next()?,
    };
    let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    (name == "ssh" || name == "ssh.exe").then(|| format!("{ssh} -o BatchMode=yes"))
}

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        // Credential helpers may answer, but not open a window.
        .args(["-c", "credential.interactive=false"])
        // No clean-up in the background that outlives the command, or is cut off by its limit.
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        // Set but empty: no askpass program, not even a configured one.
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never");
    for var in REPO_VARS {
        command.env_remove(var);
    }
    #[cfg(test)]
    without_user_config(&mut command);
    command
}

/// Tests must not depend on the user's git config (hooks, line ends, default branch).
#[cfg(test)]
pub(super) fn without_user_config(command: &mut Command) {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
}

fn run(command: Command, limit: Duration) -> Result<String, Failure> {
    let done = process::run(command, limit)
        .map_err(Failure::Start)?
        .ok_or(Failure::TimedOut(limit))?;
    if done.status.success() {
        return Ok(String::from_utf8_lossy(&done.stdout).into_owned());
    }
    let message = message(&String::from_utf8_lossy(&done.stderr))
        .unwrap_or_else(|| format!("git failed ({})", done.status));
    Err(Failure::Git(done.status.code(), message))
}

/// The line of git's error output that says what went wrong. Remotes and hooks can write
/// anything there, so control characters are dropped.
fn message(stderr: &str) -> Option<String> {
    let lines = || stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let tagged = |tag: &'static str| lines().find_map(move |l| l.strip_prefix(tag));
    let line = tagged("fatal: ")
        .or_else(|| tagged("error: "))
        .or_else(|| lines().next_back())?;
    let line: String = line.chars().filter(|c| !c.is_control()).collect();
    Some(match line.char_indices().nth(MESSAGE_MAX) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openssh_is_told_never_to_ask() {
        for (own, want) in [
            ("ssh", Some("ssh -o BatchMode=yes")),
            ("ssh -i ~/.ssh/k", Some("ssh -i ~/.ssh/k -o BatchMode=yes")),
            (
                "\"C:/Program Files/OpenSSH/ssh.exe\" -v",
                Some("\"C:/Program Files/OpenSSH/ssh.exe\" -v -o BatchMode=yes"),
            ),
            (
                "C:/Windows/System32/OpenSSH/SSH.EXE",
                Some("C:/Windows/System32/OpenSSH/SSH.EXE -o BatchMode=yes"),
            ),
            ("plink -batch", None),
            ("/opt/ssh/wrapper", None),
            ("", None),
        ] {
            assert_eq!(never_asking(own).as_deref(), want, "{own}");
        }
    }

    #[test]
    fn the_message_is_the_line_that_says_what_went_wrong() {
        assert_eq!(
            message("remote: \x1b[31mhi\nerror: small\nfatal: big\x1b[0m\n\nPlease…\n").as_deref(),
            Some("big[0m")
        );
        assert_eq!(message("hook says no\n\n").as_deref(), Some("hook says no"));
        assert_eq!(message(" \n"), None);
        let long = message(&"é".repeat(500)).unwrap();
        assert_eq!(long.chars().count(), MESSAGE_MAX + 1);
    }
}
