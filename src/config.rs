//! `config.toml` in the data folder (SPEC §3.3): typed settings, the commented default written on
//! first run, and loading the user's file over the defaults.
//!
//! An existing file is only ever read. Whatever can't be used in it keeps its default and is
//! reported as a warning that names the key, for the UI to show.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use toml::{Table, Value};
use uuid::Uuid;

use crate::session::CLAUDE;
use crate::subagent::{self, PaneMode};
use crate::tracker::expand_path;

pub const FILE_NAME: &str = "config.toml";

const PROJECTS_ROOT: &str = "~/Projects";
const TRACKER_DIR: &str = "~/Projects/tracker";
/// Short on Windows, to stay inside the 260-character path limit (SPEC §3.2).
const WORKTREES_ROOT: &str = if cfg!(windows) { r"C:\w" } else { "~/w" };

/// The per-OS data folder, where `wi` keeps its own files.
pub fn data_dir() -> Option<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "wolf-ide")?;
    Some(dirs.data_local_dir().to_path_buf())
}

/// Every setting. Paths have had a leading `~` expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Where the project picker looks for projects.
    pub projects_root: PathBuf,
    /// How many folder levels below `projects_root` it searches.
    pub scan_depth: usize,
    /// The orchestrator's program and its first arguments.
    pub command: Vec<String>,
    /// The program and first arguments of a shell pane; empty for the user's own shell.
    pub shell: Vec<String>,
    /// The program and first arguments of an editor pane; empty for `$VISUAL`, `$EDITOR` or the
    /// platform's own.
    pub editor: Vec<String>,
    pub restore_panes: bool,
    /// Scrollback lines per pane.
    pub scrollback: usize,
    pub keys: Keys,
    pub layout: Layout,
    pub worktrees: Worktrees,
    pub tracker: Tracker,
    pub subagents: subagent::Config,
}

/// `[keys]`. The key names are not checked here: whoever binds them does that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keys {
    pub mode_toggle: String,
    pub double_tap_window: Duration,
    pub command_key: String,
}

/// `[layout]`, in terminal cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub min_pane_width: u16,
    pub min_pane_height: u16,
    pub sidebar_width: u16,
    pub collapse_empty_workspaces: bool,
}

/// `[worktrees]` (SPEC §3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktrees {
    pub root: PathBuf,
    pub branch_prefix: String,
}

/// `[tracker]` (SPEC §3.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracker {
    pub dir: PathBuf,
    pub brief_agents: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            projects_root: expand_path(PROJECTS_ROOT),
            scan_depth: 3,
            command: vec![CLAUDE.to_string()],
            shell: Vec::new(),
            editor: Vec::new(),
            restore_panes: true,
            scrollback: 10_000,
            keys: Keys {
                mode_toggle: "double-ctrl".to_string(),
                double_tap_window: Duration::from_millis(350),
                command_key: "ctrl-a".to_string(),
            },
            layout: Layout {
                min_pane_width: 80,
                min_pane_height: 12,
                sidebar_width: 24,
                collapse_empty_workspaces: true,
            },
            worktrees: Worktrees {
                root: expand_path(WORKTREES_ROOT),
                branch_prefix: "wolf/".to_string(),
            },
            tracker: Tracker {
                dir: expand_path(TRACKER_DIR),
                brief_agents: true,
            },
            subagents: subagent::Config::default(),
        }
    }
}

/// What [`load`] gives back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub config: Config,
    /// One line each, ready to show.
    pub warnings: Vec<String>,
}

/// Load `config.toml` from `dir` (normally [`data_dir`]), writing the commented default there
/// first if there is none. Never fails: whatever goes wrong is a warning and a default.
pub fn load(dir: &Path) -> Loaded {
    let path = dir.join(FILE_NAME);
    let mut read = fs::read(&path);
    if matches!(&read, Err(e) if e.kind() == io::ErrorKind::NotFound) {
        match create_default(dir, &path) {
            // Also when another instance or the user got there first: read theirs.
            Ok(()) => read = fs::read(&path),
            Err(e) => return unreadable(format!("can't create {}: {e}", path.display())),
        }
    }
    match read {
        Ok(bytes) => parse(&bytes),
        Err(e) => unreadable(format!("can't read {}: {e}", path.display())),
    }
}

fn unreadable(why: String) -> Loaded {
    Loaded {
        config: Config::default(),
        warnings: vec![format!("{why}; using the defaults")],
    }
}

/// Write the default file to `path` unless something is there already, which is success too.
fn create_default(dir: &Path, path: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let text = default_text();
    // A hard link never replaces, and the file it makes is complete from the start.
    let tmp = dir.join(format!(".{FILE_NAME}.{}.tmp", Uuid::new_v4()));
    let linked = fs::write(&tmp, &text).and_then(|()| fs::hard_link(&tmp, path));
    let _ = fs::remove_file(&tmp);
    let result = match linked {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            // A file system without hard links.
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .and_then(|mut file| file.write_all(text.as_bytes()))
        }
        other => other,
    };
    match result {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// The file written on first run: every setting at its default, commented out, so that a default
/// changed later still applies.
fn default_text() -> String {
    let d = Config::default();
    format!(
        r##"# wi settings. Every value shown is the default: remove the leading "# " to change one.
# wi only reads this file once it exists. A leading ~ in a path means your home folder.
# Put Windows paths in single quotes: 'C:\work'.

# Where the project picker looks for projects, and how many folder levels down.
# projects_root = '{PROJECTS_ROOT}'
# scan_depth = {scan_depth}

# The program an orchestrator runs. A list keeps arguments with spaces whole:
# ['C:\Program Files\claude.exe', '--verbose']
# command = "{command}"

# The shell that ! opens, written like command. Empty: pwsh on Windows, or else powershell or cmd, and
# $SHELL on macOS.
# shell = ""

# The editor that e opens, written like command; the file is added as its last argument. Empty: $VISUAL,
# else $EDITOR, else edit on Windows and vi on macOS. One with a window has to wait until the file is
# closed, as "code --wait" does.
# editor = ""

# Reopen the last session's panes on start.
# restore_panes = {restore_panes}

# Scrollback lines kept per pane.
# scrollback = {scrollback}

[keys]
# What switches between INSERT and COMMAND, how long a double tap may take (milliseconds), and
# the key that enters COMMAND.
# mode_toggle = "{mode_toggle}"
# double_tap_ms = {double_tap_ms}
# command_key = "{command_key}"

[layout]
# Smallest tiled pane and the sidebar's width, in terminal cells.
# min_pane_width = {min_pane_width}
# min_pane_height = {min_pane_height}
# sidebar_width = {sidebar_width}
# Remove a workspace once its last pane closes.
# collapse_empty_workspaces = {collapse_empty_workspaces}

[worktrees]
# Where task worktrees go, and what their branch names start with.
# root = '{WORKTREES_ROOT}'
# branch_prefix = "{branch_prefix}"

[tracker]
# Projects and tasks, as Markdown files.
# dir = '{TRACKER_DIR}'
# Give orchestrators the brief about their task.
# brief_agents = {brief_agents}

[subagents]
# Subagents shown in full panes; the rest are one-line rows.
# max_panes = {max_panes}
# Seconds after which a finished subagent becomes a row.
# collapse_finished_after = {collapse_finished_after}
# "full" or "messages".
# default_mode = "{default_mode}"
"##,
        scan_depth = d.scan_depth,
        command = d.command.join(" "),
        restore_panes = d.restore_panes,
        scrollback = d.scrollback,
        mode_toggle = d.keys.mode_toggle,
        double_tap_ms = d.keys.double_tap_window.as_millis(),
        command_key = d.keys.command_key,
        min_pane_width = d.layout.min_pane_width,
        min_pane_height = d.layout.min_pane_height,
        sidebar_width = d.layout.sidebar_width,
        collapse_empty_workspaces = d.layout.collapse_empty_workspaces,
        branch_prefix = d.worktrees.branch_prefix,
        brief_agents = d.tracker.brief_agents,
        max_panes = d.subagents.max_panes,
        collapse_finished_after = d.subagents.collapse_finished_after.as_secs(),
        default_mode = mode_name(d.subagents.default_mode),
    )
}

fn mode_name(mode: PaneMode) -> &'static str {
    match mode {
        PaneMode::Full => "full",
        PaneMode::MessagesOnly => "messages",
    }
}

/// The settings in `bytes`, over the defaults.
fn parse(bytes: &[u8]) -> Loaded {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return unreadable(format!("{FILE_NAME} isn't UTF-8"));
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let table: Table = match text.parse() {
        Ok(table) => table,
        Err(e) => {
            let line = e.span().map_or(String::new(), |span| {
                let before = &text.as_bytes()[..span.start.min(text.len())];
                format!(
                    " line {}",
                    before.iter().filter(|&&b| b == b'\n').count() + 1
                )
            });
            let message = e.message().replace('\n', " ");
            return unreadable(format!("{FILE_NAME}{line}: {message}"));
        }
    };

    let mut config = Config::default();
    let mut warnings = Vec::new();
    let mut root = Section::new("", table);

    root.path("projects_root", &mut config.projects_root, &mut warnings);
    root.number("scan_depth", 0, &mut config.scan_depth, &mut warnings);
    root.command("command", &mut config.command, &mut warnings);
    root.command_or_empty("shell", &mut config.shell, &mut warnings);
    root.command_or_empty("editor", &mut config.editor, &mut warnings);
    root.flag("restore_panes", &mut config.restore_panes, &mut warnings);
    root.number("scrollback", 0, &mut config.scrollback, &mut warnings);

    let mut s = root.section("keys", &mut warnings);
    let keys = &mut config.keys;
    s.name("mode_toggle", &mut keys.mode_toggle, &mut warnings);
    let mut ms = keys.double_tap_window.as_millis() as u64;
    s.number("double_tap_ms", 1, &mut ms, &mut warnings);
    keys.double_tap_window = Duration::from_millis(ms);
    s.name("command_key", &mut keys.command_key, &mut warnings);
    s.finish(&mut warnings);

    let mut s = root.section("layout", &mut warnings);
    let layout = &mut config.layout;
    s.number(
        "min_pane_width",
        1,
        &mut layout.min_pane_width,
        &mut warnings,
    );
    s.number(
        "min_pane_height",
        1,
        &mut layout.min_pane_height,
        &mut warnings,
    );
    s.number("sidebar_width", 1, &mut layout.sidebar_width, &mut warnings);
    s.flag(
        "collapse_empty_workspaces",
        &mut layout.collapse_empty_workspaces,
        &mut warnings,
    );
    s.finish(&mut warnings);

    let mut s = root.section("worktrees", &mut warnings);
    s.path("root", &mut config.worktrees.root, &mut warnings);
    s.string(
        "branch_prefix",
        &mut config.worktrees.branch_prefix,
        &mut warnings,
    );
    s.finish(&mut warnings);

    let mut s = root.section("tracker", &mut warnings);
    s.path("dir", &mut config.tracker.dir, &mut warnings);
    s.flag(
        "brief_agents",
        &mut config.tracker.brief_agents,
        &mut warnings,
    );
    s.finish(&mut warnings);

    let mut s = root.section("subagents", &mut warnings);
    let subagents = &mut config.subagents;
    s.number("max_panes", 0, &mut subagents.max_panes, &mut warnings);
    let mut secs = subagents.collapse_finished_after.as_secs();
    s.number("collapse_finished_after", 0, &mut secs, &mut warnings);
    subagents.collapse_finished_after = Duration::from_secs(secs);
    s.mode("default_mode", &mut subagents.default_mode, &mut warnings);
    s.finish(&mut warnings);

    root.finish(&mut warnings);
    Loaded { config, warnings }
}

/// The keys of one table not yet read. Each read takes its key out, so that what
/// [`Section::finish`] finds left over is unknown.
struct Section {
    /// `""` for the top level, else `"name."`.
    prefix: String,
    table: Table,
}

impl Section {
    fn new(prefix: &str, table: Table) -> Section {
        Section {
            prefix: prefix.to_string(),
            table,
        }
    }

    fn section(&mut self, name: &str, warnings: &mut Vec<String>) -> Section {
        let table = match self.table.remove(name) {
            Some(Value::Table(table)) => table,
            None => Table::new(),
            Some(_) => {
                warnings.push(format!(
                    "{FILE_NAME}: `{name}` should be a [{name}] section; using its defaults"
                ));
                Table::new()
            }
        };
        Section::new(&format!("{name}."), table)
    }

    /// Set `target` to what `convert` makes of the key's value, if the key is there. A value it
    /// refuses leaves `target` alone and is reported as not being `expected`.
    fn read<T>(
        &mut self,
        key: &str,
        expected: &str,
        target: &mut T,
        warnings: &mut Vec<String>,
        convert: impl FnOnce(&Value) -> Option<T>,
    ) {
        let Some(value) = self.table.remove(key) else {
            return;
        };
        match convert(&value) {
            Some(new) => *target = new,
            None => warnings.push(format!(
                "{FILE_NAME}: `{}{key}` should be {expected}; using the default",
                self.prefix
            )),
        }
    }

    fn flag(&mut self, key: &str, target: &mut bool, warnings: &mut Vec<String>) {
        self.read(key, "true or false", target, warnings, Value::as_bool);
    }

    fn number<T>(&mut self, key: &str, min: u8, target: &mut T, warnings: &mut Vec<String>)
    where
        T: TryFrom<i64> + PartialOrd + From<u8>,
    {
        let expected = format!("a whole number, {min} or more and not too large");
        self.read(key, &expected, target, warnings, |v| {
            let n = T::try_from(v.as_integer()?).ok()?;
            (n >= T::from(min)).then_some(n)
        });
    }

    /// Any string, an empty one included.
    fn string(&mut self, key: &str, target: &mut String, warnings: &mut Vec<String>) {
        self.read(key, "a string", target, warnings, |v| {
            v.as_str().map(str::to_string)
        });
    }

    /// A string that isn't blank.
    fn name(&mut self, key: &str, target: &mut String, warnings: &mut Vec<String>) {
        self.read(key, "a non-empty string", target, warnings, |v| {
            let s = v.as_str()?;
            (!s.trim().is_empty()).then(|| s.to_string())
        });
    }

    /// A full path: a relative one would depend on the folder `wi` was started in.
    fn path(&mut self, key: &str, target: &mut PathBuf, warnings: &mut Vec<String>) {
        let expected = "a full path, or one starting with ~";
        self.read(key, expected, target, warnings, |v| {
            Some(expand_path(v.as_str()?)).filter(|p| p.is_absolute())
        });
    }

    /// As [`Section::command`], or an empty string for none.
    fn command_or_empty(
        &mut self,
        key: &str,
        target: &mut Vec<String>,
        warnings: &mut Vec<String>,
    ) {
        let blank = |v: &Value| v.as_str().is_some_and(|s| s.trim().is_empty());
        if self.table.get(key).is_some_and(blank) {
            self.table.remove(key);
            target.clear();
        } else {
            self.command(key, target, warnings);
        }
    }

    /// A string, split at spaces, or a list of strings taken as they are.
    fn command(&mut self, key: &str, target: &mut Vec<String>, warnings: &mut Vec<String>) {
        let expected = "a command: a string or a list of strings";
        self.read(key, expected, target, warnings, |v| {
            let mut argv: Vec<String> = match v {
                Value::String(s) => s.split_whitespace().map(str::to_string).collect(),
                Value::Array(items) => items
                    .iter()
                    .map(|item| item.as_str().map(str::to_string))
                    .collect::<Option<_>>()?,
                _ => return None,
            };
            let program = argv.first_mut().filter(|p| !p.trim().is_empty())?;
            if program.starts_with('~') {
                *program = expand_path(program).to_string_lossy().into_owned();
            }
            Some(argv)
        });
    }

    fn mode(&mut self, key: &str, target: &mut PaneMode, warnings: &mut Vec<String>) {
        let expected = r#""full" or "messages""#;
        self.read(key, expected, target, warnings, |v| {
            [PaneMode::Full, PaneMode::MessagesOnly]
                .into_iter()
                .find(|&mode| v.as_str() == Some(mode_name(mode)))
        });
    }

    /// Report the keys nothing read.
    fn finish(self, warnings: &mut Vec<String>) {
        for key in self.table.keys() {
            warnings.push(format!(
                "{FILE_NAME}: unknown key `{}{key}`, ignored",
                self.prefix
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder in the temp folder, removed on drop.
    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Temp {
            Temp(std::env::temp_dir().join(format!("wi-test-config-{}", Uuid::new_v4())))
        }

        fn with(bytes: &[u8]) -> Temp {
            let temp = Temp::new();
            fs::create_dir_all(&temp.0).unwrap();
            fs::write(temp.0.join(FILE_NAME), bytes).unwrap();
            temp
        }

        fn names(&self) -> Vec<String> {
            fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Load a file holding `text`, checking that it is left as it was.
    fn loaded(text: &[u8]) -> Loaded {
        let temp = Temp::with(text);
        let loaded = load(&temp.0);
        assert_eq!(fs::read(temp.0.join(FILE_NAME)).unwrap(), text);
        assert_eq!(temp.names(), [FILE_NAME]);
        loaded
    }

    /// An absolute path on this OS, for a TOML literal string.
    fn absolute() -> PathBuf {
        std::env::temp_dir().join("elsewhere")
    }

    #[test]
    fn a_missing_file_is_written_and_gives_the_defaults() {
        let temp = Temp::new();
        let dir = temp.0.join("not").join("yet");
        let first = load(&dir);
        assert_eq!(first.config, Config::default());
        assert_eq!(first.warnings, Vec::<String>::new());
        let text = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert_eq!(text, default_text());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file");
        assert_eq!(load(&dir), first);
    }

    #[test]
    fn the_defaults_are_the_specs() {
        let d = Config::default();
        assert_eq!(d.scrollback, 10_000);
        assert_eq!(d.worktrees.branch_prefix, "wolf/");
        assert_eq!(d.tracker.dir, expand_path("~/Projects/tracker"));
        assert_eq!(d.subagents, subagent::Config::default());
        #[cfg(windows)]
        assert_eq!(d.worktrees.root, Path::new(r"C:\w"));
        #[cfg(unix)]
        assert_eq!(d.worktrees.root, expand_path("~/w"));
    }

    /// Each setting in the generated file, uncommented, is accepted and is the default.
    #[test]
    fn the_generated_file_documents_the_defaults() {
        let mut settings = 0;
        let text: String = default_text()
            .lines()
            .map(|line| {
                let setting = line.strip_prefix("# ").filter(|rest| {
                    rest.split_once(" = ").is_some_and(|(key, _)| {
                        key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                    })
                });
                settings += usize::from(setting.is_some());
                format!("{}\n", setting.unwrap_or(line))
            })
            .collect();
        assert_eq!(settings, 21);
        assert_eq!(text.parse::<Table>().unwrap().len(), 12);
        let loaded = loaded(text.as_bytes());
        assert_eq!(loaded.warnings, Vec::<String>::new());
        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn every_setting_can_be_changed() {
        let path = absolute();
        let p = path.display();
        let text = format!(
            "projects_root = '{p}'\nscan_depth = 0\ncommand = ['my claude', '-v']\n\
             shell = 'bash --login'\neditor = 'code --wait'\n\
             restore_panes = false\nscrollback = 0\n\
             [keys]\nmode_toggle = 'f12'\ndouble_tap_ms = 500\ncommand_key = 'ctrl-b'\n\
             [layout]\nmin_pane_width = 40\nmin_pane_height = 5\nsidebar_width = 30\n\
             collapse_empty_workspaces = false\n\
             [worktrees]\nroot = '{p}'\nbranch_prefix = ''\n\
             [tracker]\ndir = '{p}'\nbrief_agents = false\n\
             [subagents]\nmax_panes = 5\ncollapse_finished_after = 10\n\
             default_mode = 'messages'\n"
        );
        let loaded = loaded(text.as_bytes());
        assert_eq!(loaded.warnings, Vec::<String>::new());
        let expected = Config {
            projects_root: path.clone(),
            scan_depth: 0,
            command: vec!["my claude".to_string(), "-v".to_string()],
            shell: vec!["bash".to_string(), "--login".to_string()],
            editor: vec!["code".to_string(), "--wait".to_string()],
            restore_panes: false,
            scrollback: 0,
            keys: Keys {
                mode_toggle: "f12".to_string(),
                double_tap_window: Duration::from_millis(500),
                command_key: "ctrl-b".to_string(),
            },
            layout: Layout {
                min_pane_width: 40,
                min_pane_height: 5,
                sidebar_width: 30,
                collapse_empty_workspaces: false,
            },
            worktrees: Worktrees {
                root: path.clone(),
                branch_prefix: String::new(),
            },
            tracker: Tracker {
                dir: path,
                brief_agents: false,
            },
            subagents: subagent::Config {
                max_panes: 5,
                collapse_finished_after: Duration::from_secs(10),
                default_mode: PaneMode::MessagesOnly,
            },
        };
        assert_eq!(loaded.config, expected);
    }

    #[test]
    fn a_partial_file_keeps_the_other_defaults() {
        let loaded = loaded(b"[tracker]\ndir = '~/notes'\n");
        assert_eq!(loaded.warnings, Vec::<String>::new());
        let mut expected = Config::default();
        expected.tracker.dir = expand_path("~/notes");
        assert_eq!(loaded.config, expected);
    }

    #[test]
    fn a_command_string_is_split_and_its_program_expanded() {
        let loaded = loaded(b"command = '~/bin/claude  --verbose'\n");
        let program = expand_path("~/bin/claude").to_string_lossy().into_owned();
        assert_eq!(loaded.config.command, [program, "--verbose".to_string()]);
    }

    #[test]
    fn bad_toml_gives_the_defaults_and_names_the_line() {
        for text in [
            "scrollback = 5\n[tracker\n",
            "scrollback = 5\nscrollback = 6\n",
        ] {
            let loaded = loaded(text.as_bytes());
            assert_eq!(loaded.config, Config::default(), "{text}");
            let [warning] = &loaded.warnings[..] else {
                panic!("{:?}", loaded.warnings);
            };
            assert!(warning.starts_with("config.toml line 2: "), "{warning}");
        }
    }

    #[test]
    fn a_file_that_is_not_utf8_gives_the_defaults() {
        let loaded = loaded(b"\xff\xfes\0c\0");
        assert_eq!(loaded.config, Config::default());
        assert_eq!(
            loaded.warnings,
            ["config.toml isn't UTF-8; using the defaults"]
        );
    }

    #[test]
    fn a_wrong_value_costs_only_its_own_setting() {
        for (setting, key) in [
            ("scrollback = 'lots'", "scrollback"),
            ("scrollback = -1", "scrollback"),
            ("scan_depth = 1.5", "scan_depth"),
            ("restore_panes = 'no'", "restore_panes"),
            ("command = ''", "command"),
            ("command = []", "command"),
            ("command = ['claude', 1]", "command"),
            ("shell = 1", "shell"),
            ("shell = []", "shell"),
            ("editor = 1", "editor"),
            ("projects_root = 'relative'", "projects_root"),
            ("[keys]\ncommand_key = ' '", "keys.command_key"),
            ("[keys]\ndouble_tap_ms = 0", "keys.double_tap_ms"),
            ("[layout]\nsidebar_width = 70000", "layout.sidebar_width"),
            ("[worktrees]\nroot = ''", "worktrees.root"),
            ("[worktrees]\nbranch_prefix = 1", "worktrees.branch_prefix"),
            ("[tracker]\ndir = true", "tracker.dir"),
            (
                "[subagents]\ndefault_mode = 'Full'",
                "subagents.default_mode",
            ),
        ] {
            let loaded = loaded(setting.as_bytes());
            assert_eq!(loaded.config, Config::default(), "{setting}");
            let [warning] = &loaded.warnings[..] else {
                panic!("{setting}: {:?}", loaded.warnings);
            };
            assert!(
                warning.contains(&format!("`{key}` should be ")),
                "{warning}"
            );
        }

        let loaded = loaded(b"scrollback = 'lots'\nscan_depth = 7\n");
        assert_eq!(loaded.config.scan_depth, 7);
    }

    #[test]
    fn unknown_keys_and_misshapen_sections_are_reported() {
        let loaded = loaded(
            b"keys = 3\nscrolback = 1\n[tracker]\nbrief_agents = false\nrun_routines = true\n[jira]\n",
        );
        assert!(!loaded.config.tracker.brief_agents);
        assert_eq!(
            loaded.warnings,
            [
                "config.toml: `keys` should be a [keys] section; using its defaults",
                "config.toml: unknown key `tracker.run_routines`, ignored",
                "config.toml: unknown key `jira`, ignored",
                "config.toml: unknown key `scrolback`, ignored",
            ]
        );
    }

    #[test]
    fn crlf_and_a_byte_order_mark_are_read() {
        let loaded = loaded(b"\xef\xbb\xbfscrollback = 5\r\n[tracker]\r\nbrief_agents = false\r\n");
        assert_eq!(loaded.warnings, Vec::<String>::new());
        assert_eq!(loaded.config.scrollback, 5);
        assert!(!loaded.config.tracker.brief_agents);

        let text = default_text().replace('\n', "\r\n");
        assert_eq!(parse(text.as_bytes()), parse(default_text().as_bytes()));
    }

    #[test]
    fn creating_never_replaces_a_file() {
        let temp = Temp::with(b"scrollback = 5\n");
        create_default(&temp.0, &temp.0.join(FILE_NAME)).unwrap();
        assert_eq!(
            fs::read(temp.0.join(FILE_NAME)).unwrap(),
            b"scrollback = 5\n"
        );
        assert_eq!(temp.names(), [FILE_NAME]);
    }

    #[test]
    fn instances_starting_together_all_see_a_whole_file() {
        let temp = Temp::new();
        std::thread::scope(|scope| {
            let started: Vec<_> = (0..8).map(|_| scope.spawn(|| load(&temp.0))).collect();
            for one in started {
                assert_eq!(one.join().unwrap(), parse(default_text().as_bytes()));
            }
        });
        assert_eq!(temp.names(), [FILE_NAME]);
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_a_warning() {
        let temp = Temp::with(b"");
        let loaded = load(&temp.0.join(FILE_NAME).join("under a file"));
        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    }
}
