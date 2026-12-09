//! Low-battery warning, critical countdown and cutoff request.
//!
//! A port of the Snips Controllers monitor (SnipsControllers src/low_battery.cpp) with the
//! thresholds and actions in firmware-design.md, *Low battery*:
//!
//! | State    | Enters at                              | Then                                  |
//! |----------|----------------------------------------|---------------------------------------|
//! | Warning  | ≤ 10 %                                 | clears at ≥ 12 %                      |
//! | Critical | ≤ 5 % for 5 s, or below the load floor | countdown; recovers at ≥ 7 %          |
//! |          | for 2 s                                |                                       |
//! | CutOff   | countdown ends (`LOWBATT_ACTION` = 1)  | holds until [`LowBatteryMonitor::reset`] |
//!
//! Snips powers itself off at the end of the countdown. Here the countdown ends in a cutoff
//! request, which waits for regen like any non-emergency cutoff.

use crate::status::{Event, StatusFlags};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// `LOWBATT_ACTION`: true = countdown then cutoff; false = warn only.
    pub cutoff: bool,
    /// `LOWBATT_COUNTDOWN_S`.
    pub countdown_s: u16,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            cutoff: true,
            countdown_s: 30,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Normal,
    Warning,
    /// `deadline_ms` is when the countdown ends; `None` without one (warn only).
    Critical {
        deadline_ms: Option<u64>,
    },
    CutOff,
}

/// What the monitor wants done after an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Output {
    pub event: Event,
    /// Ask the cutoff controller for a low-battery cutoff.
    pub request_cutoff: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct LowBatteryMonitor {
    config: Config,
    state: State,
    below_critical_since_ms: Option<u64>,
    below_floor_since_ms: Option<u64>,
}

impl LowBatteryMonitor {
    pub const WARNING_PERCENT: u8 = 10;
    /// The warning clears this far above [`Self::WARNING_PERCENT`].
    pub const WARNING_CLEAR_PERCENT: u8 = 12;
    pub const CRITICAL_PERCENT: u8 = 5;
    /// A countdown is cancelled once the percent is back at or above this.
    pub const RECOVERY_PERCENT: u8 = 7;
    pub const CRITICAL_DEBOUNCE_MS: u64 = 5_000;
    pub const FLOOR_DEBOUNCE_MS: u64 = 2_000;

    pub fn new(config: Config) -> Self {
        Self {
            config,
            state: State::Normal,
            below_critical_since_ms: None,
            below_floor_since_ms: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Back to normal, after a `RESTORE` or a preset change. A pack that's still low goes through
    /// the debounce and countdown again.
    pub fn reset(&mut self) {
        self.state = State::Normal;
        self.below_critical_since_ms = None;
        self.below_floor_since_ms = None;
    }

    pub fn fill_flags(&self, flags: &mut StatusFlags) {
        flags.low_batt_warning = self.state == State::Warning;
        flags.low_batt_critical = matches!(self.state, State::Critical { .. });
    }

    /// Call each time a new battery estimate is ready.
    ///
    /// - `percent`: the reported percent, `None` when unconfigured (the monitor then stays
    ///   normal and never asks for a cutoff).
    /// - `raw_mv`: the measured pack voltage under load, before sag correction.
    /// - `floor_mv`: the preset's load floor.
    pub fn update(
        &mut self,
        now_ms: u64,
        percent: Option<u8>,
        raw_mv: u32,
        floor_mv: u32,
    ) -> Option<Output> {
        let Some(percent) = percent else {
            self.reset();
            return None;
        };

        let below_critical = held_for(
            &mut self.below_critical_since_ms,
            percent <= Self::CRITICAL_PERCENT,
            now_ms,
            Self::CRITICAL_DEBOUNCE_MS,
        );
        let below_floor = held_for(
            &mut self.below_floor_since_ms,
            raw_mv < floor_mv,
            now_ms,
            Self::FLOOR_DEBOUNCE_MS,
        );

        let event = |event| {
            Some(Output {
                event,
                request_cutoff: false,
            })
        };

        match self.state {
            State::Normal | State::Warning if below_critical || below_floor => {
                let countdown_s = if self.config.cutoff {
                    self.config.countdown_s
                } else {
                    0
                };
                self.state = State::Critical {
                    deadline_ms: self
                        .config
                        .cutoff
                        .then(|| now_ms + countdown_s as u64 * 1_000),
                };
                event(Event::LowBattCritical { countdown_s })
            }
            State::Normal if percent <= Self::WARNING_PERCENT => {
                self.state = State::Warning;
                event(Event::LowBattWarning { percent })
            }
            State::Warning if percent >= Self::WARNING_CLEAR_PERCENT => {
                self.state = State::Normal;
                None
            }
            State::Critical { .. } if percent >= Self::RECOVERY_PERCENT && raw_mv >= floor_mv => {
                self.state = if percent <= Self::WARNING_PERCENT {
                    State::Warning
                } else {
                    State::Normal
                };
                self.below_critical_since_ms = None;
                self.below_floor_since_ms = None;
                event(Event::LowBattRecovered { percent })
            }
            State::Critical {
                deadline_ms: Some(deadline),
            } if now_ms >= deadline => {
                self.state = State::CutOff;
                Some(Output {
                    event: Event::LowBattCutoff { percent },
                    request_cutoff: true,
                })
            }
            _ => None,
        }
    }
}

/// Tracks how long `condition` has held; true once it has held for `debounce_ms`.
fn held_for(since: &mut Option<u64>, condition: bool, now_ms: u64, debounce_ms: u64) -> bool {
    if condition {
        let start = *since.get_or_insert(now_ms);
        now_ms.saturating_sub(start) >= debounce_ms
    } else {
        *since = None;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOOR: u32 = 17_400;
    const OK_MV: u32 = 22_000;

    fn monitor() -> LowBatteryMonitor {
        LowBatteryMonitor::new(Config::default())
    }

    /// Feeds `percent` once a second from `from_s` to `to_s`, returning every output.
    fn run(m: &mut LowBatteryMonitor, from_s: u64, to_s: u64, percent: u8) -> Vec<Output> {
        (from_s..=to_s)
            .filter_map(|s| m.update(s * 1_000, Some(percent), OK_MV, FLOOR))
            .collect()
    }

    #[test]
    fn warning_at_ten_percent() {
        let mut m = monitor();
        assert!(run(&mut m, 0, 5, 11).is_empty());
        let out = run(&mut m, 6, 6, 10);
        assert_eq!(out[0].event, Event::LowBattWarning { percent: 10 });
        assert!(!out[0].request_cutoff);
        assert_eq!(m.state(), State::Warning);
    }

    #[test]
    fn warning_clears_with_hysteresis() {
        let mut m = monitor();
        run(&mut m, 0, 0, 10);
        run(&mut m, 1, 1, 11);
        assert_eq!(m.state(), State::Warning);
        run(&mut m, 2, 2, 12);
        assert_eq!(m.state(), State::Normal);
    }

    #[test]
    fn critical_needs_five_seconds() {
        let mut m = monitor();
        let out = run(&mut m, 0, 4, 5);
        assert_eq!(out.len(), 1); // the warning only
        let out = run(&mut m, 5, 5, 5);
        assert_eq!(out[0].event, Event::LowBattCritical { countdown_s: 30 });
        assert_eq!(
            m.state(),
            State::Critical {
                deadline_ms: Some(35_000)
            }
        );
    }

    #[test]
    fn a_brief_dip_below_critical_is_ignored() {
        let mut m = monitor();
        run(&mut m, 0, 3, 5);
        run(&mut m, 4, 4, 6);
        let out = run(&mut m, 5, 8, 5);
        assert!(out.is_empty());
        assert_eq!(m.state(), State::Warning);
    }

    #[test]
    fn countdown_ends_in_a_cutoff_request() {
        let mut m = monitor();
        run(&mut m, 0, 5, 4);
        assert!(run(&mut m, 6, 34, 4).is_empty());
        let out = run(&mut m, 35, 35, 4);
        assert_eq!(
            out[0],
            Output {
                event: Event::LowBattCutoff { percent: 4 },
                request_cutoff: true
            }
        );
        assert_eq!(m.state(), State::CutOff);
        assert!(run(&mut m, 36, 100, 3).is_empty());
    }

    #[test]
    fn recovery_cancels_the_countdown() {
        let mut m = monitor();
        run(&mut m, 0, 5, 5);
        assert!(run(&mut m, 6, 6, 6).is_empty()); // not yet 7 %
        let out = run(&mut m, 7, 7, 7);
        assert_eq!(out[0].event, Event::LowBattRecovered { percent: 7 });
        assert_eq!(m.state(), State::Warning);
        assert!(run(&mut m, 8, 60, 7).is_empty());
    }

    #[test]
    fn warn_only_never_requests_cutoff() {
        let mut m = LowBatteryMonitor::new(Config {
            cutoff: false,
            countdown_s: 30,
        });
        let out = run(&mut m, 0, 5, 2);
        assert_eq!(
            out.last().unwrap().event,
            Event::LowBattCritical { countdown_s: 0 }
        );
        assert!(run(&mut m, 6, 600, 1).is_empty());
        assert_eq!(m.state(), State::Critical { deadline_ms: None });
    }

    #[test]
    fn load_floor_goes_critical_after_two_seconds() {
        let mut m = monitor();
        // 40 % on the estimate, but the raw voltage is under the floor.
        let below =
            |m: &mut LowBatteryMonitor, s: u64| m.update(s * 1_000, Some(40), 17_000, FLOOR);
        assert_eq!(below(&mut m, 0), None);
        assert_eq!(below(&mut m, 1), None);
        assert_eq!(
            below(&mut m, 2).unwrap().event,
            Event::LowBattCritical { countdown_s: 30 }
        );
        // Recovery needs the voltage back above the floor too.
        assert_eq!(below(&mut m, 3), None);
        assert_eq!(
            m.update(4_000, Some(40), OK_MV, FLOOR).unwrap().event,
            Event::LowBattRecovered { percent: 40 }
        );
        assert_eq!(m.state(), State::Normal);
    }

    #[test]
    fn unconfigured_does_nothing() {
        let mut m = monitor();
        for s in 0..100 {
            assert_eq!(m.update(s * 1_000, None, 0, FLOOR), None);
        }
        assert_eq!(m.state(), State::Normal);
    }

    #[test]
    fn reset_restarts_the_debounce() {
        let mut m = monitor();
        run(&mut m, 0, 35, 4);
        assert_eq!(m.state(), State::CutOff);
        m.reset();
        let out = run(&mut m, 36, 40, 4);
        // Warning straight away, critical only after the 5 s debounce again.
        assert_eq!(out[0].event, Event::LowBattWarning { percent: 4 });
        assert_eq!(out.len(), 1);
        let out = run(&mut m, 41, 41, 4);
        assert_eq!(out[0].event, Event::LowBattCritical { countdown_s: 30 });
    }

    #[test]
    fn flags_follow_state() {
        let mut m = monitor();
        let mut flags = StatusFlags::default();
        run(&mut m, 0, 0, 9);
        m.fill_flags(&mut flags);
        assert!(flags.low_batt_warning && !flags.low_batt_critical);
        run(&mut m, 1, 6, 3);
        m.fill_flags(&mut flags);
        assert!(!flags.low_batt_warning && flags.low_batt_critical);
    }
}
