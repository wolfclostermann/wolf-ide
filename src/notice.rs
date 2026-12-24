//! Transient status-line notices (SPEC §4.4 "Feedback"): one message, shown for [`LIFETIME`], that
//! a newer one replaces. Time is passed in, never read, so expiry is testable.

use std::time::{Duration, Instant};

/// How long a notice stays on the status line.
pub const LIFETIME: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub struct Notices {
    current: Option<Current>,
    /// Counts notices shown, so a replacement changes [`Notices::key`] even with the same text.
    shown: u64,
}

#[derive(Debug)]
struct Current {
    text: String,
    until: Instant,
}

impl Notices {
    /// Show `text` from `now`, replacing any notice before it.
    pub fn show(&mut self, text: impl Into<String>, now: Instant) {
        self.shown += 1;
        self.current = Some(Current {
            text: text.into(),
            until: now + LIFETIME,
        });
    }

    /// The text to show at `now`, if a notice is live.
    pub fn text(&self, now: Instant) -> Option<&str> {
        self.current
            .as_ref()
            .filter(|c| now < c.until)
            .map(|c| c.text.as_str())
    }

    /// What a frame drawn at `now` shows of the notices, for the frame key: `None` when there is
    /// none, else which one. It changes when a notice appears, is replaced and expires.
    pub fn key(&self, now: Instant) -> Option<u64> {
        self.text(now).map(|_| self.shown)
    }
}

/// The message for a copy of `text` to the clipboard; `None` for an empty copy.
pub fn copied(text: &str) -> Option<String> {
    match text.chars().count() {
        0 => None,
        1 => Some("Copied 1 character".to_string()),
        n => Some(format!("Copied {n} characters")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_lasts_five_seconds() {
        let t0 = Instant::now();
        let mut n = Notices::default();
        assert_eq!(n.text(t0), None);
        n.show("hello", t0);
        assert_eq!(n.text(t0), Some("hello"));
        assert_eq!(n.text(t0 + Duration::from_millis(4999)), Some("hello"));
        assert_eq!(n.text(t0 + Duration::from_secs(5)), None);
    }

    #[test]
    fn a_newer_notice_replaces_and_restarts_the_clock() {
        let t0 = Instant::now();
        let mut n = Notices::default();
        n.show("one", t0);
        let t1 = t0 + Duration::from_secs(3);
        n.show("two", t1);
        assert_eq!(n.text(t1), Some("two"));
        assert_eq!(n.text(t0 + Duration::from_secs(6)), Some("two"));
        assert_eq!(n.text(t1 + LIFETIME), None);
    }

    #[test]
    fn the_key_changes_on_appearing_replacing_and_expiring() {
        let t0 = Instant::now();
        let mut n = Notices::default();
        let none = n.key(t0);
        n.show("same", t0);
        let first = n.key(t0);
        assert_ne!(none, first);
        n.show("same", t0);
        assert_ne!(first, n.key(t0), "same text, still a new notice");
        assert_eq!(n.key(t0 + LIFETIME), none);
    }

    #[test]
    fn copy_wording_counts_characters() {
        assert_eq!(copied(""), None);
        assert_eq!(copied("a").as_deref(), Some("Copied 1 character"));
        assert_eq!(copied("é").as_deref(), Some("Copied 1 character"));
        assert_eq!(copied("héllo").as_deref(), Some("Copied 5 characters"));
        assert_eq!(copied("日本語🙂").as_deref(), Some("Copied 4 characters"));
    }
}
