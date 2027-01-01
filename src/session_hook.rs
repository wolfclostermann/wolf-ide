//! Following the orchestrator's session (SPEC §7.3): Claude's `SessionStart` hook runs
//! `wi session-hook <file>`, which writes the hook's JSON to a file per pane; [`SessionFile`]
//! polls it. So `wi` learns the new session id after `/clear` and `/resume`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::cli;

/// The folder of the panes' session files and briefs, in the data folder.
pub const DIR: &str = "sessions";

/// The hook's side: store its input (`input`) in `file`. Written to a temporary file and renamed,
/// so the reader never sees half of it. Prints nothing: Claude would take stdout as context.
pub fn record(mut input: impl Read, file: &Path) -> Result<()> {
    let mut bytes = Vec::new();
    input
        .read_to_end(&mut bytes)
        .context("reading the hook input")?;
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, file).with_context(|| format!("replacing {}", file.display()))
}

/// What the hook reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub session_id: Uuid,
    /// The session's transcript, `<projects>/<cwd-slug>/<session-id>.jsonl`.
    pub transcript: Option<PathBuf>,
}

impl Report {
    fn parse(text: &str) -> Option<Report> {
        let v: Value = serde_json::from_str(text).ok()?;
        Some(Report {
            session_id: Uuid::parse_str(v["session_id"].as_str()?).ok()?,
            transcript: v["transcript_path"]
                .as_str()
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
        })
    }

    /// The session's `subagents/` folder, next to its transcript.
    pub fn subagents_dir(&self) -> Option<PathBuf> {
        Some(
            self.transcript
                .as_ref()?
                .with_extension("")
                .join("subagents"),
        )
    }
}

/// One pane's session file and the settings file that makes Claude write it. Both are removed
/// on drop.
#[derive(Debug)]
pub struct SessionFile {
    file: PathBuf,
    settings: PathBuf,
    seen: Option<(u64, SystemTime)>,
}

impl SessionFile {
    /// Set up the files for the pane `key` in `dir`, with `exe` (this program) as the hook.
    pub fn create(dir: &Path, key: Uuid, exe: &Path) -> Result<SessionFile> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let session = SessionFile {
            file: dir.join(format!("{key}.json")),
            settings: dir.join(format!("{key}.settings.json")),
            seen: None,
        };
        // With `args` Claude starts the program directly: no shell, so no quoting.
        let settings = json!({"hooks": {"SessionStart": [{"hooks": [{
            "type": "command",
            "command": exe,
            "args": [cli::SESSION_HOOK, session.file],
        }]}]}});
        fs::write(&session.settings, settings.to_string())
            .with_context(|| format!("writing {}", session.settings.display()))?;
        Ok(session)
    }

    /// The file for `claude --settings`.
    pub fn settings(&self) -> &Path {
        &self.settings
    }

    /// The hook's report, if there is a new one. Costs one `stat` otherwise.
    pub fn poll(&mut self) -> Option<Report> {
        let md = fs::metadata(&self.file).ok()?;
        let stamp = (md.len(), md.modified().ok()?);
        if self.seen == Some(stamp) {
            return None;
        }
        // An unreadable file (e.g. a transient sharing error) is retried next poll.
        let text = fs::read_to_string(&self.file).ok()?;
        self.seen = Some(stamp);
        Report::parse(&text)
    }
}

impl Drop for SessionFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        let _ = fs::remove_file(&self.settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";

    fn input(id: &str) -> String {
        json!({"session_id": id, "transcript_path": format!("/p/slug/{id}.jsonl"),
               "hook_event_name": "SessionStart", "source": "clear"})
        .to_string()
    }

    #[test]
    fn each_report_is_seen_once_and_the_files_go_on_drop() {
        let dir = std::env::temp_dir().join(format!("wi-test-hook-{}", Uuid::new_v4()));
        let mut s = SessionFile::create(&dir, Uuid::new_v4(), Path::new("/bin/wi")).unwrap();
        assert_eq!(s.poll(), None, "nothing reported yet");

        let settings: Value =
            serde_json::from_str(&fs::read_to_string(s.settings()).unwrap()).unwrap();
        let hook = &settings["hooks"]["SessionStart"][0]["hooks"][0];
        assert_eq!(hook["command"], "/bin/wi");
        assert_eq!(hook["args"], json!(["session-hook", s.file]));

        record(input(A).as_bytes(), &s.file).unwrap();
        let report = s.poll().unwrap();
        assert_eq!(report.session_id.to_string(), A);
        assert_eq!(
            report.subagents_dir().unwrap(),
            Path::new("/p/slug").join(A).join("subagents")
        );
        assert_eq!(s.poll(), None, "unchanged");

        std::thread::sleep(std::time::Duration::from_millis(20));
        record(input(B).as_bytes(), &s.file).unwrap();
        assert_eq!(s.poll().unwrap().session_id.to_string(), B);

        drop(s);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Real Claude in this folder, which must be trusted: `cargo build`, then
    /// `cargo test real_claude -- --ignored --nocapture`. Uses no model turns.
    #[test]
    #[ignore = "runs the real claude"]
    fn real_claude_reports_a_new_id_after_clear() {
        use crate::session::{Launch, orchestrator_command};
        use crate::term::{Size, Term};
        use std::time::{Duration, Instant};

        let cwd = std::env::current_dir().unwrap();
        // The test binary is somewhere below target/debug; the hook needs `wi` itself, which is
        // in it.
        let name = format!("wi{}", std::env::consts::EXE_SUFFIX);
        let test_exe = std::env::current_exe().unwrap();
        let exe = test_exe
            .ancestors()
            .map(|dir| dir.join(&name))
            .find(|exe| exe.is_file())
            .expect("run `cargo build` first");
        let dir = std::env::temp_dir().join(format!("wi test hook {}", Uuid::new_v4()));
        let mut s = SessionFile::create(&dir, Uuid::new_v4(), &exe).unwrap();
        let launch = Launch::new_session();
        let command = orchestrator_command(&["claude".to_string()], &launch, Some(s.settings()));
        let size = Size {
            rows: 40,
            cols: 120,
        };
        let term = Term::spawn(&cwd, &command, &[], size, 0).unwrap();
        let mut wait = |what: &str| {
            let start = Instant::now();
            loop {
                if let Some(report) = s.poll() {
                    println!("{what}: {report:?}");
                    return report;
                }
                if start.elapsed() > Duration::from_secs(30) {
                    panic!("{what}: no report\n{}", term.parser().screen().contents());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        assert_eq!(wait("start").session_id, launch.session_id);
        std::thread::sleep(Duration::from_secs(3));
        term.write(b"/clear".to_vec());
        std::thread::sleep(Duration::from_secs(1));
        term.write(b"\r".to_vec());
        assert_ne!(wait("clear").session_id, launch.session_id);
        if let Some(h) = term.close(()) {
            h.join().unwrap();
        }
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    /// What ends a session in `wi` (SPEC §4.2): real Claude exits with 0 when told to, and not when
    /// it can't resume. In this folder, which must be trusted. Uses no model turns.
    #[test]
    #[ignore = "runs the real claude"]
    fn real_claude_exits_with_0_only_when_told_to() {
        use crate::session::{Launch, orchestrator_command};
        use crate::term::{Size, Term};
        use std::time::{Duration, Instant};

        let cwd = std::env::current_dir().unwrap();
        let new = Launch::new_session;
        for (launch, keys, told) in [
            (new(), ["/exit", "\r"], true),
            (new(), ["\x03", "\x03"], true),
            (new(), ["\x04", "\x04"], true),
            (Launch::resume(Uuid::new_v4()), ["", ""], false),
        ] {
            let command = orchestrator_command(&["claude".to_string()], &launch, None);
            let size = Size {
                rows: 40,
                cols: 120,
            };
            let mut term = Term::spawn(&cwd, &command, &[], size, 0).unwrap();
            std::thread::sleep(Duration::from_secs(8));
            for key in keys {
                term.write(key.into());
                std::thread::sleep(Duration::from_millis(400));
            }
            let start = Instant::now();
            while term.exit_code().is_none() && start.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(50));
                term.poll_exit();
            }
            let code = term.exit_code().expect("it ends");
            println!("{keys:?}: {code}\n{}", term.parser().screen().contents());
            assert_eq!(code == 0, told, "{keys:?}");
            if let Some(h) = term.close(()) {
                h.join().unwrap();
            }
        }
    }

    #[test]
    fn unusable_input_is_no_report() {
        for text in ["", "{}", "[]", r#"{"session_id":"x"}"#] {
            assert_eq!(Report::parse(text), None, "{text}");
        }
        let report = Report::parse(&format!(r#"{{"session_id":"{A}"}}"#)).unwrap();
        assert_eq!(report.subagents_dir(), None);
    }
}
