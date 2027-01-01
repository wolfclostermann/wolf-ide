# wolf-ide: specification

wolf-ide (binary `wi`) is a personal, cross-platform terminal UI for running Claude Code sessions
on software work. It is a **tiling manager for Claude sessions with an organisational layer**:
work is organised as **Project → Task → agents and shells**, and for each task you can watch the
orchestrator session, every subagent it spawns, and the builds and tests they run.

It is **rebuilt from the clanker-wrangler spec** (a private document kept outside this repo at `~/Documents/wolf-ide-private/clanker-wrangler-spec.md`,
a work tool by the same author), not from its source. Where this document says "as clanker-wrangler", the behaviour in that spec applies
unchanged; this document records what is different or new.

There is no built-in code editor. Hand edits open in the user's editor, in a pane (§4.1 "Editor panes").

---

## 1. Goals and non-goals

**Goals**

1. Run an orchestrator Claude session per task and **see what all its subagents are doing**, live,
   in panes that look like ordinary Claude sessions.
2. **See builds and tests as they run**, including ones started inside subagents.
3. Keep work organised by project and task, in plain files that people and agents both edit.
4. Work the same on **Windows and macOS**.

**Non-goals**

- A code editor, language servers, or anything else a classic IDE does.
- Driving agents through an API. Agents are programs on a pseudo-terminal, as clanker-wrangler.
- A product for other people: one user, no onboarding, config by hand.

---

## 2. Technology

As clanker-wrangler §2: **Rust (edition 2024)**, `ratatui` + `crossterm`, `portable-pty`, `vt100`,
`tui-term`, `pulldown-cmark`, `toml` / `toml_edit`, `serde_json`, `fuzzy-matcher`, `chrono`,
`directories`; on Windows `windows-sys` (console input, §2.1; job objects, §3.2 and §4.2), and on Unix `libc`
(sessions and process groups, only in `platform::process`, §3.2, and `platform::descendants`, §4.2). Not needed: `ureq` (no Jira).

### 2.1 Platforms

Built and used on **Windows first**; macOS compiles and runs its tests in CI from the first commit.

| clanker-wrangler (Unix) | wolf-ide |
| --- | --- |
| `libc` `dup` + `poll` on the PTY master, 500 ms timeout | A blocking reader thread per pane on `portable-pty`'s reader (ConPTY on Windows). It exits on EOF / error, or when the pane's weak references are gone after the next read. |
| SIGHUP, wait 200 ms, SIGKILL, reap | End the program with what it started (§4.2 "Ending what a program started") on a short-lived thread, then wait. Same "no zombies, no UI stall" rule. |
| `$SHELL -l` | `pwsh` on Windows (falling back to `powershell`, then `cmd`), `$SHELL -l` on macOS (falling back to `/bin/zsh`), or the `shell` setting (§4.1 "Shell panes"). |
| Double-tap Ctrl via kitty keyboard protocol | The detector is `keys::DoubleTap` (§4.4 "Double-tap Ctrl"). On Windows, win32-input-mode (below) reports bare Ctrl press / release in every console host; in the fallback without it the detector is off. On macOS it is off by default and opt-in through the kitty protocol (`WI_KITTY_KEYBOARD=1`, below), pending a decision. Where it is off a notice says so; `Ctrl-a` always works. |
| `open` / `xdg-open` | `open` on macOS, `start` (via `cmd /c start ""`) on Windows. |

PTY details settled in milestone 1:

- **Terminal queries are answered.** ConPTY asks for the cursor position (`CSI 6 n`) when a
  pseudoconsole starts and runs nothing until it gets an answer. Every pane therefore answers
  `CSI 6 n` (cursor position), `CSI 5 n` (`CSI 0 n`) and primary device attributes `CSI c`
  (`CSI ? 1 ; 2 c`, a VT100, so a program probing for newer keyboard protocols falls back to legacy
  keys at once). Other queries go unanswered.
- **Exit is polled too.** ConPTY gives the reader no EOF when the child exits, only when the
  pseudoconsole closes, so each tick also asks the child handle (non-blocking); that gives the exit
  code. On drop, a short-lived thread kills, waits, and only then closes the PTY (closing a ConPTY
  can block).
- **Input goes through a writer thread** per pane, so a program that stops reading can't stall the
  UI.

**Terminal input** (settled in milestone 1). All input comes through one seam, `input::poll` /
`input::read` (plus `enable`, `enable_keyboard`, `restore`, `set_mouse_capture`), yielding
crossterm `Event`s, so `keys` and `App::handle_event` don't know the platform.
`input::bare_modifiers` says whether bare modifier presses and releases are reported (`Unknown`,
`Reported`, `NotReported(why)`); the event loop passes it to the app each pass.

- **macOS:** crossterm's reader, in legacy keyboard mode by default, so bare modifiers aren't
  reported and double-tap Ctrl is off (with a notice).
  - **Double-tap Ctrl on macOS (provisional, opt-in).** With `WI_KITTY_KEYBOARD=1`,
    `enable_keyboard` (called after entering the alternate screen: terminals keep one flag stack
    per screen) probes `supports_keyboard_enhancement` and, if supported, pushes the kitty flags
    disambiguate + report event types + report alternate keys + report all keys as escape codes;
    `restore` pops them, also from the panic hook. Alternate keys fold Shift into the character
    (Shift+1 arrives as `!`), and every key re-encodes to the same legacy bytes for the pane
    (tested in `keys`). Not the default because under "all keys as escape codes" the terminal
    sends no text, only key events ("report associated text" carries it, and crossterm 0.29
    doesn't parse that field): text a key composes, such as Option+L for `@` on a German Mac
    layout, dead keys and input-method text, would be lost. **Open for the user:** keep it
    opt-in, accept the loss, or read the associated text ourselves (our own Unix input reader,
    as on Windows).
- **Windows:** crossterm reads console records there and never reports a paste (a pasted newline
  arrived as Enter). `wi` reads the console itself (`platform::input`, `platform::vt_input`):
  - The console input mode becomes `ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT` (QuickEdit
    kept as the user had it), and `wi` asks for **win32-input-mode** (`CSI ? 9001 h`). conhost
    then encodes every key event, press and release, bare modifiers included, as
    `CSI Vk;Sc;Uc;Kd;Cs;Rc _`, so keys keep their exact modifiers (Shift+Enter, Ctrl+Backspace,
    AltGr as Left Ctrl + Right Alt) and the Esc key needs no timeout. The mode is conhost's, so it
    works the same in every terminal built on ConPTY; ConPTY
    does not pass `CSI ? 9001 h/l` on to the terminal.
  - Records are read with `ReadConsoleInputW`: key-down characters are the VT input; records the
    console did not translate (window size, focus, and in the fallback below releases and bare
    modifiers) are decoded directly. Each poll first reads everything queued (in batches of 128),
    even with a zero timeout, and only then settles a sequence that has waited past its timeout,
    so a slow frame between two reads can't split a sequence whose rest is already queued
    (`platform::input_poll`, tested on every platform).
  - **Pastes:** `wi` enables bracketed paste; both Windows Terminal and conhost's own paste then
    wrap the text in `CSI 200 ~` … `CSI 201 ~`. In win32-input-mode the markers arrive as
    injected text (`Vk` 0) and the pasted characters as key presses (a CRLF as one Enter, LF as
    Ctrl+Enter); the parser collects the characters of every key press between the markers into
    one `Event::Paste`. Each key press is one line break, so both Enter and Ctrl+Enter become CR
    (a CRLF line followed by an LF one keeps both breaks, not one CRLF). Only injected text can
    end a paste: an end marker inside the pasted text arrives as key presses and stays text. In
    plain VT input (the fallback below, and macOS) the two can't be told apart, so the first
    `CSI 201 ~` ends the paste, as for any terminal program; terminals are expected to keep it out
    of pasted text (xterm, for one, strips ESC from bracketed pastes by default). A paste split
    across reads is joined; one whose end marker never comes is delivered after 1 s of quiet.
  - **Fallback** (a conhost without win32-input-mode): plain VT input, decoded the same way
    (`CSI` / `SS3` keys with xterm modifiers, `ESC` prefix as Alt, control bytes as Ctrl). A lone
    `ESC` counts as the Esc key after 30 ms of quiet, or at once when the next record arrives.
    Bare modifiers still come as raw records; Shift+Enter is indistinguishable from Enter there.
    `wi` takes a key press decoded before any win32-input sequence as the sign of the fallback
    (`Parser::press_seen` without `win32_seen`; a release doesn't count, as the release of the
    Enter that started `wi` can come before the mode is on), and turns double-tap Ctrl off there
    with a notice, since the raw records' order against the VT text is unverified. Until the
    first key press it is `Unknown` and the detector runs.
  - **Mouse:** SGR (`CSI < b;x;y M/m`) and X10 (`CSI M bxy`) reports become `Event::Mouse` with
    wheel and modifiers. `set_mouse_capture` turns reporting on through VT, not crossterm's
    `EnableMouseCapture`, which on Windows resets the console mode and loses VT input.
  - `restore` sends `CSI ? 9001 l` and puts the console mode back, on exit and from the panic
    hook.
  - No crate covered this without a large dependency tree (termwiz brings terminfo and more;
    crossterm's VT parser is private): the parser is about 550 lines (plus tests) in `platform::vt_input`, tested on
    every platform. `windows-sys` (already in the tree via `portable-pty`) provides the console
    calls.
- `keyprobe` reads through the same seam (`--crossterm` for crossterm's reader, `--mouse` for
  mouse reports).

**Classic console.** `wi` refuses to start in a classic Windows console window (conhost's own
window), with a message pointing to Windows Terminal and exit code 1; `wi --version` still works.
The check (`platform::console`) is that `GetConsoleWindow` gives a visible window of class
`ConsoleWindowClass`. Terminals built on ConPTY give a hidden pseudo-console window instead, so
Windows Terminal (also as the default terminal), WezTerm, VS Code and the like are accepted.
`keyprobe` is a diagnostic and doesn't refuse.

**Panics** (`panics`). A panic on the main thread puts the terminal back, then prints. A panic on
any other thread leaves the UI running, so the terminal stays as it is: a notice names the thread
(`Internal error in pty-reader: a pane may be stuck, details on quit`) and the message is printed
once the terminal is back. A start that fails partway also puts the terminal back.

### 2.2 Version

`wi --version` / `-V` prints `wi <version> (<short hash>[-dirty] <commit date>)`, e.g.
`wi 0.1.0 (bc7c128 2026-12-24)`, so an installed binary can be traced to its commit. `-dirty`
means tracked files had uncommitted changes at build time. Without git, or outside a checkout, it
prints `wi 0.1.0 (unknown commit)`; the build never fails over git. `build.rs` runs `git` (no
dependencies), sets `WI_GIT_*` env vars and reruns when HEAD, the branch ref, `packed-refs`, the
index or the sources change (paths come from `git rev-parse`, as `.git` is a file in worktrees).
The flag is checked first in `main()`, before the terminal is touched.

**Other arguments** (`cli`): `wi --resume <session id>` starts the orchestrator on an existing
session of the current folder (§7.3). `wi session-hook <file>` is internal (§7.3). Anything else is
an error, so that a mistyped `--resume` doesn't start a new session.

---

## 3. Data model and files

### 3.1 Tracker

Plain Markdown with front matter; parsing, surgical writes, ids and 2 s mtime polling as
clanker-wrangler §5.3–5.4.

```
<tracker>/
├── projects/<project-slug>/
│   ├── PROJECT.md
│   └── tasks/<task-slug>/
│       ├── TASK.md            # plus any notes / scratch files for the task
│       └── …
└── archive/projects/<project-slug>/tasks/<task-slug>/
```

`<tracker>` is `tracker.dir` in `config.toml`, default `~/Projects/tracker` on every OS: the files
are the user's documents, so they live where they can be browsed, opened in an editor and backed
up. `wi`'s own state stays in the data folder (§3.3).

**PROJECT.md**

```markdown
---
id: p7k2qa
repos:                       # the project's repos: folder name → main checkout
  - kroak-time-pro: ~/Projects/kroak-time-pro
  - kroak-protocol: ~/Projects/kroak-protocol
build: ./scripts/check.ps1   # optional default for `wi run` suggestions
---
# Project title

## Summary
## Notes
```

**TASK.md**

```markdown
---
id: k3f9x2
priority: 0
repos:                       # a subset of the project's repos (by name)
  - kroak-time-pro
completed: 2026-12-30        # set when archived
---
# Task title

## Summary
## Progress
- [ ] …
## Notes
```

There is no ticket table in the MVP. (Later: GitHub issues in the same table shape.)

**Ids** go into branch names (§3.2) and lock file names (§3.4), so an id written by hand is kept only
if it is 1 to 32 characters, all ASCII letters, digits, `-` or `_`, and starts with a letter or
digit, and it isn't a Windows device name such as `con`. Any other counts as missing and is replaced. Ids that differ only in case are duplicates.

- A file without an id is given one once it has been left alone for 3 s, since a save may still be
  under way; at most five files per poll.
- A file that can't be given one (read-only, or held open by another program) is tried again every
  10 s. Until then it shows no id, also where its own is a duplicate.
- A folder reached twice through a link is one file with one id: the later path shows none.

**Reading and editing:**

- Files in UTF-16, or whose front matter is never closed, are listed but never edited, and get no id.
  A `repos: [` list that goes on over several lines is not read, and can't be edited.
- Whether a line still says what the user saw (§3.4) is judged by its value: a changed comment after
  it is no conflict, and is kept.

**New projects and tasks:**

- A new task's priority is the project's highest plus one, so it comes last of those that have one.
- Without repos the file says `repos: []`. Repo names can't contain `:`.
- Lines of the summary that would start a heading or a code block get a leading `\`. `#123` is
  not a heading and stays as typed.
- A crash while writing can leave a `.wi-<uuid>.tmp` file behind. It is ignored, and not deleted.

### 3.2 Task worktrees

All of a task's worktrees sit **together**, one per repo, named after the repo:

```
<worktrees root>/<project-slug>/<task-slug>/<repo-name>/
```

- The root is `worktrees.root` in `config.toml`; default `C:\w` on Windows (short, to stay well
  inside the 260-character path limit with build folders such as `target/`), `~/w` on macOS.
- Each worktree is on branch **`wolf/<task-id>/<task-slug>`** (same name in every repo; `-2`,
  `-3` only if taken), branched from the repo's remote default branch (`origin/HEAD`, else
  `main`), as clanker-wrangler §7. The default branch is fetched first, for at most 15 s; if that
  fails the branch starts from what was last fetched, and a notice says so.
- Because repos are siblings, **`../other-repo` from one repo resolves to the task's own worktree
  of the other**, so interconnected repos build against each other's in-progress branches.
- A task with one repo uses the same layout (one subfolder).
- Worktrees are created when the task's first agent or shell starts, and reused after that.
- **Archiving** (MVP): refuse while an agent runs in the task; remove clean worktrees; delete a
  branch only if provably merged (no commits ahead, squash-merged, or the head of a merged PR), as
  clanker-wrangler §7. Dirty worktrees, unmerged branches and remotes are left alone and listed.

Details settled with `git` (milestone 2). Each repo is handled on its own: one that fails is reported
with its reason, and the others go on.

**Reuse.** What is at the worktree's path decides:

- A worktree of this repo is used as it is, on whatever branch the user has switched it to. Nothing
  is fetched.
- Nothing, or an empty folder: a worktree is created. If git still has a record of a deleted worktree
  there, the record is dropped first (`git worktree remove` without `--force`, for that path only).
  It is kept, and the repo fails, if it is locked, or if it was on a commit that no branch has.
- Anything else (files, another repo, a worktree git can't read) is left alone and the repo fails.

**Branch names:**

- A name is *taken* in a repo if the branch is checked out somewhere other than the task's own path
  (a deleted worktree still on record elsewhere counts), or if another branch's name rules it out.
- If the task's branch (or a `-2`, `-3` of it) is checked out in the **main checkout**, the repo
  fails and the reason says to switch that to another branch first. A new branch would start
  without the user's work.
- The task's own branch without a worktree is not taken: it is picked up, with a notice. So is one
  that exists only on `origin`, as last fetched; it then tracks that branch. New branches
  have no upstream, so that a plain `git push` can't go to the default branch.
- "Same name in every repo": a name taken in one repo is used in none of those that need a new
  worktree. Worktrees that exist keep their branch, and a repo added to the task later takes the name
  they are on, if that is the task's name or a `-2`, `-3` of it.
- Characters a branch name can't have become `-` (only folders named by hand have any).
- Renaming a task's folder changes its worktrees' path and branch name. The old ones stay, and a
  notice names the old branch.

**Start of a new branch:** `origin/HEAD`, else `main`, in `refs/remotes/origin/`, or if that is
missing the local branch. Starting from anything but a fresh fetch gives a notice, also when there is no
remote called `origin`. If there is no such branch, the repo fails; `wi` doesn't guess another name.

**Main checkouts** are given by full path (or `~`) and must be the top folder of a git repo: a folder
merely inside one (a versioned home folder, say) is refused.

**Running git** (`platform::process`, `git::command`):

- Git gets no terminal: a hidden console of its own on Windows, its own session on macOS. Prompts are
  off for credentials, askpass programs and OpenSSH (`BatchMode`, added to the user's own SSH
  command). What would have asked fails instead, and the reason is in the notice.
- A time limit ends git and everything it started: a job object on Windows, the process group on
  macOS. 15 s for fetching, 15 min for checking out, 30 s for anything else.
- The user's git hooks run as usual. If one fails after the worktree was made, the worktree is
  used, with a notice.
- The work runs on background threads (`git::Job`), which the event loop polls. If `wi` quits
  meanwhile, a git command under way still finishes, so no worktree is left half checked out; later steps
  aren't started, and opening the task again does the rest.
- Submodules are not initialised.

### 3.3 Data folder

From `directories` (per OS). As clanker-wrangler §9: `config.toml`, `panes.json`,
`sessions/<pane-key>.json`, `recent.toml`, `crash.log`; plus `open/` (§3.4) and `builds/` (§6).

Config sections: top level (`projects_root`, `scan_depth`, `command`, `shell`, `editor`, `restore_panes`,
`scrollback`, default 10 000 lines), `[keys]`, `[layout]`, `[worktrees]` (`root`, `branch_prefix` = `wolf/`),
`[tracker]` (`dir`, `brief_agents`), `[subagents]` (§5.4).

**`config.toml`** (`config`):

| Section | Key = default |
| --- | --- |
| top level | `projects_root = '~/Projects'`, `scan_depth = 3`, `command = "claude"`, `shell = ""` (the user's own, §4.1), `editor = ""` (`$VISUAL` and so on, §4.1), `restore_panes = true`, `scrollback = 10000` |
| `[keys]` | `mode_toggle = "double-ctrl"`, `double_tap_ms = 350`, `command_key = "ctrl-a"` |
| `[layout]` (cells) | `min_pane_width = 80`, `min_pane_height = 12`, `sidebar_width = 24`, `collapse_empty_workspaces = true` |
| `[worktrees]` | `root` (§3.2), `branch_prefix = "wolf/"` |
| `[tracker]` | `dir` (§3.1), `brief_agents = true` |
| `[subagents]` | §5.4; `collapse_finished_after` in seconds, `default_mode` `"full"` or `"messages"` |

- A missing file is written with every setting commented out, so later defaults still apply. It
  is put in place without ever replacing a file, and an existing one is only read.
- What can't be used keeps its default and gives a warning naming the key: a wrong type or value,
  an unknown key. A file that isn't valid TOML or UTF-8 gives all the defaults.
- `command`, `shell` and `editor` are a string, split at spaces, or a list of strings. `projects_root`, `tracker.dir`
  and `worktrees.root` must be full paths once a leading `~` is expanded.
- Key names (`mode_toggle`, `command_key`) are checked by what binds them, not on loading.

### 3.4 Several instances

Several `wi` instances may run at once and share one tracker. None is in charge, and any of them can
open any project or task.

- **Reading:** each instance polls the tracker by mtime (§3.1), so a change made by another
  instance, an agent or an editor shows within about 2 s.
- **Writing:** an edit is an operation on named lines ("set `priority` from 2 to 1"), never a saved
  copy of the file. The instance re-reads the file and applies the edit to what is there now. If
  the lines being edited are no longer what the user saw, nothing is written: a notice says so and
  the new content is shown. The result goes to a temporary file, the original is checked once more,
  and the temporary file is renamed over it. A change landing between that check and the rename
  would be lost; without locks, which editors and agents wouldn't honour, that can't be ruled out.
  That goes for an editor that `wi` opened too (§4.1): these writes go on while it has the file, and
  what it does about a file that changed underneath it is its own business.
- **Ids:** two instances may give the same new file an id at once. After writing one, an instance
  uses the id it reads back. Of two files with the same id, the one whose path sorts first keeps it.
- **Task open elsewhere:** an instance with a task open holds an OS file lock on
  `<data>/open/<task-id>.<instance-id>.lock`. Opening a task that another instance has locked shows
  a warning, and a second confirmation opens it anyway. The OS drops the lock when a process dies,
  so a file that can be locked is left over from a crash, and is deleted. Details (`task_lock`):
  - An instance takes its own lock first and then looks for others', so of two opening a task at
    once at least one is warned. The lock goes once the task's Claude is gone, on closing and on
    quitting.
  - Opening any task clears the leftovers of all tasks, but only files named exactly
    `<task-id>.<uuid>.lock` in that folder.
  - The second `⏎` counts from 0.5 s after the last one (so a double press doesn't) until 10 s after the
    warning. Later it warns again. A held one doesn't count, as far as that can be told (`keys::Held`,
    §4.2 "Holding `X`").
  - If the lock can't be taken or the others' can't be read, whether the task is open elsewhere
    isn't known: that gives the same warning, and a second `⏎` opens the task without a lock.
- **Opening a task again at once** after ending it: its lock is let go only when the old Claude is
  gone, which can take longer than a lock is tried for (about half a second). The instance then goes on
  with the lock it still holds, and gives no warning.
- **Worktrees:** an instance locks `wi-worktrees.lock` in the repo's git folder while it creates one, and
  looks again once it has the lock. If creating one still fails because it now exists (made by
  another program), it looks again and reuses it. A worktree that git is still filling is waited for,
  for up to 30 s.

---

## 4. Panes, layout and input

### 4.1 Pane kinds

As clanker-wrangler §4.1 (agent, shell, editor, viewer; no settings pane in the MVP), plus:

| Kind | Content |
| --- | --- |
| **Subagent** | A read-only replay of one subagent's transcript (§5) |
| **Build** | The task's `wi run` output and run history (§6) |

**Viewer, shell and editor panes** (agreed with the user on 2026-12-28; milestone 3, which is built: all
below, and `x` and `X`, §4.2 "Hiding and closing"):

- **Viewer (`v`):** the selected task's TASK.md or project's PROJECT.md, whether or not the task is
  open. It fills the main pane, renders the Markdown, scrolls with the usual keys and the wheel and
  follows changes to the file; `v` or `Esc` closes it. If the folder holds other Markdown files, `v`
  lists them first, with TASK.md (or PROJECT.md) at the top. From an open task's own panes, `v` opens
  the file as a pane beside Claude.
- **Shell (`!`):** in the focused pane's folder. On a selected task that isn't open it only says so.
- **Editor (`e`):** the file being viewed, or the selected task's or project's file. The program is the
  `editor` setting, else `$VISUAL`, else `$EDITOR`, else `edit` on Windows and `vi` on macOS.
- A shell or editor pane closes when its program ends. Claude told to end (`/exit`) takes its session
  along (§4.2); after a failure its pane stays, showing `exited`.
- **`x`** hides a shell or editor pane, whose program goes on running, and on Claude's pane the whole session.
  **`X`** closes a shell at once, along with what it started, and ends the session after a second `X` or on
  holding it. An editor asks before `X` too, as it may hold unsaved text. A viewer has nothing running, so
  both close it (§4.2 "Hiding and closing").
- Each task has one orchestrator for now: starting another agent (`n`) is milestone 5.

**Shell panes** (settled when building them: `app::shell`, `platform::shell`, `platform::program`;
milestone 3, step 4).

- **Opening:** `!` in COMMAND opens a shell beside Claude, focused and in INSERT, in the folder that the
  focused pane was started in: a `cd` in a shell isn't followed. From a subagent it is the folder Claude was
  started in.
- **From the sidebar** it opens in the session of the selected task or agent, in Claude's folder, and shows that
  session, bringing it back if it is hidden. The row of a hidden pane stands for its session. On a task that isn't open, a
  project or nothing a notice says so. While a file is being read `!` does nothing, as most keys there.
- **Which shell:** the `shell` setting, else the first there is: on Windows `pwsh`, `powershell`, `cmd`
  (`%ComSpec%`); on macOS `$SHELL`, `/bin/zsh`, `/bin/sh`, each with `-l`. A configured one gets only the arguments given there, and there is no
  falling back from it. Programs are looked for on the `PATH` that the pane gets.
- **If it can't be started**, or the folder is gone, a notice says why, and nothing else changes: the session
  selected isn't shown either.
- **Title:** `pwsh 2 · web · …`: the shell's name, with the lowest free number from 2 on if the session has another of that name,
  hidden ones included; the folder; then the window title it sets, cut to 30 cells, unless that is only the
  path of the shell itself, as Windows sets it; and its status.
- **Environment:** that of `wi`, and on Windows with what the registry has for new terminals. What a Claude
  Code session sets for the programs it starts (`CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, …) is taken out for
  every pane, for a `wi` started from one; what the user sets for Claude Code stays. The variable that `wi` gives the Claude of a task (§7.1)
  isn't given to shells.
- **It fails at once:** if a program ends with an error within 2 s of starting, a notice gives its exit code and the
  first line on its screen, as the pane is gone. (Windows PowerShell takes 0.8 s to refuse a bad option.)
- **Checked with real shells** on Windows (`real_shells_can_be_used`, not run in CI): `pwsh`, Windows PowerShell, `cmd` and Git Bash take
  typing, `Ctrl-C`, the arrow keys and a new size, and Git Bash ends on `Ctrl-D`. Not tried with any on macOS.
  Programs inherit on Windows whether to heed `Ctrl-C`: in a `wi` started by something that had it off,
  it does nothing in the panes either.

**Editor panes** (milestone 3, step 6; `app::editor`, `platform::editor`). `e` and the order of the
programs were agreed with the user; the rest was chosen when building them and isn't yet confirmed.

- **Which file:** in the viewer, over the main area or in a pane, the file shown, or in its list the
  selected one. In the sidebar the selected task's TASK.md or project's PROJECT.md; on a hidden pane's
  row its task's. From Claude's pane, a shell, an editor or a subagent, the session's task's TASK.md.
  An agent without a task, and a file that isn't there, get a notice.
- **Where:** in a pane beside Claude, focused, in INSERT. From the sidebar (also what the viewer over the
  main area was opened from) in the task's own session if that is open, showing it and bringing it back if
  hidden; for a project, or a task that isn't open, in the session shown; with none shown, a notice says
  that an open one is needed. The viewer over the main area closes; a viewer pane stays, so that the
  change is seen there.
- **One editor per file:** if a pane that `e` opened has the file, in any session, `e` shows and focuses
  that one, bringing it and its session back if they are hidden. An editor started by hand in a shell
  isn't known of.
- **Which program:** the `editor` setting, else `$VISUAL`, else `$EDITOR`, else `edit` on Windows and `vi`
  on macOS. All are split at spaces, as `command` is, so `code --wait` works (a variable that quotes a
  path with spaces doesn't: set `editor` to a list). A blank one counts as not set. The file's full path
  is added as the last argument, and no shell is involved. The program is looked for as a shell is. If it
  isn't there, a notice names it and where it was set, and the next isn't tried; without the platform's
  own, the notice says to set `editor`. Windows runs a batch file (`code.cmd`) through `cmd`, so one isn't
  given a file name with `%`, or without a space and with `&`, `|`, `<`, `>` or `^`.
- **A windowed editor has to wait** until the file is closed (`code --wait`): the pane closes when the
  program ends, and what that had started and shows no window yet is ended with it (§4.2). Closing the
  pane of one leaves its window.
- **Folder:** it is started in the file's folder, and `!` from it starts a shell there.
- **Title:** `edit TASK.md · Fix login · idle`: the program and the file, which is also what its row in
  the sidebar is called, numbered like shells if the name is taken; the task or project, cut to 30
  cells; and its status. Neither the folder nor the window title it sets.
- **If it fails at once**, the notice is that of a shell.
- **`x`** hides it. **`X`** asks first while its program runs, as ending a session does: `X again, or
  holding it, closes "edit TASK.md": changes that aren't saved are lost` (§4.2). It closes by itself when
  the program ends.
- **Hints:** `e edit` where it applies: in the sidebar on a task or project with a session to edit in, on a
  pane of a session with a task, and in the viewer. It comes after what 80 columns showed without it, so
  it is seen in wider windows.
- **Checked with Microsoft Edit** on Windows (`real_edit_shows_the_file_and_can_be_quit`, not run in CI):
  it shows the file and quits on `Ctrl-q`. Not tried with `vi` on macOS.

**Reading from the sidebar** (settled when building it: `markdown`, `viewer`, `viewer_view`,
`app::viewer`; milestone 3, step 1).

- **Opening:** `v` in COMMAND with the sidebar focused, on a task or a project, open or not. On
  anything else there (an ad-hoc agent, say) a notice says what to select. Away from the sidebar `v`
  opens a pane instead ("Viewer panes", below).
- **Where:** over the main pane's cells only. No PTY is resized and the orchestrator keeps running; its
  output doesn't redraw the screen meanwhile. It is the focused pane (yellow border), and in a narrow
  window the sidebar no longer lies over it. A task whose worktrees are ready while a file is being
  read starts in the background, with a notice, as in INSERT.
- **List:** of the `.md` files directly in the folder, `TASK.md` / `PROJECT.md` first, the others by
  name, only if there are others. `j`/`k` and the arrows move (also `Ctrl-d`/`Ctrl-u`, `g`/`G` and the
  wheel), `⏎` opens, `v` or `Esc` cancels. It is read when opened, not followed.
- **Keys** while reading: `j`/`k` and down/up by a line, `Ctrl-d`/`Ctrl-u` by half a page, `g`/`G` to
  the top and bottom, the wheel over it by 3 lines. `v`, `Esc` or `h` close it, back to the sidebar with
  the same selection. The title shows the lines above (`↑N`) and below (`↓N`).
- **Closing by doing something else:** `i`, double-tap Ctrl, `l`, `s`/`S`, `N`, the number of a
  workspace, and a click on the sidebar or the subagent column close it first and then do what they
  do. `Ctrl-a` closes it and goes to INSERT, but sends nothing to the program. `q` quits. Other keys
  do nothing, and a paste is dropped with its notice.
- **Nothing reaches the covered pane:** no key, paste, click, drag, move or wheel. **Text can't be
  selected** in the viewer yet.
- **Rendering:** Markdown with tables, task lists and strikethrough. Headings by style, without their
  `#` (H1 bold and underlined, H2 bold cyan, deeper bold). Soft line breaks are spaces. Task items show
  `[ ]` / `[x]`, quotes a bar, links their text with the address after it. Code keeps its spacing; a
  line that doesn't fit is cut at a space where it can be and goes on behind `↪`. A table is drawn in
  columns, their cells wrapped down to 8 cells a column; where that doesn't fit, each row is shown as
  `heading: value` lines. Front matter is shown dimmed, as written. HTML is shown dimmed as text.
- **Safety:** control characters (so escape sequences) and the marks that reorder text are dropped,
  also those written as character references. Tabs are four spaces. Bytes that aren't UTF-8 show as
  `�`.
- **Following:** every 2 s while open, the file is read again if its mtime or length changed, or it was
  written in the last 3 s. The view stays at the same line, or the end if the file is now shorter. A
  file that is gone or can't be read gets a message, and is shown again, where it was, once it is back.
  If the task's or project's folder is renamed, it is found again by its id.
- **Size:** only the first 256 KiB are read (whole lines), and a line at the top and bottom says so.
  Reads happen on the UI thread, which the cap keeps short.

**Viewer panes** (milestone 3, step 5; `app::viewer`, drawn by `viewer_view` as above). The choices
here were made when building it and aren't yet confirmed by the user.

- **Opening:** `v` in COMMAND with the focus on a pane of an open session, Claude's or a shell's, or on
  its subagent column, opens the session's task's TASK.md in a pane beside Claude, focused, in COMMAND. A
  session has one at most: if it has one already, `v` focuses that. An agent without a task, and a task
  that isn't in the tracker any more, get a notice that there is no task file to read.
- **It reads like the viewer above:** the same rendering, list of several Markdown files (inside the
  pane), scrolling, following, messages and size limit. The title is `TASK.md · Task · ↑N ↓N`, then
  `· zoomed`; collapsed, `▸ TASK.md · Task`. **Text can't be selected**, as there.
- **Keys** with it focused: `j`/`k` and down/up by a line, `Ctrl-d`/`Ctrl-u` by half a page, `g`/`G` to
  the top and bottom, `⏎` to open from the list. `v`, `Esc`, `x` and `X` close it at once, also from the
  list, and the focus goes to the pane focused before it. `z` zooms it.
- **Leaving:** `h`/`l` and left/right go as from any pane, `Tab`/`Shift-Tab` to the next and previous
  pane (§4.2), `s`/`S` to a subagent, and a click elsewhere. `j` and `k` scroll here, so `Tab` is the way
  to a pane above or below it.
- **Never INSERT:** there is nothing to type into. `i`, a double tap of Ctrl and `Ctrl-a` in
  COMMAND focus Claude's pane and go to INSERT there, `Ctrl-a` sending nothing. A click on it in INSERT
  focuses it and goes to COMMAND. If the pane being typed into ends and the focus falls to it, the mode
  becomes COMMAND, and keys do nothing until none has come for 0.5 s, as when Claude ends (§4.2).
- **The wheel** over it scrolls it by 3 lines, focused or not.
- **Its folder**, where `!` from it starts, is that of the pane it was opened from; from a subagent,
  Claude's.
- **It stays** with its session while that is hidden, and when its Claude is started again. It runs
  nothing, so the warning on ending a session doesn't count it.
- **Its file is followed only while it is seen:** not in a session that isn't shown, collapsed, zoomed
  away or under the viewer over the main area. Seen again, it is looked at at once if that is due.
- **A focused viewer pane counts as reading:** a task that gets ready starts in the background.

### 4.2 Task layout

Each open task has its **own workspace** (`1`–`9` switch tasks) in the task layout:

```
┌ sidebar ──────┬ orchestrator (main) ───────────────┬ subagent ──────────────┐
│ ▾ project     │                                    │ kroak-architect · opus │
│   ● task ◀    │  claude on a PTY                   ├ subagent ──────────────┤
│   ○ task      │                                    │ kroak-builder · sonnet │
│ ▾ project     │                                    ├ subagent ──────────────┤
│   ! task [you]│                                    │ ✓ scout · done 0m41    │
│               │ ❯                                  ├ build ─────────────────┤
│               │                                    │ test ⠋ 212/340  1m20   │
└───────────────┴────────────────────────────────────┴────────────────────────┘
```

- The **main area** (left) holds the orchestrator. Extra panes for the task (shells, viewers, a
  second orchestrator) are tiled into it (below).
- The **right column** holds subagent panes, with the build pane at the bottom.
- With a second orchestrator, its subagents join the same column, tagged with which orchestrator
  spawned them.
- Panes not tied to a task (ad-hoc agents) use clanker-wrangler's plain auto-tiling workspaces.

**Tiling the main area** (agreed with the user on 2026-12-28; milestone 3, step 2). A workspace is a
task, so its panes never move to another one, unlike clanker-wrangler's. One pane fills the area; more
are tiled in at most two rows, none smaller than `min_pane_width` × `min_pane_height`. When another
doesn't fit, the one focused longest ago collapses to a one-line row at the bottom, and opens again when
focused. `h` `j` `k` `l` go to the pane in that direction, and on from the main area to the sidebar and the
subagent column. INSERT types into the focused pane. `z` zooms the focused pane and back.

- **`Tab` / `Shift-Tab`** in COMMAND focus the next or previous pane of the main area, wrapping, in the
  order they are laid out when all are open: the order they were opened in, Claude's first. Collapsed ones
  are among them and open. That order, unlike that of what is on the screen, doesn't change as panes
  open and collapse, so pressing again reaches each. With one pane, a zoomed one (as `h` `j` `k` `l`, which
  reach no other pane then), the sidebar or a subagent focused, or the viewer over the main area, they do
  nothing. No program is ever sent them from COMMAND.

Settled when building it (`tiling`, `app::pane`, `app::workspace`):

- **Layout:** two go side by side if both get the minimum width, else one above the other. More go in
  two rows, the upper one with the odd one, or in a single row where the height allows no second.
  The minimums include the border, and the width counts only for panes side by side: one above
  another is as wide as it would be alone. As many are open as fit, each collapsed one costing a line. The
  open ones, then the rows, are each in the order they were opened, Claude's first, whichever is
  focused: moving the focus among the open ones moves none of them.
- **It is a pure function** (`tiling::tile`) of the area, the panes, when each was last focused, and the
  minimums, so shrinking and growing a window gives the same layout.
- **Too small:** where not even two fit, one is open and the others are rows. With the defaults, a window
  needs 25 lines to show two panes one above the other, and 264 columns for side by side. The open pane keeps at least 3 lines; rows without
  room aren't drawn, but the keys still reach them.
- **Collapsed row:** `▸ name · title · status`, dim; a shell's has its folder after the name.
- **Zoom** gives the focused pane the main area, not the sidebar or the subagent column. The rows are
  hidden too, and its title says `zoomed`. It lasts until `z`, until a pane is opened or brought back, or until it is
  hidden, closed or the only one left, and each
  workspace has its own. With a single pane, or the focus on the sidebar or a subagent, `z` only shows
  a notice.
- **Sizes:** each open pane's PTY gets the size it is drawn at, once per change, just before that
  frame. A collapsed or zoomed-away one keeps its size until it is drawn again, like one in the
  background. A new pane starts at the size it will be drawn at.
- **Output** of a collapsed or zoomed-away pane is parsed, and its exit noticed, without redrawing.
- **Only the focused pane shows its cursor.**
- **Claude's pane** is always the first. The session, `exited`, the status in the sidebar and the
  task's lock go by it alone. Starting it again (§4.3) replaces that pane and keeps the others, hidden ones too,
  running, with the focus on it, or left where it is if the user is typing or reading.
- **A pane need not have a program** (the viewer, §4.1 "Viewer panes"): it takes the focus, but nothing
  is typed into it, and the mode isn't INSERT while it has the focus.

**Several workspaces** (milestone 2, step 4; `app::workspace`). `App` holds a list of `Workspace`s
and which one is shown. Each holds one orchestrator with its session, subagent column,
selection and scrollback, and the panes beside it (above); the mode and the notices are the app's.

- A workspace that isn't shown keeps running: its output is parsed, its exit noticed, and its
  session and subagents followed (§5.1). Its output doesn't redraw the screen.
- **Sizes:** a PTY in the background is resized when it is next shown, just before that frame is
  drawn, not while the window changes. Claude redraws its whole screen on every resize, and dragging
  a window edge gives many. The cost is one such redraw after switching, inside the resize grace
  window, so it doesn't count as work.
- **Opening** one puts it after the others and shows it (a task's: §4.3 "Opening a task"). If the command can't be started, or the
  folder doesn't exist (`portable-pty` would silently use the home folder), nothing changes.
- **Hiding or ending** one moves the numbers of those after it down. If it was shown, the one after it
  is, else the one before ("Hiding and closing", below).
- A Claude that is told to end ends its session; one that fails leaves its pane, showing `exited`
  ("Hiding and closing", below).
- **Quitting** ends all of them at once, hidden ones too, with what they started, and waits at most 2 s in
  total.
- **`q` while an editor runs**, in any session, hidden ones included, warns first: `q again quits: 1 editor
  is open, and changes that aren't saved are lost`. Another `q` from 0.5 s to 5 s after the last one
  quits; a held one doesn't count, and any other input takes the warning back. Without editors `q` quits
  at once. Closing the terminal window asks nothing.

**Hiding and closing** (decided with the user on 2027-01-01; milestone 3, step 3; `app::closing`). `x` takes
something off the screen, `X` ends it. Both are for COMMAND, and for a session they act on the one whose
Claude's pane is focused, or that is selected in the sidebar. A session is its workspace: Claude and the
panes beside it.

| | `x` | `X` |
| --- | --- | --- |
| **A session** | Hides it: it leaves the main area, and everything in it goes on running | Ends it: Claude, the panes beside it and what they started |
| Asks first | no | yes, for a second `X`, or for holding it |
| In the sidebar | still listed, marked `◁` | its task isn't open any more; an agent without a task goes |
| `⏎` on it there | brings back the same live session | starts a new conversation |
| **A pane beside Claude's** | hides it, and its program goes on ("Hidden panes", below); closes one without a program | closes it at once, ending its program and what that started; an editor asks first |

Settled when building it:

- **A pane beside Claude's** is hidden or closes at once, without asking, but for `X` on an editor (below).
  The focus falls to the pane focused before it. A drag or selection in it ends, copying nothing. The mode
  stays as it is.
- **`X` on an editor** whose program runs, focused or on its hidden row, asks first, as it may hold text
  that isn't saved. The answer is as for a session: another `X` from 0.5 s on while the warning shows, or
  holding it for 1 s, and the same takes it back. The warning goes if the editor ends by itself. After
  closing one, a key still held does nothing to what has the focus next.
- **It closes by itself** when its program ends, whatever the exit code and also in the background or hidden. In
  INSERT, typing then goes to the pane the focus falls to.
- **`X` asks first:** a notice says what would end (`X again, or holding it, ends “name”, with Claude,
  1 pane beside it and 1 hidden pane`, and with editors running also `; changes that aren't saved in 1
  editor are lost`), and another `X` does it. That counts from 0.5 s after the last one, so a double press
  doesn't, and only while the notice shows, 5 s. Any other key (`x` too), a
  click, the wheel or a paste takes the warning back. Moving the mouse, a bare Shift, Ctrl or Alt and what
  programs do don't, but a double tap of Ctrl does.
- **Holding `X`** for 1 s ends the session too (the user's wish, 2027-01-01; `keys::Held`). The time is
  `wi`'s own, whatever the delay and rate at which keys repeat.
  - **Held** means that the key repeats and wasn't let go in between. Repeats arrive as presses, so on
    Windows, where releases are reported (§2.1), a press without a release since the last one is a repeat,
    unless 1.2 s have passed (the longest delay that can be set there is 1 s).
  - **A release can get lost**, when the window loses the focus. So nothing ends by a timer: it ends
    when a repeat arrives 1 s or more after the press, which shows that the key is down still. That may be
    up to one repeat late, and costs nothing while no key is held. Losing the focus, if the terminal
    reports it, counts as letting go.
  - **Let go before that**, the warning stays for a separate second `X`. Letting go of Shift first makes the
    key repeat as `x`, which is ignored until it is let go too.
  - **Without releases** (macOS, unless the keyboard protocol is on) presses less than 0.5 s apart are one
    that is held. If the first repeat takes longer, it counts as the second `X` and ends the session then.
    `x` within 0.5 s of `X` does nothing there, and quick single presses of `x` or `X` hide or close only one pane.
  - **It acts once:** on a pane beside Claude's, and on a session in which nothing runs. What is
    shown next is left alone. So does `x` held.
- **`X` without asking** if nothing runs in it any more: Claude has exited, and so has every other pane, hidden ones included.
- **Claude told to end is `X` without the question** (decided with the user on 2027-01-01): `/exit`, or
  Ctrl-C or Ctrl-D twice. The session goes, with the panes beside Claude's, the hidden ones and the lock, and `⏎` on its
  task starts a new conversation. Also in the background, hidden, and without a task. A notice says so.
  - Told to end is exit code 0. Real Claude does that for all three, and exits with 1 when it can't resume
    (2.1.358 on Windows, `real_claude_exits_with_0_only_when_told_to`).
  - **Not while an editor runs** in the session, shown or hidden: Claude's pane then stays, showing
    `exited`, a notice says that the session ends when the editor is closed, and it ends once no editor
    runs in it. Shells don't delay it. Meanwhile `⏎` on its task starts Claude again, in a new
    conversation as after any `/exit`, and the editor stays; an agent without a task can't be started
    again. Its mark in the sidebar is the red `×`.
  - **Any other exit** (a crash, a failed start, killed from outside) leaves the pane showing `exited`, for
    what it says to be read, and `⏎` resumes (§4.3). So does one whose code isn't known: on macOS the end
    of the output can come first, and the session then goes when the code does. A program ended by a
    signal counts as code 1.
  - In INSERT on that session, the mode becomes COMMAND, so that what is being typed can't land in the
    session shown next. Nor are those keys commands (`q` would quit): they do nothing until none has
    come for 0.5 s.
  - Nothing else is disturbed: the form, a file being read, and another session stay as they are.
  - One being started again (§4.3) stays until the next Claude has its place.
- **In the sidebar** both act on the session of the selected task or agent, shown or not, and the sidebar
  stays focused. On anything else a notice says why they do nothing.
- **On a subagent** they only give a notice: a subagent has no process of its own.
- **A task being started again** (§4.3) is neither hidden nor ended until it has started; a notice says so.
- **An ended conversation** isn't deleted. But opening its task starts a new one; the old one can be
  taken up with Claude's `/resume`.
- **The task's lock** goes once Claude is gone (§3.4), so the task can be opened again at once.
- **After hiding or ending a session** both keys do nothing until they are let go and 0.5 s have passed since
  the last press, or another key was pressed. Otherwise a held key could go on to close a pane of the session shown next.
- **Capital or not** goes by the character alone: some terminals report Shift with a capital, others don't,
  and Caps Lock makes one without it.
- **While a file is being read** over the main area (§4.1) both do nothing. A viewer pane is a pane
  like the others, and both close it.

**Hidden panes** (decided by the user on 2027-01-01: "closing a shell: x should hide, X should close"; the
details settled when building it). `x` never ends a program. The workspace keeps them in a list of their own
(`Workspace::hidden`), so that tiling, focus, zoom, the mouse and the key hints only ever see the others.

- **`x`** shows a notice saying how to get it back. The others are tiled without it.
- **In the sidebar** each has a row of its own, under that of its task or agent and further in, with `◁` and
  its program's status. Panes that aren't hidden have none, to keep the sidebar short. Those of a folded project's tasks aren't
  listed.
- **On its row** `⏎` shows its session, bringing that back too if it is hidden, with the pane focused and the mode still
  COMMAND. `X` closes it at once; `x` only says that it is hidden already. The preview and `v` are those
  of its task, as on the task's own row; for an agent without a task there are none.
- **Its row goes** when it is brought back, closed or ends. If it was selected, its task or agent is then.
- **It is looked after** like one in the background: its output is read, its end noticed, its clipboard writes
  dropped. It keeps its size until it is drawn again. Only its row redraws anything.
- **Coming back** it has its old place among the panes, by the order they were opened, and its scrollback.
- **Hiding or bringing back the session** leaves which of its panes are hidden as it was, and so does starting its
  Claude again. Ending the session and quitting end them too, and the warning counts them.

**Hidden sessions.** `App` keeps them in a list of their own (`App::hidden`), so that all that goes by
number or position can't reach one. What goes by session looks at both lists (`App::sessions`).

- **Hiding** shows a notice saying how to get it back. A drag in progress ends, as on a switch of workspace.
- **Numbers:** a hidden session has none, and those after it move down. Brought back it goes last. In the
  sidebar, agents without a task are listed in the order of their numbers, then the hidden ones.
- **It is looked after** like any in the background: its output is read, its session and subagents
  followed at the slow rate (§5.1), panes whose program ends closed, its clipboard writes dropped and its
  task's lock kept. Only its row in the sidebar redraws anything.
- **Coming back** it has its panes, focus, zoom, scrollback and subagents as they were. Its PTYs keep their
  size while hidden, whatever the window does, and are fitted just before the first frame.
- **Opening its task** is what brings it back, so there is never a second Claude on it. Another task
  doesn't resume a conversation that a hidden session is in (§4.3).
- **Claude fails while hidden:** it stays listed, and `⏎` does what it does for any exited one (§4.3): a task
  is started again, resuming its conversation. It stays hidden until the new Claude starts, and then
  comes back last, or in the background if the user is typing or reading. An agent without a task comes
  back showing `exited`.
- **`x` on a task whose Claude has exited** hides it too, so that `⏎` resumes it, while `X` and then `⏎`
  starts a new conversation. **An agent without a task** can't be started again, so once nothing runs in
  it `x` closes it.
- **Its task is previewed** in the sidebar like one that isn't open (§4.3), as its Claude isn't there to see.
  After hiding the last session from its row, that covers the text of the empty main area.
- **On a hidden one** selected in the sidebar, `x` gives a notice, and `X` ends it as above.

**Without a session** on the screen (decided with the user on 2026-12-28), once the last one is hidden or
ended, `wi` goes on with the sidebar, an empty main area that says how to open a task or bring a hidden
session back, and an empty subagent column, all at the same places as before.

- The mode is COMMAND and the sidebar has the focus. There is nothing to type into, so `i`, `Esc`,
  `Ctrl-a` and a double tap of Ctrl only say so, and `l` stays in the sidebar. Clicks and the wheel on
  the empty areas do nothing; a paste is dropped with its usual notice.
- The preview, the viewer, the form, opening tasks and quitting work as always. A task that is ready while
  a file is being read starts behind it, with the notice for the background.
- The status line has no session id, and its hints are the sidebar's, without `x` and INSERT, and with
  `X end` only if there are hidden sessions.
- `wi` still starts with a session of its own (§4.3).

**Ending what a program started** (`platform::descendants`; `X`, a pane closing itself, starting Claude
again in the place of an exited one, and quitting). All off the UI thread. What was made to outlive the
program is left alone, since Claude Code has a background service that sessions in other terminals
share, and a shell may start anything.

- **Windows:** a job object, which the program is put in right after it is created. All in it is ended,
  except what has a visible window, and what that started: a browser opened by following a link, or an
  editor started from a shell, would otherwise go too, with the user's work. `start cmd` and the like
  should count as having no window where Windows Terminal is the default (not tried). A program that has only
  just started and shows no window yet is ended.
  - Asking to be outside the job (breakaway) doesn't save a program without a window. Git Bash asks that
    for everything it starts whenever the job allows it, so a dev server that Claude had started ran on.
    A job that doesn't allow it makes such a start fail. So there are two jobs: the outer, without limits,
    is the one that is ended; the inner allows breakaway, which then only leads out of the inner one. If
    the inner can't be made, the outer allows it: rather a program left behind than one that won't start.
  - This also ends helpers that a command left running for later: `ssh-agent`, `gpg-agent`, build
    daemons. They start again when needed. Only what a service started, or a window, stays.
  - The gap between creating the program and putting it in the job: ConPTY doesn't let the program run
    before its cursor query is answered (§2.1), which `wi` does only afterwards. So nothing is known to
    get away; that this holds for every version of Windows isn't verified.
- **macOS:** everything in the session (`setsid`) that the program leads. SIGHUP, up to 250 ms to tidy
  up, then SIGKILL, also for programs started with `nohup`. What has a session of its own is left alone,
  as that is how programs detach, with one exception: shells in a session of their own that come from the
  program, by parent, with what they started. That is how Claude Code runs its commands there. It ends
  them itself on SIGHUP (read in 2.1.100: it lists the children with `pgrep`, level by level), but only
  while it runs, which is 250 ms here. What a command left behind whose shell had already ended isn't
  found, nor is any of it if Claude had exited before. Only type-checked on Windows; CI runs the tests.
- **Claude Code's background service** (2.1.358, checked on Windows on 2026-12-30): `claude --bg` in a pane
  has it started through WMI, so it is never in the pane's job. It and its session went on when the pane
  was closed, and the Claude in the pane ended. Not checked: `←` and `/background` in a running session,
  commands that such a session took along, and macOS.
- **`wi` crashing** ends no more than before: the terminals close, and what doesn't depend on them stays.

### 4.3 Sidebar

Projects, each unfolding to its tasks; then ad-hoc **Agents**. Task markers: `●` an agent is
working, `○` idle, `!` with `[you]` when an agent needs attention, `✓ all done`. Status
inference and attention as clanker-wrangler §4.3.

Plain `wi` starts Claude in the current folder, as an ad-hoc agent listed under **Agents**, with the
tasks in the sidebar beside it. `wi --resume <id>` does the same with an existing session.

Settled when building it (`sidebar`, `sidebar_view`, `app::sidebar`; milestone 2, step 5):

- **Rows:** each project (`▾` unfolded, `▸` folded) with its tasks under it, both in tracker order
  (priority, then title), then the heading `Agents` and the open workspaces that are no task's,
  named after their folder. A task or agent has `●` while its orchestrator is working, a red `×` if
  that has failed (§4.2), else `○` (also a task that isn't open), and a task being opened has `◌`. After its name,
  the workspace in the main pane has `◀` and a hidden one (§4.2) `◁`. `!` and
  `✓ all done` wait for attention flags (milestone 5). Long names are cut with `…`. Projects start
  unfolded, and folding lasts until `wi` quits.
- **`x`** hides the session of the selected task or agent, **`X`** ends it (§4.2 "Hiding and closing").
- **Hidden panes** have rows under their task or agent (§4.2 "Hidden panes").
- **Selection:** follows its project or task by id (by file while it has none) through tracker
  changes. If it goes, the one now at that place is selected; a task moved into a folded project
  selects the project. The first time the sidebar is focused it selects the workspace shown.
- **`⏎`:** folds or unfolds a project; shows an open agent or task, hidden or not, and focuses the main pane;
  opens a task that isn't open, or whose Claude has failed (below).
- **Preview:** while the sidebar is focused in COMMAND and a task that isn't open, or is hidden (§4.2), is
  selected, the main pane shows its title, project, priority, repos, progress and the text of TASK.md, rendered
  as the viewer does (§4.1) without its front matter and first `# ` heading, and cut at the bottom
  (no scrolling: `v` reads it). Only its first 32 KiB are rendered. The orchestrator underneath
  keeps running and keeps its size.
- **Width:** `layout.sidebar_width` (24). It has its own column while that leaves the panes at
  least 80 columns (a window of 104 with the default). In a narrower one it is hidden, and drawn
  over the left of the panes only while focused in COMMAND, so no PTY is resized by focusing it.
- **Tracker:** `tracker.dir` is polled every 2 s on a thread of its own (`tracker::watch`); the
  screen is redrawn when the rows or the preview change. A missing folder isn't created.
- **Config:** `config.toml` is loaded at start, and its warnings show as notices, one by one.
  `command` replaces `claude` (the session arguments are added to it); `WI_COMMAND` replaces the
  whole command line.

**Opening a task** (`app::open_task`; milestone 2, step 8). `⏎` on a task that isn't open here:

1. Reads its TASK.md and PROJECT.md afresh. A task without an id has to wait for one (§3.1).
2. Takes its lock, or warns (§3.4).
3. Makes sure of its worktrees in the background (§3.2). Meanwhile the row has `◌`, the status line
   says `Opening “<title>”: 1/2 worktrees` before the key hints, and everything else can be used,
   including opening other tasks. Another `⏎` on the task only says that it is being opened. There
   is no way to cancel it except quitting.
4. Reads the files again, writes the brief, starts Claude (§7.1) at the size of the main pane and
   shows it, staying in COMMAND. If the user is in INSERT or the new-task form by then, it starts in
   the background instead, with a notice giving its number, so that nothing typed ends up in it.

- **Which task it is** goes by its id alone. Its title, folder and project may change while it is
  being opened or is open; the worktrees stay where they were made.
- **Some repos without a worktree:** it opens with the others, and a notice for each gives the
  reason. **None:** it isn't opened, and the notices say why. **A task without repos** opens in its
  tracker folder at once.
- **Gone from the tracker** by the time the worktrees are there: not opened, and a notice says where
  they are. They are left alone.
- **If the brief can't be written** the task isn't opened, as Claude wouldn't know what it is for.
  Without the session files (§7.3) it opens, as any agent does.
- **Claude has exited**, other than by being told to (§4.2): `⏎` does all of this again, except for the lock, which is still held, and
  the new Claude takes the workspace's place and number (a hidden one's goes last). It resumes the session that the old one was
  in last (`/clear` and `/resume` included). It gets a new session if that one has no transcript
  (nothing was ever said), if another workspace is in it, or if the old Claude was itself resuming
  and ended before reporting a session. Other agents aren't started again.

### 4.4 Keys

clanker-wrangler's keymap (INSERT / COMMAND modes, double-tap Ctrl or `Ctrl-a`, `n`, `!`, `x`,
`hjkl`, `HJKL`, `z`, `1`–`9`, `a`, `⏎`, `v`, `e`, `D`, …), with `N` creating a task (form: project,
name, summary, repos) and these additions. A project name that doesn't exist yet creates the
project: the form then asks which repos belong to it.

| Key | Action |
| --- | --- |
| `s` / `S` | Focus next / previous subagent pane (including collapsed rows) |
| `Z` | Swap the focused subagent into the main area and back |
| `f` | Toggle the focused subagent pane between **full** and **messages only** |
| `b` | Open the build log for the latest run |

Final key choices are settled when implementing; avoid clashing with clanker-wrangler's.

**Vim keys** in COMMAND mode (all of them leave `wi` in COMMAND; none is ever sent to a program,
and in INSERT they are typed as usual):

| Key | Action |
| --- | --- |
| `h` / `l` | Focus the pane to the left / right: sidebar, the panes of the main area, subagent column (left and right too, on a viewer pane) |
| `j` / `k` | Next / previous within the focused column, wrapping: sidebar entries, or subagents as `s` / `S` (column order, collapsed rows included). In the main area, the pane below / above |
| `z` | Zoom the focused pane of the main area, and back (§4.2) |
| `Tab` / `Shift-Tab` | The next / previous pane of the main area, collapsed ones included, wrapping (§4.2) |
| `!` | Open a shell beside Claude (§4.1 "Shell panes") |
| `v` | Read the task's file: over the main area from the sidebar, else in a pane; on that pane, close it (§4.1) |
| `e` | Edit the file being viewed, or the selected or the session's task's or project's, in a pane (§4.1 "Editor panes") |
| `x` | Hide the focused pane, or on Claude's pane and in the sidebar the session (§4.2) |
| `X` | End the session, after a second `X` or holding it for 1 s; close a pane beside Claude's, or a hidden one selected in the sidebar, at once, but for an editor, which asks (§4.2) |
| `Ctrl-d` / `Ctrl-u` | Scroll the focused pane half its height down / up. In the sidebar, move the selection that far |
| `g` / `G` | The focused pane's top / back to following the latest output. In the sidebar, the first / last entry |
| `⏎` | In the sidebar, fold a project, show or open a task (§4.3), or bring back a hidden pane (§4.2) |

- **The main pane** below is the pane of the main area that was focused last. With several (§4.2),
  `h` `j` `k` `l` go to the nearest one in that direction, and of two equally near, the one focused last.
  `h` from the leftmost goes to the sidebar and `l` from the rightmost to the subagent column. `j` from
  the lowest opens the next collapsed one, in the order they were opened, so pressing it again
  reaches each in turn; `k` from the top does nothing.
- **Focus colours:** in COMMAND the focused pane has a yellow border, be it the sidebar, the main
  pane or a subagent; in INSERT the main pane, which gets the typing, has a cyan one. All other
  borders are dim, so one pane at most stands out. The sidebar's selected row is in reverse video
  while it is focused, yellow in COMMAND.
- The **focused pane** is the sidebar if focused, else the focused subagent (§5.3), else the main
  pane. The sidebar stays focused through INSERT, where typing always goes to the main pane.
  Focusing a subagent (`s`, `S`, a click), showing a workspace and clicking the main pane leave
  the sidebar.
- From the main pane `l` returns to the subagent focused last, else the first in column order;
  from the sidebar it goes to the main pane. `h` in the sidebar, `l` in the column and `l` with
  no subagents do nothing. Each workspace remembers its own; `/clear` and
  `/resume` forget it.
- **A held `v` or `Esc` acts once** in COMMAND (`keys::Held`, §4.2 "Holding `X`"), so that it neither
  opens and closes a viewer over and over nor closes one and goes on to INSERT. Without releases, as
  with `X`, a second press within 0.5 s counts as held. `j`/`k` and the arrows repeat.
- **On a viewer pane** `j`/`k` and down/up scroll by a line instead of moving, `⏎` opens from its list
  and `v`/`Esc` close it (§4.1 "Viewer panes").
- Scrolling is as with the wheel (below): the same positions and limits, and reaching the end
  follows the latest output again. While a selection is being dragged these keys do nothing.
- **Full screen** (the alternate screen, which has no scrollback): Claude Code's `fullscreen` mode
  keeps the conversation's history itself, so its pane is sent Claude's own default keys:
  `PgUp` / `PgDn` (half a screen) for `Ctrl-u` / `Ctrl-d`, `Ctrl-Home` / `Ctrl-End` for `g` / `G`.
  That counts as typing for a selection, which goes, but the mode stays COMMAND. Any other
  full-screen program may use those keys for something else, so there these do nothing (agreed with
  the user on 2026-12-30).
- The letters count only without Ctrl or Alt, and `d` / `u` only with Ctrl alone (not AltGr).
- The status line's COMMAND hints list `q quit`, `x hide`, `X end`, `N new`, `! shell`, `i insert` and
  `hjkl ^d^u move` first, since a narrow window cuts the end: these fit in 80 columns. With several panes in the main area
  there are `hjkl`, `z zoom` and `^d/^u scroll`, and `X end` and `N new` come after those, so that the others
  still fit. On a pane with a program beside Claude's it is `x hide` and `X close`, with `! shell` after scrolling. On a viewer
  pane they are its own keys, `v/Esc close · j/k ^d^u g/G scroll · h/l/Tab leave · i type · q quit` (80
  columns), then `z zoom`, `! shell`, `N new`. With several panes `Tab next pane` follows the hints named
  above, before `g/G`, so only a wide window shows it. While the sidebar
  is focused they give `x hide`, `X end`, `N new`, `⏎ open/fold`, `v read`, `! shell` and `g/G jump`, and on a hidden pane's row
  `⏎ bring back` and `X close`; while the viewer or its list is open, its own keys
  (§4.1). In COMMAND the session id is shown only in a window of 104 columns or more, so that in a
  narrower one the hints have the whole line. `e edit` is among them where it applies (§4.1 "Editor
  panes"), after what 80 columns showed without it.
- While the viewer is open it is the focused pane (§4.1 "Reading from the sidebar").

**`1`–`9`** show the workspace at that position (§4.2), hidden ones not counted; a number without one does nothing. `wi` stays
in COMMAND, as with `s` and `f`. Each workspace keeps its scrollback position, subagent focus and
pane modes, and its finished selection. A drag in progress ends: its selection is dropped without
copying, a program that was sent the press is sent the release, and the rest of the drag is ignored
in the workspace now shown.

Key encoding beyond clanker-wrangler §4.4 (settled in milestone 1):

- **Shift+Enter** sends `ESC CR`, as Alt+Enter does, which Claude Code takes as a newline.
- **AltGr** arrives on Windows as Ctrl+Alt; Ctrl+Alt with a non-letter (`@`, `\`, `{`, …) types the
  character as is. Ctrl+Alt+letter stays a chord (`ESC` + control byte).
- Key **releases** (reported on Windows) are ignored.
- **Pastes**: line endings become CR, one per line break; inside bracketed paste any `ESC[201~`
  in the text is dropped. Where the terminal's end marker can be told from pasted text (Windows,
  §2.1 "Terminal input") one inside the text doesn't end the paste.
  On Windows a paste is recognised by reading the console's VT input (§2.1 "Terminal input").
- **AltGr and double-tap Ctrl:** AltGr reports a Left Ctrl press before the Right Alt press, so
  the double-tap detector must not count a Ctrl press followed by Right Alt (unverified on a real
  AltGr keyboard). It doesn't: the Right Alt press is another key (below).

#### New-task form

Settled when building it (`form`, `form_view`, `app::form`, `repo_scan`, `tracker::save`;
milestone 2, step 6).

- **Opening:** `N` in COMMAND, from the sidebar or a pane. The form lies over the panes. The
  project field starts on the project selected in the sidebar, or that of the selected task, and
  the focus is then on the name.
- **While open**, every key and paste goes to the form: none reaches a program, and double-tap
  Ctrl and `Ctrl-a` don't change the mode (`Ctrl-a` is start of line). Mouse events are dropped,
  so a click outside does nothing. A drag under way when it opens ends, as on a switch of
  workspace. The sessions keep running.
- **Fields**, in `Tab` order: project, name, summary, repos, a path (new project only) and
  `[ Create ]`.

| Key | Action |
| --- | --- |
| `Tab` / `Shift+Tab` | Next / previous field, wrapping |
| `Enter` | A new line in the summary; adds the typed path; creates the task on `[ Create ]`; else the next field |
| `Ctrl-s` | Create the task, from any field |
| `Esc` | Close. With anything typed or picked it asks first, and a second `Esc` closes |
| `↑` / `↓` | Other existing projects (project field); rows (summary, repos); previous / next field (name, path) |
| `Space` | Pick or drop the highlighted repo |
| `←` `→` `Home` `End`, `Ctrl-a` / `Ctrl-e` | Move (`Ctrl` or `Alt` with an arrow: by word) |
| `Backspace`, `Delete`, `Ctrl-w`, `Ctrl-u`, `Ctrl-k` | Delete a character; a word back; to the start or end of the line |

- **Nothing depends on telling a modified `Enter` apart:** Shift+Enter and Alt+Enter act as
  `Enter`, since the Windows fallback and macOS legacy mode can't always tell them (§2.1).
  `Ctrl+J` is a new line in the summary too.
- **Pastes:** CRLF and CR are one line break; in a single-line field line breaks become spaces.
  Tabs become four spaces and other control characters are dropped.
- **Project:** the text names an existing project if it is its title (ignoring case and extra
  spaces) or its folder name; anything else is a new project.
- **Repos of an existing project:** those in its PROJECT.md. An only repo is picked already; of
  several, none is. What is picked or dropped by hand stays so: on coming back to the project,
  after a failed save and when the tracker is read again. A repo not touched by hand is picked
  exactly while it is the only one, so it follows PROJECT.md gaining or losing repos. A repo that
  picked itself is nothing to discard on `Esc`; dropping it is.
- **Repos of a new project:** git repos below `projects_root`, down to `scan_depth` levels, found
  on a thread while the form is usable. Links and junctions aren't followed; nothing is searched
  inside a repo, in a folder starting with `.`, or in `target`, `node_modules`, `venv` or
  `__pycache__`. Only folders with a `.git` folder are listed (a `.git` file is a linked worktree
  or submodule), and `projects_root` itself isn't. A path can be typed instead: full, `~/…`, or
  relative to `projects_root`, quotes around it allowed; it must be the top folder of a repo. A
  repo's name is its folder's, and two of one name can't both be picked. Paths below the home
  folder are written as `~/…`. The new project's first task gets all the repos picked.
- **Saving** happens on the tracker's thread, and only then is the tracker folder made. On
  failure the form stays with everything typed and says why. If the project was made and the
  task wasn't, the project field is fixed on it, so trying again adds only the task. A project of
  the new name that appeared meanwhile isn't made a second time.
- **Afterwards** the new task is selected in the sidebar, which is focused in COMMAND, so it is
  previewed. It isn't opened.

#### Double-tap Ctrl

A **double tap of a bare Ctrl toggles** INSERT and COMMAND, in both directions (from COMMAND it
returns to INSERT, as `i` / `Esc` do). `Ctrl-a` still enters COMMAND from INSERT, and in COMMAND
sends `Ctrl-a` through and returns to INSERT. Code: `keys::DoubleTap`, a pure state machine fed
every key event (presses, repeats and releases) with the time it arrived; `App::handle_event`
feeds it before the usual key handling. Settled when building it:

- **Two press-release pairs of the same Ctrl key**, Left or Right; Left then Right doesn't count,
  nor do both Ctrls held at once.
- **350 ms from the first press to the second release** (inclusive). A first tap older than that
  is forgotten, and a press after it starts a new tap.
- **A bare press:** the press must carry only the Ctrl modifier (Shift or Alt already held: no
  tap). Release modifiers are not checked (Windows reports none; crossterm's kitty decoder keeps
  Ctrl set).
- **Any other key pressed in between breaks it**, bare modifiers included: a chord (Ctrl+a,
  Ctrl+c: the Ctrl's release then counts for nothing), AltGr (its Right Alt press), Shift or Alt.
  A **release** of another key does not, since its press came before the tap began (typing that
  rolls into the tap).
- **Held Ctrl:** an autorepeat of the Ctrl breaks it, and so does a Ctrl held past the window.
- **Other input breaks it:** a paste, a mouse press / release / drag / wheel, a focus change.
  Mouse moves and resizes don't.
- **The taps reach nothing else.** A bare Ctrl encodes to no bytes, so it never reaches the pane
  and doesn't end scrollback or the selection (milestone 1 bug 1); the toggle only changes the
  mode. A third quick tap starts a new double tap.
- **Where it is unavailable** (`input::bare_modifiers` reports `NotReported`: the Windows fallback,
  macOS without the opt-in, a terminal without the kitty protocol; §2.1) the detector is off, and
  the first time this is known the notice `Double-tap Ctrl unavailable (<why>): Ctrl-a for
  COMMAND` shows (once per run).
- **Key hints:** while it is available (or not yet known) the status line shows `Ctrl Ctrl /
  Ctrl-a command` in INSERT and `i/Ctrl Ctrl insert` in COMMAND; otherwise only `Ctrl-a` and
  `i`. `Esc` does what `i` does, but isn't in the hints.
- **Times** are when `wi` handles each event (neither console records nor crossterm events carry
  a timestamp), so events queued during a stall longer than the gesture look closer together than
  they were. Frames take far less than 350 ms, so this is accepted.
- `keyprobe` runs the same detector and prints a line for each double tap it sees.
- **Unverified:** a real AltGr keyboard (tested with the event order SPEC §2.1 describes), the
  Windows fallback, and every macOS terminal.

#### Mouse

clanker-wrangler §4.4 "Mouse", applied to wolf-ide's panes (settled in milestone 1). Without
capture, Windows Terminal's alternate-scroll mode turns the wheel into Up / Down keys, which
scrolled Claude Code's prompt history instead of the pane.

- **Capture.** `wi` turns mouse reporting on (buttons, drags, any motion, SGR) at start and again
  after every resize (`set_modes`), and off in `restore`, also from the panic hook. The terminal's
  own selection then needs its bypass modifier (Shift in Windows Terminal).
- **Several panes in the main area** (§4.2): "main pane" below is the one under the pointer. A click
  on one, or on a collapsed row, focuses it and goes to INSERT; the wheel acts on it without focusing
  it. A drag stays with the pane it began in, and its rest reaches no other. If that pane is
  collapsed or zoomed away meanwhile, the drag ends as when switching workspaces (above).
  A selection is dropped by input to its own pane, not to another of the main area, and when
  its pane is no longer drawn.
- **Main pane, program asked for the mouse** (vt100 `mouse_protocol_mode` not `None`, e.g. Claude
  Code's fullscreen mode): events inside the pane's screen (not its border) go to the program in
  pane coordinates, in its mode (X10 presses only and no modifiers; 1000 presses, releases and
  wheel; 1002 also drags; 1003 also motion) and encoding (SGR, or the legacy byte encoding, which
  drops events past column / row 223; UTF-8 1005). After a press, its drags and release follow it
  to the program even outside the pane, clamped to the edge, so the program never misses a release.
  This lasts until every button pressed on the program is released (a second press mid-drag is
  forwarded too); the wheel meanwhile is routed as usual and doesn't end it. A plain move (no
  button down) means a release was missed and ends it.
  Forwarding an event returns the view to live first. **Shift** takes the mouse back for `wi`
  (wheel scrolls, drag selects); in Windows Terminal Shift is the terminal's own bypass, so this
  only matters in terminals that pass Shift+mouse through.
- **Main pane, otherwise:**
  - The **wheel** scrolls the pane's scrollback (vt100 `set_scrollback`), 3 lines a notch,
    clamped to what the scrollback holds; the title shows `scrolled ↑N` and the cursor is hidden.
    While scrolled back, output leaves the view where it is (vt100 moves the offset with it). The
    view returns to live on any key or paste sent to the pane (not COMMAND-mode keys, though `G`
    and `Ctrl-d` scroll there), on a mouse event forwarded to the program, or by wheeling back
    down past the end.
  - On the **alternate screen** (e.g. `less`) the wheel sends 3 Up / Down arrows a notch, `SS3`
    in application cursor mode, as a terminal's alternate-scroll mode does.
- **Subagent panes** (always `wi`'s, they have no program): the wheel over a full pane scrolls its
  content 3 lines a notch; rows don't scroll. The position is kept per subagent
  (`Subagent::scroll`) as the **first shown line**, so new lines arriving below don't move what is
  being read (an offset from the tail would); `None` follows the tail, and scrolling down to the
  end returns to it. The title shows `↑N`, the lines below the view. `f` resets it. A scrolled pane
  renders all of its content each frame, the tail-following one only its last screenful.
- **Sidebar.** A left click focuses it and selects the row, and on a project also folds or
  unfolds it. It leaves INSERT for COMMAND, so that keys go where the click did and nothing is
  typed into a pane that the preview may cover. The wheel scrolls its rows, leaving the
  selection. A click on the preview goes to the main pane and INSERT, and reaches nothing
  underneath. A drag begun in a pane is finished there wherever it ends.
- **Focus.** Clicking a subagent pane or row focuses it (`Column::set_focus`); a row then gets a
  pane (§5.3). Clicking the main pane in COMMAND mode returns to INSERT; the click is then handled
  as usual (forwarded, or starts a selection).
- **Selection.** A left-drag in the main pane (when the program hasn't taken the mouse, or with
  Shift) or in a subagent pane selects a **linear range** of cells (reading order, from the press
  to the pointer, clamped to the pane's content area), shown in reverse video. On release the text
  is copied to the clipboard with **OSC 52** (`ESC ] 52 ; c ; <base64> BEL`) written to the real
  terminal: from the vt100 screen as shown (scrollback included, wrapped rows joined, trailing
  blanks dropped), or from the subagent pane's drawn lines. A click without movement selects
  nothing. The highlight stays until the next click or input to the pane. A missed release (button
  let go outside the window) ends the selection at the next plain move or press. **While the button
  is down the pane holds still**, so output can't change what is being selected: the main pane shows
  its screen as it was at the press (`Pane::frozen_screen`), and for a drag in a subagent pane the
  column isn't polled. Both catch up at the release.
- **Feedback.** A **notice** is a message in the bottom status line for 5 s, in place of the key
  hints and the session id. It and its expiry are part of the frame key, so showing and clearing each redraw.
  Feedback on what was just done shows at once, and newer feedback replaces it. What mustn't be missed
  (problems at start and with opening a task) is queued: one after another, 5 s each, with
  `(+2 more)` while others wait. Feedback in between puts those off, and they then show in full. A
  notice too long for the line is wrapped, over the lowest rows of the panes. Copying a
  non-empty selection shows `Copied N characters` (`Copied 1 character`; N counts characters, not
  bytes), and flashes the selected cells (reverse video, green) for 250 ms before they settle into
  the usual highlight; an empty copy shows nothing. A paste in COMMAND mode is still dropped, with
  the notice `Paste ignored in COMMAND mode`. Code: `notice`.
- **OSC 52 from panes** (clanker-wrangler §3.3): vt100 0.16's `copy_to_clipboard` callback collects
  a program's clipboard writes; each tick forwards them to the real terminal, after checking the
  selector (`cpqs0-7`) and data (base64 characters only) so a pane can't smuggle other sequences
  out. Clipboard reads (`OSC 52 ; ?`) are not answered. Only open panes of the workspace shown may write:
  writes from one in the background, collapsed or zoomed away are dropped, not kept for later, because
  the user would find their clipboard replaced by something they can't see.
  What it wrote before the switch still counts. (This differs
  from clanker-wrangler, which forwards every pane's.)
- Code: `mouse` (coordinates, encoding, alternate-scroll arrows, scroll clamping), `selection`
  (range, text extraction), `clipboard` (base64, OSC 52), `app::mouse` (the routing decision,
  pure and tested), `app::workspace` and `app::pane` (carrying it out).

---

## 5. The subagent view

### 5.1 Data source

Claude Code writes each subagent as it runs:

```
~/.claude/projects/<cwd-slug>/<session-id>/subagents/agent-<id>.jsonl      # transcript
~/.claude/projects/<cwd-slug>/<session-id>/subagents/agent-<id>.meta.json  # metadata
```

`meta.json` holds `agentType`, `description`, `model`, `spawnDepth`, `toolUseId` (the parent's
`Agent` call) and, once the subagent has returned, `finished: true` (absent while it runs; the
file is rewritten then). The folder appears with the session's first subagent. wolf-ide chooses each orchestrator's session id and follows it through `/clear` and
`/resume` with the `SessionStart` hook (clanker-wrangler §6.3), so it knows which `subagents/`
folder to watch.

The folder is polled (≈ every 500 ms while the orchestrator is working, 2 s when idle). Each
transcript is read **incrementally** from the last byte offset; only complete lines are parsed.
An idle poll costs one `stat` per transcript and meta file plus one for the folder, which is
listed only when its mtime changes (and every 10th poll as a fallback). A transcript that shrinks,
vanishes or whose first bytes change was replaced: its pane is cleared and it is read again from
the start. No threads.

A workspace in the background (§4.2) is polled every 2 s even while it works, as nobody sees its
column, and at once when it is shown, so the first frame is up to date. That keeps the cost of
several workspaces near that of one. `/clear` and `/resume` (§7.3) are noticed with the same poll.
Hooks (`SubagentStart`, `SubagentStop`, `PostToolUse`) may be added later for anything polling
can't see.

### 5.2 Rendering

A subagent pane replays the transcript in Claude Code's style, without an input line:

- assistant text;
- each tool call as `● Tool(target)` with a short result line (`⎿ Read 214 lines`, `⎿ +12 −2`)
  and, in full mode, the result body (clipped);
- `✻ Thinking…` for thinking blocks: **thinking text is not recorded** in transcripts, so it
  can't be shown;
- the prompt it was given, then any later messages to it;
- `Interrupted` / API errors and compaction markers where they happened;
- nested subagents (`spawnDepth` > 1) indented under their parent.

**Messages only** shows the prompt and messages, assistant text, interruptions and errors; it hides
thinking and tool calls.

The header shows type, model, description, status (running / done / failed) and elapsed time.
Updates arrive one step at a time (a message, a tool call, a result), not word by word.

### 5.3 Space management

- The **3 most recently active** subagents get full panes; the rest collapse to one-line rows at
  the bottom of the column. Focusing a row swaps it into a full pane.
- A finished subagent collapses to a row after 60 s.
- Panes default to **full** mode; `f` toggles messages only.

Details (decided when building it):

- *Active* means the time of its latest transcript line; *finished* means done or failed (§5.5),
  and the 60 s count from its last line, so subagents that finished before wolf-ide started show
  as rows straight away.
- Panes and rows are each listed in **column order**, not activity order, so panes don't jump
  about: top-level subagents by start time, each followed by its nested ones.
- The focused subagent always has a pane, taking the place of the least recently active one
  (even a collapsed finished one expands while focused).
- `s` / `S` step through the column order (panes and rows alike), wrapping.
- Each subagent has a **number**, at the start of its pane title and of its row, so it can be
  followed as panes and rows change places. Numbers follow the column order: top-level ones `1`,
  `2`, `3`; nested ones `2.1`, `2.2`, `2.1.1` under their parent, so a nested one starting later
  renumbers no other. One whose parent isn't found counts as top level (and keeps its
  `spawnDepth` indent). A number doesn't depend on focus, activity or being a pane or a row; it
  changes only if an earlier-started top-level subagent is discovered later. `/clear` starts
  again from 1. The focused pane's number is shown in reverse video,
  yellow like its border in COMMAND and uncoloured in INSERT.
- Drawing (`src/subagent_view.rs`): a pane shows the *end* of its content unless scrolled with
  the wheel (§4.4 "Mouse"); the
  title carries `number type · model · description` and, right-aligned, status and elapsed
  (`0m41`, `1m20`, `1h05`); border colours are in §4.4 "Focus colours". Rows read
  `▸ number type · model · status · elapsed · description`, indented two cells per nesting level,
  below the panes. A nested pane's title has `↳` after the number. In a narrow column the
  description is cut first; the number stays. Polling is every 500 ms while a subagent runs or
  the orchestrator is working, else 2 s.

### 5.4 Config

`[subagents]`: `max_panes` (3), `collapse_finished_after` (60 s), `default_mode` (`full`).

### 5.5 Transcript format

What Claude Code writes, as observed on 2026-12 builds (31 subagent transcripts across four
projects). Nothing here is a documented interface: parse defensively, ignore what isn't
recognised, and never stop a tail on a bad line.

**Folder.** `<cwd-slug>` is the session's working directory with every UTF-16 unit that isn't an
ASCII letter or digit replaced by `-` (`C:\Users\wolf\Projects\wolf-ide` →
`C--Users-wolf-Projects-wolf-ide`). The root is `$CLAUDE_CONFIG_DIR/projects` if that is set, else
`~/.claude/projects`. Claude Code shortens slugs of very long paths with a hash; for those, find
the session by scanning the project folders for `<session-id>/` (`session::find_session_dir`).

**Lines.** One JSON object per line, written a step at a time. Every line has a `type`:

| `type` | Used | Notes |
| --- | --- | --- |
| `user` | yes | `message.content` is a string (the prompt: always the first line) or an array of `text` / `tool_result` blocks |
| `assistant` | yes | `message.content` holds **one block per line** (`thinking`, `text` or `tool_use`); blocks of one API response share `message.id` and `stop_reason` |
| `system` | `compact_boundary` only | Compaction marker |
| `attachment` | no | Hook results, tool lists, queued background-task notices, … |
| `api-request`, `api-request-blob`, `api-request-shape`, `data-flow-records` | no | Bookkeeping, **most of the file's bytes** (copies of whole requests). They start with `{"type":"…"`, so they are skipped before JSON parsing |

Fields used on `user` / `assistant` lines: `timestamp` (UTC, `2026-12-21T20:50:12.345Z`), `cwd`
(to show paths relative to it), `isMeta` (system notifications and coordinator messages: not
shown), `isCompactSummary` (the summary after compaction: not shown), `isApiErrorMessage`
(synthetic assistant message for an API error) and `toolUseResult` (below). Thinking blocks carry
`thinking: ""` (1046 of 1048 observed) and a signature.

**Tool calls and results.** A `tool_use` block has `id`, `name` and `input`; the result is a
`tool_result` block in a later `user` line with `tool_use_id` = that `id`, `content` (a string,
or blocks: `text`, `image`, `tool_reference`) and `is_error` (only when true; errors are often
wrapped in `<tool_use_error>…</tool_use_error>`). Parallel calls are several `tool_use` lines
followed by their results. The same line's `toolUseResult` is the structured result, by tool
(a plain string for errors):

| Tool | `toolUseResult` | Summary shown |
| --- | --- | --- |
| Read | `file.numLines` (`file.base64` for images) | `Read 214 lines` / `Read image` |
| Edit, Write (update) | `structuredPatch[].lines` (`+` / `-` / space prefixed) | `+12 −2`, body is the diff |
| Write (new file) | `type: "create"`, `content` | `Wrote 40 lines` |
| Bash, PowerShell | `stdout`, `stderr`, `interrupted`, `backgroundTaskId` | first output line / `(No output)` / `Running in background` |
| Grep, Glob | `mode`, `numFiles`, `numLines`, `numMatches` | `Found 4 lines` / `Found 2 files` |
| WebFetch | `bytes`, `code`, `codeText` | `Received 2.0 KB (200 OK)` |
| Agent | `agentId`, `status` | `Launched in background` / `Done` |
| TaskStop and others with `message` | `message` | its first line |
| anything else | | first line of the result text |

The call's target comes from `input`: `file_path` (Read/Write/Edit), `command` (first line),
`pattern`, `url`, `query`, `description` (Agent), else the first of those fields present.
Result bodies keep at most 20 lines of 300 chars, with a count of the lines left out.

**Status.** *Done*: `meta.json` has `finished: true` (the last line is then an `end_turn` text
message). *Failed*: the transcript's last event is `[Request interrupted by user…]` (a user text
block; the subagent was stopped, e.g. Esc in the orchestrator) or an API error message.
Otherwise *running*. A subagent whose orchestrator died without finishing it stays *running*:
the transcript can't tell; the main session transcript's `tool_result` for its `toolUseId` (or
a `SubagentStop` hook) could, later.

**Nesting.** `meta.toolUseId` is the id of the `Agent` tool call that spawned it, in the parent's
transcript (verified for depth 1: it matches the `Agent` `tool_use` in the main session
transcript, whose result's `toolUseResult.agentId` is the subagent's id). A nested subagent's
parent is therefore the subagent whose transcript has a `tool_use` with that id.
**Unverified:** no `spawnDepth` > 1 sample existed on this machine; nested transcripts are
assumed to land in the same `subagents/` folder. Where no parent is found, the indent falls back
on `spawnDepth`.

**Other fields seen in `meta.json`** (ignored unless listed): `isBuiltIn`, `modelNotNamed`,
`pickedEffortModel`, `requestNonInteractive`, `requestShape`, `launchedWithDefaults`,
`spawnedWithWorktree`, `worktreePath` and `worktreeBranch` (kept, for the header).

---

## 6. Builds: `wi run`

`wi run [--name <label>] -- <command…>` runs a command and records it for the build pane:

1. Finds the task from its cwd (the task worktree folder it runs in) and creates
   `<data>/builds/<task-id>/<timestamp>-<label>.log` plus a small `.json` (command, cwd, start,
   end, exit code, which agent if known).
2. Runs the command with output **passed through** to its caller unchanged (so the agent sees
   normal output) and **teed** to the log.
3. Exits with the command's exit code.

The build pane tails the newest running log and lists recent runs with pass / fail and duration.
**Later:** per-project stage parsing (fmt → clippy → test, with test counts), configured in
`PROJECT.md`.

The brief (§7.2) tells the orchestrator to use `wi run` and to tell its subagents to; builds run
any other way are still visible in the subagent panes, just not in the build pane.

---

## 7. Agent integration

### 7.1 Command line

As clanker-wrangler §6.1: `claude [prompt] --add-dir … --append-system-prompt <brief>
(--session-id | --resume) <uuid> --settings <SessionStart hook>`.

- **A task with one repo:** the orchestrator starts inside that repo's worktree
  (`<root>/<project>/<task>/<repo>/`), so that the repo's own `.claude/` and `CLAUDE.md` apply.
- **Several repos:** it starts in the task's worktree folder (`<root>/<project>/<task>/`), with
  `--add-dir` for each repo.
- Either way the task's tracker folder is added with `--add-dir`.

What Claude loads (checked with Claude Code 2.1.358 on Windows, `-p` mode):

| | Repo it starts in | Repo given with `--add-dir` |
| --- | --- | --- |
| Agents and skills in `.claude/` | yes | yes |
| `CLAUDE.md` | yes | only with `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1` |
| `.claude/settings.json` (seen with a hook) | yes | **no** |

So `wi` sets that variable for every orchestrator it starts for a task. In a task with several repos
the repos' own settings, hooks included, don't apply.

The brief goes in with `--append-system-prompt-file`, so its length and quoting don't depend on the
command line. The flag works but `claude --help` doesn't list it as an option.

**Trust prompt** (checked with an interactive 2.1.358 on Windows): a worktree of a repo that is trusted
starts without one, wherever the worktree is. A new folder that is no such worktree shows `Trust this
folder?`, with `No, exit` preselected. So it can come up for a task with several repos (its folder
holds the worktrees but isn't one) or none, and for a repo Claude was never used in. `wi` leaves the
answer to the user; after `No, exit`, `⏎` on the task starts Claude again.

Settled for step 7 (`brief`):

- **No repos:** it starts in the task's tracker folder, with no `--add-dir`.
- **One or several** is counted by the worktrees there are.
- Arguments are a list, `--add-dir <dir>` once per folder, followed by another option, since
  `--add-dir` takes every argument up to the next one. A folder that isn't a full path is refused.
- The brief is `<data>/sessions/<pane-key>.brief.md`, written by temporary file and rename and
  removed with the session files.
- With `tracker.brief_agents = false` there is no brief; the start folder, `--add-dir` and the
  variable stay.
- **Resume** passes the brief again, but Claude goes on using the one the conversation started with
  (checked with 2.1.358, `-p` mode). By `claude --help` (`--system-prompt-snapshot`) a changed brief
  takes effect once the conversation is compacted (not tested).
- A session can be resumed from another start folder (checked once, `-p` mode, from a subfolder of
  the first), as happens when a task goes from one repo to several.

### 7.2 The brief

Rewritten from clanker-wrangler §6.2 for projects and tasks, same structure:

- **General:** you run under wolf-ide; projects, tasks and where their files live; the file
  format; don't edit `id:` or `priority:`; don't move folders; suggest archiving when Progress is
  all ticked; durable artefacts made in a task folder move to a permanent home.
- **Builds:** run every build and test through `wi run -- <cmd>`, and tell every subagent you
  spawn to do the same. Left out until `wi run` exists (milestone 4).
- **This session:** which project and task, its `TASK.md`; keep **Progress** ticked as subagents
  finish and add notes; the task's repos, each with its path and branch, side by side in one folder
  (work there, not in the main checkouts); other tasks in the project that touch the same repos
  (leave them alone).
- **Delegation:** if the project has no agents of its own, use the shipped tiers (§7.4). `wi`
  doesn't look for agents: the brief states the condition.

If some of a task's repos fail to get a worktree, the task opens with the others: a notice gives the
reason, and the brief names the repos that are missing with the reason, and tells Claude not to make
the worktrees itself or use the main checkouts (decided with the user).

The brief names the files and doesn't copy their summaries or notes. Each value from the tracker is
kept to one line: line breaks and control characters become spaces.

### 7.3 Sessions and resume

As clanker-wrangler §6.3 and §8.7: chosen session ids, the `SessionStart` hook, `--resume` on
restore, detection of cut-off turns, `panes.json` saved every 5 s and on quit. Subagent panes are
rebuilt from transcripts on restore, not saved.

**Following the session** (brought forward from milestone 5; `session_hook`):

- Each pane has a key (a UUID) and two files in `<data>/sessions/`: `<pane-key>.settings.json`,
  passed with `--settings`, and `<pane-key>.json`, written by the hook. The settings go in a file so
  no JSON has to survive command-line quoting. Until `panes.json` exists both are removed on quit.
- The hook is `wi` itself (`<current exe> session-hook <file>`), in the hook's `args` form, which
  starts it without a shell. It stores the hook's JSON by temporary file and rename, and prints
  nothing (Claude reads a `SessionStart` hook's stdout as context).
- The file is checked with each transcript poll. A different `session_id` replaces the id in the
  status line and empties the subagent column, which then follows the `subagents/` folder next to
  the reported `transcript_path`. Subagents of the previous session are no longer shown, even if
  one is still running.
- Checked with Claude Code 2.1.358 on Windows: `--settings` hooks run as well as the project's
  own, and `--resume` keeps the session id.
- If the files can't be written `wi` starts without the hook and says so in a notice. With
  `WI_COMMAND` there is no hook.

### 7.4 Shipped agent tiers

The repo is also a Claude Code plugin marketplace (`.claude-plugin/marketplace.json`,
`plugin/`), generalised from kroak-time-pro's `.claude/agents` and `delegate` skill:

| Agent | Model | For |
| --- | --- | --- |
| `scout` | Haiku | Finding things, summarising output, running checks and reporting, mechanical edits from exact instructions |
| `builder` | Sonnet | Well-specified small changes, tests from a list, doc updates, fixing check failures |
| `architect` | Opus | Unknown causes, design, cross-module changes, reviews, anything a builder hands back |

Plus a generic **`delegate`** skill: sort by complexity, brief cold agents fully, run independent
work in parallel worktrees, escalate rather than retry, say which agent took each task. A
project's own agents (e.g. `kroak-*`) take precedence.

---

## 8. MVP scope

**In:** tracker (projects and tasks), agent and shell panes, viewer and editor panes, the brief,
task worktrees, session resume, attention flags, the task layout, subagent panes, `wi run` and the
build pane, the shipped agent tiers.

**Later:** populate, the settings pane, the generated overview, fuller archive cleanup (link
checks), build stage parsing, GitHub issues, hooks for subagent events.

**Dropped:** recurring routines and scheduling, Jira sync, remote hosting.

---

## 9. Milestones

1. **Orchestrator + live subagent panes.** One hard-coded task: a `claude` orchestrator on a
   Windows PTY in the main pane, and the subagent column replaying its subagents' transcripts
   live. Proves the riskiest, most valuable parts.
2. **Tracker and task worktrees.** Projects and tasks in the sidebar, the new-task form, worktree
   creation, the brief.
3. **Shell, viewer and editor panes**, and the auto-tiling they need (§4.2).
4. **Builds.** `wi run` and the build pane.
5. **Persistence and polish.** Session resume, `panes.json`, attention flags, archiving, the
   plugin with agent tiers.
6. **Daily driver.** Edit and ship a real project in wolf-ide for a full day without switching
   back.
