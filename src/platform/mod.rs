//! Platform differences, one small module per concern (CLAUDE.md "Platforms", SPEC §2.1). Code
//! outside `platform` must not need `#[cfg(windows)]` / `#[cfg(unix)]`.

pub mod input;
pub mod shell;
// Only Windows reads through it; its tests run everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
pub mod vt_input;
