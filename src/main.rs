//! `wi`: wolf-ide, a terminal UI for running Claude Code sessions per project and task.
//!
//! Milestone 1 (docs/SPEC.md §9): one hard-coded task, a `claude` orchestrator on a PTY in the
//! main pane and the subagent column replaying its subagents' transcripts live.

mod app;
mod keys;
mod platform;
mod session;
mod subagent;
mod term;
mod transcript;
mod ui;

fn main() -> anyhow::Result<()> {
    app::run()
}
