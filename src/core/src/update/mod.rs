//! Firmware updates over CAN (docs/firmware-update-over-can.md, PunderCAN docs/design.md
//! "Firmware update"): DPS's own rules for when an update may run. The update itself (transfer,
//! image and descriptor checks, marker, confirm or roll back) is `pundercan::update`.
//!
//! - [`idle`]: whether the load is idle enough to update.
//! - [`UpdateLoad`]: the load as an update sees it, and the [`Conditions`] it gives the transfer.
//! - [`MARKER_ADDRESS`]: where DPS keeps the update marker.

use pundercan::update::transfer::Conditions;

pub mod idle;

/// Flash address of the update marker's sector (`pundercan::update::marker`): the third sector of
/// the `nvs` partition (0x9000..0xD000), clear of the parameter record in its first two.
pub const MARKER_ADDRESS: u32 = 0xB000;
/// The flash erase unit, for the marker's sector and the OTA slot an update writes.
pub const SECTOR_SIZE: u32 = 0x1000;

const _: () = assert!(MARKER_ADDRESS >= 0xB000 && MARKER_ADDRESS + SECTOR_SIZE <= 0xD000);

/// The load, as protection sees it, for a firmware update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateLoad {
    /// Under 2 A for 5 s ([`idle::IdleTracker`]).
    pub idle: bool,
    /// The load is cut off, or a cutoff is waiting for regen to end.
    pub cut_off: bool,
    /// Low battery is critical: refuse to start (an update already running goes on).
    pub battery_critical: bool,
}

impl UpdateLoad {
    /// DPS's rules for the update: start only while the load is idle, not cut off and the battery
    /// isn't critical; end an update that hasn't selected its slot on a cutoff; restart only while
    /// idle and not cut off, so an update never restarts through a cutoff, which would rely on the
    /// pad hold.
    pub fn conditions(self) -> Conditions {
        let start_refused = if self.cut_off {
            Some("load is cut off")
        } else if !self.idle {
            Some("load not idle")
        } else if self.battery_critical {
            Some("battery critical")
        } else {
            None
        };
        Conditions {
            start_refused,
            abort: self.cut_off,
            may_restart: self.idle && !self.cut_off,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: UpdateLoad = UpdateLoad {
        idle: true,
        cut_off: false,
        battery_critical: false,
    };

    #[test]
    fn an_idle_load_is_ready() {
        assert_eq!(IDLE.conditions(), Conditions::READY);
    }

    #[test]
    fn a_busy_load_refuses_to_start_and_holds_the_restart() {
        let c = UpdateLoad {
            idle: false,
            ..IDLE
        }
        .conditions();
        assert_eq!(c.start_refused, Some("load not idle"));
        assert!(!c.abort);
        assert!(!c.may_restart);
    }

    #[test]
    fn a_cutoff_aborts_and_is_named_before_anything_else() {
        let c = UpdateLoad {
            idle: false,
            cut_off: true,
            battery_critical: true,
        }
        .conditions();
        assert_eq!(c.start_refused, Some("load is cut off"));
        assert!(c.abort);
        assert!(!c.may_restart);
    }

    #[test]
    fn critical_battery_only_refuses_to_start() {
        let c = UpdateLoad {
            battery_critical: true,
            ..IDLE
        }
        .conditions();
        assert_eq!(c.start_refused, Some("battery critical"));
        assert!(!c.abort);
        assert!(c.may_restart);
    }
}
