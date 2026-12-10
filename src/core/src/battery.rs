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
//!    while the pack rests ([`CoulombCounter`]). With none set, learn one from the charge drawn
//!    between rest points ([`CapacityLearner`]) and count against that once it's known.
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

    /// Changes the capacity, keeping the percent: a learned capacity is refined as it goes.
    pub fn set_capacity(&mut self, capacity_mah: u32) {
        let full = capacity_mah as i64 * Self::MAMS_PER_MAH;
        if full != self.full && self.full > 0 {
            self.remaining = (self.remaining as i128 * full as i128 / self.full as i128) as i64;
        }
        self.full = full;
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

/// A rest point: the voltage percent once the pack has settled, and the net charge drawn by then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RestPoint {
    permille: u16,
    drawn_mams: i64,
}

/// Learns the pack's capacity for this boot: charge drawn ÷ drop in voltage percent, between rest
/// points (|I| < 1 A for 60 s, as for the [`CoulombCounter`] correction).
///
/// - A rest point is taken when the load comes back after a settled rest, from the last settled
///   reading, so the voltage has recovered as far as it will.
/// - A pair counts only across a drop of at least [`Self::MIN_DROP_PERMILLE`], to keep the
///   curve's error small next to the drop. Until then the earlier point stays the anchor.
/// - Points at the ends of the curve (0 % or 100 %) are skipped: clamped, they understate the drop.
/// - Pairs are pooled, total charge over total drop, so a longer drop counts for more.
#[derive(Clone, Copy, Debug, Default)]
pub struct CapacityLearner {
    rest_since_ms: Option<u64>,
    /// The latest settled reading of the rest now in progress.
    resting: Option<RestPoint>,
    anchor: Option<RestPoint>,
    total_mams: i64,
    total_drop_permille: i64,
}

impl CapacityLearner {
    /// Smallest drop in voltage percent between two rest points that gives a reading.
    pub const MIN_DROP_PERMILLE: u16 = 200;
    /// Readings outside this range are discarded as implausible for a droid pack.
    pub const MIN_MAH: i64 = 500;
    pub const MAX_MAH: i64 = 100_000;

    /// `drawn_mams` is the net charge drawn since boot, in mA·ms.
    pub fn update(&mut self, ma: i32, now_ms: u64, voltage_permille: u16, drawn_mams: i64) {
        if ma.unsigned_abs() < CoulombCounter::REST_MA {
            let since = *self.rest_since_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= CoulombCounter::REST_SETTLE_MS {
                self.resting = Some(RestPoint {
                    permille: voltage_permille,
                    drawn_mams,
                });
            }
        } else {
            self.rest_since_ms = None;
            if let Some(point) = self.resting.take() {
                self.rest_point(point);
            }
        }
    }

    fn rest_point(&mut self, point: RestPoint) {
        if point.permille == 0 || point.permille >= 1_000 {
            return;
        }
        let Some(anchor) = self.anchor else {
            self.anchor = Some(point);
            return;
        };
        if point.permille > anchor.permille {
            // Reads higher than the anchor (it rested longer, say): start from here.
            self.anchor = Some(point);
            return;
        }
        let drop = (anchor.permille - point.permille) as i64;
        if drop < Self::MIN_DROP_PERMILLE as i64 {
            return;
        }
        let mams = point.drawn_mams - anchor.drawn_mams;
        let mah = mams * 1_000 / drop / CoulombCounter::MAMS_PER_MAH;
        if (Self::MIN_MAH..=Self::MAX_MAH).contains(&mah) {
            self.total_mams += mams;
            self.total_drop_permille += drop;
        }
        self.anchor = Some(point);
    }

    /// The learned capacity, once one pair of rest points has given a reading.
    pub fn capacity_mah(&self) -> Option<u32> {
        (self.total_drop_permille > 0).then(|| {
            (self.total_mams * 1_000 / self.total_drop_permille / CoulombCounter::MAMS_PER_MAH)
                as u32
        })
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
    /// The capacity in use: `BATT_CAPACITY_MAH`, else a learned one, else 0 (voltage only).
    pub capacity_mah: u32,
    /// `capacity_mah` was learned this boot.
    pub capacity_learned: bool,
}

/// The whole battery-level pipeline for one pack.
#[derive(Clone, Copy, Debug)]
pub struct BatteryEstimator {
    preset: Option<&'static Preset>,
    capacity_mah: u32,
    resistance: ResistanceEstimator,
    filter: LevelFilter,
    coulomb: Option<CoulombCounter>,
    /// Learning the capacity: only with none configured, and a chemistry that allows it.
    learner: Option<CapacityLearner>,
    hysteresis: PercentHysteresis,
    drawn_mams: i64,
    last_ms: Option<u64>,
}

impl BatteryEstimator {
    /// Gaps longer than this (a stalled task, say) count as this long for charge counting.
    pub const MAX_DT_MS: u64 = 10_000;

    /// `preset_id` is `BATT_PRESET` (0 = unconfigured); `capacity_mah` is `BATT_CAPACITY_MAH`
    /// (0 = learn it; voltage only until then).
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
            learner: preset
                .filter(|p| capacity_mah == 0 && p.chemistry.learns_capacity())
                .map(|_| CapacityLearner::default()),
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
            if let Some(learner) = &mut self.learner {
                learner.update(sample.ma, sample.now_ms, voltage_permille, self.drawn_mams);
            }
            let permille = match self.capacity() {
                0 => voltage_permille,
                capacity_mah => {
                    let counter = self
                        .coulomb
                        .get_or_insert_with(|| CoulombCounter::new(capacity_mah, voltage_permille));
                    counter.set_capacity(capacity_mah);
                    counter.update(sample.ma, dt, sample.now_ms, voltage_permille);
                    counter.permille()
                }
            };
            self.hysteresis.update(permille)
        });

        Estimate {
            percent,
            rest_mv,
            resistance_mohm: (self.resistance.resistance_uohm() + 500) / 1_000,
            used_mah: (self.drawn_mams / CoulombCounter::MAMS_PER_MAH) as i32,
            capacity_mah: self.capacity(),
            capacity_learned: self.capacity_mah == 0 && self.capacity() > 0,
        }
    }

    /// The capacity in use: configured, else learned, else 0.
    fn capacity(&self) -> u32 {
        match self.capacity_mah {
            0 => self.learner.and_then(|l| l.capacity_mah()).unwrap_or(0),
            configured => configured,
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

    const MAMS_PER_MAH: i64 = CoulombCounter::MAMS_PER_MAH;

    /// Rests from `t` for 61 s at `permille` with `drawn_mah` drawn, then loads at 5 A; returns
    /// the time after.
    fn rest_then_load(l: &mut CapacityLearner, t: u64, permille: u16, drawn_mah: i64) -> u64 {
        let drawn = drawn_mah * MAMS_PER_MAH;
        for s in 0..=61 {
            l.update(0, t + s * 1_000, permille, drawn);
        }
        l.update(5_000, t + 62_000, permille, drawn);
        t + 63_000
    }

    #[test]
    fn learner_reads_charge_over_percent_drop() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 800, 0);
        assert_eq!(l.capacity_mah(), None);
        // 3 000 mAh for 30 %: a 10 Ah pack.
        rest_then_load(&mut l, t, 500, 3_000);
        assert_eq!(l.capacity_mah(), Some(10_000));
    }

    #[test]
    fn learner_waits_for_a_large_enough_drop() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 800, 0);
        let t = rest_then_load(&mut l, t, 650, 1_500); // 15 %: too small, anchor stays at 80 %
        assert_eq!(l.capacity_mah(), None);
        rest_then_load(&mut l, t, 600, 2_000);
        assert_eq!(l.capacity_mah(), Some(10_000));
    }

    #[test]
    fn learner_needs_a_settled_rest() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 800, 0);
        // Only 30 s at rest: no point.
        for s in 0..30 {
            l.update(0, t + s * 1_000, 500, 3_000 * MAMS_PER_MAH);
        }
        l.update(5_000, t + 30_000, 500, 3_000 * MAMS_PER_MAH);
        assert_eq!(l.capacity_mah(), None);
    }

    #[test]
    fn learner_takes_the_last_settled_reading() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 800, 0);
        // The voltage keeps recovering through the rest: the last reading is the one used.
        for s in 0..=120u64 {
            let permille = if s < 100 { 450 } else { 500 };
            l.update(0, t + s * 1_000, permille, 3_000 * MAMS_PER_MAH);
        }
        l.update(5_000, t + 121_000, 500, 3_000 * MAMS_PER_MAH);
        assert_eq!(l.capacity_mah(), Some(10_000));
    }

    #[test]
    fn learner_skips_the_ends_of_the_curve() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 1_000, 0); // clamped at full: skipped
        let t = rest_then_load(&mut l, t, 800, 1_000);
        let t = rest_then_load(&mut l, t, 0, 9_000); // clamped at empty: skipped
        assert_eq!(l.capacity_mah(), None);
        rest_then_load(&mut l, t, 500, 4_000);
        assert_eq!(l.capacity_mah(), Some(10_000));
    }

    #[test]
    fn learner_moves_the_anchor_up() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 700, 0);
        let t = rest_then_load(&mut l, t, 800, 100); // reads higher: new anchor
        rest_then_load(&mut l, t, 500, 3_100);
        assert_eq!(l.capacity_mah(), Some(10_000));
    }

    #[test]
    fn learner_discards_implausible_readings() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 800, 0);
        let t = rest_then_load(&mut l, t, 500, 100); // 333 mAh pack: discarded
        assert_eq!(l.capacity_mah(), None);
        let t = rest_then_load(&mut l, t, 800, 100);
        rest_then_load(&mut l, t, 500, 100 + 40_000); // 133 Ah: discarded
        assert_eq!(l.capacity_mah(), None);
    }

    #[test]
    fn learner_pools_pairs_by_drop() {
        let mut l = CapacityLearner::default();
        let t = rest_then_load(&mut l, 0, 900, 0);
        let t = rest_then_load(&mut l, t, 600, 3_000); // 30 % for 3 000 mAh: 10 Ah
        rest_then_load(&mut l, t, 400, 5_400); // 20 % for 2 400 mAh: 12 Ah
        // (3 000 + 2 400) / 50 %, not the plain mean of 11 Ah.
        assert_eq!(l.capacity_mah(), Some(10_800));
    }

    #[test]
    fn set_capacity_keeps_the_percent() {
        let mut c = CoulombCounter::new(10_000, 600);
        c.set_capacity(12_000);
        assert_eq!(c.permille(), 600);
        c.update(12_000, 360_000, 0, 600); // 1 200 mAh of 12 000: 10 %
        assert_eq!(c.permille(), 500);
    }

    /// Runs a 6S Li-ion pack: rests 70 s at `rest_from`, then draws 10 A for `minutes` while the
    /// rest voltage falls to `rest_to`, then rests 70 s and loads again. Returns the last estimate.
    fn discharge(e: &mut BatteryEstimator, rest_from: u32, rest_to: u32, minutes: u64) -> Estimate {
        let r_mohm = preset::by_id(2).unwrap().default_resistance_mohm();
        let sag = 10 * r_mohm;
        let mut t = 0;
        let mut last = e.update(sample(t, rest_from, 0));
        for _ in 0..70 {
            t += 1_000;
            last = e.update(sample(t, rest_from, 0));
        }
        let steps = minutes * 60;
        for k in 1..=steps {
            t += 1_000;
            let rest = rest_from - ((rest_from - rest_to) as u64 * k / steps) as u32;
            last = e.update(sample(t, rest - sag, 10_000));
        }
        for _ in 0..70 {
            t += 1_000;
            last = e.update(sample(t, rest_to, 0));
        }
        t += 1_000;
        e.update(sample(t, rest_to - sag / 2, 5_000));
        last
    }

    #[test]
    fn estimator_learns_the_capacity_with_none_set() {
        let mut e = BatteryEstimator::new(2, 0);
        let flex = preset::by_id(2).unwrap();
        let (from, to) = (23_400, 21_900);
        let drop = (flex.permille_for_rest_mv(from) - flex.permille_for_rest_mv(to)) as u32;
        assert!(drop >= CapacityLearner::MIN_DROP_PERMILLE as u32, "{drop}");

        let before = discharge(&mut e, from, to, 30);
        assert_eq!((before.capacity_mah, before.capacity_learned), (0, false));

        // 10 A for 30 min = 5 000 mAh over the drop.
        let est = e.update(sample(10_000_000, to - 650, 5_000));
        let expected = 5_000 * 1_000 / drop;
        assert!(est.capacity_learned);
        assert!(
            est.capacity_mah.abs_diff(expected) <= expected / 50,
            "{} vs {expected}",
            est.capacity_mah
        );
        assert!(e.coulomb.is_some(), "counts charge once learned");
    }

    #[test]
    fn a_configured_capacity_is_not_learned() {
        let mut e = BatteryEstimator::new(2, 4_000);
        let est = discharge(&mut e, 23_400, 21_900, 30);
        assert_eq!((est.capacity_mah, est.capacity_learned), (4_000, false));
        assert!(e.learner.is_none());
    }

    #[test]
    fn lifepo4_and_unconfigured_do_not_learn() {
        assert!(BatteryEstimator::new(5, 0).learner.is_none());
        assert!(BatteryEstimator::new(0, 0).learner.is_none());
        assert!(BatteryEstimator::new(1, 0).learner.is_some());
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
