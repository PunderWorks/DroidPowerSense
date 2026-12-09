//! Battery level: from voltage and current samples to a steady whole percent.
//!
//! This adapts the Snips Controllers filter (SnipsControllers src/battery_level_filter.cpp) to a
//! droid's loads (firmware-design.md, *Battery level*):
//!
//! 1. Correct for sag: rest voltage = V + I × R, with R learned from steps in load current
//!    ([`ResistanceEstimator`]). Snips only smooths a 100 mA radio burst; a droid's motors pull
//!    tens of amps for seconds, longer than any average can hide.
//! 2. Smooth the rest voltage with Snips' time-constant moving average ([`LevelFilter`]) and map it
//!    to a percent on the preset's curve.
//! 3. With a capacity set, count charge instead, corrected slowly toward the voltage estimate
//!    while the pack rests ([`CoulombCounter`]).
//! 4. Report a whole percent with Snips' hysteresis ([`PercentHysteresis`]).

use crate::preset::{self, Preset};

/// One measurement of the pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Monotonic time in milliseconds.
    pub now_ms: u64,
    /// Measured pack-side voltage: INA237 VBUS while the load is on, the IO6 ADC otherwise.
    pub mv: u32,
    /// Current, positive for discharge, negative for regen.
    pub ma: i32,
}

/// Learns the resistance between the pack's rest voltage and the measured voltage from steps in
/// current: R = −ΔV / ΔI between two close samples.
#[derive(Clone, Copy, Debug)]
pub struct ResistanceEstimator {
    r_uohm: u32,
    last: Option<Sample>,
}

impl ResistanceEstimator {
    /// Smallest current step that gives a usable resistance reading.
    pub const MIN_STEP_MA: u32 = 3_000;
    /// Samples further apart than this aren't compared: the rest voltage may have moved.
    pub const MAX_STEP_GAP_MS: u64 = 200;
    /// Readings outside this range are discarded as noise or a changed load path.
    pub const MIN_UOHM: u32 = 1_000;
    pub const MAX_UOHM: u32 = 1_000_000;
    /// Each accepted reading moves the estimate this fraction (1/8) of the way.
    const BLEND_SHIFT: u32 = 3;

    pub fn new(default_mohm: u32) -> Self {
        Self {
            r_uohm: default_mohm * 1_000,
            last: None,
        }
    }

    pub fn resistance_uohm(&self) -> u32 {
        self.r_uohm
    }

    /// Forget the previous sample, so the next one doesn't form a step with it. Call this when the
    /// voltage source changes (ADC to VBUS), since the two read slightly differently.
    pub fn break_step(&mut self) {
        self.last = None;
    }

    pub fn update(&mut self, sample: Sample) {
        if let Some(last) = self.last {
            let gap = sample.now_ms.saturating_sub(last.now_ms);
            let di = sample.ma as i64 - last.ma as i64;
            if gap <= Self::MAX_STEP_GAP_MS && di.unsigned_abs() >= Self::MIN_STEP_MA as u64 {
                let dv = sample.mv as i64 - last.mv as i64;
                // mV / mA = Ω; times 10⁶ for µΩ.
                let r = -dv * 1_000_000 / di;
                if (Self::MIN_UOHM as i64..=Self::MAX_UOHM as i64).contains(&r) {
                    let current = self.r_uohm as i64;
                    self.r_uohm = (current + ((r - current) >> Self::BLEND_SHIFT)) as u32;
                }
            }
        }
        self.last = Some(sample);
    }

    /// The pack's rest voltage for a measured voltage and current.
    pub fn rest_mv(&self, mv: u32, ma: i32) -> u32 {
        // mA × µΩ = nV; ÷ 10⁶ for mV.
        let sag = ma as i64 * self.r_uohm as i64 / 1_000_000;
        (mv as i64 + sag).max(0) as u32
    }
}

/// Snips' moving average with a time constant in milliseconds, so it behaves the same at any
/// sample rate and catches up at once after a long gap.
#[derive(Clone, Copy, Debug, Default)]
pub struct LevelFilter {
    /// Smoothed value in microvolts, and the time of the last sample.
    state: Option<(i64, u64)>,
}

impl LevelFilter {
    pub const TIME_CONSTANT_MS: u64 = 5_000;

    /// Feed a rest voltage; returns the smoothed voltage. The first sample primes the filter.
    pub fn update(&mut self, mv: u32, now_ms: u64) -> u32 {
        let input_uv = mv as i64 * 1_000;
        let smoothed = match self.state {
            None => input_uv,
            Some((smoothed, last_ms)) => {
                let dt = now_ms.saturating_sub(last_ms) as i64;
                // alpha = dt / (τ + dt)
                smoothed + (input_uv - smoothed) * dt / (Self::TIME_CONSTANT_MS as i64 + dt)
            }
        };
        self.state = Some((smoothed, now_ms));
        ((smoothed + 500) / 1_000) as u32
    }
}

/// Snips' hysteresis on the reported whole percent: it changes only once the exact value is 0.3 %
/// past the rounding boundary, so a value sitting on a boundary doesn't flicker.
#[derive(Clone, Copy, Debug, Default)]
pub struct PercentHysteresis {
    reported: Option<u8>,
}

impl PercentHysteresis {
    pub const HYSTERESIS_PERMILLE: i32 = 3;

    pub fn update(&mut self, permille: u16) -> u8 {
        let rounded = ((permille.min(1_000) + 5) / 10) as u8;
        let reported = match self.reported {
            None => rounded,
            Some(reported) => {
                let distance = permille as i32 - reported as i32 * 10;
                if distance.abs() >= 5 + Self::HYSTERESIS_PERMILLE {
                    rounded
                } else {
                    reported
                }
            }
        };
        self.reported = Some(reported);
        reported
    }
}

/// Counts charge out of (and back into) a pack of known capacity.
#[derive(Clone, Copy, Debug)]
pub struct CoulombCounter {
    /// Full charge in mA·ms.
    full: i64,
    /// Charge remaining in mA·ms.
    remaining: i64,
    /// When the pack last came to rest (|I| below the threshold), if it's resting now.
    rest_since_ms: Option<u64>,
}

impl CoulombCounter {
    const MAMS_PER_MAH: i64 = 3_600_000;
    /// Below this current the pack counts as resting.
    pub const REST_MA: u32 = 1_000;
    /// The pack must rest this long before its voltage is trusted to correct the count.
    pub const REST_SETTLE_MS: u64 = 60_000;
    /// Time constant of the correction toward the voltage estimate while resting.
    pub const CORRECTION_TIME_CONSTANT_MS: i64 = 300_000;

    /// A counter for `capacity_mah`, starting at `permille`.
    pub fn new(capacity_mah: u32, permille: u16) -> Self {
        let full = capacity_mah as i64 * Self::MAMS_PER_MAH;
        Self {
            full,
            remaining: full * permille.min(1_000) as i64 / 1_000,
            rest_since_ms: None,
        }
    }

    pub fn permille(&self) -> u16 {
        if self.full == 0 {
            return 0;
        }
        (self.remaining * 1_000 / self.full) as u16
    }

    /// Integrate `ma` over `dt_ms`, then, if the pack has rested long enough, move toward
    /// `voltage_permille`.
    pub fn update(&mut self, ma: i32, dt_ms: u64, now_ms: u64, voltage_permille: u16) {
        let dt = dt_ms as i64;
        self.remaining = (self.remaining - ma as i64 * dt).clamp(0, self.full);

        if ma.unsigned_abs() < Self::REST_MA {
            let since = *self.rest_since_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= Self::REST_SETTLE_MS {
                let target = self.full * voltage_permille.min(1_000) as i64 / 1_000;
                let step =
                    (target - self.remaining) * dt / (Self::CORRECTION_TIME_CONSTANT_MS + dt);
                self.remaining = (self.remaining + step).clamp(0, self.full);
            }
        } else {
            self.rest_since_ms = None;
        }
    }
}

/// What the estimator reports after each sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate {
    /// Whole percent, or `None` with no preset configured.
    pub percent: Option<u8>,
    /// Smoothed, sag-corrected pack voltage.
    pub rest_mv: u32,
    /// Current resistance estimate, pack plus board path.
    pub resistance_mohm: u32,
    /// Net charge drawn since boot (negative if regen has put back more than was drawn).
    pub used_mah: i32,
}

/// The whole battery-level pipeline for one pack.
#[derive(Clone, Copy, Debug)]
pub struct BatteryEstimator {
    preset: Option<&'static Preset>,
    capacity_mah: u32,
    resistance: ResistanceEstimator,
    filter: LevelFilter,
    coulomb: Option<CoulombCounter>,
    hysteresis: PercentHysteresis,
    drawn_mams: i64,
    last_ms: Option<u64>,
}

impl BatteryEstimator {
    /// Gaps longer than this (a stalled task, say) count as this long for charge counting.
    pub const MAX_DT_MS: u64 = 10_000;

    /// `preset_id` is `BATT_PRESET` (0 = unconfigured); `capacity_mah` is `BATT_CAPACITY_MAH`
    /// (0 = unknown, no coulomb counting).
    pub fn new(preset_id: u8, capacity_mah: u32) -> Self {
        let preset = preset::by_id(preset_id);
        let default_mohm = preset.map_or(preset::PATH_RESISTANCE_MOHM, |p| {
            p.default_resistance_mohm()
        });
        Self {
            preset,
            capacity_mah,
            resistance: ResistanceEstimator::new(default_mohm),
            filter: LevelFilter::default(),
            coulomb: None,
            hysteresis: PercentHysteresis::default(),
            drawn_mams: 0,
            last_ms: None,
        }
    }

    pub fn preset(&self) -> Option<&'static Preset> {
        self.preset
    }

    /// See [`ResistanceEstimator::break_step`].
    pub fn break_step(&mut self) {
        self.resistance.break_step();
    }

    pub fn update(&mut self, sample: Sample) -> Estimate {
        let dt = self.last_ms.map_or(0, |last| {
            sample.now_ms.saturating_sub(last).min(Self::MAX_DT_MS)
        });
        self.last_ms = Some(sample.now_ms);
        self.drawn_mams += sample.ma as i64 * dt as i64;

        self.resistance.update(sample);
        let rest_now = self.resistance.rest_mv(sample.mv, sample.ma);
        let rest_mv = self.filter.update(rest_now, sample.now_ms);

        let percent = self.preset.map(|preset| {
            let voltage_permille = preset.permille_for_rest_mv(rest_mv);
            let permille = if self.capacity_mah > 0 {
                let counter = self.coulomb.get_or_insert_with(|| {
                    CoulombCounter::new(self.capacity_mah, voltage_permille)
                });
                counter.update(sample.ma, dt, sample.now_ms, voltage_permille);
                counter.permille()
            } else {
                voltage_permille
            };
            self.hysteresis.update(permille)
        });

        Estimate {
            percent,
            rest_mv,
            resistance_mohm: (self.resistance.resistance_uohm() + 500) / 1_000,
            used_mah: (self.drawn_mams / CoulombCounter::MAMS_PER_MAH) as i32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(now_ms: u64, mv: u32, ma: i32) -> Sample {
        Sample { now_ms, mv, ma }
    }

    #[test]
    fn resistance_learns_from_current_steps() {
        let mut r = ResistanceEstimator::new(100);
        // True path resistance 20 mΩ: 10 A more drops 200 mV.
        for k in 0..60u64 {
            r.update(sample(k * 100, 24_000 - 20, 1_000));
            r.update(sample(k * 100 + 50, 24_000 - 220, 11_000));
        }
        let learned = r.resistance_uohm();
        assert!((19_000..=21_000).contains(&learned), "{learned}");
    }

    #[test]
    fn resistance_ignores_small_steps() {
        let mut r = ResistanceEstimator::new(100);
        r.update(sample(0, 24_000, 1_000));
        r.update(sample(50, 23_000, 2_000)); // 1 A step, huge ΔV: ignored
        assert_eq!(r.resistance_uohm(), 100_000);
    }

    #[test]
    fn resistance_ignores_distant_samples() {
        let mut r = ResistanceEstimator::new(100);
        r.update(sample(0, 24_000, 0));
        r.update(sample(1_000, 23_900, 10_000));
        assert_eq!(r.resistance_uohm(), 100_000);
    }

    #[test]
    fn resistance_ignores_out_of_range_readings() {
        let mut r = ResistanceEstimator::new(100);
        r.update(sample(0, 24_000, 0));
        r.update(sample(50, 24_100, 10_000)); // voltage rose with load: negative R
        r.update(sample(100, 10_000, 20_000)); // 1.4 Ω
        assert_eq!(r.resistance_uohm(), 100_000);
    }

    #[test]
    fn break_step_stops_a_source_change_reading_as_resistance() {
        let mut r = ResistanceEstimator::new(100);
        r.update(sample(0, 24_300, 0)); // ADC, load off
        r.break_step();
        r.update(sample(50, 23_000, 5_000)); // VBUS, load on
        assert_eq!(r.resistance_uohm(), 100_000);
    }

    #[test]
    fn rest_voltage_adds_sag_and_subtracts_regen() {
        let r = ResistanceEstimator::new(100);
        assert_eq!(r.rest_mv(23_000, 10_000), 24_000);
        assert_eq!(r.rest_mv(25_000, -10_000), 24_000);
        assert_eq!(r.rest_mv(500, -10_000), 0);
    }

    #[test]
    fn filter_primes_then_moves_by_time_constant() {
        let mut f = LevelFilter::default();
        assert_eq!(f.update(24_000, 0), 24_000);
        // dt = τ: halfway.
        assert_eq!(f.update(23_000, 5_000), 23_500);
    }

    #[test]
    fn filter_is_rate_independent() {
        let (mut slow, mut fast) = (LevelFilter::default(), LevelFilter::default());
        slow.update(24_000, 0);
        fast.update(24_000, 0);
        let slow_out = slow.update(23_000, 1_000);
        let mut fast_out = 0;
        for t in 1..=10 {
            fast_out = fast.update(23_000, t * 100);
        }
        // dt / (τ + dt) only approximates an exponential, so one long step lands a little short of
        // many short ones (here 13 mV of a 1 V change); close enough at any loop rate.
        assert!(
            slow_out.abs_diff(fast_out) <= 20,
            "{slow_out} vs {fast_out}"
        );
    }

    #[test]
    fn hysteresis_holds_near_a_boundary() {
        let mut h = PercentHysteresis::default();
        assert_eq!(h.update(504), 50);
        assert_eq!(h.update(506), 50); // past the rounding boundary, inside the margin
        assert_eq!(h.update(496), 50);
        assert_eq!(h.update(508), 51); // 0.8 % away
        assert_eq!(h.update(503), 51);
        assert_eq!(h.update(502), 50);
    }

    #[test]
    fn hysteresis_clamps_to_100() {
        let mut h = PercentHysteresis::default();
        assert_eq!(h.update(1_200), 100);
    }

    #[test]
    fn coulomb_counts_charge() {
        let mut c = CoulombCounter::new(5_000, 1_000);
        // 2.5 A for an hour, in 1 s steps: half the pack.
        for s in 1..=3_600u64 {
            c.update(2_500, 1_000, s * 1_000, 1_000);
        }
        assert_eq!(c.permille(), 500);
    }

    #[test]
    fn coulomb_regen_adds_charge_up_to_full() {
        let mut c = CoulombCounter::new(1_000, 990);
        c.update(-5_000, 10_000, 10_000, 990);
        assert_eq!(c.permille(), 1_000);
    }

    #[test]
    fn coulomb_corrects_toward_voltage_only_after_resting() {
        let mut c = CoulombCounter::new(5_000, 800);
        // Resting but not yet settled: no correction.
        for s in 1..=59u64 {
            c.update(0, 1_000, s * 1_000, 500);
        }
        assert_eq!(c.permille(), 800);
        // Settled: drifts toward 500 with a 300 s time constant.
        for s in 60..=660u64 {
            c.update(0, 1_000, s * 1_000, 500);
        }
        let p = c.permille();
        assert!((520..=560).contains(&p), "{p}");
    }

    #[test]
    fn unconfigured_reports_no_percent() {
        let mut e = BatteryEstimator::new(0, 0);
        let est = e.update(sample(0, 24_000, 0));
        assert_eq!(est.percent, None);
        assert_eq!(est.rest_mv, 24_000);
    }

    #[test]
    fn percent_holds_steady_through_motor_sag() {
        // FLEX 6S at a 3.84 V/cell rest (50 %), with the learned resistance matching the pack.
        let r_mohm = by_id_resistance(2);
        let rest = 3_840 * 6;
        let mut e = BatteryEstimator::new(2, 0);
        let mut t = 0;
        let mut lowest = 100;
        // A minute of driving: 20 A bursts of 2 s, with 1 A between.
        for burst in 0..15 {
            for (ma, ms) in [(20_000, 2_000u64), (1_000, 2_000)] {
                for _ in 0..(ms / 50) {
                    t += 50;
                    let mv = (rest as i64 - ma as i64 * r_mohm as i64 / 1_000) as u32;
                    let percent = e.update(sample(t, mv, ma)).percent.unwrap();
                    if burst > 0 {
                        lowest = lowest.min(percent);
                    }
                }
            }
        }
        assert!(lowest >= 49, "dropped to {lowest}%");
    }

    #[test]
    fn uncorrected_sag_would_read_much_lower() {
        // The same 20 A at 130 mΩ uncorrected would look like a 2.6 V drop: near empty.
        let flex = crate::preset::by_id(2).unwrap();
        let sagged = flex.permille_for_rest_mv(3_840 * 6 - 2_600);
        assert!(sagged < 100, "{sagged}");
    }

    #[test]
    fn capacity_switches_to_coulomb_counting() {
        let mut e = BatteryEstimator::new(5, 10_000); // 8S LiFePO4, 10 Ah
        let rest = 3_400 * 8; // full
        let mut t = 0;
        let mut last = None;
        // 10 A for 30 minutes: half the pack, while the flat LiFePO4 voltage barely moves.
        for _ in 0..1_800 {
            t += 1_000;
            last = e
                .update(sample(t, rest - 10_000 * 90 / 1_000, 10_000))
                .percent;
        }
        assert_eq!(last, Some(50));
    }

    #[test]
    fn used_charge_is_net_of_regen() {
        let mut e = BatteryEstimator::new(2, 0);
        e.update(sample(0, 24_000, 0));
        e.update(sample(10_000, 24_000, 3_600)); // 10 s × 3.6 A = 10 mAh
        e.update(sample(15_000, 24_000, -3_600)); // 5 s back = −5 mAh
        assert_eq!(e.update(sample(15_000, 24_000, 0)).used_mah, 5);
    }

    #[test]
    fn long_gaps_are_capped() {
        let mut e = BatteryEstimator::new(2, 0);
        e.update(sample(0, 24_000, 0));
        let est = e.update(sample(3_600_000, 24_000, 3_600));
        assert_eq!(est.used_mah, 10); // capped at 10 s
    }

    fn by_id_resistance(id: u8) -> u32 {
        crate::preset::by_id(id).unwrap().default_resistance_mohm()
    }
}
