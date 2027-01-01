//! The editor that `e` starts (SPEC §4.1 "Editor panes"): which program, and with what arguments.

use std::path::Path;

use anyhow::{Context, Result};

use super::program;

/// The one that is tried when neither the setting nor a variable names another.
const DEFAULT: &str = if cfg!(windows) { "edit" } else { "vi" };

/// The program and arguments that edit `file`, which is the last of them: `configured` (the `editor`
/// setting), else `$VISUAL`, else `$EDITOR`, else the platform's own.
pub fn command(configured: &[String], file: &Path) -> Result<Vec<String>> {
    let variable = |name| std::env::var(name).ok();
    let (visual, editor) = (variable("VISUAL"), variable("EDITOR"));
    choose(
        configured,
        visual.as_deref(),
        editor.as_deref(),
        DEFAULT,
        file,
    )
}

/// [`command`] with the variables and the default given. The first that names a program is the one:
/// if that isn't there, the next isn't tried.
fn choose(
    configured: &[String],
    visual: Option<&str>,
    editor: Option<&str>,
    default: &str,
    file: &Path,
) -> Result<Vec<String>> {
    // Split at spaces like the settings, for `code --wait`. A blank one counts as not set.
    let split = |value: Option<&str>| {
        let words = value.unwrap_or_default().split_whitespace();
        words.map(str::to_string).collect::<Vec<_>>()
    };
    let (mut command, from) = [
        (configured.to_vec(), "the editor in config.toml"),
        (split(visual), "from $VISUAL"),
        (split(editor), "from $EDITOR"),
    ]
    .into_iter()
    .find(|(command, _)| !command.is_empty())
    .unwrap_or_else(|| (vec![default.to_string()], ""));
    let name = command[0].clone();
    let found = program::find(&name).with_context(|| {
        if from.is_empty() {
            format!("there is no program {name}: set editor in config.toml")
        } else {
            format!("there is no program {name} ({from})")
        }
    })?;
    // It is started in the file's folder, where a relative one would mean something else.
    let found = std::path::absolute(&found).unwrap_or(found);
    can_take(&found, file)?;
    command[0] = found.to_string_lossy().into_owned();
    command.push(file.to_string_lossy().into_owned());
    Ok(command)
}

/// Windows runs a batch file, such as `code.cmd`, through `cmd`, which takes some characters of a file
/// name as its own: `&` would start another program.
#[cfg(windows)]
fn can_take(program: &Path, file: &Path) -> Result<()> {
    let batch = program
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let file = file.to_string_lossy();
    // With a space the argument is quoted, and then only `%` still counts.
    let quoted = file.contains([' ', '\t']);
    anyhow::ensure!(
        !batch || !(file.contains('%') || !quoted && file.contains(['&', '|', '<', '>', '^'])),
        "{} is a batch file, which can't be given the file name {file}",
        program.display()
    );
    Ok(())
}

#[cfg(unix)]
fn can_take(_: &Path, _: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    /// A folder with a space in its name, holding programs that can be found, removed on drop.
    struct Programs(PathBuf);

    impl Programs {
        fn new() -> Programs {
            let name = format!("wi test editors {}", uuid::Uuid::new_v4());
            let dir = std::env::temp_dir().join(name);
            fs::create_dir_all(&dir).unwrap();
            Programs(dir)
        }

        /// A file called `name` that counts as a program, and its path.
        fn add(&self, name: &str) -> String {
            let path = self.0.join(name);
            fs::write(&path, "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path.to_string_lossy().into_owned()
        }
    }

    impl Drop for Programs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// A program that is there, by a path without spaces, to stand for one named in a variable.
    const SHELL: &str = if cfg!(windows) { "cmd.exe" } else { "sh" };

    #[test]
    fn the_setting_comes_before_the_variables_and_they_before_the_default() {
        let file = std::env::temp_dir().join("with a space").join("TASK.md");
        let name = file.to_string_lossy().into_owned();
        let programs = Programs::new();
        let [set, default] = ["set.exe", "default.exe"].map(|p| programs.add(p));
        let setting = [set.clone(), "--an argument".into()];
        let visual = format!("  {SHELL}   --wait ");
        let editor = format!("{SHELL} -e");
        let found = program::find(SHELL).unwrap();
        let found = found.to_string_lossy().into_owned();
        let choose = |configured: &[String], visual, editor| {
            choose(configured, visual, editor, &default, &file).unwrap()
        };

        assert_eq!(
            choose(&setting, Some(&visual), Some(&editor)),
            words(&[&set, "--an argument", &name])
        );
        assert_eq!(
            choose(&[], Some(&visual), Some(&editor)),
            words(&[&found, "--wait", &name])
        );
        assert_eq!(
            choose(&[], Some(" "), Some(&editor)),
            words(&[&found, "-e", &name])
        );
        assert_eq!(choose(&[], None, Some("")), words(&[&default, &name]));
        assert_eq!(choose(&[], None, None), words(&[&default, &name]));
    }

    #[test]
    fn a_missing_program_is_named_with_where_it_was_set_and_nothing_else_is_tried() {
        let file = std::env::temp_dir().join("TASK.md");
        let missing = "no-such-editor";
        let error = |configured: &[String], visual, editor, default| {
            let chosen = choose(configured, visual, editor, default, &file);
            chosen.unwrap_err().to_string()
        };
        let setting = [missing.to_string()];
        let there = Some(SHELL);
        for (error, from) in [
            (
                error(&setting, there, there, SHELL),
                "(the editor in config.toml)",
            ),
            (error(&[], Some(missing), there, SHELL), "(from $VISUAL)"),
            (error(&[], None, Some(missing), SHELL), "(from $EDITOR)"),
            (error(&[], None, None, missing), "set editor in config.toml"),
        ] {
            assert!(error.contains(&format!("no program {missing}")), "{error}");
            assert!(error.ends_with(from), "{error}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_batch_file_is_not_given_a_name_that_cmd_would_read_as_its_own() {
        let programs = Programs::new();
        let [batch, exe] = ["editor.cmd", "editor.exe"].map(|p| programs.add(p));
        let given = |program: &str, file: &str| {
            let setting = [program.to_string()];
            choose(&setting, None, None, DEFAULT, Path::new(file)).is_ok()
        };
        for file in [r"C:\a&b\x.md", r"C:\a\x^.md", r"C:\a b\%PATH%.md"] {
            assert!(!given(&batch, file), "{file}");
            assert!(given(&exe, file), "{file}");
        }
        for file in [r"C:\a\x.md", r"C:\a b\x&y.md", r"C:\a (1)\x.md"] {
            assert!(given(&batch, file), "{file}");
        }
    }
}
