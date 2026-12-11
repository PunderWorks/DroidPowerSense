//! Whether the load is idle enough to update (decided 2026-12-10): under [`IDLE_A`] for
//! [`IDLE_MS`] without a break. Checked before accepting an update and again before the restart
//! into the new image, which waits for it.

/// Current, either way (regen too), below which the load counts as idle.
pub const IDLE_A: f32 = 2.0;
/// How long the current must stay below [`IDLE_A`].
pub const IDLE_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IdleTracker {
    /// Since when every sample has been below [`IDLE_A`].
    below_since_ms: Option<u64>,
}

impl IdleTracker {
    pub const fn new() -> Self {
        Self {
            below_since_ms: None,
        }
    }

    /// A load current sample, in amps (negative in regen). A failed reading (NaN) breaks the run.
    pub fn observe(&mut self, current_a: f32, now_ms: u64) {
        if current_a.abs() < IDLE_A {
            self.below_since_ms.get_or_insert(now_ms);
        } else {
            self.below_since_ms = None;
        }
    }

    /// No current reading at all (the INA237 missing or failing): not idle.
    pub fn no_reading(&mut self) {
        self.below_since_ms = None;
    }

    pub fn is_idle(&self, now_ms: u64) -> bool {
        self.below_since_ms
            .is_some_and(|t| now_ms.saturating_sub(t) >= IDLE_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_after_five_seconds_below_two_amps() {
        let mut t = IdleTracker::new();
        assert!(!t.is_idle(100_000));
        for ms in (0..=5_000).step_by(100) {
            t.observe(1.9, ms);
            assert_eq!(t.is_idle(ms), ms >= 5_000, "at {ms}");
        }
    }

    #[test]
    fn a_spike_either_way_restarts_the_wait() {
        for spike in [2.0, -2.5, f32::NAN] {
            let mut t = IdleTracker::new();
            t.observe(0.5, 0);
            t.observe(spike, 3_000);
            t.observe(-1.0, 3_100);
            assert!(!t.is_idle(8_000), "spike {spike}");
            assert!(t.is_idle(8_100), "spike {spike}");
        }
    }

    #[test]
    fn no_reading_is_not_idle() {
        let mut t = IdleTracker::new();
        t.observe(0.0, 0);
        t.no_reading();
        assert!(!t.is_idle(10_000));
    }
}
