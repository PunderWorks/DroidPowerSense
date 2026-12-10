//! The load cutoff: who may turn the load off, when, and how it comes back
//! (firmware-design.md, *Protection*).
//!
//! - **Overcurrent** is an emergency. The firmware's ALERT interrupt drives PWR_CUTOFF high itself,
//!   within microseconds, then reports it here with [`CutoffController::overcurrent_tripped`]. It
//!   never waits for regen: the INA237 overcurrent alert fires only on positive current, so it
//!   can't coincide with regen.
//! - **Low battery and commands** are not emergencies. During regen they wait
//!   ([`CutoffController::request_cutoff`]), because cutting the switch then dumps the regenerated
//!   energy into the output TVS. They fire once current has been above the regen threshold for
//!   200 ms, with no time limit.
//! - **LM5060 fault:** PWR_PGOOD high while PWR_CUTOFF is low, after the soft-start window, means
//!   the LM5060 has latched off by itself.
//! - **Restore** is the only way back, by command or by cycling the remote switch: no automatic
//!   retry.

use crate::latch::Latched;
use crate::status::{CutoffReason, Event, StatusFlags};

#[derive(Clone, Copy, Debug)]
pub struct CutoffController {
    /// PWR_CUTOFF level the firmware should drive: true = high = load off.
    asserted: bool,
    reason: CutoffReason,
    /// A non-emergency cutoff waiting for regen to end.
    pending: Option<CutoffReason>,
    regen: bool,
    regen_clear_since_ms: Option<u64>,
    /// PWR_PGOOD is ignored until then: the LM5060 is still soft-starting.
    soft_start_until_ms: u64,
    hw_fault: bool,
}

impl CutoffController {
    /// Current below this is regen.
    pub const REGEN_MA: i32 = -500;
    /// Regen has ended once current has stayed at or above [`Self::REGEN_MA`] this long.
    pub const REGEN_CLEAR_MS: u64 = 200;
    /// After power-up or a restore, PWR_PGOOD may stay high this long while the output
    /// soft-starts (40–250 ms in simulation).
    pub const SOFT_START_MS: u64 = 500;

    pub fn new(now_ms: u64) -> Self {
        Self {
            asserted: false,
            reason: CutoffReason::None,
            pending: None,
            regen: false,
            regen_clear_since_ms: None,
            soft_start_until_ms: now_ms + Self::SOFT_START_MS,
            hw_fault: false,
        }
    }

    /// The level to drive on PWR_CUTOFF (IO1): true = high = load off.
    pub fn cutoff_output(&self) -> bool {
        self.asserted
    }

    pub fn reason(&self) -> CutoffReason {
        self.reason
    }

    pub fn regen(&self) -> bool {
        self.regen
    }

    /// The state to keep across a reset ([`crate::latch`]).
    pub fn latched(&self) -> Latched {
        Latched {
            cutoff: self.asserted.then_some(self.reason),
            pending: self.pending,
        }
    }

    /// After a reset: carries on with the cutoff the board had, without new events. A held
    /// cutoff waits for regen again, starting from regen, since current isn't known yet.
    pub fn resume(&mut self, latched: &Latched) {
        if let Some(reason) = latched.cutoff {
            self.assert(reason);
        } else if let Some(reason) = latched.pending {
            self.pending = Some(reason);
            self.regen = true;
        }
    }

    /// The ALERT interrupt has already driven PWR_CUTOFF high. Records it and returns the event.
    pub fn overcurrent_tripped(&mut self, peak_ma: i32) -> Event {
        self.asserted = true;
        self.reason = CutoffReason::Overcurrent;
        self.pending = None;
        let peak_a = (peak_ma.max(0) as u32).div_ceil(1_000).min(u16::MAX as u32) as u16;
        Event::OvercurrentCutoff { peak_a }
    }

    /// A non-emergency cutoff (low battery or command). Cuts off now, or, during regen, holds it
    /// and returns `CUTOFF_HELD_REGEN`. The requester reports its own event (`LOW_BATT_CUTOFF`,
    /// `COMMAND_CUTOFF`).
    pub fn request_cutoff(&mut self, reason: CutoffReason) -> Option<Event> {
        if self.asserted {
            return None;
        }
        if self.regen {
            self.pending = Some(reason);
            return Some(Event::CutoffHeldRegen { cause: reason });
        }
        self.assert(reason);
        None
    }

    /// Clears a cutoff or an LM5060 fault. The firmware must then pulse PWR_CUTOFF high and back
    /// low (which also clears an LM5060 latch) and read DIAG_ALRT to clear the INA237's latched
    /// alert. Returns `RESTORED` if anything was cleared.
    pub fn restore(&mut self, now_ms: u64) -> Option<Event> {
        let previous = if self.pending.is_some() {
            // A held cutoff that never fired: cancel it.
            self.pending.take().unwrap_or_default()
        } else {
            self.reason
        };
        let had_anything = self.asserted || self.hw_fault || previous != CutoffReason::None;
        self.asserted = false;
        self.reason = CutoffReason::None;
        self.hw_fault = false;
        self.soft_start_until_ms = now_ms + Self::SOFT_START_MS;
        had_anything.then_some(Event::Restored { previous })
    }

    /// Call on every current sample and PWR_PGOOD reading.
    pub fn update(&mut self, now_ms: u64, current_ma: i32, pgood_high: bool) -> Option<Event> {
        if current_ma < Self::REGEN_MA {
            self.regen = true;
            self.regen_clear_since_ms = None;
        } else if self.regen {
            let since = *self.regen_clear_since_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= Self::REGEN_CLEAR_MS {
                self.regen = false;
                self.regen_clear_since_ms = None;
            }
        }

        if !self.regen
            && let Some(reason) = self.pending.take()
        {
            self.assert(reason);
        }

        if self.asserted || now_ms < self.soft_start_until_ms {
            return None;
        }
        match (self.hw_fault, pgood_high) {
            (false, true) => {
                self.hw_fault = true;
                self.reason = CutoffReason::Lm5060Fault;
                Some(Event::HwFault)
            }
            // The LM5060 restarted by itself (its UVLO or VIN cycled).
            (true, false) => {
                self.hw_fault = false;
                self.reason = CutoffReason::None;
                Some(Event::Restored {
                    previous: CutoffReason::Lm5060Fault,
                })
            }
            _ => None,
        }
    }

    pub fn fill_flags(&self, flags: &mut StatusFlags, pgood_high: bool) {
        flags.load_on = !self.asserted && !pgood_high;
        flags.cutoff = self.asserted;
        flags.hw_fault = self.hw_fault;
        flags.regen = self.regen;
        flags.cutoff_pending_regen = self.pending.is_some();
        flags.cutoff_reason = self.reason;
    }

    fn assert(&mut self, reason: CutoffReason) {
        self.asserted = true;
        self.reason = reason;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AFTER_SOFT_START: u64 = CutoffController::SOFT_START_MS;

    #[test]
    fn latched_cutoff_survives_a_reset() {
        let mut c = CutoffController::new(0);
        c.overcurrent_tripped(45_000);
        let latched = c.latched();
        assert_eq!(latched.cutoff, Some(CutoffReason::Overcurrent));

        let mut after = CutoffController::new(0);
        after.resume(&latched);
        assert!(after.cutoff_output());
        assert_eq!(after.reason(), CutoffReason::Overcurrent);
        // Still off until a restore.
        for t in (0..5_000).step_by(50) {
            assert_eq!(after.update(t, 0, true), None);
        }
        assert!(after.cutoff_output());
        assert!(after.restore(5_000).is_some());
        assert!(!after.cutoff_output());
        assert!(after.latched().is_empty());
    }

    #[test]
    fn a_held_cutoff_survives_a_reset_and_still_waits_for_regen() {
        let mut c = CutoffController::new(0);
        c.update(AFTER_SOFT_START, -2_000, false);
        assert!(c.request_cutoff(CutoffReason::Command).is_some());
        let latched = c.latched();
        assert_eq!(latched.cutoff, None);
        assert_eq!(latched.pending, Some(CutoffReason::Command));

        let mut after = CutoffController::new(0);
        after.resume(&latched);
        assert!(!after.cutoff_output(), "not during regen");
        after.update(100, 0, false);
        assert!(!after.cutoff_output(), "regen must stay clear for 200 ms");
        after.update(300, 0, false);
        assert!(after.cutoff_output());
        assert_eq!(after.reason(), CutoffReason::Command);
    }

    #[test]
    fn nothing_latched_resumes_nothing() {
        let mut c = CutoffController::new(0);
        c.resume(&Latched::default());
        assert!(!c.cutoff_output());
        assert!(c.latched().is_empty());
    }

    #[test]
    fn starts_with_the_load_on() {
        let c = CutoffController::new(0);
        assert!(!c.cutoff_output());
        assert_eq!(c.reason(), CutoffReason::None);
    }

    #[test]
    fn overcurrent_records_and_reports_peak() {
        let mut c = CutoffController::new(0);
        assert_eq!(
            c.overcurrent_tripped(41_200),
            Event::OvercurrentCutoff { peak_a: 42 }
        );
        assert!(c.cutoff_output());
        assert_eq!(c.reason(), CutoffReason::Overcurrent);
    }

    #[test]
    fn overcurrent_overrides_a_held_cutoff() {
        let mut c = CutoffController::new(0);
        c.update(100, -5_000, false);
        c.request_cutoff(CutoffReason::Command);
        c.overcurrent_tripped(45_000);
        let mut flags = StatusFlags::default();
        c.fill_flags(&mut flags, true);
        assert!(!flags.cutoff_pending_regen);
        assert_eq!(flags.cutoff_reason, CutoffReason::Overcurrent);
    }

    #[test]
    fn command_cuts_off_at_once_without_regen() {
        let mut c = CutoffController::new(0);
        c.update(100, 2_000, false);
        assert_eq!(c.request_cutoff(CutoffReason::Command), None);
        assert!(c.cutoff_output());
        assert_eq!(c.reason(), CutoffReason::Command);
    }

    #[test]
    fn cutoff_waits_for_regen_to_end() {
        let mut c = CutoffController::new(0);
        c.update(100, -3_000, false);
        assert_eq!(
            c.request_cutoff(CutoffReason::LowBattery),
            Some(Event::CutoffHeldRegen {
                cause: CutoffReason::LowBattery
            })
        );
        assert!(!c.cutoff_output());
        // Regen continues for a long time: still held.
        for t in (200..60_000).step_by(50) {
            c.update(t, -1_000, false);
        }
        assert!(!c.cutoff_output());
        // Current back above −0.5 A, but not yet for 200 ms.
        c.update(60_000, 0, false);
        c.update(60_150, 0, false);
        assert!(!c.cutoff_output());
        c.update(60_200, 0, false);
        assert!(c.cutoff_output());
        assert_eq!(c.reason(), CutoffReason::LowBattery);
    }

    #[test]
    fn a_regen_blip_restarts_the_wait() {
        let mut c = CutoffController::new(0);
        c.update(0, -1_000, false);
        c.request_cutoff(CutoffReason::Command);
        c.update(100, 0, false);
        c.update(250, -600, false);
        c.update(300, 0, false);
        c.update(450, 0, false);
        assert!(!c.cutoff_output());
        c.update(500, 0, false);
        assert!(c.cutoff_output());
    }

    #[test]
    fn small_negative_current_is_not_regen() {
        let mut c = CutoffController::new(0);
        c.update(100, -400, false);
        assert!(!c.regen());
        assert_eq!(c.request_cutoff(CutoffReason::Command), None);
        assert!(c.cutoff_output());
    }

    #[test]
    fn second_request_while_off_does_nothing() {
        let mut c = CutoffController::new(0);
        c.request_cutoff(CutoffReason::Command);
        assert_eq!(c.request_cutoff(CutoffReason::LowBattery), None);
        assert_eq!(c.reason(), CutoffReason::Command);
    }

    #[test]
    fn restore_clears_a_cutoff() {
        let mut c = CutoffController::new(0);
        c.overcurrent_tripped(50_000);
        assert_eq!(
            c.restore(1_000),
            Some(Event::Restored {
                previous: CutoffReason::Overcurrent
            })
        );
        assert!(!c.cutoff_output());
        assert_eq!(c.reason(), CutoffReason::None);
    }

    #[test]
    fn restore_cancels_a_held_cutoff() {
        let mut c = CutoffController::new(0);
        c.update(0, -2_000, false);
        c.request_cutoff(CutoffReason::Command);
        assert_eq!(
            c.restore(100),
            Some(Event::Restored {
                previous: CutoffReason::Command
            })
        );
        for t in (150..1_000).step_by(50) {
            c.update(t, 0, false);
        }
        assert!(!c.cutoff_output());
    }

    #[test]
    fn restore_with_nothing_to_clear_reports_nothing() {
        let mut c = CutoffController::new(0);
        assert_eq!(c.restore(100), None);
    }

    #[test]
    fn pgood_is_ignored_during_soft_start() {
        let mut c = CutoffController::new(0);
        for t in (0..AFTER_SOFT_START).step_by(50) {
            assert_eq!(c.update(t, 0, true), None);
        }
    }

    #[test]
    fn pgood_high_after_soft_start_is_a_fault() {
        let mut c = CutoffController::new(0);
        assert_eq!(c.update(AFTER_SOFT_START, 0, true), Some(Event::HwFault));
        assert_eq!(c.update(AFTER_SOFT_START + 50, 0, true), None);
        assert_eq!(c.reason(), CutoffReason::Lm5060Fault);
        let mut flags = StatusFlags::default();
        c.fill_flags(&mut flags, true);
        assert!(flags.hw_fault && !flags.cutoff && !flags.load_on);
    }

    #[test]
    fn pgood_high_while_cut_off_is_not_a_fault() {
        let mut c = CutoffController::new(0);
        c.request_cutoff(CutoffReason::Command);
        assert_eq!(c.update(AFTER_SOFT_START + 100, 0, true), None);
    }

    #[test]
    fn restore_after_a_fault_waits_for_soft_start_again() {
        let mut c = CutoffController::new(0);
        c.update(AFTER_SOFT_START, 0, true);
        assert_eq!(
            c.restore(1_000),
            Some(Event::Restored {
                previous: CutoffReason::Lm5060Fault
            })
        );
        assert_eq!(c.update(1_200, 0, true), None);
        assert_eq!(
            c.update(1_000 + AFTER_SOFT_START, 0, true),
            Some(Event::HwFault)
        );
    }

    #[test]
    fn lm5060_restarting_by_itself_clears_the_fault() {
        let mut c = CutoffController::new(0);
        c.update(AFTER_SOFT_START, 0, true);
        assert_eq!(
            c.update(AFTER_SOFT_START + 50, 0, false),
            Some(Event::Restored {
                previous: CutoffReason::Lm5060Fault
            })
        );
        assert_eq!(c.reason(), CutoffReason::None);
    }

    #[test]
    fn flags_while_running_and_cut_off() {
        let mut c = CutoffController::new(0);
        let mut flags = StatusFlags::default();
        c.fill_flags(&mut flags, false);
        assert!(flags.load_on && !flags.cutoff);
        c.update(100, -2_000, false);
        c.request_cutoff(CutoffReason::LowBattery);
        c.fill_flags(&mut flags, false);
        assert!(flags.regen && flags.cutoff_pending_regen && flags.load_on);
        for t in (150..500).step_by(50) {
            c.update(t, 0, false);
        }
        c.fill_flags(&mut flags, true);
        assert!(flags.cutoff && !flags.load_on && !flags.cutoff_pending_regen);
        assert_eq!(flags.cutoff_reason, CutoffReason::LowBattery);
    }
}
