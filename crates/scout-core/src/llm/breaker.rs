//! Which targets are failing, and for how long to leave them alone.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    /// Failures in a row since the last success.
    failures: u32,
    /// Set while open: when the next probe may go.
    open_until: Option<Instant>,
    /// The wait in force, doubled by each failed probe.
    wait: Duration,
}

/// Per target, in memory, for this process. A target that keeps failing
/// is skipped without spending any of a call's time on it.
pub struct Breaker {
    after: u32,
    open_for: Duration,
    max: Duration,
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
    states: Mutex<HashMap<String, State>>,
}

impl Breaker {
    pub fn new(after: u32, open_for: Duration, max: Duration, clock: Box<dyn Fn() -> Instant + Send + Sync>) -> Self {
        Self { after, open_for, max, clock, states: Mutex::new(HashMap::new()) }
    }

    /// Whether `name` is being passed over now: open, and its wait not
    /// yet over. Asks without changing anything.
    pub fn is_shut(&self, name: &str) -> bool {
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states.get(name).and_then(|state| state.open_until).is_some_and(|until| (self.clock)() < until)
    }

    /// A call is about to go to `name`. If that makes it the probe of an
    /// open breaker whose wait is over, the breaker shuts again for one
    /// more wait while the probe finds out — so everyone else passes the
    /// target over meanwhile, and a probe that never reports (a caller
    /// that gave up, an answer that neither counts nor clears) costs one
    /// wait and not for ever.
    pub fn probe(&self, name: &str) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = states.get_mut(name) else { return };
        let now = (self.clock)();
        if state.open_until.is_some_and(|until| now >= until) {
            state.open_until = Some(now + state.wait);
        }
    }

    /// `name` answered. Returns whether that closed an open breaker.
    pub fn succeeded(&self, name: &str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states.remove(name).is_some_and(|state| state.open_until.is_some())
    }

    /// `name` failed in a way that counts. Returns whether that opened it
    /// just now.
    pub fn failed(&self, name: &str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(name.to_string()).or_default();
        state.failures += 1;
        let now = (self.clock)();
        if state.open_until.is_some() {
            // The probe failed: shut again, for twice as long.
            state.wait = (state.wait * 2).min(self.max);
            state.open_until = Some(now + state.wait);
            false
        } else if state.failures >= self.after {
            state.wait = self.open_for;
            state.open_until = Some(now + state.wait);
            true
        } else {
            false
        }
    }

    /// Opens `name` whatever its count: a refused key will be refused
    /// again. Returns whether it was shut before.
    pub fn open(&self, name: &str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(name.to_string()).or_default();
        if state.open_until.is_some() {
            return self.reopen(state);
        }
        state.wait = self.open_for;
        state.open_until = Some((self.clock)() + state.wait);
        true
    }

    /// An open breaker refused again: a failed probe, by another name.
    fn reopen(&self, state: &mut State) -> bool {
        state.wait = (state.wait * 2).min(self.max);
        state.open_until = Some((self.clock)() + state.wait);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// A breaker on a clock the test moves: opens after 3, for 30 s, up to 300 s.
    fn breaker() -> (Breaker, Arc<Mutex<Instant>>) {
        let now = Arc::new(Mutex::new(Instant::now()));
        let clock = now.clone();
        let breaker = Breaker::new(3, Duration::from_secs(30), Duration::from_secs(300), Box::new(move || *clock.lock().unwrap()));
        (breaker, now)
    }

    fn pass(now: &Arc<Mutex<Instant>>, secs: u64) {
        *now.lock().unwrap() += Duration::from_secs(secs);
    }

    #[test]
    fn three_failures_in_a_row_open_it_and_a_success_in_between_starts_the_count_again() {
        let (b, _now) = breaker();
        assert!(!b.failed("a") && !b.failed("a"));
        assert!(!b.succeeded("a"), "it was not open, so nothing closed");
        assert!(!b.failed("a") && !b.failed("a"));
        assert!(!b.is_shut("a"), "two since the success");
        assert!(b.failed("a"), "the third opens it, and says so");
        assert!(b.is_shut("a"));
        assert!(!b.is_shut("b"), "one target's failures are its own");
    }

    #[test]
    fn when_the_wait_is_over_one_call_goes_through_as_a_probe() {
        let (b, now) = breaker();
        for _ in 0..3 {
            b.failed("a");
        }
        pass(&now, 29);
        assert!(b.is_shut("a"));
        pass(&now, 2);
        assert!(!b.is_shut("a"), "open to a probe");
        b.probe("a");
        assert!(b.is_shut("a"), "and only the one: the rest pass it over while the probe is out");
        assert!(b.succeeded("a"), "closing is reported, for the gauge");
        assert!(!b.is_shut("a"));
    }

    #[test]
    fn a_failed_probe_doubles_the_wait_up_to_the_ceiling() {
        let (b, now) = breaker();
        for _ in 0..3 {
            b.failed("a");
        }
        let mut wait = 30;
        for _ in 0..6 {
            pass(&now, wait + 1);
            assert!(!b.is_shut("a"), "probe after {wait}s");
            b.probe("a");
            b.failed("a");
            wait = (wait * 2).min(300);
            pass(&now, wait - 1);
            assert!(b.is_shut("a"), "still shut {}s into a wait of {wait}s", wait - 1);
            // Back to the moment the probe failed, for the next round.
            *now.lock().unwrap() -= Duration::from_secs(wait - 1);
        }
        assert_eq!(wait, 300);
    }

    #[test]
    fn a_refused_key_opens_it_at_once() {
        let (b, _now) = breaker();
        assert!(b.open("a"));
        assert!(b.is_shut("a"));
        assert!(!b.open("a"), "already open: nothing new to report");
    }

    #[test]
    fn a_probe_that_never_reports_costs_one_more_wait_and_not_for_ever() {
        // The caller gave up, or the answer was one that neither counts
        // against the target nor clears it. Nothing comes back.
        let (b, now) = breaker();
        for _ in 0..3 {
            b.failed("a");
        }
        pass(&now, 31);
        b.probe("a");
        assert!(b.is_shut("a"));
        pass(&now, 31);
        assert!(!b.is_shut("a"), "the next call may try it again");
    }
}
