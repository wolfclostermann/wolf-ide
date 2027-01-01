//! Real git repos with a local remote, and a script in place of Claude that writes down how it was
//! started and then echoes what is typed. Everything is in a temporary folder.

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

use super::*;
use crate::config::Config;
use crate::git::tests::{Sandbox, run, text};
use crate::platform::shell;
use crate::session_hook;
use crate::ui;

const SCREEN: Rect = Rect::new(0, 0, 140, 30);
const WAIT: Duration = Duration::from_secs(90);

/// A project `Garden` with the repos `web` and `api`, and tasks in it.
struct Fixture(Sandbox);

impl Fixture {
    /// Tasks are `(folder, repos)`; each has its folder's name as its id and title.
    fn new(tasks: &[(&str, &[&str])]) -> Fixture {
        let sandbox = Sandbox::new();
        let f = Fixture(sandbox);
        for repo in ["web", "api"] {
            f.0.clone(repo);
        }
        let repos = ["web", "api"].map(|r| format!("  - {r}: {}\n", text(&f.0.repo(r))));
        f.write(
            "tracker/projects/garden/PROJECT.md",
            &format!("---\nid: p1\nrepos:\n{}---\n# Garden\n", repos.concat()),
        );
        for (task, repos) in tasks {
            f.task(task, task, repos);
        }
        f
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.0.join(path)
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn task(&self, folder: &str, id: &str, repos: &[&str]) {
        let repos: String = repos.iter().map(|r| format!("  - {r}\n")).collect();
        self.write(
            &format!("tracker/projects/garden/tasks/{folder}/TASK.md"),
            &format!("---\nid: {id}\nrepos:\n{repos}---\n# {folder}\n"),
        );
    }

    fn worktree(&self, path: &str) -> PathBuf {
        self.path("w/garden").join(path)
    }

    /// The command standing in for Claude: it writes its arguments, folder, terminal size and
    /// the variable to a new file in `starts`.
    fn stub(&self) -> Vec<String> {
        fs::create_dir_all(self.path("starts")).unwrap();
        let starts = self.path("starts");
        let var = brief::ENV.0;
        if cfg!(windows) {
            let starts = starts.display();
            // It reads what is typed itself: a cmd.exe started for that could outlive it.
            // Counted by folders made, as %RANDOM% is the same for all scripts of one second.
            let script = format!(
                "@echo off\r\nset N=0\r\n:next\r\nset /a N+=1 > nul\r\nset F={starts}\\%N%\r\n\
                 mkdir \"%F%\" 2> nul || goto next\r\n\
                 (echo args %*& echo env %{var}%& echo cwd %CD%& mode con) > \"%F%.tmp\"\r\n\
                 ren \"%F%.tmp\" *.txt\r\n:read\r\nset /p L=\r\nif \"%L%\"==\"exit 0\" exit 0\r\n\
                 if \"%L%\"==\"exit 1\" exit 1\r\ngoto read\r\n"
            );
            self.write("stub.cmd", &script);
            let script = self.path("stub.cmd").display().to_string();
            // `call` keeps cmd from taking the quotes off a path with a space.
            ["cmd.exe", "/d", "/c", "call", &script]
                .map(str::to_string)
                .into()
        } else {
            let starts = text(&starts);
            let script = format!(
                "F='{starts}'/$$\n(echo \"args $*\"; echo \"env ${var}\"; echo \"cwd $(pwd)\"; \
                 stty size) > \"$F.tmp\"\nmv \"$F.tmp\" \"$F.txt\"\nexec cat\n"
            );
            self.write("stub.sh", &script);
            vec!["/bin/sh".into(), text(&self.path("stub.sh"))]
        }
    }

    fn config(&self) -> Config {
        let mut config = Config {
            command: self.stub(),
            ..Config::default()
        };
        config.worktrees.root = self.path("w");
        config.tracker.dir = self.path("tracker");
        config.projects_root = self.path("repos");
        config
    }

    fn app(&self) -> App {
        self.app_with(self.config())
    }

    /// In COMMAND with the sidebar focused, once it lists the tracker. Its first workspace is an
    /// echoing program.
    fn app_with(&self, config: Config) -> App {
        // Claude's own folder is never looked at.
        crate::session::tests::PROJECTS.set(Some(self.path("claude")));
        let program = shell::echoing_program().join(" ");
        let mut app = App::new(
            &self.0.0,
            SCREEN,
            Launch::new_session(),
            Some(&program),
            config,
            Some(&self.path("data")),
        )
        .unwrap();
        // The tasks run the stub.
        app.command_override = None;
        app.watch_tracker(self.path("tracker"));
        draw(&mut app);
        until(&mut app, "the tracker", |app| {
            !app.sidebar.projects().is_empty()
        });
        app.mode = Mode::Command;
        app.focus_sidebar();
        app
    }

    /// What the stub wrote on each start, once there are `n`.
    fn starts(&self, n: usize) -> Vec<String> {
        let deadline = Instant::now() + WAIT;
        loop {
            let mut files: Vec<_> = fs::read_dir(self.path("starts"))
                .unwrap()
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|e| e == "txt"))
                .map(|e| (e.metadata().unwrap().modified().unwrap(), e.path()))
                .collect();
            if files.len() >= n {
                files.sort();
                return files
                    .iter()
                    .map(|(_, path)| String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned())
                    .collect();
            }
            // A `.tmp` left behind means that the stub couldn't rename it.
            assert!(
                Instant::now() < deadline,
                "{} of {n} starts: {:?}",
                files.len(),
                self.files("starts")
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn files(&self, dir: &str) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.path(dir)) else {
            return Vec::new();
        };
        let names = entries.flatten();
        names
            .map(|e| e.file_name().into_string().unwrap())
            .collect()
    }

    /// Checking out `repo` waits until [`Fixture::release`], and says that it does.
    fn hold(&self, repo: &str) {
        let filter = format!(
            "echo x > '{}'; until [ -e '{}' ]; do sleep 0.05; done; cat",
            text(&self.path("held")),
            text(&self.path("go"))
        );
        let repo = self.0.repo(repo);
        run(&repo, &["config", "filter.slow.smudge", &filter]);
        fs::create_dir_all(repo.join(".git/info")).unwrap();
        fs::write(repo.join(".git/info/attributes"), "* filter=slow\n").unwrap();
    }

    fn until_held(&self, app: &mut App) {
        until(app, "git to start", |_| self.path("held").exists());
    }

    fn release(&self) {
        fs::write(self.path("go"), "").unwrap();
    }
}

/// Tick as the event loop does until `done`.
fn until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done(app) {
        assert!(
            Instant::now() < deadline,
            "no {what}; notice {:?}",
            app.notice(Instant::now())
        );
        std::thread::sleep(Duration::from_millis(10));
        app.tick();
    }
}

fn opened(app: &mut App) {
    until(app, "end of the opening", |app| app.openings.is_empty());
}

fn draw(app: &mut App) -> String {
    let areas = app.areas(SCREEN);
    let now = SystemTime::now();
    app.layout_frame(&areas, now);
    let mut terminal = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).unwrap();
    terminal.draw(|f| ui::draw(f, app, &areas, now)).unwrap();
    let buf = terminal.backend().buffer();
    let row = |y| {
        (0..SCREEN.width)
            .map(|x| buf[(x, y)].symbol())
            .collect::<String>()
    };
    let rows: Vec<String> = (0..SCREEN.height).map(row).collect();
    rows.join("\n")
}

fn enter_at(app: &mut App, now: Instant) {
    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    app.handle_event_at(Event::Key(key), now);
}

/// Select the task and press `Enter`.
fn open(app: &mut App, id: &str) {
    app.mode = Mode::Command;
    app.focus_sidebar();
    app.sidebar.select_task(id);
    enter_at(app, Instant::now());
}

/// Every notice shown or waiting.
fn notices(app: &App) -> Vec<String> {
    notices_at(app, Instant::now())
}

fn notices_at(app: &App, mut now: Instant) -> Vec<String> {
    let mut all = Vec::new();
    while let Some(text) = app.notice(now) {
        all.push(text.to_string());
        now += crate::notice::LIFETIME;
    }
    all
}

fn finish(app: App) {
    for h in app.close() {
        h.join().unwrap();
    }
}

fn brief_path(start: &str) -> PathBuf {
    let args = start.lines().next().unwrap();
    let (_, rest) = args.split_once("--append-system-prompt-file ").unwrap();
    let end = rest.find(".brief.md").unwrap() + ".brief.md".len();
    PathBuf::from(rest[..end].trim_start_matches('"'))
}

fn same(a: &Path, b: &Path) -> bool {
    fs::canonicalize(a).unwrap() == fs::canonicalize(b).unwrap()
}

fn cwd(start: &str) -> PathBuf {
    let line = start.lines().find_map(|l| l.strip_prefix("cwd ")).unwrap();
    PathBuf::from(line.trim())
}

#[test]
fn enter_opens_a_task_in_its_worktrees_with_its_brief() {
    let f = Fixture::new(&[("sowing", &["web", "api"]), ("frost", &["api"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    assert_eq!(app.workspaces.len(), 1, "git isn't waited for");
    let drawn = draw(&mut app);
    assert!(
        drawn.contains("Opening \u{201c}sowing\u{201d}: "),
        "{drawn}"
    );
    assert!(drawn.contains("◌ sowing"), "{drawn}");
    // Once more doesn't start another.
    enter_at(&mut app, Instant::now());
    assert_eq!(app.openings.len(), 1);
    assert_eq!(notices(&app), ["Still opening \u{201c}sowing\u{201d}"]);
    opened(&mut app);

    assert_eq!((app.workspaces.len(), app.shown), (2, 1), "it is shown");
    assert!(!app.sidebar_focused());
    assert_eq!(app.shown().task(), Some("sowing"));
    let start = &f.starts(1)[0];
    assert!(same(&cwd(start), &f.worktree("sowing")), "{start}");
    assert!(start.contains("\nenv 1"), "{start}");
    assert_eq!(start.matches("--add-dir").count(), 3, "{start}");
    assert!(start.contains("--session-id"), "{start}");
    assert!(start.contains("--settings"), "{start}");
    // The size the pane is drawn at, from the start.
    let size = app.areas.main_term_size();
    for n in [size.rows, size.cols] {
        assert!(start.contains(&n.to_string()), "{size:?} {start}");
    }
    let brief = fs::read_to_string(brief_path(start)).unwrap();
    assert!(brief.contains("- Task: sowing"), "{brief}");
    assert!(brief.contains("on branch `wolf/sowing/sowing`"), "{brief}");
    assert!(brief.contains("- frost (uses api)"), "{brief}");
    for repo in ["web", "api"] {
        let file = f.worktree("sowing").join(repo).join("a.txt");
        assert_eq!(fs::read_to_string(file).unwrap(), "one");
    }
    assert_eq!(f.files("data/open").len(), 1);
    assert!(app.opening_text().is_none());

    // It is open: `Enter` shows it, whatever it is called now.
    app.show(0);
    f.task("sowing", "sowing", &["web"]);
    fs::rename(
        f.path("tracker/projects/garden/tasks/sowing"),
        f.path("tracker/projects/garden/tasks/renamed"),
    )
    .unwrap();
    until(&mut app, "the new folder", |app| {
        app.sidebar
            .task("sowing")
            .is_some_and(|(_, t)| t.slug == "renamed")
    });
    open(&mut app, "sowing");
    assert_eq!((app.workspaces.len(), app.shown), (2, 1));
    assert!(app.openings.is_empty());

    finish(app);
    assert_eq!(f.files("data/open"), [""; 0]);
    assert_eq!(f.files("data/sessions"), [""; 0]);
}

#[test]
fn a_task_opens_with_the_repos_that_have_a_worktree() {
    let f = Fixture::new(&[("sowing", &["gone", "web", "lost"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    assert_eq!(app.shown().task(), Some("sowing"));
    let start = &f.starts(1)[0];
    assert!(same(&cwd(start), &f.worktree("sowing/web")), "{start}");
    let brief = fs::read_to_string(brief_path(start)).unwrap();
    assert!(brief.contains("- gone: PROJECT.md gives no"), "{brief}");
    let notices = notices(&app);
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[0].starts_with("Opened \u{201c}sowing\u{201d} without gone: "));
    assert!(notices[1].contains("without lost: "));
    finish(app);
}

#[test]
fn a_task_without_any_worktree_is_not_opened() {
    let f = Fixture::new(&[("sowing", &["gone", "lost"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    assert_eq!(app.workspaces.len(), 1);
    assert!(app.sidebar_focused());
    let notices = notices(&app);
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[1].contains("\u{201c}sowing\u{201d} wasn't opened. No worktree for lost: "));
    assert_eq!(f.files("data/open"), [""; 0], "the lock is released");
    finish(app);
}

#[test]
fn a_task_without_repos_opens_at_once_in_its_tracker_folder() {
    let f = Fixture::new(&[("sowing", &[])]);
    let mut config = f.config();
    config.tracker.brief_agents = false;
    let mut app = f.app_with(config);
    open(&mut app, "sowing");
    assert_eq!(app.shown().task(), Some("sowing"));
    let start = &f.starts(1)[0];
    let folder = f.path("tracker/projects/garden/tasks/sowing");
    assert!(same(&cwd(start), &folder), "{start}");
    assert!(!start.contains("--append-system-prompt-file"), "{start}");
    assert!(start.contains("\nenv 1"), "{start}");
    finish(app);
}

#[test]
fn a_task_open_in_another_instance_needs_a_second_enter() {
    let f = Fixture::new(&[("sowing", &[])]);
    let mut app = f.app();
    let other = TaskLock::take(&f.path("data/open"), "sowing", Uuid::new_v4()).unwrap();
    app.sidebar.select_task("sowing");
    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    enter_at(&mut app, t0);
    assert!(app.notice(t0).unwrap().contains("is open in another wi"));
    // A held key isn't an answer, nor is one long after.
    for ms in (400..2000).step_by(400) {
        enter_at(&mut app, at(ms));
    }
    enter_at(&mut app, at(20_000));
    assert_eq!(app.workspaces.len(), 1);
    assert!(app.notice(at(20_000)).unwrap().contains("in another wi"));
    assert_eq!(f.files("data/open").len(), 1, "ours is let go meanwhile");
    enter_at(&mut app, at(21_000));
    assert_eq!(app.notice(at(21_000)), None, "it has its answer");
    assert_eq!(app.shown().task(), Some("sowing"));
    assert_eq!(f.files("data/open").len(), 2);
    drop(other);
    finish(app);
    assert_eq!(f.files("data/open"), [""; 0]);
}

/// However long the key takes to repeat, where the terminal reports it being let go.
#[test]
fn a_held_enter_does_not_answer_the_warning() {
    let f = Fixture::new(&[("sowing", &[])]);
    let mut app = f.app();
    let _other = TaskLock::take(&f.path("data/open"), "sowing", Uuid::new_v4()).unwrap();
    app.sidebar.select_task("sowing");
    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    let release = |app: &mut App, now| {
        let (code, none) = (KeyCode::Enter, KeyModifiers::NONE);
        let key = KeyEvent::new_with_kind(code, none, KeyEventKind::Release);
        app.handle_event_at(Event::Key(key), now);
    };
    release(&mut app, t0);
    for ms in [0, 1000, 1600, 2200] {
        enter_at(&mut app, at(ms));
    }
    assert_eq!(app.workspaces.len(), 1);
    release(&mut app, at(2300));
    enter_at(&mut app, at(2800));
    assert_eq!(app.shown().task(), Some("sowing"));
    finish(app);
}

#[test]
fn what_cannot_be_written_is_said_and_only_the_brief_stops_it() {
    let f = Fixture::new(&[("sowing", &[])]);
    let mut app = f.app();
    // The data folder can't be made.
    f.write("a file", "");
    app.data = Some(f.path("a file"));
    app.sidebar.select_task("sowing");
    let t0 = Instant::now();
    let later = t0 + Duration::from_secs(1);
    enter_at(&mut app, t0);
    let warning = app.notice(t0).unwrap();
    assert!(warning.contains("may be open in another wi"), "{warning}");
    enter_at(&mut app, later);
    assert_eq!(app.workspaces.len(), 1);
    let why = app.notice(later).unwrap();
    assert!(why.contains("its brief can't be written"), "{why}");

    app.config.tracker.brief_agents = false;
    enter_at(&mut app, later);
    let later = later + Duration::from_secs(1);
    enter_at(&mut app, later);
    assert_eq!(app.shown().task(), Some("sowing"));
    let all = notices_at(&app, later);
    assert!(
        all.iter().any(|n| n.starts_with("Can't follow /clear")),
        "{all:?}"
    );
    finish(app);
}

/// Have the shown task's program fail, and wait for that to be noticed.
fn exit(app: &mut App) {
    app.shown().term().write(shell::fail_echoing_program());
    until(app, "exit", |app| {
        app.shown().term().status() == Status::Exited
    });
}

#[test]
fn enter_on_a_task_whose_claude_has_exited_starts_it_again() {
    let f = Fixture::new(&[("sowing", &["web"]), ("frost", &[])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    let first = app.shown().launch().session_id;
    open(&mut app, "frost");
    app.show(1);
    exit(&mut app);

    // Claude never wrote a transcript, so there is nothing to resume.
    open(&mut app, "sowing");
    assert_eq!(app.workspaces.len(), 3);
    opened(&mut app);
    assert_eq!((app.workspaces.len(), app.shown), (3, 1), "in its place");
    assert_ne!(app.shown().term().status(), Status::Exited);
    let second = app.shown().launch().clone();
    assert!(second.session_id != first && !second.resume);
    f.starts(3);
    assert_eq!(f.files("data/open").len(), 2, "still locked");

    // With one it is resumed, also after a `/clear` that wasn't polled yet.
    let cleared = Uuid::new_v4();
    f.write(&format!("claude/x/{cleared}.jsonl"), "{}");
    let key = brief_path(
        f.starts(3)
            .iter()
            .find(|s| s.contains(&second.session_id.to_string()))
            .unwrap(),
    );
    let report = PathBuf::from(key.to_str().unwrap().replace(".brief.md", ".json"));
    exit(&mut app);
    let input = format!(r#"{{"session_id":"{cleared}"}}"#);
    session_hook::record(input.as_bytes(), &report).unwrap();
    open(&mut app, "sowing");
    opened(&mut app);
    let third = app.shown().launch().clone();
    assert_eq!((third.session_id, third.resume), (cleared, true));
    let starts = f.starts(4);
    assert!(
        starts
            .iter()
            .any(|s| s.contains(&format!("--resume {cleared}"))),
        "{starts:?}"
    );

    // It ends without having reported a session: resuming doesn't work, so not again.
    exit(&mut app);
    open(&mut app, "sowing");
    opened(&mut app);
    assert!(!app.shown().launch().resume);
    f.starts(5);
    finish(app);
    assert_eq!(f.files("data/open"), [""; 0]);
}

#[test]
fn two_tasks_on_one_repo_open_at_once() {
    let f = Fixture::new(&[("sowing", &["web"]), ("frost", &["web", "api"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    open(&mut app, "frost");
    assert_eq!(app.openings.len(), 2);
    assert!(app.opening_text().unwrap().contains("2 tasks"));
    opened(&mut app);
    assert_eq!(app.workspaces.len(), 3, "{:?}", notices(&app));
    let starts = f.starts(2);
    for path in ["sowing/web", "frost"] {
        assert!(starts.iter().any(|s| same(&cwd(s), &f.worktree(path))));
    }
    let branch = |path| run(&f.worktree(path), &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(branch("sowing/web"), "wolf/sowing/sowing");
    assert_eq!(branch("frost/web"), "wolf/frost/frost");
    finish(app);
}

#[test]
fn quitting_during_a_checkout_does_not_wait_for_it() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    f.hold("web");
    let mut app = f.app();
    open(&mut app, "sowing");
    f.until_held(&mut app);
    let start = Instant::now();
    finish(app);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(f.files("data/open"), [""; 0]);
    f.release();

    // The checkout goes on, and the next wi uses it.
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    assert_eq!(app.shown().task(), Some("sowing"), "{:?}", notices(&app));
    let file = f.worktree("sowing/web/a.txt");
    assert_eq!(fs::read_to_string(file).unwrap(), "one");
    finish(app);
}

#[test]
fn a_task_that_goes_or_moves_while_it_is_opened() {
    let f = Fixture::new(&[("sowing", &["web"]), ("frost", &["web"])]);
    f.hold("web");
    let mut app = f.app();
    open(&mut app, "sowing");
    f.until_held(&mut app);
    open(&mut app, "frost");
    let folder = |name: &str| f.path("tracker/projects/garden/tasks").join(name);
    // Unlike the tracker, which hasn't looked again yet, this is noticed at once.
    fs::remove_dir_all(folder("frost")).unwrap();
    fs::rename(folder("sowing"), folder("reaping")).unwrap();
    f.release();
    opened(&mut app);
    assert_eq!(app.workspaces.len(), 2);
    assert_eq!(app.shown().task(), Some("sowing"));
    let start = &f.starts(1)[0];
    assert!(same(&cwd(start), &f.worktree("sowing/web")), "{start}");
    let brief = fs::read_to_string(brief_path(start)).unwrap();
    assert!(brief.contains("reaping"), "{brief}");
    let all = notices(&app);
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(all[0].contains("\u{201c}frost\u{201d} wasn't opened: it is no longer in the tracker"));
    assert!(all[0].contains("Its worktrees are in"));
    assert_eq!(f.files("data/open").len(), 1);
    finish(app);
}

#[test]
fn what_is_typed_meanwhile_stays_in_its_pane() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    f.hold("web");
    let mut app = f.app();
    open(&mut app, "sowing");
    f.until_held(&mut app);
    app.mode = Mode::Insert;
    f.release();
    opened(&mut app);
    assert_eq!((app.workspaces.len(), app.shown), (2, 0));
    assert_eq!(
        notices(&app),
        ["Opened \u{201c}sowing\u{201d} in the background, as number 2"]
    );
    assert_ne!(app.workspaces[1].term().status(), Status::Exited);
    finish(app);
}

/// The panes beside an exited Claude stay when it is started again, running, and the new one starts
/// at the size it gets beside them.
#[test]
fn starting_claude_again_keeps_the_panes_beside_it() {
    use crate::app::Content;
    use crate::term::Term;
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut app = f.app();
    app.config.layout.min_pane_width = 10;
    app.config.layout.min_pane_height = 5;
    open(&mut app, "sowing");
    opened(&mut app);
    let cwd = std::env::current_dir().unwrap();
    let areas = app.areas;
    let shell = |size| {
        let program = shell::echoing_program();
        Ok(Content::Term(Term::spawn(&cwd, &program, &[], size, 100)?))
    };
    let pane = app
        .shown_mut()
        .open_pane("shell", &cwd, &areas, shell)
        .unwrap();
    draw(&mut app);
    exit(&mut app);

    open(&mut app, "sowing");
    opened(&mut app);
    let shown = app.shown();
    assert_ne!(shown.term().status(), Status::Exited);
    assert_eq!(shown.panes().len(), 2);
    assert_eq!(shown.focused_pane().id(), shown.panes()[0].id());
    let kept = shown.pane(pane).unwrap().term().unwrap();
    kept.write(b"still-here\r".to_vec());
    until(&mut app, "the shell", |app| {
        let kept = app.shown().pane(pane).unwrap().term().unwrap();
        kept.parser().screen().contents().contains("still-here")
    });
    draw(&mut app);
    assert_eq!(app.shown().term().resized().0, 0, "the right size at once");

    // Typing in the shell meanwhile goes on there.
    exit(&mut app);
    open(&mut app, "sowing");
    app.sidebar_focused = false;
    app.shown_mut().focus_pane(pane);
    app.mode = Mode::Insert;
    opened(&mut app);
    assert_ne!(app.shown().term().status(), Status::Exited);
    assert_eq!(app.shown().focused_pane().id(), pane);
    draw(&mut app);
    assert_eq!(app.shown().term().resized().0, 0);
    finish(app);
}

/// Without the variable that Claude is given for a task. Hidden, it outlasts a Claude that failed.
#[test]
fn a_shell_of_a_task_starts_in_its_worktree_and_stays_with_the_task() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut config = f.config();
    config.shell = f.stub();
    let mut app = f.app_with(config);
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    press(&mut app, '!');
    assert_eq!((app.shown().panes().len(), app.mode), (2, Mode::Insert));
    let start = &f.starts(2)[1];
    assert!(same(&cwd(start), &f.worktree("sowing/web")), "{start}");
    assert!(!start.contains("env 1"), "{start}");
    let shell = app.shown().focused_pane().id();
    app.mode = Mode::Command;
    press(&mut app, 'x');
    exit(&mut app);

    open(&mut app, "sowing");
    opened(&mut app);
    let shown = app.shown();
    assert_ne!(shown.term().status(), Status::Exited);
    assert_eq!((shown.panes().len(), shown.hidden_panes().len()), (1, 1));
    app.focus_sidebar();
    press(&mut app, 'j');
    assert_eq!(app.sidebar.selected_row().unwrap().pane, Some(shell));
    enter_at(&mut app, Instant::now());
    let kept = app.shown().focused_pane();
    assert_eq!((kept.id(), app.shown().panes()[1].id()), (shell, shell));
    kept.write(b"still-here\r".to_vec());
    until(&mut app, "the shell", |app| {
        let term = app.shown().focused_pane().term().unwrap();
        term.parser().screen().contents().contains("still-here")
    });
    finish(app);
}

/// Press `X` on the selected or focused session, and again as an answer.
fn end_twice(app: &mut App) {
    let key = Event::Key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
    let now = Instant::now();
    app.handle_event_at(key.clone(), now);
    app.handle_event_at(key, now + REPEAT);
}

/// Closing the last session, a task's: its lock goes, and it can be opened again at once.
#[test]
fn a_closed_task_lets_its_lock_go_and_opens_again() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut app = f.app();
    app.close_workspace(app.shown().id());
    assert!(app.current().is_none());
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    assert_eq!(app.shown().task(), Some("sowing"));
    assert!(!app.sidebar_focused(), "it is shown and focused");
    assert_eq!(f.files("data/open").len(), 1);

    end_twice(&mut app);
    assert!(app.current().is_none() && app.sidebar_focused());
    assert!(app.preview().is_some(), "it is still selected");
    // At once, so while the old Claude may still be ending.
    enter_at(&mut app, Instant::now());
    opened(&mut app);
    f.starts(2);
    let row = app.sidebar.selected_row().unwrap();
    assert_eq!(row.workspace, Some(app.shown().id()));
    assert_eq!(f.files("data/open").len(), 1);
    let warned = notices(&app).iter().any(|n| n.contains("another wi"));
    assert!(!warned, "{:?}", notices(&app));

    end_twice(&mut app);
    until(&mut app, "the lock to go", |app| app.closing.is_empty());
    assert_eq!(f.files("data/open"), [""; 0]);
    finish(app);
}

/// Ending its Claude can take longer than a lock is tried for: the lock is this instance's still.
#[test]
fn a_task_opens_again_while_its_old_claude_is_slow_to_go() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut app = f.app();
    app.close_workspace(app.shown().id());
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    // Keep the lock, as the thread ending that Claude does until it is gone.
    let lock = app.shown_mut().lock_mut().take();
    assert!(lock.is_some());
    end_twice(&mut app);
    enter_at(&mut app, Instant::now());
    let warnings = notices(&app);
    assert!(
        !warnings.iter().any(|n| n.contains("another wi")),
        "{warnings:?}"
    );
    opened(&mut app);
    f.starts(2);
    // The old one going takes nothing from the new.
    drop(lock);
    assert_eq!(f.files("data/open").len(), 1);
    finish(app);
}

/// A task that is ready while a file is being read over the empty main area.
#[test]
fn a_task_opened_behind_the_viewer_is_there_afterwards() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    f.hold("web");
    let mut app = f.app();
    app.close_workspace(app.shown().id());
    open(&mut app, "sowing");
    f.until_held(&mut app);
    let key = |app: &mut App, c| {
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )));
    };
    key(&mut app, 'x');
    let warning = "Still opening \u{201c}sowing\u{201d}";
    assert_eq!(app.notice(Instant::now()), Some(warning));
    key(&mut app, 'v');
    f.release();
    opened(&mut app);
    assert!(app.viewer().is_some());
    let background = "Opened \u{201c}sowing\u{201d} in the background, as number 1";
    let all = notices(&app);
    assert!(all.iter().any(|n| n == background), "{all:?}");
    app.held.let_go();
    key(&mut app, 'v');
    assert!(app.sidebar_focused());
    assert!(draw(&mut app).contains(" orchestrator "));
    finish(app);
}

/// The new Claude is to have the old one's place and lock.
#[test]
fn a_task_being_started_again_is_neither_hidden_nor_closed() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    exit(&mut app);
    open(&mut app, "sowing");
    if !app.openings.is_empty() {
        for c in ['x', 'X'] {
            app.notices = Default::default();
            press(&mut app, c);
            let warning = "Still opening \u{201c}sowing\u{201d}";
            assert_eq!(app.notice(Instant::now()), Some(warning));
        }
    }
    opened(&mut app);
    assert_eq!((app.workspaces.len(), app.hidden.len()), (2, 0));
    assert_eq!(f.files("data/open").len(), 1);
    finish(app);
}

/// `/exit` ends the session as `X` does, hidden or not: the lock goes, and `Enter` starts afresh.
#[test]
fn a_task_whose_claude_was_told_to_end_is_not_open_any_more() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut app = f.app();
    for (n, hidden) in [(1, false), (2, true)] {
        open(&mut app, "sowing");
        opened(&mut app);
        f.starts(n);
        let id = app.shown().id();
        let launch = app.shown().launch().clone();
        assert!(!launch.resume, "a new conversation");
        // There is something to resume.
        f.write(&format!("claude/x/{}.jsonl", launch.session_id), "{}");
        if hidden {
            press(&mut app, 'x');
        }
        let program = app.session(id).unwrap().term();
        program.write(shell::end_echoing_program());
        until(&mut app, "its end", |app| app.session(id).is_none());
        until(&mut app, "the reapers", |app| app.closing.is_empty());
        assert_eq!(f.files("data/open"), [""; 0]);
        assert_eq!((app.workspaces.len(), app.hidden.len()), (1, 0));
        let ended = "Claude in \u{201c}sowing\u{201d} has ended";
        let all = notices(&app);
        assert!(all.iter().any(|n| n == ended), "{all:?}");
    }
    finish(app);
}

/// An editor may hold text that isn't saved, so the session waits for it, and `Enter` starts Claude
/// again meanwhile, in a new conversation, with the editor as it was.
#[test]
fn an_editor_keeps_the_session_of_a_claude_told_to_end() {
    let f = Fixture::new(&[("sowing", &[])]);
    let mut config = f.config();
    config.editor = shell::stand_in_editor();
    let mut app = f.app_with(config);
    let file = f.path("tracker/projects/garden/tasks/sowing/TASK.md");
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    press(&mut app, 'e');
    let first = app.shown().id();
    let editor = app.shown().editor_of(&file).expect("an editor");
    app.mode = Mode::Command;
    app.shown_mut().focus_orchestrator();
    press(&mut app, 'x');
    assert_eq!(app.hidden.len(), 1);

    let session = app.session(first).unwrap();
    let conversation = session.launch().session_id;
    f.write(&format!("claude/x/{conversation}.jsonl"), "{}");
    session.term().write(shell::end_echoing_program());
    until(&mut app, "its exit", |app| {
        app.session(first).unwrap().term().exit_code() == Some(0)
    });
    app.tick();
    assert!(app.session(first).is_some());
    let waits =
        "Claude in \u{201c}sowing\u{201d} has ended: the session ends when its editor is closed";
    let all = notices(&app);
    assert_eq!(all.iter().filter(|n| *n == waits).count(), 1, "{all:?}");
    assert_eq!(f.files("data/open").len(), 1, "still locked");

    // `Enter`, from where it is hidden.
    press(&mut app, '?');
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(2);
    let next = app.shown();
    assert_ne!(next.id(), first);
    assert_eq!(
        (next.editor_of(&file), next.pane_count()),
        (Some(editor), 2)
    );
    assert!(!next.launch().resume && next.launch().session_id != conversation);
    assert!(app.session(first).is_none() && app.hidden.is_empty());

    // Told to end again, and this time the editor is closed.
    let second = next.id();
    app.shown().term().write(shell::end_echoing_program());
    until(&mut app, "its exit", |app| {
        app.session(second).unwrap().term().exit_code() == Some(0)
    });
    app.tick();
    assert!(app.session(second).is_some());
    let term = app.shown().pane(editor).unwrap().term().unwrap();
    term.write(shell::end_echoing_program());
    until(&mut app, "its end", |app| app.session(second).is_none());
    until(&mut app, "the reapers", |app| app.closing.is_empty());
    assert_eq!(f.files("data/open"), [""; 0]);
    finish(app);
}

/// Its place is the next Claude's, even if it turns out that it ended on purpose.
#[test]
fn a_session_being_started_again_is_not_taken_away() {
    // Two, so that the program isn't in the folder removed below.
    let f = Fixture::new(&[("sowing", &["web", "api"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    let id = app.shown().id();
    fs::remove_dir_all(f.worktree("sowing/web")).unwrap();
    run(&f.0.repo("web"), &["worktree", "prune"]);
    f.hold("web");
    app.open_task(Some(id), Instant::now());
    f.until_held(&mut app);
    app.shown().term().write(shell::end_echoing_program());
    until(&mut app, "its exit", |app| {
        app.session(id).unwrap().term().exit_code() == Some(0)
    });
    app.tick();
    assert!(app.session(id).is_some());
    f.release();
    opened(&mut app);
    assert!(app.session(id).is_none());
    assert_eq!(app.workspaces.len(), 2);
    assert_ne!(app.shown().term().status(), Status::Exited);
    assert_eq!(f.files("data/open").len(), 1);
    finish(app);
}

fn press(app: &mut App, c: char) {
    let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    app.handle_event(Event::Key(key));
}

/// The Claude of a hidden task runs on, with its lock, and `Enter` starts no second one.
#[test]
fn enter_on_a_hidden_task_brings_the_same_claude_back() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    let id = app.shown().id();
    let session = app.shown().launch().session_id;
    press(&mut app, 'x');
    assert_eq!((app.workspaces.len(), app.hidden.len()), (1, 1));
    app.tick();
    assert_eq!(f.files("data/open").len(), 1, "still locked");
    let other = TaskLock::take(&f.path("data/open"), "sowing", Uuid::new_v4()).unwrap();
    assert!(other.elsewhere().unwrap(), "another wi sees it is open");
    drop(other);

    open(&mut app, "sowing");
    assert!(app.openings.is_empty() && app.hidden.is_empty());
    assert_eq!((app.shown().id(), app.shown), (id, 1));
    assert_eq!(app.shown().launch().session_id, session);
    assert_ne!(app.shown().term().status(), Status::Exited);
    assert_eq!(f.starts(1).len(), 1);
    finish(app);
    assert_eq!(f.files("data/open"), [""; 0]);
}

/// A crash and then `x`, or the other way round: `Enter` resumes the conversation. After `X` it
/// starts a new one.
#[test]
fn enter_resumes_a_hidden_task_whose_claude_has_exited() {
    let f = Fixture::new(&[("sowing", &["web"])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    let session = app.shown().launch().session_id;
    f.write(&format!("claude/x/{session}.jsonl"), "{}");
    for hidden_first in [true, false] {
        let old = app.shown().id();
        if hidden_first {
            press(&mut app, 'x');
            let program = app.session(old).unwrap().term();
            program.write(shell::fail_echoing_program());
            until(&mut app, "exit", |app| {
                app.session(old).unwrap().term().status() == Status::Exited
            });
        } else {
            exit(&mut app);
            press(&mut app, 'x');
        }
        assert_eq!(app.hidden.len(), 1);
        assert!(draw(&mut app).contains("× sowing ◁"));
        assert_eq!(f.files("data/open").len(), 1, "still locked");

        open(&mut app, "sowing");
        if !app.openings.is_empty() {
            assert_eq!(app.hidden.len(), 1, "until it starts");
            open(&mut app, "sowing");
            assert_eq!(app.openings.len(), 1, "not twice");
        }
        opened(&mut app);
        assert!(app.hidden.is_empty());
        assert_eq!((app.workspaces.len(), app.shown), (2, 1));
        assert_ne!(app.shown().id(), old);
        let launch = app.shown().launch();
        let resumed = launch.resume && launch.session_id == session;
        // The second one was resuming and never reported: then it isn't tried again.
        assert_eq!(resumed, hidden_first);
        assert_eq!(f.files("data/open").len(), 1);
        f.starts(if hidden_first { 2 } else { 3 });
    }

    exit(&mut app);
    press(&mut app, 'X');
    assert!(app.hidden.is_empty() && app.workspaces.len() == 1);
    open(&mut app, "sowing");
    opened(&mut app);
    assert!(!app.shown().launch().resume, "a new conversation");
    f.starts(4);
    finish(app);
    assert_eq!(f.files("data/open"), [""; 0]);
}

/// The one started again comes back behind what the user is typing, with the last number.
#[test]
fn a_hidden_task_started_again_while_typing_comes_back_in_the_background() {
    let f = Fixture::new(&[("sowing", &["web"]), ("frost", &[])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    opened(&mut app);
    f.starts(1);
    exit(&mut app);
    press(&mut app, 'x');
    open(&mut app, "frost");
    f.starts(2);
    // Held up, so that typing comes first.
    fs::remove_dir_all(f.worktree("sowing/web")).unwrap();
    run(&f.0.repo("web"), &["worktree", "prune"]);
    f.hold("web");
    open(&mut app, "sowing");
    f.until_held(&mut app);
    app.mode = Mode::Insert;
    f.release();
    opened(&mut app);
    assert_eq!((app.workspaces.len(), app.shown), (3, 1));
    assert!(app.hidden.is_empty());
    let background = "Opened \u{201c}sowing\u{201d} in the background, as number 3";
    let all = notices(&app);
    assert!(all.iter().any(|n| n == background), "{all:?}");
    assert_ne!(app.workspaces[2].term().status(), Status::Exited);
    assert_eq!(f.files("data/open").len(), 2);
    finish(app);
}

/// A hidden session may have gone over to it with `/resume`.
#[test]
fn a_session_that_a_hidden_one_is_in_is_not_resumed() {
    let f = Fixture::new(&[("sowing", &[]), ("frost", &[])]);
    let mut app = f.app();
    open(&mut app, "sowing");
    let sowing = app.shown().id();
    let session = app.shown().launch().session_id;
    f.write(&format!("claude/x/{session}.jsonl"), "{}");
    open(&mut app, "frost");
    f.starts(2);
    // As Claude reports it.
    let pane = Uuid::new_v4();
    let dir = f.path("reports");
    let file = session_hook::SessionFile::create(&dir, pane, Path::new("wi")).unwrap();
    let input = format!(r#"{{"session_id":"{session}"}}"#);
    session_hook::record(input.as_bytes(), &dir.join(format!("{pane}.json"))).unwrap();
    app.shown_mut().set_session_file(file);
    press(&mut app, 'x');
    until(&mut app, "the report", |app| {
        app.hidden[0].launch().session_id == session
    });
    app.show(1);
    assert_eq!(app.shown().id(), sowing);
    exit(&mut app);
    open(&mut app, "sowing");
    opened(&mut app);
    let launch = app.shown().launch();
    assert!(!launch.resume && launch.session_id != session);
    finish(app);
}
