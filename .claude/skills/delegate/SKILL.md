---
name: delegate
description: Use before spawning any subagent on wolf-ide, and when the user asks to hand work to agents or run items in parallel. Sorts each task by complexity and sends it to the matching project agent (scout on Haiku, builder on Sonnet, architect on Opus) instead of running everything on the session's model. Also covers splitting work into parallel worktrees and escalating a task that a cheaper agent hands back.
---

# Delegating wolf-ide work by complexity

Every subagent costs a cold start, so the session's own model stays the orchestrator: it plans,
decides, reviews and talks to the user. The hands-on work goes to the cheapest agent that can do
it well. The three agents live in `.claude/agents/`; their model is fixed in their frontmatter,
so spawn them by `subagent_type` and don't pass `model`.

This skill is also the first draft of the generic `delegate` skill wolf-ide will ship
(`docs/SPEC.md` §7.4); keep it free of anything that only makes sense for this repo where you can.

## 1. Sort the task

Take the **first** row that fits.

| Pick | When the task… | Examples |
|---|---|---|
| `architect` (Opus) | touches the PTY or terminal-emulation layer, threads, the event loop, process lifetime or platform-specific code; is a bug whose cause isn't known; changes a data model or file format across modules; is design or a spec decision; reviews another agent's branch; was handed back by a builder | Windows ConPTY reader thread, transcript tailing design, key encoding, the task-layout engine |
| `builder` (Sonnet) | has a clear spec in `docs/SPEC.md` or the brief and stays inside one module; is a widget or rendering within an agreed design; config or Markdown front-matter code; writes tests from a given list; updates docs to a decided outcome; fixes check failures | rendering a subagent pane from parsed events, `config.toml` defaults, front-matter parser tests |
| `scout` (Haiku) | finds or reads things, looks up a crate's API, samples transcript files, summarises output, runs the checks and reports, or edits mechanically from exact instructions; no judgement about behaviour | "what does `portable-pty` return on Windows EOF?", "run the checks and list failures", "list every field in a subagent `.meta.json`" |
| do it yourself | is a one-line answer from what's already in context, or needs the user | a quick grep, a question only the user can answer |

Raise one tier when the work turns out to cross into platform, PTY or threading code, or when
the spec is silent on behaviour that has to be chosen.

## 2. Brief the agent

A subagent starts cold. Give it:
- the task, and the `docs/SPEC.md` sections that cover it;
- what is already known from this session (causes traced, files, decisions the user made);
- the branch or worktree to use (never `main`), and whether to commit;
- that builds and tests go through `wi run -- <cmd>` once it exists (until then, the commands in
  `CLAUDE.md`);
- what to report back and when to stop.

## 3. Parallel work

- Tasks that touch the same code go to **one** agent, one after the other, on stacked branches.
- Independent tasks run in parallel, each in its own worktree (`isolation: "worktree"`) and in the
  background.
- Review each finished branch (architect work for anything non-trivial), run the checks on it,
  then merge in a planned order and run the checks on the merged result.

## 4. Escalate, don't retry

- A builder that hands back (ambiguous spec, platform or threading involvement, unknown cause,
  checks failing twice): send the same task to `architect` with the builder's notes. Don't retry
  it on Sonnet.
- A scout that hands back: give it to a builder or the architect as the reason says.
- Never move a failed architect task down a tier. If the architect is stuck, bring it to the user.

## 5. With other skills

Skills that spawn their own subagents (`mattpocock-skills` `tdd`, `research`, `code-review`;
`/code-review`) should spawn these agents too: tell them which `subagent_type` to use per task by
the table above.

## 6. Say what you chose

When you delegate, tell the user in one line per task which agent took it and why, so a wrong call
is easy to spot.
