//! Transient status-line notices (SPEC §4.4 "Feedback"): one message at a time, each shown for
//! [`LIFETIME`]. Two kinds:
//!
//! - [`Notices::show`]: feedback on what was just done. It shows at once, and a newer one replaces
//!   it.
//! - [`Notices::queue`]: something the user must not miss, such as why a repo has no worktree.
//!   They show one after another; feedback in between puts them off, and they show in full after it.
//!
//! Time is passed in, never read, so expiry is testable.

use std::time::{Duration, Instant};

/// How long a notice stays on the status line.
pub const LIFETIME: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub struct Notices {
    /// In the order they show, each from its `from` until [`LIFETIME`] later.
    list: Vec<Notice>,
    /// Counts showings, so a replacement changes [`Notices::key`] even with the same text.
    count: u64,
}

#[derive(Debug)]
struct Notice {
    text: String,
    from: Instant,
    /// Which showing this is.
    number: u64,
    /// Added with [`Notices::queue`].
    queued: bool,
}

impl Notices {
    /// Show `text` from `now`, in place of any feedback before it.
    pub fn show(&mut self, text: impl Into<String>, now: Instant) {
        self.drop_expired(now);
        let waiting = std::mem::take(&mut self.list);
        self.push(text.into(), now, false);
        self.queue_again(waiting, now);
    }

    /// Show `text` once those before it have been shown.
    pub fn queue(&mut self, text: impl Into<String>, now: Instant) {
        self.drop_expired(now);
        let from = self.list.last().map_or(now, |last| last.from + LIFETIME);
        self.push(text.into(), from, true);
    }

    /// Take away feedback that no longer holds. What is queued moves up.
    pub fn clear_feedback(&mut self, now: Instant) {
        self.drop_expired(now);
        if self.list.iter().any(|n| !n.queued) {
            let waiting = std::mem::take(&mut self.list);
            self.queue_again(waiting, now);
        }
    }

    fn queue_again(&mut self, notices: Vec<Notice>, now: Instant) {
        for notice in notices.into_iter().filter(|n| n.queued) {
            self.queue(notice.text, now);
        }
    }

    fn push(&mut self, text: String, from: Instant, queued: bool) {
        self.count += 1;
        self.list.push(Notice {
            text,
            from,
            number: self.count,
            queued,
        });
    }

    fn drop_expired(&mut self, now: Instant) {
        self.list.retain(|n| now < n.from + LIFETIME);
    }

    fn current(&self, now: Instant) -> Option<&Notice> {
        self.list
            .iter()
            .find(|n| n.from <= now && now < n.from + LIFETIME)
    }

    /// The text to show at `now`, if a notice is live.
    pub fn text(&self, now: Instant) -> Option<&str> {
        self.current(now).map(|n| n.text.as_str())
    }

    /// How many are still to come after the one shown at `now`.
    pub fn waiting(&self, now: Instant) -> usize {
        self.list.iter().filter(|n| n.from > now).count()
    }

    /// What a frame drawn at `now` shows of the notices, for the frame key: `None` when there is
    /// none, else which one and how many wait. It changes when a notice appears, is replaced and
    /// expires.
    pub fn key(&self, now: Instant) -> Option<(u64, usize)> {
        self.current(now).map(|n| (n.number, self.waiting(now)))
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
    fn queued_notices_show_one_after_another_and_none_is_lost() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut n = Notices::default();
        n.show("feedback", t0);
        n.queue("a", at(1000));
        n.queue("b", at(1000));
        assert_eq!(
            (n.text(at(4999)), n.waiting(at(4999))),
            (Some("feedback"), 2)
        );
        assert_eq!((n.text(at(5000)), n.waiting(at(5000))), (Some("a"), 1));
        assert_ne!(n.key(at(4999)), n.key(at(5000)), "redraws");
        // Feedback in between: "a" gets its whole time afterwards.
        n.show("one", at(6000));
        n.show("two", at(7000));
        assert_eq!(n.text(at(11_999)), Some("two"));
        assert_eq!(n.text(at(12_000)), Some("a"));
        assert_eq!(n.text(at(17_000)), Some("b"));
        assert_eq!(n.waiting(at(17_000)), 0);
        assert_eq!(n.text(at(22_000)), None);
        // Feedback taken away leaves the rest.
        n.queue("kept", at(30_000));
        n.show("feedback", at(30_000));
        n.clear_feedback(at(31_000));
        assert_eq!(n.text(at(31_000)), Some("kept"));
        n.clear_feedback(at(32_000));
        assert_eq!(n.text(at(36_000)), None, "its time didn't start again");
        // Long after, the next one doesn't wait.
        n.queue("c", at(60_000));
        assert_eq!(n.text(at(60_000)), Some("c"));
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
