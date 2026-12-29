use super::*;

fn choice(title: &str, repos: &[&str]) -> Choice {
    Choice {
        slug: title.to_lowercase().replace(' ', "-"),
        title: title.to_string(),
        repos: repos.iter().map(|r| r.to_string()).collect(),
        tasks: vec!["Old task".to_string()],
    }
}

fn form(selected: Option<&str>) -> Form {
    let projects = vec![
        choice("Pond", &["api", "web"]),
        choice("Bare Hill", &[]),
        choice("Marsh", &["tool"]),
    ];
    Form::new(projects, selected, repos_root())
}

fn repos_root() -> PathBuf {
    std::env::temp_dir().join("wi-test-form-repos")
}

fn press(form: &mut Form, code: KeyCode, modifiers: KeyModifiers) -> Action {
    form.key(&KeyEvent::new(code, modifiers))
}

fn key(form: &mut Form, code: KeyCode) -> Action {
    press(form, code, KeyModifiers::NONE)
}

fn typed(form: &mut Form, text: &str) {
    for c in text.chars() {
        key(form, KeyCode::Char(c));
    }
}

fn save(form: &mut Form) -> NewTask {
    match press(form, KeyCode::Char('s'), KeyModifiers::CONTROL) {
        Action::Save(new) => new,
        other => panic!("{other:?}, {:?}", form.error()),
    }
}

/// Go to `field` with Tab.
fn go(form: &mut Form, field: Field) {
    for _ in 0..8 {
        if form.focus() == field {
            return;
        }
        key(form, KeyCode::Tab);
    }
    panic!("no {field:?}");
}

#[test]
fn it_starts_on_the_selected_project_and_takes_a_task_with_some_repos() {
    let mut f = form(Some("pond"));
    assert_eq!((f.project.text(), f.focus()), ("Pond", Field::Name));
    typed(&mut f, "Dig");
    key(&mut f, KeyCode::Tab);
    typed(&mut f, "one");
    // Every Enter is a new line in the summary, whatever the terminal tells of Shift or Alt.
    for mods in [KeyModifiers::NONE, KeyModifiers::SHIFT, KeyModifiers::ALT] {
        press(&mut f, KeyCode::Enter, mods);
    }
    press(&mut f, KeyCode::Char('j'), KeyModifiers::CONTROL);
    typed(&mut f, "two");
    key(&mut f, KeyCode::Tab);
    assert_eq!(f.focus(), Field::Repos);
    key(&mut f, KeyCode::Down);
    key(&mut f, KeyCode::Down);
    key(&mut f, KeyCode::Char(' '));
    assert!(f.items()[1].picked);
    assert_eq!(
        save(&mut f),
        NewTask {
            project: Target::Existing("pond".into()),
            title: "Dig".into(),
            summary: "one\n\n\n\ntwo".into(),
            repos: vec!["web".into()],
        }
    );
    // While it is written nothing changes it.
    assert!(f.saving());
    assert_eq!(key(&mut f, KeyCode::Esc), Action::None);
    f.paste("x");
    typed(&mut f, "x");
    assert_eq!(f.name.text(), "Dig");
}

#[test]
fn tab_goes_round_the_fields_there_are() {
    let mut f = form(Some("bare-hill"));
    let mut seen = vec![f.focus()];
    for _ in 0..4 {
        key(&mut f, KeyCode::Tab);
        seen.push(f.focus());
    }
    use Field::{Create, Name, Project, Summary};
    assert_eq!(seen, [Name, Summary, Create, Project, Name]);
    key(&mut f, KeyCode::BackTab);
    assert_eq!(f.focus(), Project);
    press(&mut f, KeyCode::Tab, KeyModifiers::SHIFT);
    assert_eq!(f.focus(), Create);
    // Enter moves on from a single line; on the button it submits.
    key(&mut f, KeyCode::Tab);
    key(&mut f, KeyCode::Enter);
    assert_eq!(f.focus(), Name);
}

#[test]
fn the_project_field_finds_existing_projects_and_cycles_through_them() {
    let mut f = form(None);
    assert_eq!((f.focus(), f.named()), (Field::Project, Named::Nothing));
    typed(&mut f, "  bare   hill ");
    assert!(matches!(f.named(), Named::Existing(p) if p.slug == "bare-hill"));
    press(&mut f, KeyCode::Char('u'), KeyModifiers::CONTROL);
    typed(&mut f, "bare-hill");
    assert!(matches!(f.named(), Named::Existing(p) if p.slug == "bare-hill"));
    typed(&mut f, "s");
    assert_eq!(f.named(), Named::New);
    key(&mut f, KeyCode::Down);
    assert_eq!(f.project.text(), "Pond");
    key(&mut f, KeyCode::Up);
    assert_eq!(f.project.text(), "Marsh");
    key(&mut f, KeyCode::Down);
    assert_eq!(f.project.text(), "Pond");
}

#[test]
fn equal_titles_are_told_apart_by_the_one_selected() {
    let mut second = choice("Pond", &["b"]);
    second.slug = "pond-2".into();
    let projects = vec![choice("Pond", &["a"]), second];
    let f = Form::new(projects, Some("pond-2"), repos_root());
    assert!(matches!(f.named(), Named::Existing(p) if p.slug == "pond-2"));
}

#[test]
fn picks_belong_to_their_project() {
    let mut f = form(Some("pond"));
    go(&mut f, Field::Repos);
    key(&mut f, KeyCode::Char(' '));
    go(&mut f, Field::Project);
    key(&mut f, KeyCode::Down);
    key(&mut f, KeyCode::Down);
    assert_eq!(f.project.text(), "Marsh");
    go(&mut f, Field::Name);
    typed(&mut f, "x");
    // Marsh's only repo, and nothing from Pond.
    assert_eq!(save(&mut f).repos, ["tool"]);
}

#[test]
fn a_new_project_takes_repos_found_and_typed() {
    let mut f = form(None);
    typed(&mut f, "Moor");
    assert!(!f.wants_scan(), "not while the name is being typed");
    key(&mut f, KeyCode::Enter);
    assert!(f.wants_scan());
    f.scan_started();
    assert!(!f.wants_scan());
    typed(&mut f, "Dig");
    let root = repos_root();
    f.scanned(
        vec![root.join("zed"), root.join("group").join("Alpha")],
        false,
    );
    f.scanned(vec![root.join("mid"), root.join("zed")], true);
    let names: Vec<String> = f.items().into_iter().map(|i| i.name).collect();
    assert_eq!(names, ["Alpha", "mid", "zed"]);
    assert_eq!(f.scanning(), Scanning::Done);

    go(&mut f, Field::Repos);
    key(&mut f, KeyCode::End);
    key(&mut f, KeyCode::Char(' '));
    go(&mut f, Field::Path);
    typed(&mut f, "other/beta");
    let want = root.join("other").join("beta");
    assert_eq!(key(&mut f, KeyCode::Enter), Action::CheckPath(want.clone()));
    // Not added yet: submitting would drop it without a word.
    assert_eq!(
        press(&mut f, KeyCode::Char('s'), KeyModifiers::CONTROL),
        Action::None
    );
    assert!(f.error().unwrap().contains("Enter"));
    f.checked(Ok(want.clone()));
    assert_eq!((f.path.text(), f.error()), ("", None));
    assert_eq!(f.items()[f.row()].name, "beta");

    let new = save(&mut f);
    let Target::New { title, repos } = &new.project else {
        panic!("{new:?}");
    };
    assert_eq!(title, "Moor");
    let picked: Vec<&str> = repos.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(picked, ["beta", "zed"]);
    assert_eq!(repos[0].path, Some(written(&want)));
    assert_eq!(new.repos, ["beta", "zed"]);
}

#[test]
fn a_bad_path_stays_and_two_repos_of_one_name_cant_both_be_picked() {
    let mut f = form(None);
    typed(&mut f, "Moor");
    go(&mut f, Field::Path);
    typed(&mut f, "nope");
    f.checked(Err("nope is not a folder".into()));
    assert_eq!(f.path.text(), "nope");
    assert_eq!(f.error(), Some("nope is not a folder"));

    let root = repos_root();
    f.scanned(
        vec![root.join("a").join("api"), root.join("b").join("API")],
        true,
    );
    go(&mut f, Field::Repos);
    key(&mut f, KeyCode::Char(' '));
    key(&mut f, KeyCode::Down);
    key(&mut f, KeyCode::Char(' '));
    assert_eq!(f.items().iter().filter(|i| i.picked).count(), 1);
    assert!(f.error().unwrap().contains("picked already"));
}

#[test]
fn the_highlight_stays_on_its_repo_as_more_are_found() {
    let mut f = form(None);
    typed(&mut f, "Moor");
    let root = repos_root();
    f.scanned(vec![root.join("m"), root.join("n")], false);
    go(&mut f, Field::Repos);
    key(&mut f, KeyCode::Down);
    f.scanned(vec![root.join("a"), root.join("z")], true);
    assert_eq!(f.items()[f.row()].name, "n");
}

#[test]
fn a_project_and_a_name_are_needed() {
    let mut f = form(None);
    let submit = |f: &mut Form| press(f, KeyCode::Char('s'), KeyModifiers::CONTROL);
    go(&mut f, Field::Create);
    assert_eq!(submit(&mut f), Action::None);
    assert_eq!(f.focus(), Field::Project);
    typed(&mut f, "Pond");
    assert_eq!(submit(&mut f), Action::None);
    assert_eq!(
        (f.focus(), f.error()),
        (Field::Name, Some("A name is needed"))
    );
    typed(&mut f, "old  TASK");
    assert!(f.task_name_taken());
    // A name already used only gets a hint.
    assert!(matches!(submit(&mut f), Action::Save(_)));
}

#[test]
fn closing_asks_once_more_when_something_was_typed() {
    assert_eq!(key(&mut form(Some("pond")), KeyCode::Esc), Action::Close);
    assert_eq!(key(&mut form(None), KeyCode::Esc), Action::Close);
    let mut f = form(Some("pond"));
    typed(&mut f, "x");
    assert_eq!(key(&mut f, KeyCode::Esc), Action::None);
    assert!(f.confirming_close());
    // Any other key takes the question back.
    key(&mut f, KeyCode::Left);
    assert!(!f.confirming_close());
    assert_eq!(key(&mut f, KeyCode::Esc), Action::None);
    assert_eq!(key(&mut f, KeyCode::Esc), Action::Close);
}

#[test]
fn a_failure_keeps_the_text_and_a_made_project_is_not_made_again() {
    let mut f = form(None);
    typed(&mut f, "Moor");
    key(&mut f, KeyCode::Tab);
    typed(&mut f, "Dig");
    key(&mut f, KeyCode::Tab);
    typed(&mut f, "Why");
    f.scanned(vec![repos_root().join("api")], true);
    go(&mut f, Field::Repos);
    key(&mut f, KeyCode::Char(' '));

    let first = save(&mut f);
    let failed = |project: Option<&str>| Failed {
        project: project.map(str::to_string),
        why: "disk full".into(),
    };
    f.failed(&first, failed(None));
    assert_eq!(f.error(), Some("disk full"));
    assert_eq!(save(&mut f), first);

    f.failed(&first, failed(Some("moor")));
    assert!(f.error().unwrap().starts_with("The project was created"));
    assert_eq!(
        (f.project.text(), f.name.text(), f.summary.text()),
        ("Moor", "Dig", "Why")
    );
    assert!(f.project_locked());
    for _ in 0..6 {
        key(&mut f, KeyCode::Tab);
        assert_ne!(f.focus(), Field::Project);
    }
    let again = save(&mut f);
    assert_eq!(again.project, Target::Existing("moor".into()));
    assert_eq!(again.repos, ["api"]);
}

#[test]
fn typed_paths_resolve_and_are_written_below_home_with_a_tilde() {
    let root = repos_root();
    assert_eq!(resolve(" \"a/b/\" ", &root), root.join("a").join("b"));
    let home = directories::BaseDirs::new()
        .unwrap()
        .home_dir()
        .to_path_buf();
    assert_eq!(resolve("~/x/y", &root), home.join("x").join("y"));
    assert_eq!(written(&home.join("x").join("y")), "~/x/y");
    assert_eq!(written(&home), home.to_string_lossy());
    let outside = Path::new("elsewhere").join("z");
    assert_eq!(written(&outside), outside.to_string_lossy());
}

fn picks(form: &Form) -> Vec<bool> {
    form.items().into_iter().map(|i| i.picked).collect()
}

/// Cycle the project field to `title`, and go on to the name.
fn switch_to(form: &mut Form, title: &str) {
    go(form, Field::Project);
    for _ in 0..3 {
        if form.project.text() == title {
            break;
        }
        key(form, KeyCode::Down);
    }
    assert_eq!(form.project.text(), title);
    go(form, Field::Name);
}

/// The projects of [`form`], with Marsh's repos as given.
fn marsh_with(repos: &[&str]) -> Vec<Choice> {
    vec![
        choice("Pond", &["api", "web"]),
        choice("Bare Hill", &[]),
        choice("Marsh", repos),
    ]
}

/// Press Space on the repo in `row`.
fn space_on(form: &mut Form, row: usize) {
    go(form, Field::Repos);
    key(form, KeyCode::Home);
    for _ in 0..row {
        key(form, KeyCode::Down);
    }
    key(form, KeyCode::Char(' '));
}

#[test]
fn an_only_repo_is_picked_already_and_saved() {
    let mut f = form(Some("marsh"));
    assert_eq!(picks(&f), [true]);
    typed(&mut f, "Dig");
    assert_eq!(save(&mut f).repos, ["tool"]);
    // Also when the project is named in the field, not by the sidebar.
    let mut f = form(None);
    typed(&mut f, "marsh");
    assert_eq!(picks(&f), [true]);
    // Of several, none is.
    assert_eq!(picks(&form(Some("pond"))), [false, false]);
}

#[test]
fn a_repo_that_picked_itself_is_nothing_to_discard_but_dropping_it_is() {
    assert_eq!(key(&mut form(Some("marsh")), KeyCode::Esc), Action::Close);
    let mut f = form(Some("marsh"));
    space_on(&mut f, 0);
    assert_eq!(picks(&f), [false]);
    assert_eq!(key(&mut f, KeyCode::Esc), Action::None);
    assert!(f.confirming_close());
    // Picked again, the form is as it opened.
    space_on(&mut f, 0);
    assert_eq!(key(&mut f, KeyCode::Esc), Action::Close);
}

#[test]
fn a_dropped_only_repo_stays_dropped() {
    let mut f = form(Some("marsh"));
    space_on(&mut f, 0);
    switch_to(&mut f, "Pond");
    switch_to(&mut f, "Marsh");
    assert_eq!(picks(&f), [false]);

    let mut projects = marsh_with(&["tool"]);
    projects[2].tasks.clear();
    f.set_projects(projects);
    assert_eq!(picks(&f), [false]);

    typed(&mut f, "Dig");
    let new = save(&mut f);
    assert!(new.repos.is_empty());
    let why = "disk full".to_string();
    f.failed(&new, Failed { project: None, why });
    assert_eq!(picks(&f), [false]);
    assert!(save(&mut f).repos.is_empty());
}

#[test]
fn an_untouched_repo_is_picked_only_while_it_is_the_only_one() {
    let mut f = form(Some("marsh"));
    f.set_projects(marsh_with(&["tool", "lib"]));
    assert_eq!(picks(&f), [false, false]);
    f.set_projects(marsh_with(&["lib"]));
    assert_eq!(picks(&f), [true]);
    assert_eq!(key(&mut f, KeyCode::Esc), Action::Close);
}

#[test]
fn what_was_picked_or_dropped_by_hand_is_kept_as_repos_come_and_go() {
    // Picked of two, then the only one.
    let mut f = form(Some("marsh"));
    f.set_projects(marsh_with(&["tool", "lib"]));
    space_on(&mut f, 1);
    f.set_projects(marsh_with(&["lib"]));
    assert_eq!(picks(&f), [true]);
    f.set_projects(marsh_with(&["tool", "lib"]));
    assert_eq!(picks(&f), [false, true]);

    // Dropped, then one of two, then the only one again.
    let mut f = form(Some("marsh"));
    space_on(&mut f, 0);
    f.set_projects(marsh_with(&["tool", "lib"]));
    assert_eq!(picks(&f), [false, false]);
    f.set_projects(marsh_with(&["tool"]));
    assert_eq!(picks(&f), [false]);

    // Dropped and picked again is a pick by hand: it outlasts a second repo.
    space_on(&mut f, 0);
    f.set_projects(marsh_with(&["tool", "lib"]));
    assert_eq!(picks(&f), [true, false]);
}
