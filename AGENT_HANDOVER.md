# Agent handover: wolf-ide

## Metadata

- **Agent:** Claude Code (Opus 5.5)
- **Timestamp:** 2026-12-24
- **Branch:** `m1/scaffold` (milestone 1, PR into `main`); `m1/mouse` stacked on it, awaiting the
  user's hand test
- **Status:** milestone 1 functionally complete. Public repo
  https://github.com/wolfclostermann/wolf-ide; PR https://github.com/wolfclostermann/wolf-ide/pull/1
  is green on Windows and macOS. Test build of `m1/mouse`:
  `.claude/worktrees/mouse/target/release/wi.exe`.

## Objective

Build wolf-ide (`wi`), a Rust TUI for running Claude Code sessions per Project → Task, with live
read-only panes for each subagent and a live build pane. Full spec: `docs/SPEC.md`.

## Completed work (milestone 1)

- Scaffold, CI (fmt, clippy, test on `windows-latest` and `macos-latest`).
- `term`: orchestrator `claude --session-id <uuid>` on a PTY (ConPTY), reader/writer threads,
  answers ConPTY's start-up cursor query, exit polled through the child handle.
- `keys`: crossterm key events → xterm bytes; `Ctrl-a` enters COMMAND mode.
- `input` + `platform/{input,vt_input}`: on Windows, VT input with win32-input-mode, so pastes
  arrive whole and bare Ctrl is visible. Tested by the user in Windows Terminal (over RDP).
- `transcript`, `subagent`, `subagent_view`: live subagent column (SPEC §5), tested by the user.
- `keyprobe` binary for checking what a terminal reports.
- `m1/mouse` (not merged): wheel scrolling, click-to-focus, drag-select copying via OSC 52,
  forwarding to programs that want the mouse, OSC 52 from panes. SPEC §4.4 "Mouse".
- The clanker-wrangler spec (the user's work tool that wolf-ide is rebuilt from) is kept out of
  the public repo at `~/Documents/wolf-ide-private/clanker-wrangler-spec.md`; it was removed from
  git history before the first push.

## Gotchas / blockers

- **The repo is public.** Never commit the clanker-wrangler spec, real transcript content, or
  anything from the user's work.
- vt100 is pinned to 0.16 because tui-term 0.3.4 renders that version.
- Thinking blocks are recorded with empty text; transcripts are written a step at a time.
- No `SessionStart` hook yet: `/clear` in the orchestrator loses the subagent folder until M4.
- Nested subagent (spawnDepth > 1) parent linking is unverified against real data.
- With mouse capture on, Windows Terminal's own selection needs Shift.
- CI's stable Rust can be newer than the local one, with new clippy lints: run `rustup update
  stable` before the checks. GitHub's macOS arm64 runners sometimes aren't available; re-run
  the job (`gh run rerun <id> --failed`), or switch to `macos-15-intel` if it keeps happening.

## Next actions

1. User hand-tests `m1/mouse` (wheel, drag-copy to the Mac over RDP, subagent panes); then merge
   it onto `m1/scaffold`.
2. Merge the milestone 1 PR into `main` once CI is green and the user agrees.
3. Milestone 2 (SPEC §9): tracker and task worktrees, the sidebar, the new-task form, the brief.
