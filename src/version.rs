//! `wi --version`: the crate version plus the git commit the binary was built from
//! (recorded by `build.rs`, docs/SPEC.md §2.2).

/// The version line for this build.
pub fn line() -> String {
    format(
        env!("CARGO_PKG_VERSION"),
        env!("WI_GIT_HASH"),
        env!("WI_GIT_DATE"),
        env!("WI_GIT_DIRTY") == "1",
    )
}

/// `wi 0.1.0 (bc7c128 2026-12-24)`, `-dirty` after the hash when tracked files were modified,
/// or `wi 0.1.0 (unknown commit)` when the build had no git information.
fn format(version: &str, hash: &str, date: &str, dirty: bool) -> String {
    if hash.is_empty() {
        return format!("wi {version} (unknown commit)");
    }
    let dirty = if dirty { "-dirty" } else { "" };
    let date = if date.is_empty() {
        String::new()
    } else {
        format!(" {date}")
    };
    format!("wi {version} ({hash}{dirty}{date})")
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn clean_build() {
        assert_eq!(
            format("0.1.0", "bc7c128", "2026-12-24", false),
            "wi 0.1.0 (bc7c128 2026-12-24)"
        );
    }

    #[test]
    fn dirty_build() {
        assert_eq!(
            format("0.1.0", "bc7c128", "2026-12-24", true),
            "wi 0.1.0 (bc7c128-dirty 2026-12-24)"
        );
    }

    #[test]
    fn unknown_commit() {
        assert_eq!(format("0.1.0", "", "", false), "wi 0.1.0 (unknown commit)");
        assert_eq!(format("0.1.0", "", "", true), "wi 0.1.0 (unknown commit)");
    }

    #[test]
    fn missing_date_is_omitted() {
        assert_eq!(format("0.1.0", "bc7c128", "", false), "wi 0.1.0 (bc7c128)");
    }
}
