//! How many pixels may be decoding at once (ADR-0028).

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::error::{check_cancelled, Result};

/// Stored pixels that decodes may hold between them. A photo larger than this
/// decodes alone.
const SHARED_PIXELS: u64 = 160_000_000;
/// How often a waiting decode looks for cancellation.
const PATIENCE: Duration = Duration::from_millis(20);

#[derive(Default)]
struct State {
    used: u64,
    next_ticket: u64,
    /// Those waiting, first come first.
    waiting: VecDeque<u64>,
}

/// A pool of pixels, handed out in the order asked.
pub struct PixelBudget {
    capacity: u64,
    state: Mutex<State>,
    freed: Condvar,
}

/// Pixels held until dropped.
pub struct Reservation<'a> {
    budget: &'a PixelBudget,
    pixels: u64,
}

impl PixelBudget {
    pub fn new(capacity: u64) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::default(),
            freed: Condvar::new(),
        }
    }

    /// The budget every decoder draws on.
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<PixelBudget> = OnceLock::new();
        SHARED.get_or_init(|| Self::new(SHARED_PIXELS))
    }

    /// Waits for room for `width` × `height` pixels, or until `cancel` is set.
    pub fn reserve(&self, width: u32, height: u32, cancel: &AtomicBool) -> Result<Reservation<'_>> {
        let pixels = (u64::from(width) * u64::from(height)).min(self.capacity);
        // Nothing panics while holding the lock, so a poisoned one is sound.
        let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.waiting.push_back(ticket);
        loop {
            if let Err(cancelled) = check_cancelled(cancel) {
                state.waiting.retain(|waiting| *waiting != ticket);
                self.freed.notify_all();
                return Err(cancelled);
            }
            if state.waiting.front() == Some(&ticket) && state.used + pixels <= self.capacity {
                state.waiting.pop_front();
                state.used += pixels;
                // The next in line may fit as well.
                self.freed.notify_all();
                return Ok(Reservation {
                    budget: self,
                    pixels,
                });
            }
            state = self
                .freed
                .wait_timeout(state, PATIENCE)
                .unwrap_or_else(|held| held.into_inner())
                .0;
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut state = self
            .budget
            .state
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        state.used -= self.pixels;
        self.budget.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;

    fn idle() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn holders_never_exceed_the_budget() {
        let budget = PixelBudget::new(100);
        let (held, most) = (AtomicU64::new(0), AtomicU64::new(0));
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..5 {
                        let _room = budget.reserve(40, 1, &idle()).unwrap();
                        let now = held.fetch_add(40, Ordering::SeqCst) + 40;
                        most.fetch_max(now, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(1));
                        held.fetch_sub(40, Ordering::SeqCst);
                    }
                });
            }
        });
        assert!(most.load(Ordering::SeqCst) <= 80);
    }

    #[test]
    fn something_larger_than_the_budget_runs_alone() {
        let budget = PixelBudget::new(100);
        let room = budget.reserve(1000, 1000, &idle()).unwrap();
        assert_eq!(room.pixels, 100);
    }

    #[test]
    fn a_cancelled_wait_gives_up_its_place() {
        let budget = Arc::new(PixelBudget::new(100));
        let first = budget.reserve(100, 1, &idle()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (done, finished) = mpsc::channel();
        let waiter = {
            let (budget, cancel) = (budget.clone(), cancel.clone());
            thread::spawn(move || {
                let outcome = budget.reserve(100, 1, &cancel).map(|_| ());
                done.send(outcome.is_err()).unwrap();
            })
        };
        thread::sleep(Duration::from_millis(50));
        cancel.store(true, Ordering::SeqCst);
        assert!(finished.recv_timeout(Duration::from_secs(5)).unwrap());
        waiter.join().unwrap();
        drop(first);
        // The queue is clear for the next.
        budget.reserve(100, 1, &idle()).unwrap();
    }
}
