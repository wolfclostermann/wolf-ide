# Agent handover: wolf-ide

## Metadata

- **Agent:** Claude Code (Opus 5.5)
- **Timestamp:** 2026-12-21
- **Branch:** `m1/scaffold` (Cargo scaffold + CI), with agent branches `m1/pty-core`,
  `m1/transcripts`, `m1/keyprobe` stacked on it
- **Status:** milestone 1 in progress.

## Milestone 1 plan

1. `m1/scaffold` (done): Cargo project, binary `wi`, module stubs, CI on windows/macos.
   vt100 is pinned to 0.16 because tui-term 0.3.4 renders that version.
2. In parallel:
   - architect → `m1/pty-core`: `term` (PTY + vt100 + reader thread + kill), `keys`, `platform`,
     `app`/`ui` event loop, orchestrator `claude --session-id <uuid>` (`WI_COMMAND` overrides).
   - architect → `m1/transcripts`: cwd slug, incremental JSONL tailing, event model, `meta.json`,
     subagent column model (SPEC §5.3), transcript format written into SPEC §5.
   - builder → `m1/keyprobe`: `src/bin/keyprobe.rs` to check bare-Ctrl reporting on Windows.
3. Then: review each branch; once the user agrees, merge them onto `m1/scaffold`. After that a
   builder renders subagent panes from the model and wires the watcher into the event loop.
4. M1 scope decision: no brief, no `SessionStart` hook and no resume yet, so `/clear` in the
   orchestrator loses its subagent folder until M4.

## Objective

Build wolf-ide (`wi`), a Rust TUI for running Claude Code sessions per Project → Task, with live
read-only panes for each subagent and a live build pane. Full spec: `docs/SPEC.md`.

## Completed work

- Design interview with the user (all branches settled); outcomes recorded in `docs/SPEC.md`.
- `docs/clanker-wrangler-spec.md`: the spec of the user's work tool that wolf-ide is rebuilt from.
- `CLAUDE.md`, `.claude/agents/{scout,builder,architect}.md`, `.claude/skills/delegate/SKILL.md`:
  model tiers for developing wolf-ide itself.

## Modified files & current state

All committed on `main`: `docs/SPEC.md`, `docs/clanker-wrangler-spec.md`, `CLAUDE.md`,
`AGENT_HANDOVER.md`, `.claude/agents/*.md`, `.claude/skills/delegate/SKILL.md`. The repo has no
remote yet.

## Gotchas / blockers

- **Subagent transcripts** live at `~/.claude/projects/<cwd-slug>/<session-id>/subagents/agent-<id>.jsonl`
  with a sibling `.meta.json` (`agentType`, `description`, `model`, `spawnDepth`, `finished`,
  `toolUseId`). Verified on this machine. **Thinking blocks are recorded with empty text**, so
  only `✻ Thinking…` can be shown.
- Transcripts are written a step at a time, not streamed: subagent panes update in bursts.
- clanker-wrangler is Unix-only in places (`libc` poll, SIGHUP, `$SHELL -l`, kitty keyboard
  double-tap). SPEC §2.1 lists the Windows replacements; double-tap Ctrl in Windows Terminal is
  unverified, so build a `keyprobe` early and keep `Ctrl-a` as the fallback.
- Windows path length: task worktrees default to the short root `C:\w`.
- No Rust project exists yet (`cargo init` is part of milestone 1); no CI yet.

## Next actions

1. Plan milestone 1 (SPEC §9): one hard-coded task, a `claude` orchestrator on a Windows PTY in
   the main pane, and the subagent column replaying that session's subagent transcripts live.
2. Set up the Cargo project, the checks in `CLAUDE.md`, and a GitHub Actions workflow building
   and testing on `windows-latest` and `macos-latest`.
3. Suggested split (use the `delegate` skill): architect for the PTY/event-loop core and the
   transcript-tailing design; builder for pane rendering and config; scout for crate API lookups
   and sampling real transcripts.
