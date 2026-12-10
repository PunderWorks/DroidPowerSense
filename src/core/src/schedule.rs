//! Repeating deadlines for the periodic messages, at a rate the host can change.

/// A message sent `rate_hz` times a second. The next send is due one period (at the current
/// rate) after the last, so a rate change applies at once. A late poll keeps the phase, and one
/// later than a whole period starts it again rather than sending a burst to catch up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Periodic {
    /// When the last send was due; `None` before the first and while off.
    last_ms: Option<u64>,
}

impl Periodic {
    pub const fn new() -> Self {
        Self { last_ms: None }
    }

    /// True if the message is due at `now_ms`; it then counts as sent. At rate 0 (off) it is
    /// never due, and becomes due at once when a rate is set again.
    pub fn poll(&mut self, now_ms: u64, rate_hz: u8) -> bool {
        let Some(period) = period_ms(rate_hz) else {
            self.last_ms = None;
            return false;
        };
        let due = match self.last_ms {
            None => now_ms,
            Some(last) => last + period,
        };
        if now_ms < due {
            return false;
        }
        self.last_ms = Some(if now_ms - due < period { due } else { now_ms });
        true
    }

    /// When it is next due (at or before now if it is due); `None` while the rate is 0.
    pub fn deadline(&self, rate_hz: u8) -> Option<u64> {
        let period = period_ms(rate_hz)?;
        Some(self.last_ms.map_or(0, |last| last + period))
    }
}

fn period_ms(rate_hz: u8) -> Option<u64> {
    (rate_hz > 0).then(|| 1000 / rate_hz as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_at_the_rate() {
        let mut p = Periodic::new();
        let fired: Vec<u64> = (0..=1000).filter(|&t| p.poll(t, 5)).collect();
        assert_eq!(fired, [0, 200, 400, 600, 800, 1000]);
        assert_eq!(p.deadline(5), Some(1200));
    }

    #[test]
    fn due_at_once_before_the_first_send() {
        let p = Periodic::new();
        assert_eq!(p.deadline(1), Some(0));
    }

    #[test]
    fn keeps_its_phase_when_polled_a_little_late() {
        let mut p = Periodic::new();
        assert!(p.poll(3, 10));
        assert_eq!(p.deadline(10), Some(103));
        assert!(p.poll(110, 10));
        assert_eq!(p.deadline(10), Some(203));
    }

    #[test]
    fn skips_missed_periods_without_a_burst() {
        let mut p = Periodic::new();
        assert!(p.poll(0, 10));
        assert!(p.poll(550, 10));
        assert!(!p.poll(551, 10));
        assert_eq!(p.deadline(10), Some(650));
    }

    #[test]
    fn rate_zero_is_off_and_resumes_at_once() {
        let mut p = Periodic::new();
        assert!(p.poll(0, 20));
        assert!(!p.poll(500, 0));
        assert_eq!(p.deadline(0), None);
        assert!(p.poll(700, 20));
        assert_eq!(p.deadline(20), Some(750));
    }

    #[test]
    fn a_rate_change_applies_at_once() {
        let mut p = Periodic::new();
        assert!(p.poll(0, 1));
        assert!(p.poll(20, 50), "raised from 1 Hz to 50 Hz");
        assert!(!p.poll(30, 50));
        assert!(p.poll(40, 50));
    }
}
