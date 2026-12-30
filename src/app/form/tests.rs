use std::fs;
use std::time::{Duration, Instant, SystemTime};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::Rect;
use uuid::Uuid;

use super::*;
use crate::config::Config;
use crate::form::Field;
use crate::input::BareModifiers;
use crate::platform::shell;
use crate::session::Launch;
use crate::term::Status;
use crate::ui;
use ratatui::text::Span;

const WIDE: Rect = Rect::new(0, 0, 130, 32);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("wi-test-form-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// An app whose tracker and projects folder are inside `temp`.
fn app(temp: &Temp) -> App {
    let config = Config {
        projects_root: temp.0.join("code"),
        ..Config::default()
    };
    let cwd = std::env::current_dir().unwrap();
    let program = shell::echoing_program().join(" ");
    let mut app = App::new(
        &cwd,
        WIDE,
        Launch::new_session(),
        Some(&program),
        config,
        None,
    )
    .unwrap();
    app.watch_tracker(temp.0.join("tracker"));
    draw(&mut app, WIDE);
    app
}

/// An app in COMMAND with the project `Pond` listed and selected.
fn app_with_pond(temp: &Temp) -> App {
    temp.write(
        "tracker/projects/pond/PROJECT.md",
        "---\nid: p1\nrepos:\n  - api: ~/code/api\n  - web: ~/code/web\n---\n# Pond\n",
    );
    let mut app = app(temp);
    wait(&mut app, |app| !app.sidebar.projects().is_empty());
    app.mode = Mode::Command;
    app.focus_sidebar();
    app.sidebar.first();
    app
}

fn finish(app: App) {
    for h in app.close() {
        h.join().unwrap();
    }
}

/// Tick as the event loop does until `done`.
fn wait(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
        app.tick();
    }
}

fn draw(app: &mut App, screen: Rect) -> Terminal<TestBackend> {
    let areas = app.areas(screen);
    let now = SystemTime::now();
    app.layout_frame(&areas, now);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|f| ui::draw(f, app, &areas, now)).unwrap();
    terminal
}

fn text(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let lines = (0..buf.area.height).map(|y| {
        let mut line = String::new();
        let mut x = 0;
        while x < buf.area.width {
            let symbol = buf[(x, y)].symbol();
            line.push_str(symbol);
            // A wide character's second cell holds nothing of its own.
            x += Span::raw(symbol).width().max(1) as u16;
        }
        line.trim_end().to_string()
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_event(Event::Key(KeyEvent::new(code, modifiers)));
}

fn key(app: &mut App, code: KeyCode) {
    press(app, code, KeyModifiers::NONE);
}

fn typed(app: &mut App, chars: &str) {
    for c in chars.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn new_form(app: &mut App) {
    press(app, KeyCode::Char('N'), KeyModifiers::SHIFT);
    assert!(app.form().is_some(), "no form");
}

fn submit(app: &mut App) {
    press(app, KeyCode::Char('s'), KeyModifiers::CONTROL);
}

fn pane(app: &App) -> String {
    app.shown().term().parser().screen().contents()
}

#[test]
fn every_key_paste_and_click_goes_to_the_form_and_none_to_the_pane() {
    let temp = Temp::new();
    let mut app = app_with_pond(&temp);
    app.set_bare_modifiers(BareModifiers::Reported, Instant::now());
    // The pane shows what reaches the program. Not every one prints something at its start.
    app.shown().term().write(b"reached".to_vec());
    wait(&mut app, |app| pane(app).contains("reached"));
    std::thread::sleep(Duration::from_millis(500));
    let before = pane(&app);
    new_form(&mut app);
    let opened = app.frame_key();

    typed(&mut app, "qi123marker");
    press(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.handle_event(Event::Paste("pasted-marker ".into()));
    for kind in [
        KeyEventKind::Press,
        KeyEventKind::Release,
        KeyEventKind::Press,
        KeyEventKind::Release,
    ] {
        let code = KeyCode::Modifier(ModifierKeyCode::LeftControl);
        let tap = KeyEvent::new_with_kind(code, KeyModifiers::CONTROL, kind);
        app.handle_event(Event::Key(tap));
    }
    for (kind, column) in [
        (MouseEventKind::Down(MouseButton::Left), 0),
        (MouseEventKind::Drag(MouseButton::Left), 5),
        (MouseEventKind::Up(MouseButton::Left), 5),
        (MouseEventKind::Down(MouseButton::Left), 128),
        (MouseEventKind::ScrollUp, 30),
    ] {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column,
            row: 20,
            modifiers: KeyModifiers::NONE,
        }));
    }
    assert_eq!(app.mode, Mode::Command);
    assert!(app.shown().selection().is_none());
    assert_eq!(app.sidebar.selected_row().unwrap().title, "Pond");
    let name = app.form().unwrap().name.text();
    // Ctrl-a went to the start of the line.
    assert_eq!(name, "pasted-marker qi123marker");
    assert_ne!(app.frame_key().form, opened.form, "typing redraws");

    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(pane(&app), before, "something reached the program");

    key(&mut app, KeyCode::Esc);
    assert!(app.form().is_some(), "asks first");
    assert!(text(&draw(&mut app, WIDE)).contains("Esc again to discard"));
    key(&mut app, KeyCode::Esc);
    assert!(app.form().is_none());
    assert_eq!(app.mode, Mode::Command);
    assert_eq!(app.frame_key().form, None);
    assert!(
        !temp
            .0
            .join("tracker")
            .join("projects")
            .join("pond")
            .join("tasks")
            .exists()
    );
    finish(app);
}

#[test]
fn n_in_insert_is_typed_and_the_hints_name_it() {
    let temp = Temp::new();
    let mut app = app(&temp);
    press(&mut app, KeyCode::Char('N'), KeyModifiers::SHIFT);
    assert!(app.form().is_none());
    app.mode = Mode::Command;
    for focus_sidebar in [false, true] {
        if focus_sidebar {
            app.focus_sidebar();
        }
        let screen = Rect::new(0, 0, 80, 24);
        let shown = text(&draw(&mut app, screen));
        let status = shown.lines().last().unwrap();
        for hint in ["q quit", "x close", "N new", "insert"] {
            assert!(status.contains(hint), "{status}");
        }
    }
    finish(app);
}

#[test]
fn a_task_in_an_existing_project_is_saved_selected_and_previewed() {
    let temp = Temp::new();
    let mut app = app_with_pond(&temp);
    // Folded: the new task has to unfold it.
    app.sidebar.toggle_fold();
    new_form(&mut app);
    assert_eq!(app.form().unwrap().focus(), Field::Name);
    typed(&mut app, "Dig it");
    key(&mut app, KeyCode::Tab);
    app.handle_event(Event::Paste("Deep.\r\nWide.".into()));
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char(' '));
    submit(&mut app);
    wait(&mut app, |app| app.form().is_none());

    let row = app.sidebar.selected_row().unwrap();
    assert_eq!((row.kind, row.title.as_str()), (Kind::Task, "Dig it"));
    assert!(app.sidebar_focused());
    let (_, task) = app.preview().expect("previewed");
    assert_eq!(task.doc.summary, "Deep.\nWide.");
    assert_eq!(task.doc.repos[0].name, "web");
    assert_eq!(task.doc.repos.len(), 1);
    assert!(app.shown().term().status() != Status::Exited);
    assert!(app.notice(Instant::now()).unwrap().contains("Dig it"));
    // With a task selected the form starts on its project.
    new_form(&mut app);
    assert_eq!(app.form().unwrap().project.text(), "Pond");
    finish(app);
}

#[test]
fn a_task_of_a_project_with_one_repo_lists_it_without_picking() {
    let temp = Temp::new();
    temp.write(
        "tracker/projects/marsh/PROJECT.md",
        "---\nid: m1\nrepos:\n  - tool: ~/code/tool\n---\n# Marsh\n",
    );
    let mut app = app(&temp);
    wait(&mut app, |app| !app.sidebar.projects().is_empty());
    app.mode = Mode::Command;
    app.focus_sidebar();
    app.sidebar.first();
    new_form(&mut app);
    typed(&mut app, "Drain");
    submit(&mut app);
    wait(&mut app, |app| app.form().is_none());

    let (_, task) = app.preview().expect("previewed");
    assert_eq!(task.doc.repos.len(), 1);
    assert_eq!(task.doc.repos[0].name, "tool");
    finish(app);
}

#[test]
fn a_new_project_is_made_with_the_repos_found() {
    let temp = Temp::new();
    fs::create_dir_all(temp.0.join("code").join("group").join("tool").join(".git")).unwrap();
    let mut app = app(&temp);
    app.mode = Mode::Command;
    new_form(&mut app);
    typed(&mut app, "Moor");
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "Drain");
    wait(&mut app, |app| {
        app.form().unwrap().scanning() == crate::form::Scanning::Done
    });
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.form().unwrap().focus(), Field::Repos);
    key(&mut app, KeyCode::Char(' '));
    assert!(
        !temp.0.join("tracker").exists(),
        "made before anything was saved"
    );
    submit(&mut app);
    wait(&mut app, |app| app.form().is_none());

    let (project, task) = app.preview().expect("previewed");
    assert_eq!(project.doc.title, "Moor");
    assert_eq!(project.doc.repos[0].name, "tool");
    let path = project.doc.repos[0].path.as_deref().unwrap();
    assert!(path.ends_with("tool"), "{path}");
    assert_eq!(task.doc.title, "Drain");
    assert_eq!(task.doc.repos[0].name, "tool");
    finish(app);
}

#[test]
fn a_typed_path_is_checked_and_added() {
    let temp = Temp::new();
    fs::create_dir_all(temp.0.join("code")).unwrap();
    fs::create_dir_all(temp.0.join("far").join("gadget").join(".git")).unwrap();
    let mut app = app(&temp);
    app.mode = Mode::Command;
    new_form(&mut app);
    typed(&mut app, "Moor");
    for _ in 0..3 {
        key(&mut app, KeyCode::Tab);
    }
    assert_eq!(app.form().unwrap().focus(), Field::Path);
    let gadget: PathBuf = temp.0.join("far").join("gadget");
    app.handle_event(Event::Paste(format!("\"{}\"", gadget.display())));
    key(&mut app, KeyCode::Enter);
    wait(&mut app, |app| app.form().unwrap().path.text().is_empty());
    let items = app.form().unwrap().items();
    assert_eq!(items.len(), 1);
    assert!(items[0].picked && items[0].name == "gadget");
    finish(app);
}

#[test]
fn a_failed_save_keeps_the_form_and_what_was_typed() {
    let temp = Temp::new();
    // A file where the tracker folder should be.
    temp.write("tracker", "not a folder");
    let mut app = app(&temp);
    app.mode = Mode::Command;
    new_form(&mut app);
    typed(&mut app, "Moor");
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "Drain");
    submit(&mut app);
    wait(&mut app, |app| !app.form().unwrap().saving());
    let form = app.form().unwrap();
    assert!(form.error().is_some());
    assert_eq!((form.project.text(), form.name.text()), ("Moor", "Drain"));
    let shown = text(&draw(&mut app, WIDE));
    assert!(shown.contains("creating"), "{shown}");
    finish(app);
}

#[test]
fn the_form_fits_narrow_and_short_windows_and_keeps_the_focus_in_view() {
    let temp = Temp::new();
    let mut app = app_with_pond(&temp);
    new_form(&mut app);
    typed(
        &mut app,
        "日本語 a long name that doesn't fit a narrow window END",
    );
    for (width, height) in [(40, 10), (30, 6), (12, 4), (5, 3), (1, 1), (200, 60)] {
        draw(&mut app, Rect::new(0, 0, width, height));
    }
    let screen = Rect::new(0, 0, 40, 10);
    let mut terminal = draw(&mut app, screen);
    let shown = text(&terminal);
    assert!(shown.contains("END"), "{shown}");
    let cursor = terminal.get_cursor_position().unwrap();
    assert!(cursor.x < 39 && cursor.y < 9, "{cursor:?}");

    // The fields below come into view as they are reached, in a window too short for them all.
    let short = Rect::new(0, 0, 60, 9);
    for want in ["Summary", "[ ] web", "[ Create ]"] {
        key(&mut app, KeyCode::Tab);
        if want == "[ ] web" {
            key(&mut app, KeyCode::Down);
        }
        let shown = text(&draw(&mut app, short));
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    finish(app);
}

#[test]
fn the_form_as_drawn() {
    let temp = Temp::new();
    let mut app = app_with_pond(&temp);
    new_form(&mut app);
    typed(&mut app, "Dig the pond");
    key(&mut app, KeyCode::Tab);
    app.handle_event(Event::Paste("Deeper at the north end.\nLine it.".into()));
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Char(' '));
    let shown = text(&draw(&mut app, Rect::new(0, 0, 100, 26)));
    println!("{shown}");
    for part in [
        "new task",
        "Project  Pond",
        "Dig the pond",
        "▸Repos    [x] api",
        "[ ] web",
        "[ Create ]",
        "Space picks",
        "Ctrl-s create",
        "Esc cancel",
        "NEW TASK",
    ] {
        assert!(shown.contains(part), "{part}\n{shown}");
    }
    finish(app);
}
