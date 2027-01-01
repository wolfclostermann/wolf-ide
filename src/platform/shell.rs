//! The shell that `!` opens (SPEC §4.1 "Shell panes"), and the per-platform commands that the PTY tests
//! need.

use anyhow::{Context, Result, bail};

use super::program;

/// The program and arguments of the user's shell: `configured`, or if that is empty the first of the
/// platform's that is there.
pub fn command(configured: &[String]) -> Result<Vec<String>> {
    if let Some((program, args)) = configured.split_first() {
        let file = program::find(program)
            .with_context(|| format!("there is no program {program} (the shell in config.toml)"))?;
        return Ok(with_args(file, args));
    }
    let defaults = defaults();
    for (program, args) in &defaults {
        if let Some(file) = program::find(program) {
            return Ok(with_args(file, args));
        }
    }
    let tried: Vec<&str> = defaults.iter().map(|(p, _)| p.as_str()).collect();
    bail!("there is none of {}", tried.join(", "))
}

fn with_args(file: std::path::PathBuf, args: &[String]) -> Vec<String> {
    let program = file.to_string_lossy().into_owned();
    std::iter::once(program)
        .chain(args.iter().cloned())
        .collect()
}

/// The shells to try when none is configured.
fn defaults() -> Vec<(String, Vec<String>)> {
    #[cfg(windows)]
    let (shells, args) = {
        let cmd = std::env::var("ComSpec").unwrap_or_else(|_| "cmd".into());
        (vec!["pwsh".into(), "powershell".into(), cmd], vec![])
    };
    // A login shell, as macOS terminals start one: it sets up the PATH.
    #[cfg(unix)]
    let (shells, args) = {
        let own = std::env::var("SHELL").ok().filter(|s| !s.is_empty());
        let shells = own.into_iter().chain(["/bin/zsh".into(), "/bin/sh".into()]);
        (shells.collect::<Vec<String>>(), vec!["-l".to_string()])
    };
    shells.into_iter().map(|s| (s, args.clone())).collect()
}

/// What to call the shell started by `command`: `pwsh`, `zsh`.
pub fn name(command: &[String]) -> String {
    let program = std::path::Path::new(command.first().map_or("", String::as_str));
    let name = if cfg!(windows) {
        program.file_stem()
    } else {
        program.file_name()
    };
    name.map_or_else(|| "shell".into(), |n| n.to_string_lossy().into_owned())
}
/// Argv that runs a one-line command through the platform's basic command interpreter.
#[cfg(test)]
pub fn command_line(line: &str) -> Vec<String> {
    #[cfg(windows)]
    let argv = ["cmd.exe", "/d", "/c", line];
    #[cfg(unix)]
    let argv = ["/bin/sh", "-c", line];
    argv.iter().map(|s| s.to_string()).collect()
}

/// A program that echoes typed input on the PTY and runs until killed.
#[cfg(test)]
pub fn echoing_program() -> Vec<String> {
    #[cfg(windows)]
    let argv = ["cmd.exe", "/d", "/q"];
    #[cfg(unix)]
    let argv = ["cat"];
    argv.iter().map(|s| s.to_string()).collect()
}

/// A stand-in for an editor, as the `editor` setting: given a file as its last argument it prints
/// `editing <file>` and then is [`echoing_program`].
#[cfg(test)]
pub fn stand_in_editor() -> Vec<String> {
    #[cfg(windows)]
    let argv = ["cmd.exe", "/d", "/q", "/k", "echo", "editing"];
    // The file is `$0` of the script.
    #[cfg(unix)]
    let argv = ["/bin/sh", "-c", "printf 'editing %s\\n' \"$0\"; exec cat"];
    argv.iter().map(|s| s.to_string()).collect()
}

/// Have the programs started from here on heed `Ctrl-C`. On Windows they inherit whether to, and a test run
/// that another program started in a process group of its own ignores it.
#[cfg(test)]
pub fn heed_ctrl_c() {
    #[cfg(windows)]
    // SAFETY: without a handler it only sets that flag of this process.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0);
    }
}

/// Input that makes [`echoing_program`] exit with a code other than 0.
#[cfg(test)]
pub fn fail_echoing_program() -> Vec<u8> {
    #[cfg(windows)]
    let input = b"exit 1\r";
    // Ctrl-C.
    #[cfg(unix)]
    let input = b"\x03";
    input.to_vec()
}

/// Input that makes [`echoing_program`] exit by itself, with code 0.
#[cfg(test)]
pub fn end_echoing_program() -> Vec<u8> {
    #[cfg(windows)]
    let input = b"exit 0\r";
    #[cfg(unix)]
    let input = b"\x04";
    input.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_shell_is_there_and_has_a_short_name() {
        let command = command(&[]).unwrap();
        assert!(
            std::path::Path::new(&command[0]).is_absolute(),
            "{command:?}"
        );
        let name = name(&command);
        assert!(
            !name.is_empty() && !name.contains(['.', '/', '\\']),
            "{name}"
        );
        #[cfg(windows)]
        assert!(
            ["pwsh", "powershell", "cmd"].contains(&&name.to_lowercase()[..]),
            "{name}"
        );
        #[cfg(unix)]
        assert_eq!(command[1..], ["-l"]);
    }

    #[test]
    fn a_configured_shell_keeps_its_arguments_and_has_to_exist() {
        let mut configured = echoing_program();
        configured.push("an argument".into());
        let command = command(&configured).unwrap();
        assert_eq!(command[1..], configured[1..]);
        assert_eq!(name(&command), if cfg!(windows) { "cmd" } else { "cat" });
        let error = super::command(&["no-such-shell".into()]).unwrap_err();
        assert!(error.to_string().contains("no-such-shell"), "{error}");
    }
}
