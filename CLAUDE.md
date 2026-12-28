# wolf-ide

A personal Rust terminal UI (binary `wi`) for running Claude Code sessions organised as
Project → Task → agents and shells, with live panes for every subagent and a build pane.

- **Specification:** `docs/SPEC.md`. It is the source of truth; behaviour not in it is a question
  for the user, not a guess. Record decisions back into it.
- **Design it is rebuilt from:** the clanker-wrangler spec (the author's work tool), kept
  **outside the repo** at `~/Documents/wolf-ide-private/clanker-wrangler-spec.md` because the repo
  is public. Never copy it, or quote it at length, into the repo. Rebuild from the spec; there is
  no source to copy. Agents working off this machine won't have it: `docs/SPEC.md` must stand on
  its own for anything they need.
- **Milestones:** `docs/SPEC.md` §9. Current progress and next steps: `AGENT_HANDOVER.md`.

## Delegation

Before spawning any subagent, use the `delegate` skill (`.claude/skills/delegate/`): route work to
`scout` (Haiku), `builder` (Sonnet) or `architect` (Opus) by complexity, and say which took each
task. The orchestrating session plans, reviews and talks to the user.

## Platforms

- **Windows first.** Develop and run on Windows (PowerShell); every feature must work there.
- **macOS must keep compiling and passing tests**, checked in CI from the first commit. Keep
  platform differences behind small `#[cfg(windows)]` / `#[cfg(unix)]` modules, one per concern
  (PTY reading, killing processes, default shell, opening files).
- No `libc`-only code paths outside those modules.

## Code

- Rust edition 2024, stable toolchain. Crates as `docs/SPEC.md` §2.
- One concern per module; the module list in the clanker-wrangler spec §3.2 is the starting shape.
- Idle costs nothing: redraw only on change, poll files by mtime (SPEC §5.1 for transcripts).
- Never write user files wholesale: surgical writes to tracker files only (clanker-wrangler §5.3).
- Git operations follow clanker-wrangler §7 / SPEC §3.2: branch from the remote default, delete
  only provably merged branches, never touch dirty worktrees or remotes.

## Shell

- Never glob with an unquoted variable in bash (`rm $TMP/*.bak`). Quote every variable, and
  delete only exact paths you created.

## Checks

Run before every commit and report the result:

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all
```

(Once `wi run` exists, run them through it: `wi run -- cargo test --all`.)

## Git

- Default branch `main`. Never work on `main` directly: branch per piece of work.
- Subagents work on their own branch or worktree, as the orchestrator briefs them.
- Commit only when the task or the user says to; merge only when the user says to.
