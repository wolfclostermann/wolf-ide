//! A process on a PTY with a vt100 screen (clanker-wrangler §4.2, SPEC §2.1): spawning, the
//! reader thread, resizing, status inference from output, and killing on drop.
