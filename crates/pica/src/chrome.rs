//! When the controls drawn over the photo are visible (ADR-0014).

use std::time::{Duration, Instant};

/// How long controls stay after the last sign that they are wanted.
pub const IDLE: Duration = Duration::from_millis(2500);

#[derive(Debug)]
pub struct Chrome {
    wanted_until: Instant,
    /// The shortcut sheet is open.
    pub help: bool,
}

impl Chrome {
    /// Controls start visible, so a new window shows that they exist.
    pub fn new(now: Instant) -> Self {
        Self {
            wanted_until: now + IDLE,
            help: false,
        }
    }

    /// The pointer moved or an edit was made.
    pub fn poke(&mut self, now: Instant) {
        self.wanted_until = now + IDLE;
    }

    /// `held` covers what keeps controls up regardless of time: the pointer on
    /// them, or nothing open.
    pub fn visible(&self, now: Instant, held: bool) -> bool {
        held || self.help || now < self.wanted_until
    }

    /// When a redraw is needed to hide controls that are up only for a while.
    pub fn hides_at(&self, now: Instant) -> Option<Instant> {
        (now < self.wanted_until).then_some(self.wanted_until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_leave_after_a_pause_and_return_on_activity() {
        let start = Instant::now();
        let mut chrome = Chrome::new(start);
        assert!(chrome.visible(start, false));
        assert_eq!(chrome.hides_at(start), Some(start + IDLE));

        let later = start + IDLE;
        assert!(!chrome.visible(later, false));
        assert_eq!(chrome.hides_at(later), None);

        chrome.poke(later);
        assert!(chrome.visible(later, false));
    }

    #[test]
    fn held_controls_and_the_help_sheet_stay() {
        let start = Instant::now();
        let mut chrome = Chrome::new(start);
        let later = start + IDLE * 4;

        assert!(chrome.visible(later, true));
        chrome.help = true;
        assert!(chrome.visible(later, false));
    }
}
