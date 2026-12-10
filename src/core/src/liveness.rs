//! Which tasks are still running, for the watchdog: it is fed only while every watched task has
//! checked in recently, so one stuck task resets the board, not only a stuck executor.

/// `N` task slots, each watched or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Liveness<const N: usize> {
    /// When each watched task last checked in.
    last_ms: [Option<u64>; N],
}

impl<const N: usize> Default for Liveness<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Liveness<N> {
    pub const fn new() -> Self {
        Self { last_ms: [None; N] }
    }

    /// Starts watching `task`, as if it had just checked in. Out-of-range slots are ignored.
    pub fn watch(&mut self, task: usize, now_ms: u64) {
        if let Some(slot) = self.last_ms.get_mut(task) {
            *slot = Some(now_ms);
        }
    }

    /// `task` is alive. Unwatched tasks are ignored.
    pub fn beat(&mut self, task: usize, now_ms: u64) {
        if let Some(Some(last)) = self.last_ms.get_mut(task) {
            *last = (*last).max(now_ms);
        }
    }

    /// True if every watched task checked in within `max_age_ms`.
    pub fn healthy(&self, now_ms: u64, max_age_ms: u64) -> bool {
        self.stalled(now_ms, max_age_ms).is_none()
    }

    /// The first watched task that hasn't checked in within `max_age_ms`.
    pub fn stalled(&self, now_ms: u64, max_age_ms: u64) -> Option<usize> {
        self.last_ms
            .iter()
            .position(|last| last.is_some_and(|t| now_ms.saturating_sub(t) > max_age_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthy_while_every_watched_task_beats() {
        let mut l = Liveness::<3>::new();
        l.watch(0, 0);
        l.watch(2, 0);
        for t in (0..10_000).step_by(500) {
            l.beat(0, t);
            l.beat(2, t);
            assert!(l.healthy(t, 2_000), "{t}");
        }
    }

    #[test]
    fn one_stuck_task_is_enough() {
        let mut l = Liveness::<2>::new();
        l.watch(0, 0);
        l.watch(1, 0);
        for t in (0..=3_000).step_by(100) {
            l.beat(0, t);
        }
        assert_eq!(l.stalled(3_000, 2_000), Some(1));
        assert!(!l.healthy(3_000, 2_000));
    }

    #[test]
    fn unwatched_tasks_dont_count() {
        let mut l = Liveness::<2>::new();
        l.watch(0, 0);
        l.beat(1, 100);
        l.beat(0, 5_000);
        assert!(l.healthy(5_000, 2_000));
    }

    #[test]
    fn the_age_limit_is_inclusive() {
        let mut l = Liveness::<1>::new();
        l.watch(0, 1_000);
        assert!(l.healthy(3_000, 2_000));
        assert!(!l.healthy(3_001, 2_000));
    }

    #[test]
    fn out_of_range_slots_are_ignored() {
        let mut l = Liveness::<1>::new();
        l.watch(5, 0);
        l.beat(5, 0);
        assert!(l.healthy(1_000_000, 1));
    }
}
