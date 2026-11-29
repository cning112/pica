//! Which photos failed to decode, so each failure shows only on its own photo
//! and is not retried until the folder is reloaded (ADR-0012).

use std::collections::{HashMap, HashSet};

use pica_core::DecodeLevel;

#[derive(Debug, Default)]
pub struct Failures {
    /// Photos that cannot be shown at screen size, with the reason.
    unviewable: HashMap<u64, String>,
    /// Photos that show at screen size but failed at full size.
    no_full_size: HashSet<u64>,
}

impl Failures {
    pub fn record(&mut self, id: u64, level: DecodeLevel, reason: String) {
        match level {
            // The screen-size decode that follows decides.
            DecodeLevel::Preview => {}
            DecodeLevel::ScreenFit => {
                self.unviewable.insert(id, reason);
            }
            DecodeLevel::FullRes => {
                self.no_full_size.insert(id);
            }
        }
    }

    /// Why a photo cannot be shown, if it cannot.
    pub fn reason(&self, id: u64) -> Option<&str> {
        self.unviewable.get(&id).map(String::as_str)
    }

    /// Whether asking for this decode again would be pointless.
    pub fn blocks(&self, id: u64, level: DecodeLevel) -> bool {
        self.unviewable.contains_key(&id)
            || (level == DecodeLevel::FullRes && self.no_full_size.contains(&id))
    }

    pub fn clear(&mut self) {
        self.unviewable.clear();
        self.no_full_size.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [DecodeLevel; 3] = [
        DecodeLevel::Preview,
        DecodeLevel::ScreenFit,
        DecodeLevel::FullRes,
    ];

    #[test]
    fn a_failed_screen_decode_marks_only_that_photo() {
        let mut failures = Failures::default();
        failures.record(3, DecodeLevel::ScreenFit, "damaged".into());

        assert_eq!(failures.reason(3), Some("damaged"));
        assert!(ALL.iter().all(|level| failures.blocks(3, *level)));
        assert_eq!(failures.reason(4), None);
        assert!(ALL.iter().all(|level| !failures.blocks(4, *level)));
    }

    #[test]
    fn a_failed_preview_is_ignored() {
        let mut failures = Failures::default();
        failures.record(1, DecodeLevel::Preview, "no thumbnail".into());

        assert_eq!(failures.reason(1), None);
        assert!(!failures.blocks(1, DecodeLevel::ScreenFit));
    }

    #[test]
    fn a_failed_full_size_decode_keeps_the_screen_image() {
        let mut failures = Failures::default();
        failures.record(1, DecodeLevel::FullRes, "too large".into());

        assert_eq!(failures.reason(1), None);
        assert!(failures.blocks(1, DecodeLevel::FullRes));
        assert!(!failures.blocks(1, DecodeLevel::ScreenFit));
    }

    #[test]
    fn reloading_the_folder_forgets_failures() {
        let mut failures = Failures::default();
        failures.record(1, DecodeLevel::ScreenFit, "damaged".into());
        failures.clear();

        assert!(!failures.blocks(1, DecodeLevel::ScreenFit));
    }
}
