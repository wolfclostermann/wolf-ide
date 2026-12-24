//! The real terminal's input, as crossterm-shaped [`Event`](ratatui::crossterm::event::Event)s
//! (SPEC §2.1 "Terminal input"). Use this, never `crossterm::event` directly: on Windows `wi`
//! reads the console's VT input itself so pastes arrive as one `Event::Paste`.
//!
//! - [`enable`] after raw mode is on, [`restore`] before it is turned off (also from the panic
//!   hook; safe to call twice).
//! - [`poll`] / [`read`] as crossterm's `event::poll` / `event::read`.
//! - [`set_mouse_capture`] turns mouse reporting on or off.
//! - [`describe`] says which reader is in use (for `keyprobe`).

#[allow(unused_imports)] // `describe` and `set_mouse_capture` are only used by keyprobe so far
pub use crate::platform::input::{describe, enable, poll, read, restore, set_mouse_capture};
