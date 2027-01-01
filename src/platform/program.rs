//! Finding a program the way a new terminal would, before it is started on a PTY: an error from the
//! PTY doesn't say simply that there is no such program.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use portable_pty::CommandBuilder;

/// The file that `name` starts: itself if it is a path, else the first on the `PATH` that a pane's
/// program gets. On Windows that is the one in the registry, as in a new terminal.
pub fn find(name: &str) -> Option<PathBuf> {
    let path = CommandBuilder::new(name)
        .get_env("PATH")
        .map(OsString::from);
    find_in(name, &path.unwrap_or_default())
}

fn find_in(name: &str, path: &OsStr) -> Option<PathBuf> {
    if Path::new(name).components().count() > 1 {
        return os::candidates(Path::new(name))
            .into_iter()
            .find(|p| os::can_start(p));
    }
    std::env::split_paths(path)
        // One that depends on the current folder could be anything.
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| os::candidates(&dir.join(name)))
        .find(|p| os::can_start(p))
}

#[cfg(windows)]
mod os {
    use super::{Path, PathBuf};

    /// What can be started by itself.
    const EXTENSIONS: [&str; 4] = ["exe", "com", "cmd", "bat"];

    /// The files that `path` may stand for. One without an extension can't be started: it is a
    /// script for another shell.
    pub fn candidates(path: &Path) -> Vec<PathBuf> {
        let known =
            |e: &std::ffi::OsStr| EXTENSIONS.iter().any(|known| e.eq_ignore_ascii_case(known));
        if path.extension().is_some_and(known) {
            return vec![path.to_path_buf()];
        }
        let with = |extension: &str| {
            let mut file = path.as_os_str().to_owned();
            file.push(".");
            file.push(extension);
            PathBuf::from(file)
        };
        EXTENSIONS.into_iter().map(with).collect()
    }

    /// Not following links: those of apps from the Store, such as `pwsh`, can be started but not
    /// read.
    pub fn can_start(path: &Path) -> bool {
        path.symlink_metadata().is_ok_and(|m| !m.is_dir())
    }
}

#[cfg(unix)]
mod os {
    use std::os::unix::fs::PermissionsExt;

    use super::{Path, PathBuf};

    pub fn candidates(path: &Path) -> Vec<PathBuf> {
        vec![path.to_path_buf()]
    }

    pub fn can_start(path: &Path) -> bool {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_program_is_found_on_the_path_or_by_its_own() {
        let root = std::env::temp_dir().join(format!("wi-test-program-{}", uuid::Uuid::new_v4()));
        let [first, second] = ["first", "second"].map(|d| root.join(d));
        for dir in [&first, &second] {
            fs::create_dir_all(dir).unwrap();
        }
        let file = second.join(if cfg!(windows) { "tool.exe" } else { "tool" });
        fs::write(&file, "").unwrap();
        // In the way: a folder, and a file that can't be started.
        fs::create_dir(first.join(file.file_name().unwrap())).unwrap();
        fs::write(first.join("other"), "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths([&first, &second]).unwrap();
        assert_eq!(find_in("tool", &path), Some(file.clone()));
        assert_eq!(find_in("other", &path), None);
        assert_eq!(find_in("missing", &path), None);
        assert_eq!(find_in("tool", OsStr::new("")), None);
        assert_eq!(find_in(file.to_str().unwrap(), OsStr::new("")), Some(file));
        let missing = second.join("missing");
        assert_eq!(find_in(missing.to_str().unwrap(), &path), None);
        fs::remove_dir_all(&root).unwrap();
    }
}
