//! Platform differences, one small module per concern (CLAUDE.md "Platforms", SPEC §2.1). Code
//! outside `platform` must not need `#[cfg(windows)]` / `#[cfg(unix)]`.

pub mod shell;
