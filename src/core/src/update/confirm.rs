//! Keep a new image or roll it back, after the restart into it (PunderCAN docs/design.md,
//! "Rollback"; the same rules as PunderCAN's `ImageConfirmer`).
//!
//! The bootloader starts a new image as PendingVerify, and starts the old one again if the new one
//! resets before it is confirmed.
//!
//! - **Pending, with a marker for the running slot** (it came over CAN): confirmed once it has
//!   worked on the bus for [`HEALTHY_MS`] without a break, with the board's own checks passing.
//!   Working on the bus means online, transmit working, and NodeStatus heard from the marker's
//!   node within [`OFFLINE_MS`]. If that hasn't happened [`DEADLINE_MS`] after boot, it rolls
//!   back.
//! - **Pending, without such a marker** (flashed some other way): confirmed as soon as the board's
//!   own checks pass. It never waits for the bus. It still rolls back if they haven't passed by
//!   the deadline.
//! - **Not pending** (confirmed already, or flashed over USB): nothing to do.
//!
//! The marker never outlives the boot it was written for. [`Confirmer::begin`] says to clear one
//! that doesn't name a pending running image, and the caller clears it before acting on
//! [`Action::Confirm`] or [`Action::RollBack`].

use super::marker::Marker;

/// How long an image that came over CAN must work on the bus, without a break, before it is kept.
pub const HEALTHY_MS: u64 = 10_000;
/// How long after boot an unconfirmed image has before it is rolled back.
pub const DEADLINE_MS: u64 = 60_000;
/// A node not heard from for this long is offline (DroneCAN's NodeStatus offline timeout).
pub const OFFLINE_MS: u64 = 3_000;

/// What the bootloader and the marker sector say at boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootFacts {
    /// The running image is new and unconfirmed (OTA state PendingVerify).
    pub pending: bool,
    /// Flash address of the running image's slot.
    pub running_slot: u32,
    /// The marker sector's contents, if it holds a marker.
    pub marker: Option<Marker>,
}

/// The bus, as the CAN driver sees it at a tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BusHealth {
    /// CAN is started and DPS is sending NodeStatus.
    pub online: bool,
    /// Every frame DPS queued since the last tick was sent: the controller isn't bus-off or
    /// error-passive and isn't refusing frames. A controller whose frames go unacknowledged
    /// retries them until it refuses more, so this catches a dead transmit path.
    pub transmit_ok: bool,
}

/// What the caller does after a tick. Before either action, it clears the marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Mark the running image Valid.
    Confirm,
    /// Mark the running image Invalid and restart into the previous one.
    RollBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The running image needed no confirming.
    NotPending,
    /// Pending, waiting for the conditions.
    Waiting,
    /// Confirmed by this boot.
    Confirmed,
    /// Rolled back by this boot (the restart follows at once).
    RolledBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Confirmer {
    state: State,
    /// The marker's node, for an image that came over CAN.
    source: Option<u8>,
    boot_ms: u64,
    /// When the source node's NodeStatus was last heard.
    heard_ms: Option<u64>,
    /// Since when the bus has worked without a break.
    healthy_since_ms: Option<u64>,
}

impl Confirmer {
    /// Once, at boot. The `bool` says to clear the marker now: it is there but names nothing (after
    /// a rollback, a USB flash, or a restart that didn't switch slots).
    pub fn begin(boot: BootFacts, now_ms: u64) -> (Self, bool) {
        let ours = boot
            .marker
            .filter(|m| boot.pending && m.slot_address == boot.running_slot);
        let clear = boot.marker.is_some() && ours.is_none();
        let confirmer = Self {
            state: if boot.pending {
                State::Waiting
            } else {
                State::NotPending
            },
            source: ours.map(|m| m.source_node),
            boot_ms: now_ms,
            heard_ms: None,
            healthy_since_ms: None,
        };
        (confirmer, clear)
    }

    /// A NodeStatus arrived from `node`.
    pub fn heard_node_status(&mut self, node: u8, now_ms: u64) {
        if self.source == Some(node) {
            self.heard_ms = Some(now_ms);
        }
    }

    /// Call about once a second, and at least every [`OFFLINE_MS`]. `board_ok`: the board's own
    /// checks pass (INA237 found and set up, cutoff path armed).
    pub fn tick(&mut self, bus: BusHealth, board_ok: bool, now_ms: u64) -> Action {
        if self.state != State::Waiting {
            return Action::Nothing;
        }
        let ready = match self.source {
            None => board_ok,
            Some(_) => {
                let heard = self
                    .heard_ms
                    .is_some_and(|t| now_ms.saturating_sub(t) <= OFFLINE_MS);
                if bus.online && bus.transmit_ok && heard {
                    let since = *self.healthy_since_ms.get_or_insert(now_ms);
                    now_ms - since >= HEALTHY_MS && board_ok
                } else {
                    self.healthy_since_ms = None;
                    false
                }
            }
        };
        if ready {
            self.state = State::Confirmed;
            Action::Confirm
        } else if now_ms.saturating_sub(self.boot_ms) >= DEADLINE_MS {
            self.state = State::RolledBack;
            Action::RollBack
        } else {
            Action::Nothing
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The node an image that came over CAN waits to hear from.
    pub fn source_node(&self) -> Option<u8> {
        self.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOT_A: u32 = 0x1_0000;
    const SLOT_B: u32 = 0x20_0000;
    const AMIDALA: u8 = 10;
    const GOOD: BusHealth = BusHealth {
        online: true,
        transmit_ok: true,
    };

    fn marker(slot: u32) -> Option<Marker> {
        Some(Marker {
            slot_address: slot,
            source_node: AMIDALA,
        })
    }

    fn boot(pending: bool, marker: Option<Marker>) -> (Confirmer, bool) {
        Confirmer::begin(
            BootFacts {
                pending,
                running_slot: SLOT_B,
                marker,
            },
            1_000,
        )
    }

    /// Ticks every second from 1 s to `until_ms`, hearing Amidala when `hear` says so; returns
    /// the first action and when it came.
    fn run(
        c: &mut Confirmer,
        until_ms: u64,
        mut bus: impl FnMut(u64) -> BusHealth,
        mut hear: impl FnMut(u64) -> bool,
    ) -> Option<(Action, u64)> {
        for t in (1_000..=until_ms).step_by(1_000) {
            if hear(t) {
                c.heard_node_status(AMIDALA, t);
            }
            let a = c.tick(bus(t), true, t);
            if a != Action::Nothing {
                return Some((a, t));
            }
        }
        None
    }

    #[test]
    fn not_pending_does_nothing_and_clears_a_stale_marker() {
        let (mut c, clear) = boot(false, None);
        assert!(!clear);
        assert_eq!(c.tick(GOOD, true, 100_000), Action::Nothing);
        assert_eq!(c.state(), State::NotPending);
        // A marker left after a rollback or a USB flash.
        let (c, clear) = boot(false, marker(SLOT_B));
        assert!(clear);
        assert_eq!(c.source_node(), None);
    }

    #[test]
    fn pending_with_a_marker_for_another_slot_is_not_from_can() {
        // A power cut between writing the marker and selecting the slot, then a Wi-Fi/USB install.
        let (mut c, clear) = boot(true, marker(SLOT_A));
        assert!(clear);
        assert_eq!(c.source_node(), None);
        assert_eq!(c.tick(BusHealth::default(), true, 1_000), Action::Confirm);
    }

    #[test]
    fn pending_without_a_marker_waits_only_for_the_board() {
        let (mut c, clear) = boot(true, None);
        assert!(!clear);
        assert_eq!(c.tick(BusHealth::default(), false, 1_000), Action::Nothing);
        assert_eq!(c.tick(BusHealth::default(), true, 2_000), Action::Confirm);
        assert_eq!(c.state(), State::Confirmed);
        assert_eq!(c.tick(GOOD, true, 3_000), Action::Nothing);
    }

    #[test]
    fn pending_without_a_marker_rolls_back_if_the_board_never_passes() {
        let (mut c, _) = boot(true, None);
        assert_eq!(c.tick(GOOD, false, 60_999), Action::Nothing);
        assert_eq!(c.tick(GOOD, false, 61_000), Action::RollBack);
    }

    #[test]
    fn from_can_confirms_after_ten_healthy_seconds() {
        let (mut c, clear) = boot(true, marker(SLOT_B));
        assert!(!clear);
        assert_eq!(c.source_node(), Some(AMIDALA));
        // Healthy from the first tick at 1 s: confirmed at 11 s.
        assert_eq!(
            run(&mut c, 70_000, |_| GOOD, |_| true),
            Some((Action::Confirm, 11_000))
        );
        assert_eq!(c.state(), State::Confirmed);
    }

    #[test]
    fn from_can_waits_for_the_board_checks_too() {
        let (mut c, _) = boot(true, marker(SLOT_B));
        for t in (1_000..=20_000).step_by(1_000) {
            c.heard_node_status(AMIDALA, t);
            assert_eq!(c.tick(GOOD, false, t), Action::Nothing);
        }
        assert_eq!(c.tick(GOOD, true, 21_000), Action::Confirm);
    }

    #[test]
    fn a_break_restarts_the_ten_seconds() {
        let (mut c, _) = boot(true, marker(SLOT_B));
        // Transmit fails at 8 s: healthy again from 9 s, so confirmed at 19 s.
        let bus = |t| BusHealth {
            transmit_ok: t != 8_000,
            ..GOOD
        };
        assert_eq!(
            run(&mut c, 70_000, bus, |_| true),
            Some((Action::Confirm, 19_000))
        );
    }

    #[test]
    fn the_source_going_quiet_is_a_break() {
        let (mut c, _) = boot(true, marker(SLOT_B));
        // Amidala silent from 5 s to 9 s: last heard at 4 s, so offline from 8 s (more than
        // 3 s); heard again at 10 s, so confirmed at 20 s.
        let hear = |t| !(5_000..10_000).contains(&t);
        assert_eq!(
            run(&mut c, 70_000, |_| GOOD, hear),
            Some((Action::Confirm, 20_000))
        );
    }

    #[test]
    fn only_the_marker_node_counts() {
        let (mut c, _) = boot(true, marker(SLOT_B));
        for t in (1_000..=60_000).step_by(1_000) {
            c.heard_node_status(AMIDALA + 1, t);
            assert_eq!(c.tick(GOOD, true, t), Action::Nothing, "at {t}");
        }
        assert_eq!(c.tick(GOOD, true, 61_000), Action::RollBack);
        assert_eq!(c.state(), State::RolledBack);
        assert_eq!(c.tick(GOOD, true, 62_000), Action::Nothing);
    }

    #[test]
    fn from_can_rolls_back_at_the_deadline_without_the_bus() {
        let (mut c, _) = boot(true, marker(SLOT_B));
        // Online and heard, but transmit never works.
        let bus = |_| BusHealth {
            transmit_ok: false,
            ..GOOD
        };
        assert_eq!(
            run(&mut c, 120_000, bus, |_| true),
            Some((Action::RollBack, 61_000))
        );
    }
}
