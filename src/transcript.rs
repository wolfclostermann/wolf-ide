//! Reading subagent transcripts (SPEC §5.1): polling a session's `subagents/` folder, reading each
//! `agent-<id>.jsonl` incrementally from its last byte offset, parsing complete lines into events,
//! and reading the sibling `.meta.json`.
