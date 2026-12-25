//! The command line (SPEC §2.2): what `wi` was asked to do.

use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use crate::session::Launch;

/// The hidden subcommand Claude's `SessionStart` hook runs (`crate::session_hook`).
pub const SESSION_HOOK: &str = "session-hook";

const USAGE: &str = "usage: wi [--resume <session id> | --version]";

#[derive(Debug, PartialEq, Eq)]
pub enum Cli {
    Run(Launch),
    Version,
    /// Record the hook's input in this file.
    SessionHook(PathBuf),
}

/// Parse the arguments after the program name. Anything unknown is an error: ignoring a mistyped
/// `--resume` would silently start a new session.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Cli> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(Cli::Run(Launch::new_session()));
    };
    let cli = match first.to_str() {
        Some("--version" | "-V") => Cli::Version,
        Some("--resume") => {
            let id = args
                .next()
                .with_context(|| format!("--resume needs a session id\n{USAGE}"))?;
            let id = id.to_string_lossy();
            let id = Uuid::parse_str(&id)
                .with_context(|| format!("{id:?} is not a session id (a UUID)\n{USAGE}"))?;
            Cli::Run(Launch::resume(id))
        }
        Some(SESSION_HOOK) => Cli::SessionHook(args.next().context("missing file")?.into()),
        _ => bail!("unknown argument {first:?}\n{USAGE}"),
    };
    if let Some(extra) = args.next() {
        bail!("unexpected argument {extra:?}\n{USAGE}");
    }
    Ok(cli)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Cli> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn no_arguments_start_a_new_session() {
        let Cli::Run(launch) = run(&[]).unwrap() else {
            panic!("expected a run");
        };
        assert!(!launch.resume);
    }

    #[test]
    fn known_arguments() {
        let id = "3f3c8d40-5856-4b65-abd1-e5858503b9c2";
        assert_eq!(
            run(&["--resume", id]).unwrap(),
            Cli::Run(Launch::resume(Uuid::parse_str(id).unwrap()))
        );
        assert_eq!(run(&["--version"]).unwrap(), Cli::Version);
        assert_eq!(run(&["-V"]).unwrap(), Cli::Version);
        assert_eq!(
            run(&["session-hook", "a b.json"]).unwrap(),
            Cli::SessionHook("a b.json".into())
        );
    }

    #[test]
    fn mistakes_are_errors() {
        for args in [
            &["--resume"][..],
            &["--resume", "nope"],
            &["--resum", "x"],
            &["--version", "x"],
            &["session-hook"],
        ] {
            assert!(run(args).is_err(), "{args:?}");
        }
    }
}
