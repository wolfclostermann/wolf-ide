//! The viewer's state (SPEC §4.1 "Viewer"): the list of a folder's Markdown files, or one of them
//! as read and rendered, followed as it changes, and where it is scrolled to.
//! [`App`](crate::app::App) opens it and gives it keys, `viewer_view` draws it.
//!
//! Files are read on the UI thread, which the cap on their size keeps short.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use ratatui::style::{Color, Style};
use ratatui::text::Line;

use crate::markdown;
use crate::subagent_view::wrap;

/// The most of a file that is read and shown.
pub const CAP: u64 = 256 * 1024;
/// How often the file shown is looked at again.
pub const CHECK: Duration = Duration::from_secs(2);
/// A file written this recently may be written again without its mtime or length changing, so it
/// is read again whatever those say.
const SETTLE: Duration = Duration::from_secs(3);

/// Whose folder is being read, so that it can be found again if that is renamed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub task: bool,
    pub id: Option<String>,
    pub title: String,
}

/// How the keys and the wheel move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Lines(isize),
    HalfUp,
    HalfDown,
    Top,
    Bottom,
}

#[derive(Debug)]
pub struct Viewer {
    owner: Owner,
    dir: PathBuf,
    page: Page,
    /// The size of the pane inside its border.
    width: usize,
    height: usize,
    /// Bumped whenever what is drawn may have changed.
    seq: u64,
}

#[derive(Debug)]
pub enum Page {
    List { names: Vec<String>, selected: usize },
    File(Shown),
}

#[derive(Debug)]
pub struct Shown {
    name: String,
    content: Content,
    /// Length and mtime as read, once the mtime is old enough to be trusted.
    stamp: Option<(u64, SystemTime)>,
    checked: Instant,
    lines: Vec<Line<'static>>,
    /// The first line shown. Kept while there is a message instead of the file.
    top: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Content {
    #[default]
    Unread,
    /// What was read, and the file's size if that is more.
    Text { bytes: Vec<u8>, size: Option<u64> },
    /// There is nothing to show, for this reason.
    Problem { why: String, missing: bool },
}

/// The names of the Markdown files directly in `dir`: `main` first if it is there, then the
/// others by name.
fn markdown_files(dir: &Path, main: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let path = entry.path();
            let markdown = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
            markdown && path.is_file()
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_key(|name| (name != main, name.to_lowercase(), name.clone()));
    names
}

/// The file at `path` as it is now, and its stamp if that can be trusted. `old` is what was read
/// with `seen`; `None` if there is no need to read it again.
fn read(
    path: &Path,
    name: &str,
    seen: Option<(u64, SystemTime)>,
) -> Option<(Content, Option<(u64, SystemTime)>)> {
    let problem = |why: String, missing| Some((Content::Problem { why, missing }, None));
    let cant = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => problem(
            format!(
                "{name} isn't there: it was deleted or moved, or never written. It is shown once \
                 it is there."
            ),
            true,
        ),
        _ => problem(format!("Can't read {name}: {e}"), false),
    };
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) => return cant(e),
    };
    // Opening a pipe would wait for someone to write to it.
    if !meta.is_file() {
        return problem(format!("Can't read {name}: it isn't a file"), false);
    }
    let stamp = meta.modified().ok().map(|m| (meta.len(), m));
    if stamp.is_some() && stamp == seen {
        return None;
    }
    let settled = stamp.filter(|(_, modified)| {
        let apart = SystemTime::now().duration_since(*modified);
        apart.unwrap_or_else(|e| e.duration()) >= SETTLE
    });
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|f| f.take(CAP + 1).read_to_end(&mut bytes));
    if let Err(e) = read {
        return cant(e);
    }
    let mut size = None;
    if bytes.len() as u64 > CAP {
        size = Some(meta.len().max(bytes.len() as u64));
        bytes.truncate(CAP as usize);
        // Not in the middle of a line, or of a character.
        if let Some(end) = bytes.iter().rposition(|&b| b == b'\n') {
            bytes.truncate(end + 1);
        }
    }
    Some((Content::Text { bytes, size }, settled))
}

impl Shown {
    fn new(name: String, now: Instant) -> Shown {
        Shown {
            name,
            content: Content::Unread,
            stamp: None,
            checked: now,
            lines: Vec::new(),
            top: 0,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Look at the file again, and render it if it changed. Returns whether it did.
    fn check(&mut self, dir: &Path, width: usize, height: usize, now: Instant) -> bool {
        self.checked = now;
        let name = markdown::clean(&self.name);
        let Some((content, stamp)) = read(&dir.join(&self.name), &name, self.stamp) else {
            return false;
        };
        self.stamp = stamp;
        if content == self.content {
            return false;
        }
        self.content = content;
        self.render(width, height);
        true
    }

    fn render(&mut self, width: usize, height: usize) {
        self.lines = match &self.content {
            Content::Unread => Vec::new(),
            Content::Problem { why, .. } => wrap(&markdown::clean(why), width.max(1))
                .into_iter()
                .map(|l| Line::styled(l, Style::new().fg(Color::Yellow)))
                .collect(),
            Content::Text { bytes, size } => {
                let mut lines = markdown::render(&String::from_utf8_lossy(bytes), width);
                if let Some(size) = size {
                    let note = format!(
                        "Too large: only the first {} KiB of {} KiB are shown.",
                        CAP / 1024,
                        size.div_ceil(1024)
                    );
                    let note: Vec<Line> = wrap(&note, width.max(1))
                        .into_iter()
                        .map(|l| Line::styled(l, Style::new().fg(Color::Yellow)))
                        .collect();
                    lines.splice(0..0, note.iter().cloned().chain([Line::default()]));
                    lines.push(Line::default());
                    lines.extend(note);
                }
                lines
            }
        };
        // A shorter file leaves the view at its end; a message leaves it for the file's return.
        if matches!(self.content, Content::Text { .. }) {
            self.top = self.top.min(self.lines.len().saturating_sub(height));
        }
    }
}

impl Viewer {
    /// Read `main` (TASK.md or PROJECT.md) in `dir`, or list the folder's Markdown files first if
    /// it holds others, for a pane `width` by `height` inside its border.
    pub fn open(
        owner: Owner,
        dir: PathBuf,
        main: &str,
        width: usize,
        height: usize,
        now: Instant,
    ) -> Viewer {
        let names = markdown_files(&dir, main);
        let others = names.iter().any(|name| name != main);
        let mut viewer = Viewer {
            owner,
            dir,
            page: Page::List { names, selected: 0 },
            width,
            height,
            seq: 0,
        };
        if !others {
            viewer.show(main.to_string(), now);
        }
        viewer
    }

    fn show(&mut self, name: String, now: Instant) {
        let mut shown = Shown::new(name, now);
        shown.check(&self.dir, self.width, self.height, now);
        self.page = Page::File(shown);
        self.seq += 1;
    }

    pub fn owner(&self) -> &Owner {
        &self.owner
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file shown, or the one selected in the list.
    pub fn file(&self) -> Option<PathBuf> {
        let name = match &self.page {
            Page::File(shown) => &shown.name,
            Page::List { names, selected } => names.get(*selected)?,
        };
        Some(self.dir.join(name))
    }

    pub fn page(&self) -> &Page {
        &self.page
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Fit a pane `width` by `height` inside its border.
    pub fn set_size(&mut self, width: usize, height: usize) {
        if (width, height) == (self.width, self.height) {
            return;
        }
        let narrower = width != self.width;
        (self.width, self.height) = (width, height);
        if let Page::File(shown) = &mut self.page {
            if narrower {
                shown.render(width, height);
            } else if matches!(shown.content, Content::Text { .. }) {
                shown.top = shown.top.min(shown.lines.len().saturating_sub(height));
            }
        }
        self.seq += 1;
    }

    /// Look at the file again if it is due.
    pub fn poll(&mut self, now: Instant) {
        if let Page::File(shown) = &mut self.page
            && now.saturating_duration_since(shown.checked) >= CHECK
            && shown.check(&self.dir, self.width, self.height, now)
        {
            self.seq += 1;
        }
    }

    /// The file shown was not there when last looked at.
    pub fn is_missing(&self) -> bool {
        matches!(
            &self.page,
            Page::File(Shown {
                content: Content::Problem { missing: true, .. },
                ..
            })
        )
    }

    /// The folder has been renamed to `dir`.
    pub fn move_to(&mut self, dir: PathBuf, now: Instant) {
        self.dir = dir;
        if let Page::File(shown) = &mut self.page {
            shown.stamp = None;
            if shown.check(&self.dir, self.width, self.height, now) {
                self.seq += 1;
            }
        }
    }

    /// `Enter`: read the file selected in the list.
    pub fn enter(&mut self, now: Instant) {
        if let Page::List { names, selected } = &self.page
            && let Some(name) = names.get(*selected)
        {
            self.show(name.clone(), now);
        }
    }

    /// Move the list's selection, or scroll the file.
    pub fn motion(&mut self, motion: Motion) {
        let half = (self.height / 2).max(1) as isize;
        let delta = match motion {
            Motion::Lines(lines) => lines,
            Motion::HalfUp => -half,
            Motion::HalfDown => half,
            Motion::Top => isize::MIN,
            Motion::Bottom => isize::MAX,
        };
        let (at, max) = match &mut self.page {
            Page::List { names, selected } => (selected, names.len().saturating_sub(1)),
            Page::File(shown) => {
                if !matches!(shown.content, Content::Text { .. }) {
                    return;
                }
                let max = shown.lines.len().saturating_sub(self.height);
                (&mut shown.top, max)
            }
        };
        let new = at.saturating_add_signed(delta).min(max);
        if new != *at {
            *at = new;
            self.seq += 1;
        }
    }

    /// The lines on the screen, and how many there are above and below them.
    pub fn visible(&self) -> (&[Line<'static>], usize, usize) {
        let Page::File(shown) = &self.page else {
            return (&[], 0, 0);
        };
        let top = shown.top.min(shown.lines.len().saturating_sub(self.height));
        let end = (top + self.height).min(shown.lines.len());
        (&shown.lines[top..end], top, shown.lines.len() - end)
    }
}

#[cfg(test)]
mod tests;
