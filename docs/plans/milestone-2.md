# Milestone 2 plan: tracker and task worktrees

**Status: agreed with the user on 2026-12-26; all steps are built (2026-12-28).** What is left are the
hand tests at the end of "Tests". `docs/SPEC.md` is the source of truth; the decisions
below are recorded there.

**Goal:** pick a task in the sidebar, press `⏎`, and get an orchestrator in that task's own
worktrees that knows what it is working on. Several tasks can be open at once.

## Decisions

1. With one repo the orchestrator starts inside that repo's worktree; with several, in the task
   folder with `--add-dir` for each (SPEC §7.1). Step 0 checks what Claude loads in each case.
2. Plain `wi` starts Claude in the current folder, under **Agents** (SPEC §4.3).
3. A new project name in the new-task form creates the project (SPEC §4.4).
4. The tracker is `~/Projects/tracker` by default (SPEC §3.1).
5. The default branch is fetched before branching, for at most 15 s (SPEC §3.2).
6. Shell, viewer and editor panes are the next milestone (SPEC §9).

## Steps

| # | Step | Agent | Needs |
| --- | --- | --- | --- |
| 0 | **Check Claude's behaviour**: what loads from the start folder and from `--add-dir`; the trust prompt in new folders; how a long, multi-line brief gets through the Windows command line, or from a file | scout | – |
| 1 | **`config`**: `config.toml` with commented defaults, merged on load | builder | – |
| 2 | **`tracker`**: parse PROJECT.md and TASK.md, line edits, ids, polling, the write rules in SPEC §3.4 | builder, architect reviews | – |
| 3 | **`git`**: branch names, creating and reusing worktrees, per repo; off the UI thread | architect | 1 |
| 4 | **Several sessions in `App`**: move everything belonging to one orchestrator (terminal, session file, subagent column, selection) into its own type; `App` holds a list; `1`–`9` switch | architect | – |
| 4b | **Vim keys** in COMMAND mode (asked for by the user, below) | builder | 4 |
| 5 | **Sidebar**: projects, tasks and Agents; `●` / `○` status; moving, unfolding, task preview; mouse | builder | 2, 4 |
| 6 | **New-task form** (`N`): project, name, summary, repos; writes the files | builder | 2, 3 |
| 7 | **The brief** and the launch arguments (SPEC §7.1, §7.2) | builder | 0, 2 |
| 8 | **Open a task** (`⏎`): lock, worktrees, launch, switch if already open | architect | 3–5, 7 |

**Order:** 0, 2 and 4 can start at once, each in its own worktree: they touch different files.
Then 1 and 3, then 5, 6 and 7, then 8. Step 4 is the riskiest, since it reworks `app.rs`; it
changes nothing visible until there is a second session, so it merges on its own first.

Each step is its own branch and PR, with the usual checks.

### Vim keys (step 4b)

In COMMAND mode, beside `s` / `S`, which stay:

| Key | Action |
| --- | --- |
| `h` / `l` | Focus the pane to the left / right: sidebar, main pane, subagent column |
| `j` / `k` | Next / previous within the focused column: subagents (collapsed rows included, which open while focused), sidebar entries |
| `Ctrl-d` / `Ctrl-u` | Scroll the focused pane half a page down / up |
| `g` / `G` | Top / back to following the latest output |

`l` returns to the subagent focused last. The sidebar part comes with step 5. The keys are added to
SPEC §4.4 and the status-line hints when built.

## Tests

- **Tracker:** edits keep every other byte, CRLF and a missing final newline included; an edit to a
  file changed meanwhile, both on other lines (applied) and on the same line (refused).
- **Git:** real temporary repos with a local "remote": reuse, a taken branch name, no `origin/HEAD`,
  one repo of several failing.
- **Sessions:** a background session keeps reading output and following its subagents; closing one
  leaves the others alone.
- **Locks:** a second process sees the lock; a killed process leaves none.
- **By hand:** two `wi` instances on one tracker; two tasks on the same repo at once.

## Not in this milestone

Other pane kinds (milestone 3), `wi run` and the build pane (4), archiving, `panes.json` and attention flags (5);
until then the sidebar shows only working or idle, and finished worktrees are removed by hand.
