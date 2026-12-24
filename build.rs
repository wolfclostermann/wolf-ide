//! Records the git commit `wi` is built from, for `wi --version` (docs/SPEC.md §2.2).
//!
//! Sets `WI_GIT_HASH`, `WI_GIT_DATE` and `WI_GIT_DIRTY` (`1`/`0`). Hash and date are empty when
//! git is missing or this is not a checkout; the build never fails because of git.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// A path printed by git, which is relative to the directory git ran in.
fn git_path(args: &[&str], base: &Path) -> Option<PathBuf> {
    git(args).map(|p| base.join(p))
}

fn watch(path: &Path) {
    // A missing file makes cargo rerun every build, so only watch what exists.
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn main() {
    let base = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let _ = std::env::set_current_dir(&base);

    let hash = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_default();
    let date = git(&["show", "-s", "--format=%cs", "HEAD"]).unwrap_or_default();
    let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some();
    println!("cargo:rustc-env=WI_GIT_HASH={hash}");
    println!("cargo:rustc-env=WI_GIT_DATE={date}");
    println!("cargo:rustc-env=WI_GIT_DIRTY={}", u8::from(dirty));

    // `.git` is a file in a worktree, so ask git where things are. HEAD and the index are
    // per worktree (`--git-dir`); refs and packed-refs are shared (`--git-common-dir`).
    if let Some(git_dir) = git_path(&["rev-parse", "--git-dir"], &base) {
        watch(&git_dir.join("HEAD")); // checkout, or a detached commit
        watch(&git_dir.join("index")); // staging changes the dirty flag
    }
    if let Some(common) = git_path(&["rev-parse", "--git-common-dir"], &base) {
        // A new commit moves the branch ref (HEAD itself stays "ref: ..."); it may be packed.
        if let Some(r) = git(&["rev-parse", "--symbolic-full-name", "HEAD"]) {
            watch(&common.join(r));
        }
        watch(&common.join("packed-refs"));
    }
    // Unstaged edits to tracked files change neither HEAD nor the index, so watch the sources.
    for p in ["src", "tests", "Cargo.toml", "Cargo.lock", "build.rs"] {
        watch(&base.join(p));
    }
}
