//! The user's default interactive shell (SPEC §2.1): `pwsh` on Windows, falling back to
//! `powershell.exe`; `$SHELL -l` on Unix. Shell panes arrive after milestone 1; for now this holds
//! the per-platform commands the PTY tests need.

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
