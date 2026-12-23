use std::{
    collections::BTreeMap,
    mem,
    task::{Context, Poll, Waker},
    time::Duration,
};

use compio_log::{debug, instrument};

use super::{ClockHandle, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TimerKey {
    deadline: Instant,
    generation: u64,
}

#[derive(Debug)]
pub(crate) struct TimerRuntime {
    generation: u64,
    wheel: BTreeMap<TimerKey, Option<Waker>>,
    clock: Option<ClockHandle>,
}

impl TimerRuntime {
    pub fn new(clock: Option<ClockHandle>) -> Self {
        Self {
            generation: 0,
            wheel: BTreeMap::default(),
            clock,
        }
    }

    /// The current instant on the runtime's clock.
    pub fn now(&self) -> Instant {
        match &self.clock {
            Some(clock) => Instant::from_std(clock.0.now()),
            None => Instant::from_std(std::time::Instant::now()),
        }
    }

    /// Return true if the timer has completed.
    pub fn is_completed(&self, key: &TimerKey) -> bool {
        !self.wheel.contains_key(key)
    }

    /// Insert a new timer. If the deadline is in the past, return `None`.
    pub fn insert(&mut self, deadline: Instant) -> Option<TimerKey> {
        if deadline <= self.now() {
            return None;
        }
        let key = TimerKey {
            deadline,
            generation: self.generation,
        };
        self.wheel.insert(key, None);

        self.generation = self
            .generation
            .checked_add(1)
            .expect("too many timers created");

        Some(key)
    }

    /// Update the waker for a timer.
    pub fn update_waker(&mut self, key: &TimerKey, waker: &Waker) {
        // Only set the waker if the timer is not completed
        let Some(w) = self.wheel.get_mut(key) else {
            return;
        };

        // If there's already a waker set, check for duplication
        if let Some(w) = w
            && waker.will_wake(w)
        {
            return;
        }

        *w = Some(waker.clone())
    }

    /// Cancel a timer.
    pub fn cancel(&mut self, key: &TimerKey) {
        self.wheel.remove(key);
    }

    /// The deadline of the first timer, which [`min_timeout`](Self::min_timeout)
    /// measures from now and [`is_due_at`](Self::is_due_at) compares with.
    #[cfg(all(compio_sim, target_os = "linux"))]
    pub fn first_deadline(&self) -> Option<Instant> {
        self.wheel.first_key_value().map(|(key, _)| key.deadline)
    }

    /// Get the minimum timeout duration for the next poll.
    pub fn min_timeout(&self) -> Option<Duration> {
        self.wheel.first_key_value().map(|(key, _)| {
            let now = self.now();
            key.deadline.saturating_duration_since(now)
        })
    }

    /// Whether the first timer is due now: the same answer as a
    /// [`min_timeout`](Self::min_timeout) of zero, without the subtraction.
    #[cfg(all(compio_sim, target_os = "linux"))]
    pub fn is_due(&self) -> bool {
        self.is_due_at(self.now())
    }

    /// Whether the first timer is due at `now`, which the caller read from
    /// this runtime's clock; see [`is_due`](Self::is_due).
    #[cfg(all(compio_sim, target_os = "linux"))]
    pub fn is_due_at(&self, now: Instant) -> bool {
        self.wheel
            .first_key_value()
            .is_some_and(|(key, _)| key.deadline <= now)
    }

    /// Wake all the timer futures that have reached their deadline.
    pub fn wake(&mut self) {
        if self.wheel.is_empty() {
            return;
        }

        let now = self.now();

        // No timer is due: the split below would find none expired and only
        // rebuild the wheel's nodes. A simulator wakes every runtime's timers
        // at each step, so skip it there.
        #[cfg(all(compio_sim, target_os = "linux"))]
        if !self.is_due_at(now) {
            return;
        }

        let pending = self.wheel.split_off(&TimerKey {
            deadline: now,
            generation: u64::MAX,
        });

        let expired = mem::replace(&mut self.wheel, pending);
        for (_, w) in expired {
            if let Some(w) = w {
                w.wake();
            }
        }
    }

    pub fn poll_timer(&mut self, cx: &mut Context<'_>, key: &TimerKey) -> Poll<()> {
        instrument!(compio_log::Level::DEBUG, "poll_timer", ?cx, ?key);
        if self.is_completed(key) {
            debug!("ready");
            Poll::Ready(())
        } else {
            debug!("pending");
            self.update_waker(key, cx.waker());
            Poll::Pending
        }
    }
}
