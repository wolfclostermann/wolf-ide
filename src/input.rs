//! The real terminal's input, as crossterm-shaped [`Event`](ratatui::crossterm::event::Event)s
//! (SPEC §2.1 "Terminal input"). Use this, never `crossterm::event` directly: on Windows `wi`
//! reads the console's VT input itself so pastes arrive as one `Event::Paste`.
//!
//! - [`enable`] after raw mode is on, [`enable_keyboard`] after entering the alternate screen,
//!   [`restore`] before leaving it and turning raw mode off (also from the panic hook; safe to
//!   call twice).
//! - [`poll`] / [`read`] as crossterm's `event::poll` / `event::read`.
//! - [`set_mouse_capture`] turns mouse reporting on or off.
//! - [`bare_modifiers`] says whether bare modifier presses and releases are reported (double-tap
//!   Ctrl needs them).
//! - [`describe`] says which reader is in use (for `keyprobe`).

#[allow(unused_imports)] // `describe` is only used by keyprobe, the rest only by `wi`
pub use crate::platform::input::{
    BareModifiers, bare_modifiers, describe, enable, enable_keyboard, poll, read, restore,
    set_mouse_capture,
};
