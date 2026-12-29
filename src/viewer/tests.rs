use uuid::Uuid;

use super::*;

/// A folder of its own, and the files made in it, removed one by one at the end.
struct Folder {
    dir: PathBuf,
    made: Vec<PathBuf>,
}

impl Folder {
    fn new() -> Folder {
        let dir = std::env::temp_dir().join(format!("wi-test-viewer-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Folder {
            dir,
            made: Vec::new(),
        }
    }

    fn write(&mut self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.join(name);
        fs::write(&path, bytes).unwrap();
        self.made.push(path.clone());
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        for path in &self.made {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

fn open(folder: &Folder, now: Instant) -> Viewer {
    let owner = Owner {
        task: true,
        id: Some("id".into()),
        title: "Title".into(),
    };
    Viewer::open(owner, folder.dir.clone(), "TASK.md", 40, 4, now)
}

fn shown(viewer: &Viewer) -> Vec<String> {
    let lines = viewer.visible().0.iter();
    lines.map(ToString::to_string).collect()
}

/// `count` paragraphs, so twice that many lines less one.
fn paragraphs(count: usize) -> String {
    (0..count).map(|i| format!("p{i}\n\n")).collect()
}

#[test]
fn the_main_file_is_read_at_once_unless_there_are_others_to_list() {
    let mut folder = Folder::new();
    folder.write("TASK.md", b"# Read me\n");
    folder.write("data.txt", b"no");
    let now = Instant::now();
    assert_eq!(shown(&open(&folder, now)), ["Read me"]);

    folder.write("notes.md", b"a note\n");
    folder.write("Design.MD", b"design\n");
    let inner = folder.dir.join("sub.md");
    fs::create_dir(&inner).unwrap();
    let mut viewer = open(&folder, now);
    let Page::List { names, selected: 0 } = viewer.page() else {
        panic!("{:?}", viewer.page());
    };
    assert_eq!(names, &["TASK.md", "Design.MD", "notes.md"]);
    viewer.motion(Motion::Bottom);
    viewer.motion(Motion::Lines(1));
    viewer.motion(Motion::Lines(-1));
    viewer.enter(now);
    assert_eq!(shown(&viewer), ["design"]);
    fs::remove_dir(inner).unwrap();
}

#[test]
fn scrolling_stops_at_the_ends() {
    let mut folder = Folder::new();
    folder.write("TASK.md", paragraphs(10).as_bytes());
    let mut viewer = open(&folder, Instant::now());
    let at = |v: &Viewer| (v.visible().1, v.visible().2);
    assert_eq!(at(&viewer), (0, 15));
    let seq = viewer.seq();
    viewer.motion(Motion::Lines(-1));
    assert_eq!(viewer.seq(), seq, "nothing to redraw");
    viewer.motion(Motion::Lines(3));
    viewer.motion(Motion::HalfDown);
    assert_eq!(at(&viewer), (5, 10));
    viewer.motion(Motion::HalfUp);
    assert_eq!(at(&viewer), (3, 12));
    viewer.motion(Motion::Bottom);
    viewer.motion(Motion::HalfDown);
    assert_eq!(at(&viewer), (15, 0));
    viewer.motion(Motion::Top);
    assert_eq!(at(&viewer), (0, 15));
    assert!(viewer.seq() > seq);
}

#[test]
fn a_file_that_changes_shrinks_disappears_and_returns_is_followed() {
    let mut folder = Folder::new();
    let path = folder.write("TASK.md", paragraphs(10).as_bytes());
    let t0 = Instant::now();
    let mut viewer = open(&folder, t0);
    viewer.motion(Motion::Lines(8));
    assert_eq!(shown(&viewer)[0], "p4");

    fs::write(&path, paragraphs(12)).unwrap();
    viewer.poll(t0 + CHECK / 2);
    assert_eq!(viewer.visible().2, 7, "not due yet");
    viewer.poll(t0 + CHECK);
    assert_eq!(viewer.visible().1, 8, "stays where it was");
    assert_eq!(viewer.visible().2, 11);

    let seq = viewer.seq();
    viewer.poll(t0 + CHECK * 2);
    assert_eq!(viewer.seq(), seq, "nothing changed, nothing to redraw");

    fs::remove_file(&path).unwrap();
    viewer.poll(t0 + CHECK * 3);
    assert!(viewer.is_missing() && viewer.seq() > seq);
    assert!(shown(&viewer)[0].starts_with("TASK.md isn't there"));
    viewer.motion(Motion::Lines(1));

    fs::write(&path, paragraphs(12)).unwrap();
    viewer.poll(t0 + CHECK * 4);
    assert_eq!(viewer.visible().1, 8, "back where it was");

    fs::write(&path, paragraphs(3)).unwrap();
    viewer.poll(t0 + CHECK * 5);
    assert_eq!((viewer.visible().1, viewer.visible().2), (1, 0));

    // A folder in its place can't be read.
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    viewer.poll(t0 + CHECK * 6);
    assert!(shown(&viewer)[0].starts_with("Can't read TASK.md"));
    assert!(!viewer.is_missing());
    fs::remove_dir(&path).unwrap();
}

/// The same length and mtime, as two writes within one tick leave them.
#[test]
fn a_file_just_written_is_read_again_whatever_its_stamp() {
    let mut folder = Folder::new();
    let path = folder.write("TASK.md", b"one\n");
    let t0 = Instant::now();
    let mut viewer = open(&folder, t0);
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, b"two\n").unwrap();
    let file = File::options().write(true).open(&path).unwrap();
    file.set_modified(modified).unwrap();
    viewer.poll(t0 + CHECK);
    assert_eq!(shown(&viewer), ["two"]);
}

#[test]
fn bytes_that_are_not_utf8_are_shown_as_far_as_they_can_be() {
    let mut folder = Folder::new();
    folder.write("TASK.md", b"caf\xe9 \xff\x1b[2J\n");
    let viewer = open(&folder, Instant::now());
    assert_eq!(shown(&viewer), ["caf\u{fffd} \u{fffd}[2J"]);
}

#[test]
fn only_the_start_of_a_huge_file_is_read_and_that_is_said() {
    let mut folder = Folder::new();
    let line = "word word word\n\n";
    let count = CAP as usize * 3 / line.len();
    folder.write("TASK.md", line.repeat(count).as_bytes());
    let mut viewer = open(&folder, Instant::now());
    assert_eq!(
        shown(&viewer)[0],
        "Too large: only the first 256 KiB of 768"
    );
    viewer.motion(Motion::Bottom);
    assert_eq!(shown(&viewer)[3], "KiB are shown.");
    let Page::File(file) = viewer.page() else {
        panic!("not a file");
    };
    assert!(
        file.lines.len() <= count / 3 * 2 + 8,
        "{}",
        file.lines.len()
    );
}

#[test]
fn a_new_width_renders_again() {
    let mut folder = Folder::new();
    folder.write("TASK.md", b"one two three four\n");
    let mut viewer = open(&folder, Instant::now());
    viewer.set_size(9, 4);
    assert_eq!(shown(&viewer), ["one two", "three", "four"]);
}
