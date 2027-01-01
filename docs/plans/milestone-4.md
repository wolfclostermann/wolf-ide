# Milestone 4 plan: builds

**Status: a draft, not agreed with the user yet.** `docs/SPEC.md` §6 is the outline this fills in. What is
decided moves there.

**Goal:** see in `wi` what a task's builds and tests are doing, whoever started them: the orchestrator, a
subagent or the user in a shell pane.

## Settled already (SPEC §6)

- `wi run [--name <label>] -- <command…>` passes the command's output through unchanged, copies it to a log,
  and exits with the command's exit code.
- Logs are in `<data>/builds/<task-id>/`, each with a small `.json` beside it: command, folder, start,
  end, exit code.
- The build pane follows the newest running log and lists recent runs with their result and duration.
- The brief tells Claude to use `wi run`, and to have its subagents do so.

## To decide with the user

Each with a recommendation.

1. **Where the build pane is.** Recommended: an ordinary pane beside Claude, opened with `b` and closed with
   `x`, `X`, `b` or `Esc`, as a viewer pane. It uses the tiling there is. The other way is a fixed strip under
   Claude, which takes room all the time.
2. **Whether it opens by itself** when a build starts. Recommended: no. The status line and the task's row in
   the sidebar show that one runs, and then whether it passed.
3. **Terminal or pipe.** Through a pipe many programs drop their colours and progress bars. Recommended: a
   pipe when `wi run`'s own output is one, as it is for Claude, and straight to the terminal otherwise, with the
   copy made through a PTY.
4. **How much is kept.** Recommended: the last 20 runs of each task, each log up to 10 MB, the oldest removed
   when a new run starts. Removing a task's logs when it is archived comes with archiving (milestone 5).
5. **Outside a task** (an ad-hoc agent, or any folder that isn't a task's worktree). Recommended: run the
   command as always, and record nothing.
6. **Which agent started it.** Recommended: leave it out for now. What a run inherits doesn't reliably say
   which subagent it is from.

## Steps

| # | Step | Agent | Needs |
| --- | --- | --- | --- |
| 1 | **`wi run`:** finding the task, running, copying the output, the exit code, Ctrl-C, cleaning up | architect | – |
| 2 | **Reading runs:** the list, the newest log followed, runs cut off by a crash | builder | 1 |
| 3 | **The build pane** and its keys | builder | 2 |
| 4 | **Status** in the sidebar and the status line | builder | 2 |
| 5 | **The brief** names `wi run` | builder | 1 |

Step 1 is the riskiest: it is in the way of every build, so it must never change what a command does, prints
or returns. If it can't record a run, the command runs all the same.

## Tests

- Exit codes, also of a command that can't be started or is killed; output byte for byte, stdout and stderr
  apart; no output for a long time; a very large one; Ctrl-C reaching the command and what it started.
- Two runs at once in a task, and from two `wi`s. A data folder that can't be written.
- A run whose `wi run` was killed doesn't show as running for ever.
- **By hand:** a real build by Claude in a task, and one by a subagent.
