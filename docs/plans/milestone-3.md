# Milestone 3 plan: viewer, shell and editor panes

**Status: agreed with the user on 2026-12-28.** `docs/SPEC.md` is the source of truth; the decisions below
are recorded there (§4.1, §4.2). All steps are built. Steps 0 to 2 are merged; step 3 is on `m3/closing`, step 4 on
`m3/shells`, step 5 on `m3/viewer-panes`, step 6 on `m3/editors`.

**Goal:** read and edit a task's file, and run commands in its worktree, without leaving `wi`.

## Decisions

1. **`v` reads the selected task's TASK.md**, or a project's PROJECT.md, whether or not the task is
   open. It fills the main pane, renders the Markdown, scrolls with the usual keys and the wheel,
   and follows changes to the file. `v` or `Esc` closes it. If the folder holds other Markdown files,
   `v` lists them first, with TASK.md at the top.
   From an open task's own panes, `v` opens the same thing as a pane beside Claude.
2. **`!` opens a shell** in the focused pane's folder, so for a task with one repo in its worktree. On
   a selected task that isn't open it does nothing but say so.
3. **`e` edits** the file being viewed, or the selected task's file, in a pane. The program is the new
   `editor` setting, else `$VISUAL`, else `$EDITOR`, else `edit` on Windows (it comes with Windows 11)
   and `vi` on macOS.
4. **A shell or editor pane closes** when its program ends. Claude told to end (`/exit`) is as `X` below,
   without the question; after a failure its pane stays, showing `exited` (agreed on 2027-01-01).
5. **Panes share the main area** of their task and never move to another workspace, since a workspace
   is a task: one fills it, more are tiled in at most two rows, none smaller than
   `min_pane_width` × `min_pane_height`. When another doesn't fit, the one focused longest ago
   collapses to a one-line row at the bottom, and opens again when focused, as subagents do.
   This differs from clanker-wrangler, which moves panes that don't fit to the next workspace.
6. **Moving:** `h` `j` `k` `l` go to the pane in that direction, on from the main area to the sidebar and
   the subagent column. Typing in INSERT goes to the focused pane. Yellow and cyan borders mean what
   they do now. `z` zooms the focused pane and back.
7. **`x` hides** the focused pane, whose program goes on running; on Claude's pane, the whole session.
   `⏎` in the sidebar brings either back. **`X` closes** a shell at once (both decided by the user on 2027-01-01: "closing a
   shell: x should hide, X should close"). A viewer closes with either, and an editor asks before `X`.
   On Claude's pane `X` ends the session, and asks for a second `X` first, or for
   holding it 1 s (agreed on 2027-01-01). Hiding or ending the last session leaves the sidebar and an empty main pane.

## Steps

| # | Step | Agent | Needs |
| --- | --- | --- | --- |
| 0 | **The form picks a project's only repo** by itself | builder | – |
| 1 | **Reading files** (`v` in the sidebar): Markdown rendering, scrolling, following the file. Replaces the preview's drawing | builder | – |
| 2 | **Several panes in a workspace**: tiling, focus, zoom, collapsing, sizes, mouse and selection per pane. Claude's pane is still the only kind | architect | – |
| 3 | **Hiding and ending** sessions (`x`, `X`), closing panes, and `wi` without any session; a closed pane ends what its program started too | architect | 2 |
| 4 | **Shell panes** (`!`) | builder, architect reviews | 2, 3 |
| 5 | **Viewer panes** (`v` in an open task) | builder | 1, 2, 3 |
| 6 | **Editor panes** (`e`) and the `editor` setting | builder | 4, 5 |

**Order:** 0 and 1 first, since 1 is useful by itself. 2 can be built beside 1. Step 2 is the riskiest: it
reworks `app::workspace` and the mouse code, so it merges on its own before anything uses it.

Each step is its own branch and PR, with the usual checks.

## Tests

- **Reading:** a file that changes, shrinks, disappears or isn't UTF-8 while it is shown; long lines,
  wide characters, tables and code blocks in a narrow pane.
- **Tiling:** every pane has the PTY size it is drawn at; no pane below the minimum; a window shrunk and
  grown again gives the same layout; one resize per pane, not one per frame.
- **Input:** keys, pastes and mouse reach the focused pane only.
- **Closing:** a program started from a closed shell is gone too; ending the last session leaves `wi`
  usable; the task's lock is released.
- **Hiding:** the same live session or shell comes back, with what it wrote meanwhile; no second Claude for a hidden
  task; quitting ends hidden sessions and shells.
- **By hand:** `edit` in a pane (keys, mouse, saving), a build in a shell beside Claude, and hiding, ending
  and reopening a task.

## Not in this milestone

`wi run` and the build pane (4). A second agent for a task and new ad-hoc agents (`n`), swapping
(`HJKL`), `panes.json`, attention flags and archiving (5).
