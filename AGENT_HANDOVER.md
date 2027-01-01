# Agent handover: wolf-ide

## Metadata

- **Agent:** Claude Code (Opus 5.6)
- **Timestamp:** 2027-01-01
- **Branch:** `m3/viewer-panes`, from `m3/shells` (https://github.com/wolfclostermann/wolf-ide/pull/22), which is from
  `m3/closing` (https://github.com/wolfclostermann/wolf-ide/pull/21); neither is merged yet.
- **Status:** milestones 1 and 2 are merged. Milestone 3 (shell, viewer and editor panes) has an
  agreed plan, `docs/plans/milestone-3.md`. Steps 0 to 2 are merged and hand-tested. Step 3 (hiding and
  ending sessions, closing panes, `wi` without a session) is done on `m3/closing`, step 4 (shells) on
  `m3/shells`, and step 5 (viewer panes) on this branch, to be reviewed and tested by hand; step 6 follows.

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
- Mouse (merged from `m1/mouse`, hand-tested by the user): wheel scrolling, click-to-focus, drag-select copying via OSC 52,
  forwarding to programs that want the mouse, OSC 52 from panes. SPEC §4.4 "Mouse".
- The clanker-wrangler spec (the user's work tool that wolf-ide is rebuilt from) is kept out of
  the public repo at `~/Documents/wolf-ide-private/clanker-wrangler-spec.md`; it was removed from
  git history before the first push.

## How input reaches the screen

From a read-through by a Claude session run inside `wi` while hand-testing `m1/mouse`. Line numbers are for `eb9bf06` (same code as the `m1/mouse` merge into `m1/scaffold`).

```text
Windows: CONIN$ records → platform/input.rs → vt_input.rs        Unix: crossterm
  → App::handle_event → keys.rs / mouse.rs encode → Term::write → pty-writer thread → claude
claude → PTY → pty-reader thread → vt100 parser, output_seq += 1
agent-<id>.jsonl → Tail::poll → parse_line → SessionWatcher → Column, column_seq += 1
FrameKey changed → terminal.draw → ui.rs + subagent_view.rs
```

- **Main loop** (`app::run`, `src/app.rs:305-360`): `tick`, draw if the `FrameKey` changed (or on a
  resize, or once a second), wait up to 50 ms for input, handle it, then write OSC 52 to the real
  terminal. PTY output and transcripts don't wake the loop; it finds them by polling.
- **Threads:** console input, transcripts and drawing all run on the main thread. Only the PTY has
  threads of its own (`pty-reader`, `pty-writer`, `pty-reaper`, `src/term.rs:348-418`).
- **`vt_input::Parser`** has no clock and makes no system calls. Layer 1 (`feed_unit`, 119)
  decodes win32-input-mode sequences; layer 2 (`char_in`, 240) handles CSI, SS3, paste and mouse.
  The caller settles unfinished input with `expire` (189): 30 ms, or 1 s inside a paste.
- **Mouse:** `State::route` (`src/app/mouse.rs:85`) decides and is pure; `App::apply` (241) acts.
- **Resize:** the PTY is resized inside the draw, by `App::layout_frame` (`src/app.rs:219`).
- **`Tail::poll`** (`src/transcript.rs:83`): one stat when idle, reads from the saved offset, keeps
  partial lines, starts again if the file shrank or its first 256 bytes changed.

## Bugs found

All were traced in the code; none has been reproduced by running `wi`. **Bugs 1–9 are fixed**, merged
into `m1/scaffold` and hand-tested by the user (1–7 by architect on `m1/input-fixes`, 8–9 by builder on `m1/render-fixes`), each with
a regression test; **10–13 are fixed** in PR 3 (above), also with regression
tests; the unconfirmed ones are open. Unverified assumptions from the bug-6
fix, in SPEC §2.1: that conhost sends a pasted ESC as an Esc key press, and that xterm strips ESC
from bracketed pastes by default.

### Worth fixing first

1. **Bare Shift, Ctrl or Alt ends scrollback and clears the selection (Windows).** They arrive as
   `KeyCode::Modifier` presses (`src/platform/vt_input.rs:447-503`), and `handle_key` calls
   `typed_into_pane` before encoding (`src/app.rs:253`), though they encode to no bytes. SPEC §4.4
   says only a key *sent to the pane* does this. Fix: encode first, and call `typed_into_pane` only
   if there are bytes. **Affects the hand test.**
2. **A wheel event during a forwarded drag ends the forwarding** (`src/app/mouse.rs:145`). A
   release outside the pane then never reaches the program, against SPEC §4.4. Fix: keep
   `forwarding` set for wheel events. Check a second button press mid-drag too: the first release
   ends forwarding while another button is still down. **Affects the hand test.**
3. **Output can show up to 1 s late.** `last_key` is retaken after the draw (`src/app.rs:329`), so
   output parsed after the pane rendered but before that line counts as drawn. Fix: read
   `output_seq` before rendering and keep that value in `last_key`. The key is retaken because a
   resize may change it, so keep that behaviour for the other fields.
4. **Slow frames can corrupt input (Windows).** `Reader::poll` calls `expire` before looking for
   queued records (`src/platform/input.rs:236-241`). If a sequence is split across two reads and
   the frame between them takes 30 ms or more, its start is dropped and its tail is typed into the
   pane. How often is unknown. Fix: read queued records before expiring.
5. **Draining stops after one batch (Windows).** `poll(Duration::ZERO)` returns before reading the
   console (`src/platform/input.rs:242`), so a frame handles at most 128 records. This makes 4 more
   likely. Fix together with 4.

### Smaller

6. **An end marker inside a paste ends it early** (`src/platform/vt_input.rs:284-291`) and the rest
   is typed as keys. The stripping in `encode_paste` (`src/keys.rs:143`) runs too late to help.
7. **A paste loses a blank line where LF follows CRLF (Windows).** conhost sends CRLF as `\r` and LF
   as `\n`, so the two together look like one CRLF to `encode_paste` (`src/keys.rs:141`).
8. **Subagent prose loses its indentation.** `wrap` drops leading spaces
   (`src/subagent_view.rs:466-505`), which flattens indented code.
9. **The first line of many tool results shows twice**, as the summary and as the first body line
   (`src/transcript.rs:387-442`, drawn by `tool_lines`, `src/subagent_view.rs:373`). It happens for
   errors and wherever the summary comes from the text. Diffs are unaffected.
10. **A panic on a PTY thread restores the real terminal while the UI keeps drawing.** The panic
    hook covers every thread (`src/main.rs:98-104`).
11. **Raw mode stays on if `enter_terminal` fails partway:** `?` at `src/main.rs:49` skips
    `restore_terminal`.
12. **A transcript reset can be lost.** If the seek or read fails after `clear()`
    (`src/transcript.rs:104-111`), the next poll re-reads the file without reporting a reset, so
    the pane shows its content twice.
13. **Copied text can differ from what was selected:** a selection stores screen cells and the text
    is read on release (`src/app/mouse.rs:290-309`), so output that scrolls the pane mid-drag
    changes it.

### Unconfirmed

- A long transcript may stall typing: reading, parsing and drawing it share the main thread.
- An npm-installed `claude` may not start on Windows: portable-pty's lookup may pick the
  extensionless script over `claude.cmd`.
- Alt+numpad characters may be lost on Windows, as they arrive on the Alt key's release.

### Questions for the user

- ~~A paste in COMMAND mode is silently dropped.~~ Decided: still dropped, with the notice
  `Paste ignored in COMMAND mode` (SPEC §4.4 "Feedback", done on `m1/copy-feedback`).

### Test gaps

`app::run`, `App::handle_event`, `App::apply`, `src/platform/input.rs` and `src/ui.rs` have no
direct tests, and bugs 1 to 5 are mostly there. `vt_input`, `transcript` and `State::route` are
well covered. The panic hook is only tested through its message log (`panics::Log`), not by a real
background panic in a running `wi`.

## Gotchas / blockers

- **The repo is public.** Never commit the clanker-wrangler spec, real transcript content, or
  anything from the user's work.
- vt100 is pinned to 0.16 because tui-term 0.3.4 renders that version.
- Thinking blocks are recorded with empty text; transcripts are written a step at a time.
- `wi` refuses to run in a classic console window (SPEC §2.1), so test it in Windows Terminal.
- There is no Python on this machine; use Perl (Git Bash) or PowerShell for scripts.
- Nested subagent (spawnDepth > 1) parent linking is unverified against real data.
- Closing a pane ends what its program started (`platform::descendants`, SPEC §4.2), except what has a
  window or was started by a service, and on macOS what detached itself. Git Bash has everything break away
  from a job that allows it, hence the two nested ones. On macOS only CI runs that code; that it finds the
  commands of a real Claude there isn't tested.
- **Parked by the user:** after exiting Claude and leaving the main pane empty, the user saw COMMAND
  without the hint bar and with a wrong border. Not reproduced: the real `wi` with a real Claude in a
  150x40 pseudo-terminal drew both correctly after `/exit` or two Ctrl-C, with Ctrl-a or a double tap.
  The state it was seen in no longer arises after a normal exit, which ends the session now (SPEC §4.2); it
  still does when Claude fails.
  Unknown: window size, task or ad-hoc session, several sessions, Windows Terminal itself.
- With mouse capture on, Windows Terminal's own selection needs Shift.
- CI's stable Rust can be newer than the local one, with new clippy lints: run `rustup update
  stable` before the checks. GitHub's macOS arm64 runners sometimes aren't available; re-run
  the job (`gh run rerun <id> --failed`), or switch to `macos-15-intel` if it keeps happening.

## Next actions

The user runs real work in `wi`, several instances at once. How they will share the tracker is
settled in SPEC §3.4.

**Installed binary** (`~/.cargo/bin`): `wi.exe` is `755d10b` (PR 4). `wi-next.exe` is
`004ce0c` (milestone 3, step 2). After each merge to `main`, whichever isn't running is updated. `cargo install` can't replace a running `wi.exe`; `cargo build` is
fine, and `cargo run --bin wi` tests a branch without installing it.

1. **Following session changes:** done (`/clear`, `/resume`, `wi --resume <id>`).
2. **Not confirmed by hand:** drag-select in the main pane while Claude is writing (PR 3). Replies
   arrive in one lump, so the user couldn't test it and assumes it works until shown otherwise. The
   subagent pane was tested and works.
3. **Decision open, the user will handle macOS later: double-tap Ctrl on macOS.** The kitty flags lose composed text (Option+key, dead
   keys) because crossterm 0.29 doesn't parse "associated text", so they are opt-in
   (`WI_KITTY_KEYBOARD=1`, SPEC §2.1). Options: keep opt-in (recommended to the user, no answer yet),
   accept the loss, or read Unix input ourselves.
4. **Milestone 2:** done. Since milestone 3, step 3, `/exit` ends the session and `⏎` starts a new
   conversation; only after a failure does it resume. Hand
   tests not reported on yet, with real Claude in Windows Terminal:
   - Two `wi` instances on one tracker: opening the same task in both (warning, second `⏎`), and a
     task created in one showing in the other.
   - Two tasks on the same repo at once, each on its own branch.
   - The trust prompt on the first start of a task with several repos (SPEC §7.1).
   - `config` is loaded at start. Not read by anything yet: `restore_panes`,
     `[keys]` names and `layout.collapse_empty_workspaces`.
   - `brief::Input::wi_run` is false until milestone 4 (set in `app::open_task`).
   - Choices in step 8 that the user hasn't confirmed (SPEC §4.3 "Opening a task", §3.4): not
     opening without a brief; warning when the lock can't be checked; opening in the background
     when the user is in INSERT; what `⏎` does when Claude has exited; how notices queue.
   - The tests of `app::open_task` run real git and a script in place of Claude. The data folder
     can't be redirected on Windows, so running the `wi` binary uses the real one.
5. **Milestone 3:** `docs/plans/milestone-3.md`.
   - **Step 0** (the form picks a project's only repo,
     https://github.com/wolfclostermann/wolf-ide/pull/17) and **step 1** (`v` in the sidebar,
     https://github.com/wolfclostermann/wolf-ide/pull/18) are merged and hand-tested. Line breaks in
     Markdown follow standard Markdown: the user's decision.
   - **Step 2** (several panes, SPEC §4.2 "Tiling the main area") is merged
     (https://github.com/wolfclostermann/wolf-ide/pull/19) and hand-tested, but with one pane only, as
     nothing opened a second one then. With shells (step 4) the rest can be: see below.
   - **Scroll keys on a full-screen Claude** (SPEC §4.4 "Full screen"): the user runs Claude with
     `"tui": "fullscreen"`, where `Ctrl-u`, `Ctrl-d`, `g` and `G` did nothing in its pane. They now
     send Claude's own keys.
   - **Step 3** (`x` hides a session, `X` ends it, and `wi` without a session; SPEC §4.2 "Hiding and closing")
     is on `m3/closing` (https://github.com/wolfclostermann/wolf-ide/pull/21). The user has tested hiding, `X` with its
     question, the marks in the sidebar and quitting. Still to test by hand, added after that: a dev server
     that Claude started goes with `X`; `/exit` ends the session, and `⏎` then starts a new conversation;
     holding `X` for 1 s, and letting go before; the preview of a hidden task. The choices made when
     building it are listed there.
   - **A held key** is told from one pressed again by `keys::Held`. Use it for other questions that a second
     press answers.
   - **Step 4** (`!` opens a shell, `x` hides one and `X` closes it; SPEC §4.1 "Shell panes", §4.2 "Hidden
     panes") is on `m3/shells`. To test by hand: typing, `Ctrl-C`, the history and a full-screen program in
     `pwsh`; a build beside Claude; hiding it while it runs and bringing it back from the sidebar; three
     panes and more, `hjkl`, `z`, the mouse and resizing the window; `X` with a dev server running. Not
     tried with any real shell on macOS. `real_shells_can_be_used` (ignored) drives the real ones.
   - **Step 5** (`v` from a session opens the task's file in a pane; SPEC §4.1 "Viewer panes") is on
     `m3/viewer-panes`. Its choices aren't confirmed by the user, among them `Tab`/`Shift-Tab` going round
     the panes (since `j`/`k` scroll on a viewer) and a held `v`/`Esc` acting once. To test by hand: `v`
     from Claude and from a shell, scrolling and the wheel, editing TASK.md elsewhere meanwhile,
     `h`/`l`/`Tab`, holding `v` and `Esc`, clicking in INSERT, `z`, several Markdown files, and a narrow
     window.
   - **Noticed, not changed:** a held `Esc` in the new-task form asks and then discards, as its repeat
     counts as the second `Esc`.
   - **Next: 6.**

## What step 6 needs from steps 2 to 5

- **Pieces:** `tiling` (pure: `tile` lays out, `towards` finds the pane in a direction), `app::pane`
  (`Pane`, with a `Content`), `app::workspace` (the panes, focus, zoom, what was drawn where),
  `app::mouse` (routing by `PaneId`; one drag at a time in the workspace).
- **Opening:** `App::open_shell` (`app::shell`) is the example. `Workspace::open_pane(name, folder, areas, |size| content)`
  gives the size the pane will be drawn at and focuses it, in a session that is shown or not;
  `App::show_session` then shows that and leaves the sidebar. `App::session_for_shell` finds the session from wherever the
  focus is. `Workspace::free_name` numbers panes of one name. Use `App::areas(…)`'s last result, `self.areas`.
- **Folder:** where `!` from that pane starts. A viewer's is that of the pane it was opened from; an
  editor's is to be chosen.
- **No session:** `App::current` and `current_mut` give `None` when none is open; then the mode is COMMAND
  and `e` has nowhere to go. Go to INSERT with `App::insert`, not by setting `mode`: it moves off a
  viewer pane. `shown` and `shown_mut` are for tests.
- **`e` on a viewer pane** is to edit the file shown (SPEC §4.1). `App::viewer_pane_key` hands on what it
  doesn't use. The file is `Viewer::dir` and the name of `Page::File`; on the list, there is the
  selection. The viewer over the main area takes its own keys (`App::viewer_key`), where `e` does nothing.
- **Hidden sessions** are in `App::hidden`, not in `App::workspaces`: whatever must cover every session
  (looking after it, finding it by id or task) goes through `App::sessions`, `session` or `session_mut`.
- **Closing and hiding** (`app::closing`): `Pane::can_hide` is true for a pane with a program. One whose
  program has ended closes on the next tick, with a notice if it failed at once (`Pane::failed_start`).
  `Workspace::running` counts the panes with a program for the warning on ending a session. If the pane
  typed into goes and the focus falls to a viewer, `App::leave_insert_on_viewer` goes to COMMAND.
- **`X` on an editor is to ask first:** `App::focused_session` and `on_hidden_pane` close a pane at once.
  `Confirm` there is for a session only: have it name a session or a pane, and the pane say whether it asks.
  Mind what `end_focused` does with a held `X`.
- **Hidden panes** are in `Workspace::hidden`, not in `panes`: what must cover every program looks at both. Their
  rows in the sidebar have `Row::pane` and no `Row::workspace`. `Sidebar::selected_owner` is the row they belong to.
- **Editors:** `Content::Term`. `platform::program::find` finds the program, and `Config::shell` shows how to add an
  optional command to the settings. The title shows the pane's folder after its name (`ui::title_spans`); an
  editor's should have its file.
- **Tests:** `term::tree_tests::Tree` gives a pane a program that has started another, and says whether they
  run. `app::pane::tests::no_program` is a pane without a program.

Branch new work from `main`, once this is merged.
