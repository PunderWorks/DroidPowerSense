//! The board's decisions, step by step: the glue between the measurements, the battery estimate,
//! the low-battery monitor and the cutoff, and what the board reports.
//!
//! The firmware samples the hardware, calls [`Controller::on_sample`] and drives PWR_CUTOFF from
//! [`Controller::cutoff_output`]. Everything it reports comes from here, so the whole sequence is
//! tested on the host.

use crate::battery::{BatteryEstimator, Estimate, Sample};
use crate::circuit::CircuitId;
use crate::dronecan::board;
use crate::latch::Latched;
use crate::low_battery::LowBatteryMonitor;
use crate::params::{ParamId, Params};
use crate::preset::Preset;
use crate::protection::CutoffController;
use crate::serial::{BatteryLine, StatusLine};
use crate::status::{CutoffReason, Event, StatusFlags};
use crate::update::UpdateLoad;
use crate::update::idle::IdleTracker;
use crate::vbat;
use pundercan::dronecan::types::power::{BatteryInfo, CircuitStatus};
use pundercan::dronecan::types::protocol::NodeStatus;
use pundercan::dronecan::types::punderworks::power::BoardStatus;

/// INA237 readings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InaReading {
    /// VOUT, the load side.
    pub vbus_mv: u32,
    pub current_ma: i32,
    pub die_temp_mc: i32,
}

/// One round of measurements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measurements {
    pub now_ms: u64,
    /// `None` when the INA237 didn't answer.
    pub ina: Option<InaReading>,
    /// The IO6 pin voltage; `None` if the ADC failed.
    pub vbat_pin_mv: Option<u32>,
    /// PWR_PGOOD: high = switch off or LM5060 fault.
    pub pgood_high: bool,
}

/// Up to four events from one call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Events {
    items: [Option<Event>; 4],
}

impl Events {
    fn push(&mut self, e: Option<Event>) {
        if let Some(e) = e
            && let Some(slot) = self.items.iter_mut().find(|s| s.is_none())
        {
            *slot = Some(e);
        }
    }

    fn one(e: Option<Event>) -> Self {
        let mut events = Self::default();
        events.push(e);
        events
    }

    pub fn iter(&self) -> impl Iterator<Item = Event> + '_ {
        self.items.iter().flatten().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.items[0].is_none()
    }
}

/// The outcome of a cutoff command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandResult {
    /// The load is off (now or already).
    Done,
    /// Regen is under way; the cutoff fires when it ends.
    PendingRegen,
}

/// A hardware change a parameter change needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareChange {
    None,
    /// Rewrite the INA237 overcurrent limit.
    OvercurrentLimit {
        ma: u32,
    },
    /// Switch the UART baud rate, after any reply has gone out.
    SerialBaud(u32),
    /// Takes effect at the next boot (`CAN_NODE_ID`).
    AfterReboot,
}

/// Mean power over the last 10 s, in 1 s buckets.
#[derive(Clone, Copy, Debug, Default)]
struct PowerAverage {
    sum_mw: [i64; 10],
    count: [u32; 10],
    second: Option<u64>,
}

impl PowerAverage {
    fn update(&mut self, now_ms: u64, mw: i64) {
        let s = now_ms / 1000;
        if let Some(prev) = self.second {
            // Clear every bucket the clock has moved past, at most all ten.
            for k in (prev + 1)..=s.min(prev + 10) {
                let i = (k % 10) as usize;
                self.sum_mw[i] = 0;
                self.count[i] = 0;
            }
        }
        self.second = Some(s.max(self.second.unwrap_or(0)));
        let i = (s % 10) as usize;
        self.sum_mw[i] += mw;
        self.count[i] += 1;
    }

    fn mean_mw(&self) -> i32 {
        let n: u32 = self.count.iter().sum();
        if n == 0 {
            return 0;
        }
        (self.sum_mw.iter().sum::<i64>() / n as i64) as i32
    }
}

/// The latest measurements and estimate.
#[derive(Clone, Copy, Debug, Default)]
struct Latest {
    battery_mv: u32,
    vout_mv: u32,
    current_ma: i32,
    die_temp_mc: i32,
    vbat_adc_mv: u32,
    pgood_high: bool,
    sensor_ok: bool,
    estimate: Option<Estimate>,
}

pub struct Controller {
    circuit: CircuitId,
    idle: IdleTracker,
    params: Params,
    estimator: BatteryEstimator,
    low_batt: LowBatteryMonitor,
    cutoff: CutoffController,
    latest: Latest,
    power: PowerAverage,
}

impl Controller {
    pub fn new(circuit: CircuitId, params: Params, now_ms: u64) -> Self {
        Self {
            circuit,
            idle: IdleTracker::new(),
            estimator: BatteryEstimator::new(params.batt_preset, params.batt_capacity_mah),
            low_batt: LowBatteryMonitor::new(params.low_battery_config()),
            cutoff: CutoffController::new(now_ms),
            params,
            latest: Latest {
                sensor_ok: true,
                ..Default::default()
            },
            power: PowerAverage::default(),
        }
    }

    pub fn circuit(&self) -> CircuitId {
        self.circuit
    }

    pub fn params(&self) -> &Params {
        &self.params
    }

    /// For `serial::handle` and `dronecan::param::get_set`; call [`Controller::apply_param`] for
    /// each parameter they change.
    pub fn params_mut(&mut self) -> &mut Params {
        &mut self.params
    }

    pub fn preset(&self) -> Option<&'static Preset> {
        self.estimator.preset()
    }

    /// The level to drive on PWR_CUTOFF: true = high = load off.
    pub fn cutoff_output(&self) -> bool {
        self.cutoff.cutoff_output()
    }

    /// The cutoff state to keep across a reset. Store it whenever [`Controller::cutoff_output`]
    /// may have changed.
    pub fn latched(&self) -> Latched {
        self.cutoff.latched()
    }

    /// At boot, after a reset that wasn't a power cycle: carries on with the cutoff the board had.
    /// The low-battery monitor starts again, so a pack still low counts down again.
    pub fn resume(&mut self, latched: &Latched) {
        self.cutoff.resume(latched);
    }

    /// Processes one round of measurements.
    pub fn on_sample(&mut self, m: &Measurements) -> Events {
        let mut events = Events::default();
        self.latest.pgood_high = m.pgood_high;
        self.latest.sensor_ok = m.ina.is_some();
        if let Some(pin_mv) = m.vbat_pin_mv {
            self.latest.vbat_adc_mv = vbat::battery_mv(pin_mv, vbat::DEFAULT_DIODE_DROP_MV);
        }
        let ina = m.ina.unwrap_or(InaReading {
            vbus_mv: 0,
            current_ma: 0,
            die_temp_mc: self.latest.die_temp_mc,
        });
        match m.ina {
            Some(r) => self.idle.observe(r.current_ma as f32 / 1000.0, m.now_ms),
            None => self.idle.no_reading(),
        }
        self.latest.vout_mv = ina.vbus_mv;
        self.latest.current_ma = ina.current_ma;
        self.latest.die_temp_mc = ina.die_temp_mc;

        events.push(self.cutoff.update(m.now_ms, ina.current_ma, m.pgood_high));

        // While the load is on, VOUT is the pack voltage less the FET and shunt drop, which the
        // sag correction covers. With it off, VOUT is 0: use the ADC.
        let load_on = !self.cutoff.cutoff_output() && !m.pgood_high;
        let (battery_mv, battery_ma) = match m.ina {
            Some(r) if load_on => (r.vbus_mv, r.current_ma),
            _ => (self.latest.vbat_adc_mv, 0),
        };
        self.latest.battery_mv = battery_mv;
        self.power
            .update(m.now_ms, ina.vbus_mv as i64 * ina.current_ma as i64 / 1000);

        if battery_mv == 0 {
            // No reading at all (running from USB, or both sensors failed): nothing to estimate.
            return events;
        }
        let estimate = self.estimator.update(Sample {
            now_ms: m.now_ms,
            mv: battery_mv,
            ma: battery_ma,
        });
        self.latest.estimate = Some(estimate);

        let floor_mv = self
            .preset()
            .map_or(crate::preset::UNCONFIGURED_LOAD_FLOOR_MV, |p| {
                p.load_floor_mv()
            });
        if let Some(out) = self
            .low_batt
            .update(m.now_ms, estimate.percent, battery_mv, floor_mv)
        {
            events.push(Some(out.event));
            if out.request_cutoff {
                events.push(self.cutoff.request_cutoff(CutoffReason::LowBattery));
            }
        }
        events
    }

    /// The load, for a firmware update: idle (under 2 A for 5 s, by the INA237), cut off (or a
    /// cutoff waiting for regen), and whether low battery is critical.
    pub fn update_load(&self, now_ms: u64) -> UpdateLoad {
        let flags = self.flags();
        UpdateLoad {
            idle: self.idle.is_idle(now_ms),
            cut_off: flags.cutoff || flags.cutoff_pending_regen,
            battery_critical: flags.low_batt_critical,
        }
    }

    /// The ALERT interrupt has already driven PWR_CUTOFF high. `peak_ma` is the current read
    /// after it (or the last sample's).
    pub fn on_overcurrent(&mut self, peak_ma: i32) -> Event {
        self.cutoff
            .overcurrent_tripped(peak_ma.max(self.latest.current_ma))
    }

    /// A `CUTOFF` command (serial or DroneCAN).
    pub fn command_cutoff(&mut self) -> (CommandResult, Events) {
        if self.cutoff.cutoff_output() {
            return (CommandResult::Done, Events::default());
        }
        match self.cutoff.request_cutoff(CutoffReason::Command) {
            Some(held) => (CommandResult::PendingRegen, Events::one(Some(held))),
            None => (CommandResult::Done, Events::one(Some(Event::CommandCutoff))),
        }
    }

    /// A `RESTORE` command. The firmware then pulses PWR_CUTOFF high and low and clears the
    /// INA237's latched alert. The low-battery monitor starts again from its debounce.
    pub fn restore(&mut self, now_ms: u64) -> Events {
        self.low_batt.reset();
        Events::one(self.cutoff.restore(now_ms))
    }

    /// Applies a parameter the host has just changed.
    pub fn apply_param(&mut self, id: ParamId) -> (Events, HardwareChange) {
        let p = self.params;
        match id {
            ParamId::BattPreset | ParamId::BattCapacityMah => {
                self.estimator = BatteryEstimator::new(p.batt_preset, p.batt_capacity_mah);
                self.latest.estimate = None;
                self.low_batt.reset();
                let event = (id == ParamId::BattPreset).then_some(Event::PresetChanged {
                    preset_id: p.batt_preset,
                });
                (Events::one(event), HardwareChange::None)
            }
            ParamId::LowbattAction | ParamId::LowbattCountdownS => {
                self.low_batt = LowBatteryMonitor::new(p.low_battery_config());
                (Events::default(), HardwareChange::None)
            }
            ParamId::OcLimitA => (
                Events::default(),
                HardwareChange::OvercurrentLimit {
                    ma: p.oc_limit_ma(),
                },
            ),
            ParamId::SerialBaud => (Events::default(), HardwareChange::SerialBaud(p.serial_baud)),
            ParamId::CanNodeId => (Events::default(), HardwareChange::AfterReboot),
            ParamId::CanFastRateHz | ParamId::SerialRateHz => {
                (Events::default(), HardwareChange::None)
            }
        }
    }

    /// After `DEFAULTS` or ERASE: applies every parameter. Returns `PRESET_CHANGED` if the preset
    /// changed, and the overcurrent limit and baud to set.
    pub fn reset_params(&mut self, previous: &Params) -> (Events, [HardwareChange; 2]) {
        let mut events = Events::default();
        for id in [ParamId::BattPreset, ParamId::LowbattAction] {
            let (e, _) = self.apply_param(id);
            if id != ParamId::BattPreset || previous.batt_preset != self.params.batt_preset {
                events.push(e.iter().next());
            }
        }
        let (_, oc) = self.apply_param(ParamId::OcLimitA);
        let (_, baud) = self.apply_param(ParamId::SerialBaud);
        (events, [oc, baud])
    }

    pub fn flags(&self) -> StatusFlags {
        let mut flags = StatusFlags::default();
        self.cutoff.fill_flags(&mut flags, self.latest.pgood_high);
        self.low_batt.fill_flags(&mut flags);
        flags.unconfigured = self.preset().is_none();
        flags.sensor_fault = !self.latest.sensor_ok;
        flags.capacity_learned = self.latest.estimate.is_some_and(|e| e.capacity_learned);
        flags
    }

    /// The capacity in use: `BATT_CAPACITY_MAH`, else the one learned this boot, else 0.
    pub fn capacity_mah(&self) -> u32 {
        self.latest
            .estimate
            .map_or(self.params.batt_capacity_mah, |e| e.capacity_mah)
    }

    pub fn percent(&self) -> Option<u8> {
        self.latest.estimate.and_then(|e| e.percent)
    }

    /// The lit switch LED (IO12): true = on (firmware-design.md, *Lit switch LED*).
    pub fn led_on(&self, now_ms: u64) -> bool {
        led_on(&self.flags(), now_ms)
    }

    // --- Reports -----------------------------------------------------------------------------

    pub fn node_status(&self, uptime_sec: u32) -> NodeStatus {
        board::node_status(uptime_sec, &self.flags())
    }

    pub fn battery_info(&self) -> BatteryInfo {
        let reading = board::BatteryReading {
            battery_mv: self.latest.battery_mv,
            current_ma: self.latest.current_ma,
            average_power_mw: self.power.mean_mw(),
            percent: self.percent(),
            capacity_mah: self.capacity_mah(),
        };
        board::battery_info(self.circuit, self.preset(), &reading, &self.flags())
    }

    pub fn circuit_status(&self) -> CircuitStatus {
        board::circuit_status(
            self.circuit,
            self.latest.vout_mv,
            self.latest.current_ma,
            &self.flags(),
        )
    }

    pub fn board_status(&self) -> BoardStatus {
        board::board_status(
            self.circuit,
            &self.flags(),
            self.params.batt_preset,
            self.latest.die_temp_mc,
            self.latest.vbat_adc_mv,
        )
    }

    pub fn status_line(&self, uptime_ms: u64) -> StatusLine {
        StatusLine {
            circuit: self.circuit.number(),
            uptime_ms,
            vbat_mv: self.latest.battery_mv,
            vout_mv: self.latest.vout_mv,
            current_ma: self.latest.current_ma,
            soc: self.percent(),
            flags: self.flags().to_word(),
        }
    }

    pub fn battery_line(&self) -> BatteryLine<'static> {
        let e = self.latest.estimate;
        BatteryLine {
            circuit: self.circuit.number(),
            preset: self.preset(),
            soc: self.percent(),
            rest_mv: e.map_or(0, |e| e.rest_mv),
            capacity_mah: self.capacity_mah(),
            used_mah: e.map_or(0, |e| e.used_mah),
            resistance_mohm: e.map_or(0, |e| e.resistance_mohm),
            board_c: self.latest.die_temp_mc / 1000,
        }
    }
}

/// The LED pattern for these flags, sampled at `now_ms`. Most urgent first: cut off or faulted
/// (double blink every 2 s), critical (4 Hz), warning (1 Hz), else solid on.
pub fn led_on(flags: &StatusFlags, now_ms: u64) -> bool {
    if flags.cutoff || flags.hw_fault {
        let t = now_ms % 2000;
        t < 150 || (300..450).contains(&t)
    } else if flags.low_batt_critical {
        now_ms % 250 < 125
    } else if flags.low_batt_warning {
        now_ms % 1000 < 500
    } else {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Value;
    use crate::preset;

    const FLEX: u8 = 2;

    fn params(preset_id: u8) -> Params {
        let mut p = Params::default();
        p.set(ParamId::BattPreset, Value::Int(preset_id as i64))
            .unwrap();
        p
    }

    fn ina(vbus_mv: u32, current_ma: i32) -> Option<InaReading> {
        Some(InaReading {
            vbus_mv,
            current_ma,
            die_temp_mc: 35_000,
        })
    }

    fn load_on(now_ms: u64, vbus_mv: u32, current_ma: i32) -> Measurements {
        Measurements {
            now_ms,
            ina: ina(vbus_mv, current_ma),
            vbat_pin_mv: Some(2_000),
            pgood_high: false,
        }
    }

    /// Runs samples every 50 ms from `from` to `to`; returns every event.
    fn run(c: &mut Controller, from: u64, to: u64, f: impl Fn(u64) -> Measurements) -> Vec<Event> {
        let mut out = Vec::new();
        let mut t = from;
        while t <= to {
            out.extend(c.on_sample(&f(t)).iter());
            t += 50;
        }
        out
    }

    #[test]
    fn healthy_pack_reports_and_keeps_the_load_on() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        let events = run(&mut c, 0, 10_000, |t| load_on(t, 23_500, 800));
        assert!(events.is_empty(), "{events:?}");
        assert!(!c.cutoff_output());
        let f = c.flags();
        assert!(f.load_on && !f.unconfigured && !f.sensor_fault);
        let pct = c.percent().unwrap();
        assert!((40..=90).contains(&pct), "{pct}");
        assert!(c.led_on(1234));

        let s = c.status_line(10_000);
        assert_eq!((s.vbat_mv, s.vout_mv, s.current_ma), (23_500, 23_500, 800));
        let b = c.battery_line();
        assert_eq!(b.preset.unwrap().id, FLEX);
        assert_eq!(b.board_c, 35);
        assert!(b.rest_mv > 23_500);

        let info = c.battery_info();
        assert_eq!(info.battery_id, 1);
        assert_eq!(info.status_flags, BatteryInfo::STATUS_FLAG_IN_USE);
        // 23.5 V x 0.8 A.
        assert!(
            (info.average_power_10sec - 18.8).abs() < 0.05,
            "{}",
            info.average_power_10sec
        );
        assert_eq!(c.circuit_status().circuit_id, 1);
        assert_eq!(c.board_status().preset_id, FLEX);
        assert_eq!(c.node_status(10).vendor_specific_status_code, f.to_word());
    }

    #[test]
    fn update_load_is_idle_after_five_quiet_seconds() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        run(&mut c, 0, 4_950, |t| load_on(t, 23_500, 1_500));
        assert!(!c.update_load(4_950).idle);
        run(&mut c, 5_000, 5_000, |t| load_on(t, 23_500, 1_500));
        let load = c.update_load(5_000);
        assert!(load.idle && !load.cut_off && !load.battery_critical);
        // A drive burst, then quiet again: 5 s more.
        run(&mut c, 5_050, 5_050, |t| load_on(t, 23_500, 8_000));
        run(&mut c, 5_100, 10_050, |t| load_on(t, 23_500, 100));
        assert!(!c.update_load(10_050).idle);
        run(&mut c, 10_100, 10_100, |t| load_on(t, 23_500, 100));
        assert!(c.update_load(10_100).idle);
        // The INA237 failing: not idle.
        c.on_sample(&Measurements {
            ina: None,
            ..load_on(10_150, 0, 0)
        });
        assert!(!c.update_load(20_000).idle);
    }

    #[test]
    fn update_load_reports_a_cutoff() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        run(&mut c, 0, 6_000, |t| load_on(t, 23_500, 100));
        c.command_cutoff();
        assert!(c.update_load(6_000).cut_off);
    }

    #[test]
    fn unconfigured_reports_no_percent() {
        let mut c = Controller::new(CircuitId::Two, Params::default(), 0);
        run(&mut c, 0, 2_000, |t| load_on(t, 23_500, 800));
        assert_eq!(c.percent(), None);
        assert!(c.flags().unconfigured);
        assert!(c.led_on(1), "unconfigured never nags");
    }

    #[test]
    fn load_off_uses_the_adc() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        let (_, _) = c.command_cutoff();
        // VOUT is 0 with the load off; IO6 reads 2.1 V: 23.1 V + 0.3 V diode = 23.4 V.
        c.on_sample(&Measurements {
            now_ms: 1000,
            ina: ina(0, 0),
            vbat_pin_mv: Some(2_100),
            pgood_high: true,
        });
        assert_eq!(c.status_line(0).vbat_mv, 23_400);
        assert_eq!(c.board_status().vbat_adc, 23.4);
    }

    #[test]
    fn no_battery_reading_skips_the_estimate() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        c.command_cutoff();
        c.on_sample(&Measurements {
            now_ms: 100,
            ina: ina(0, 0),
            vbat_pin_mv: Some(0),
            pgood_high: true,
        });
        assert_eq!(c.percent(), None);
    }

    #[test]
    fn sensor_fault_flag() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        c.on_sample(&Measurements {
            now_ms: 100,
            ina: None,
            vbat_pin_mv: Some(2_000),
            pgood_high: false,
        });
        assert!(c.flags().sensor_fault);
        // Still estimates from the ADC.
        assert!(c.percent().is_some());
    }

    #[test]
    fn low_battery_counts_down_then_cuts_off() {
        let mut p = params(FLEX);
        p.set(ParamId::LowbattCountdownS, Value::Int(5)).unwrap();
        let mut c = Controller::new(CircuitId::One, p, 0);
        // 6S at 19.3 V under a light load is about empty.
        let events = run(&mut c, 0, 30_000, |t| load_on(t, 19_300, 500));
        let codes: Vec<&str> = events.iter().map(|e| e.name()).collect();
        assert!(codes.contains(&"LOW_BATT_CRITICAL"), "{codes:?}");
        assert!(codes.contains(&"LOW_BATT_CUTOFF"), "{codes:?}");
        assert!(c.cutoff_output());
        assert_eq!(c.flags().cutoff_reason, CutoffReason::LowBattery);
        assert!(!c.led_on(200), "double blink is off between pulses");
    }

    #[test]
    fn low_battery_cutoff_waits_for_regen() {
        let mut p = params(FLEX);
        p.set(ParamId::LowbattCountdownS, Value::Int(5)).unwrap();
        let mut c = Controller::new(CircuitId::One, p, 0);
        run(&mut c, 0, 9_000, |t| load_on(t, 19_300, 500));
        // Regen through the deadline.
        let events = run(&mut c, 9_050, 30_000, |t| load_on(t, 19_300, -2_000));
        assert!(
            events.iter().any(|e| e.name() == "CUTOFF_HELD_REGEN"),
            "{events:?}"
        );
        assert!(!c.cutoff_output());
        assert!(c.flags().cutoff_pending_regen);
        run(&mut c, 30_050, 31_000, |t| load_on(t, 19_300, 500));
        assert!(c.cutoff_output());
    }

    #[test]
    fn a_low_battery_cutoff_survives_a_reset() {
        let mut p = params(FLEX);
        p.set(ParamId::LowbattCountdownS, Value::Int(5)).unwrap();
        let mut c = Controller::new(CircuitId::One, p, 0);
        run(&mut c, 0, 30_000, |t| load_on(t, 19_300, 500));
        assert!(c.cutoff_output());
        let latched = c.latched();

        // The board resets: a new controller, resumed from the latch.
        let mut after = Controller::new(CircuitId::One, p, 0);
        after.resume(&latched);
        assert!(after.cutoff_output());
        assert_eq!(after.flags().cutoff_reason, CutoffReason::LowBattery);
        let events = run(&mut after, 0, 5_000, |t| Measurements {
            now_ms: t,
            ina: ina(0, 0),
            vbat_pin_mv: Some(1_750),
            pgood_high: true,
        });
        assert!(after.cutoff_output(), "stays off until RESTORE: {events:?}");
        let restored = after.restore(5_000);
        assert_eq!(
            restored.iter().collect::<Vec<_>>(),
            [Event::Restored {
                previous: CutoffReason::LowBattery
            }]
        );
        assert!(!after.cutoff_output());
    }

    #[test]
    fn command_cutoff_and_restore() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        run(&mut c, 0, 1_000, |t| load_on(t, 23_500, 800));
        let (r, e) = c.command_cutoff();
        assert_eq!(r, CommandResult::Done);
        assert_eq!(e.iter().collect::<Vec<_>>(), [Event::CommandCutoff]);
        assert!(c.cutoff_output());
        // Again: already off, nothing new.
        let (r, e) = c.command_cutoff();
        assert_eq!(r, CommandResult::Done);
        assert!(e.is_empty());

        let e = c.restore(2_000);
        assert_eq!(
            e.iter().collect::<Vec<_>>(),
            [Event::Restored {
                previous: CutoffReason::Command
            }]
        );
        assert!(!c.cutoff_output());
        assert!(c.restore(2_100).is_empty());
    }

    #[test]
    fn command_cutoff_during_regen_is_pending() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        run(&mut c, 0, 1_000, |t| load_on(t, 24_000, -3_000));
        let (r, e) = c.command_cutoff();
        assert_eq!(r, CommandResult::PendingRegen);
        assert_eq!(e.iter().next().unwrap().name(), "CUTOFF_HELD_REGEN");
        assert!(!c.cutoff_output());
    }

    #[test]
    fn overcurrent_takes_the_peak() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        c.on_sample(&load_on(0, 23_000, 41_500));
        assert_eq!(
            c.on_overcurrent(12_000),
            Event::OvercurrentCutoff { peak_a: 42 }
        );
        assert!(c.cutoff_output());
        let f = c.flags();
        assert_eq!(f.cutoff_reason, CutoffReason::Overcurrent);
        assert_eq!(
            c.circuit_status().error_flags,
            CircuitStatus::ERROR_FLAG_OVERCURRENT
        );
    }

    #[test]
    fn lm5060_fault_after_soft_start() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        let fault = |t| Measurements {
            pgood_high: true,
            ..load_on(t, 0, 0)
        };
        let events = run(&mut c, 0, 1_000, fault);
        assert_eq!(events, [Event::HwFault]);
        assert!(c.flags().hw_fault);
    }

    #[test]
    fn preset_change_rebuilds_the_estimate() {
        let mut c = Controller::new(CircuitId::One, Params::default(), 0);
        run(&mut c, 0, 1_000, |t| load_on(t, 23_500, 800));
        c.params_mut()
            .set(ParamId::BattPreset, Value::Int(FLEX as i64))
            .unwrap();
        let (e, hw) = c.apply_param(ParamId::BattPreset);
        assert_eq!(
            e.iter().collect::<Vec<_>>(),
            [Event::PresetChanged { preset_id: FLEX }]
        );
        assert_eq!(hw, HardwareChange::None);
        assert_eq!(c.preset().unwrap().id, FLEX);
        assert_eq!(c.percent(), None, "until the next sample");
        c.on_sample(&load_on(1_050, 23_500, 800));
        assert!(c.percent().is_some());

        c.params_mut()
            .set(ParamId::BattCapacityMah, Value::Int(4000))
            .unwrap();
        let (e, _) = c.apply_param(ParamId::BattCapacityMah);
        assert!(e.is_empty());
    }

    #[test]
    fn hardware_changes() {
        let mut c = Controller::new(CircuitId::One, Params::default(), 0);
        c.params_mut()
            .set(ParamId::OcLimitA, Value::Real(30.0))
            .unwrap();
        assert_eq!(
            c.apply_param(ParamId::OcLimitA).1,
            HardwareChange::OvercurrentLimit { ma: 30_000 }
        );
        c.params_mut()
            .set(ParamId::SerialBaud, Value::Int(9600))
            .unwrap();
        assert_eq!(
            c.apply_param(ParamId::SerialBaud).1,
            HardwareChange::SerialBaud(9600)
        );
        assert_eq!(
            c.apply_param(ParamId::CanNodeId).1,
            HardwareChange::AfterReboot
        );
        assert_eq!(c.apply_param(ParamId::SerialRateHz).1, HardwareChange::None);
        assert_eq!(
            c.apply_param(ParamId::LowbattAction).1,
            HardwareChange::None
        );
    }

    #[test]
    fn reset_params_reapplies_everything() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        let before = *c.params();
        *c.params_mut() = Params::default();
        let (e, hw) = c.reset_params(&before);
        assert_eq!(
            e.iter().collect::<Vec<_>>(),
            [Event::PresetChanged { preset_id: 0 }]
        );
        assert_eq!(
            hw,
            [
                HardwareChange::OvercurrentLimit { ma: 40_000 },
                HardwareChange::SerialBaud(115_200)
            ]
        );
        assert!(c.preset().is_none());
        // Unchanged preset: no event.
        let before = *c.params();
        let (e, _) = c.reset_params(&before);
        assert!(e.is_empty());
    }

    #[test]
    fn led_patterns() {
        let normal = StatusFlags::default();
        assert!((0..2000).step_by(10).all(|t| led_on(&normal, t)));
        let warn = StatusFlags {
            low_batt_warning: true,
            ..normal
        };
        assert!(led_on(&warn, 100) && !led_on(&warn, 600));
        let crit = StatusFlags {
            low_batt_critical: true,
            ..warn
        };
        assert!(led_on(&crit, 100) && !led_on(&crit, 200) && led_on(&crit, 260));
        let cut = StatusFlags {
            cutoff: true,
            ..crit
        };
        let on: Vec<bool> = [0, 200, 350, 500, 1900]
            .iter()
            .map(|&t| led_on(&cut, t))
            .collect();
        assert_eq!(on, [true, false, true, false, false]);
        let fault = StatusFlags {
            hw_fault: true,
            ..normal
        };
        assert!(!led_on(&fault, 1000));
    }

    #[test]
    fn power_average_window() {
        let mut p = PowerAverage::default();
        assert_eq!(p.mean_mw(), 0);
        for t in (0..10_000).step_by(100) {
            p.update(t, 10_000);
        }
        assert_eq!(p.mean_mw(), 10_000);
        // Ten seconds at 20 W pushes the 10 W seconds out.
        for t in (10_000..20_000).step_by(100) {
            p.update(t, 20_000);
        }
        assert_eq!(p.mean_mw(), 20_000);
        // A long gap clears everything older.
        p.update(100_000, 5_000);
        assert_eq!(p.mean_mw(), 5_000);
    }

    #[test]
    fn events_hold_four() {
        let mut e = Events::default();
        for _ in 0..6 {
            e.push(Some(Event::HwFault));
        }
        e.push(None);
        assert_eq!(e.iter().count(), 4);
    }

    #[test]
    fn unconfigured_cuts_off_below_the_lowest_preset_floor() {
        let mut p = Params::default();
        p.set(ParamId::LowbattCountdownS, Value::Int(5)).unwrap();
        let mut c = Controller::new(CircuitId::One, p, 0);
        // A 6S pack sitting at 19 V is low but above every floor: no alarm without a preset.
        let events = run(&mut c, 0, 10_000, |t| load_on(t, 19_000, 500));
        assert!(events.is_empty(), "{events:?}");
        // Sagging below 14.5 V for 2 s goes critical, then cuts off after the countdown.
        let floor = preset::UNCONFIGURED_LOAD_FLOOR_MV;
        let events = run(&mut c, 10_050, 30_000, |t| load_on(t, floor - 100, 500));
        let codes: Vec<&str> = events.iter().map(|e| e.name()).collect();
        assert!(codes.contains(&"LOW_BATT_CRITICAL"), "{codes:?}");
        assert!(codes.contains(&"LOW_BATT_CUTOFF"), "{codes:?}");
        assert!(c.cutoff_output());
        assert_eq!(c.flags().cutoff_reason, CutoffReason::LowBattery);
    }

    #[test]
    fn a_learned_capacity_is_reported_and_flagged() {
        let mut c = Controller::new(CircuitId::One, params(FLEX), 0);
        assert_eq!(c.battery_line().capacity_mah, 0);
        let sag = 10 * preset::by_id(FLEX).unwrap().default_resistance_mohm();
        // Rest at 23.4 V, 10 A for 30 min down to 21.9 V, rest, then load again.
        run(&mut c, 0, 70_000, |t| load_on(t, 23_400, 0));
        let start = 70_050;
        let end = start + 30 * 60_000;
        run(&mut c, start, end, |t| {
            load_on(
                t,
                23_400 - (1_500 * (t - start) / (end - start)) as u32 - sag,
                10_000,
            )
        });
        run(&mut c, end + 50, end + 70_000, |t| load_on(t, 21_900, 0));
        assert!(!c.flags().capacity_learned);
        run(&mut c, end + 70_050, end + 71_000, |t| {
            load_on(t, 21_900 - sag / 2, 5_000)
        });

        let flags = c.flags();
        assert!(flags.capacity_learned);
        assert_ne!(flags.to_word() & StatusFlags::CAPACITY_LEARNED, 0);
        let learned = c.battery_line().capacity_mah;
        assert!((5_000..=50_000).contains(&learned), "{learned}");
        assert!(c.battery_info().full_charge_capacity_wh.is_finite());
    }

    #[test]
    fn a_configured_capacity_is_reported_unflagged() {
        let mut p = params(FLEX);
        p.set(ParamId::BattCapacityMah, Value::Int(4_000)).unwrap();
        let mut c = Controller::new(CircuitId::One, p, 0);
        run(&mut c, 0, 1_000, |t| load_on(t, 23_400, 500));
        assert_eq!(c.battery_line().capacity_mah, 4_000);
        assert!(!c.flags().capacity_learned);
    }

    #[test]
    fn preset_floor_is_used() {
        assert!(preset::by_id(FLEX).unwrap().load_floor_mv() > 0);
    }
}
