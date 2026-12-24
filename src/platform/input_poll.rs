//! Waiting for console input and settling unfinished sequences (SPEC §2.1 "Terminal input").
//!
//! The loop behind `input::poll` on Windows, kept apart from the console calls so its order can
//! be tested anywhere: whatever is queued is always read before anything counts as overdue. A
//! frame slower than [`ESC_TIMEOUT`](super::vt_input::ESC_TIMEOUT) between two reads must not
//! settle the start of a sequence whose rest is already queued (its tail would be typed into
//! the pane), and a zero timeout still drains the queue.

use std::io;
use std::time::{Duration, Instant};

use super::vt_input::Parser;

/// Where input comes from: the console, or a script in tests.
pub trait Source {
    fn now(&self) -> Instant;
    /// Feed everything queued into `parser`, without blocking. Returns how many records were read.
    fn read_queued(&mut self, parser: &mut Parser) -> io::Result<usize>;
    /// Block until input is queued or `timeout` passes (`None`: no limit).
    fn wait(&mut self, timeout: Option<Duration>) -> io::Result<()>;
}

pub struct Reader {
    pub parser: Parser,
    /// When input last arrived, for settling a lone ESC or an unfinished paste.
    last_input: Instant,
}

impl Reader {
    pub fn new(now: Instant) -> Reader {
        Reader {
            parser: Parser::new(),
            last_input: now,
        }
    }

    /// Whether an event is ready, waiting up to `timeout` for one.
    pub fn poll(&mut self, source: &mut impl Source, timeout: Duration) -> io::Result<bool> {
        let deadline = source.now().checked_add(timeout);
        loop {
            if self.parser.has_event() {
                return Ok(true);
            }
            if source.read_queued(&mut self.parser)? > 0 {
                self.last_input = source.now();
                continue;
            }
            let now = source.now();
            let due = self.parser.timeout().map(|t| self.last_input + t);
            if due.is_some_and(|d| now >= d) {
                self.parser.expire();
                continue;
            }
            if deadline.is_some_and(|d| now >= d) {
                return Ok(false);
            }
            let wait = [deadline, due]
                .into_iter()
                .flatten()
                .min()
                .map(|until| until - now);
            source.wait(wait)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::vt_input;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use std::collections::VecDeque;

    /// Input arriving at set times on a clock that only moves when told to, or while waiting.
    struct Script {
        start: Instant,
        clock: Duration,
        /// (arrival time, text), in order.
        pending: VecDeque<(Duration, &'static str)>,
    }

    impl Script {
        fn new(input: &[(u64, &'static str)]) -> Script {
            Script {
                start: Instant::now(),
                clock: Duration::ZERO,
                pending: input
                    .iter()
                    .map(|&(ms, s)| (Duration::from_millis(ms), s))
                    .collect(),
            }
        }

        fn advance(&mut self, ms: u64) {
            self.clock += Duration::from_millis(ms);
        }
    }

    impl Source for Script {
        fn now(&self) -> Instant {
            self.start + self.clock
        }

        fn read_queued(&mut self, parser: &mut Parser) -> io::Result<usize> {
            let mut read = 0;
            while let Some(&(at, text)) = self.pending.front()
                && at <= self.clock
            {
                self.pending.pop_front();
                for u in text.encode_utf16() {
                    parser.feed_unit(u);
                    read += 1;
                }
            }
            Ok(read)
        }

        fn wait(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            let next = self.pending.front().map(|&(at, _)| at.max(self.clock));
            let until = timeout.map(|t| self.clock + t);
            self.clock = match (next, until) {
                (Some(n), Some(u)) => n.min(u),
                (Some(t), None) | (None, Some(t)) => t,
                (None, None) => panic!("waiting forever"),
            };
            Ok(())
        }
    }

    fn events(r: &mut Reader) -> Vec<Event> {
        std::iter::from_fn(|| r.parser.next()).collect()
    }

    fn press(code: KeyCode, mods: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Press))
    }

    #[test]
    fn a_zero_timeout_reads_what_is_queued() {
        let mut s = Script::new(&[(0, "ab")]);
        let mut r = Reader::new(s.now());
        assert!(r.poll(&mut s, Duration::ZERO).unwrap());
        assert_eq!(
            events(&mut r),
            vec![
                press(KeyCode::Char('a'), KeyModifiers::NONE),
                press(KeyCode::Char('b'), KeyModifiers::NONE)
            ]
        );
        assert!(!r.poll(&mut s, Duration::ZERO).unwrap());
    }

    #[test]
    fn a_slow_frame_does_not_split_a_queued_sequence() {
        // An arrow key split across two reads, the rest queued during a 40 ms frame.
        let mut s = Script::new(&[(0, "\x1b["), (5, "A")]);
        let mut r = Reader::new(s.now());
        assert!(!r.poll(&mut s, Duration::ZERO).unwrap());
        s.advance(40);
        assert!(r.poll(&mut s, Duration::ZERO).unwrap());
        assert_eq!(events(&mut r), vec![press(KeyCode::Up, KeyModifiers::NONE)]);
    }

    #[test]
    fn a_lone_esc_settles_once_input_is_quiet() {
        let mut s = Script::new(&[(0, "\x1b")]);
        let mut r = Reader::new(s.now());
        assert!(!r.poll(&mut s, Duration::ZERO).unwrap());
        // Waiting settles it after the timeout, not at the poll's deadline.
        assert!(r.poll(&mut s, Duration::from_secs(1)).unwrap());
        assert_eq!(s.clock, vt_input::ESC_TIMEOUT);
        assert_eq!(
            events(&mut r),
            vec![press(KeyCode::Esc, KeyModifiers::NONE)]
        );
    }

    #[test]
    fn a_slow_frame_with_nothing_queued_settles_the_esc() {
        let mut s = Script::new(&[(0, "\x1b"), (100, "x")]);
        let mut r = Reader::new(s.now());
        assert!(!r.poll(&mut s, Duration::ZERO).unwrap());
        s.advance(40);
        assert!(r.poll(&mut s, Duration::ZERO).unwrap());
        assert_eq!(
            events(&mut r),
            vec![press(KeyCode::Esc, KeyModifiers::NONE)]
        );
    }

    #[test]
    fn waits_for_input_up_to_the_timeout() {
        let mut s = Script::new(&[(20, "x")]);
        let mut r = Reader::new(s.now());
        assert!(!r.poll(&mut s, Duration::from_millis(10)).unwrap());
        assert_eq!(s.clock, Duration::from_millis(10));
        assert!(r.poll(&mut s, Duration::from_millis(50)).unwrap());
        assert_eq!(s.clock, Duration::from_millis(20));
    }
}
