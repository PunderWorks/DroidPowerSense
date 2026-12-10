//! Status flags, cutoff reasons and events: the board's state as CAN and serial report it
//! (firmware-design.md, *Status flags* and *Events*).

/// Why the load is off. The discriminant is the 4-bit code in status flags bits 12–15 and the
/// `cause`/`previous` event arguments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CutoffReason {
    #[default]
    None = 0,
    Overcurrent = 1,
    LowBattery = 2,
    Command = 3,
    /// The LM5060 latched off on its own (V_DS fault).
    Lm5060Fault = 4,
}

impl CutoffReason {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => CutoffReason::None,
            1 => CutoffReason::Overcurrent,
            2 => CutoffReason::LowBattery,
            3 => CutoffReason::Command,
            4 => CutoffReason::Lm5060Fault,
            _ => return None,
        })
    }
}

/// The 16-bit status word, the same on CAN (NodeStatus `vendor_specific_status_code`,
/// BoardStatus) and serial.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusFlags {
    /// PWR_PGOOD low and PWR_CUTOFF low.
    pub load_on: bool,
    /// PWR_CUTOFF asserted.
    pub cutoff: bool,
    /// LM5060 latched off.
    pub hw_fault: bool,
    /// Current below the regen threshold.
    pub regen: bool,
    /// A non-emergency cutoff is waiting for regen to end.
    pub cutoff_pending_regen: bool,
    pub low_batt_warning: bool,
    /// Countdown running (or, with `LOWBATT_ACTION` = 0, critical without one).
    pub low_batt_critical: bool,
    /// `BATT_PRESET` = 0.
    pub unconfigured: bool,
    /// INA237 not responding.
    pub sensor_fault: bool,
    /// The reported capacity was learned this boot, not set in `BATT_CAPACITY_MAH`.
    pub capacity_learned: bool,
    pub cutoff_reason: CutoffReason,
}

impl StatusFlags {
    pub const LOAD_ON: u16 = 1 << 0;
    pub const CUTOFF: u16 = 1 << 1;
    pub const HW_FAULT: u16 = 1 << 2;
    pub const REGEN: u16 = 1 << 3;
    pub const CUTOFF_PENDING_REGEN: u16 = 1 << 4;
    pub const LOW_BATT_WARNING: u16 = 1 << 5;
    pub const LOW_BATT_CRITICAL: u16 = 1 << 6;
    pub const UNCONFIGURED: u16 = 1 << 7;
    pub const SENSOR_FAULT: u16 = 1 << 8;
    pub const CAPACITY_LEARNED: u16 = 1 << 9;
    const REASON_SHIFT: u16 = 12;

    pub fn to_word(&self) -> u16 {
        let bit = |set: bool, mask: u16| if set { mask } else { 0 };
        bit(self.load_on, Self::LOAD_ON)
            | bit(self.cutoff, Self::CUTOFF)
            | bit(self.hw_fault, Self::HW_FAULT)
            | bit(self.regen, Self::REGEN)
            | bit(self.cutoff_pending_regen, Self::CUTOFF_PENDING_REGEN)
            | bit(self.low_batt_warning, Self::LOW_BATT_WARNING)
            | bit(self.low_batt_critical, Self::LOW_BATT_CRITICAL)
            | bit(self.unconfigured, Self::UNCONFIGURED)
            | bit(self.sensor_fault, Self::SENSOR_FAULT)
            | bit(self.capacity_learned, Self::CAPACITY_LEARNED)
            | (self.cutoff_reason.code() as u16) << Self::REASON_SHIFT
    }

    /// Decodes a status word. Reserved bits are ignored; an unknown reason code reads as `None`.
    pub fn from_word(word: u16) -> Self {
        let bit = |mask: u16| word & mask != 0;
        StatusFlags {
            load_on: bit(Self::LOAD_ON),
            cutoff: bit(Self::CUTOFF),
            hw_fault: bit(Self::HW_FAULT),
            regen: bit(Self::REGEN),
            cutoff_pending_regen: bit(Self::CUTOFF_PENDING_REGEN),
            low_batt_warning: bit(Self::LOW_BATT_WARNING),
            low_batt_critical: bit(Self::LOW_BATT_CRITICAL),
            unconfigured: bit(Self::UNCONFIGURED),
            sensor_fault: bit(Self::SENSOR_FAULT),
            capacity_learned: bit(Self::CAPACITY_LEARNED),
            cutoff_reason: CutoffReason::from_code((word >> Self::REASON_SHIFT) as u8)
                .unwrap_or_default(),
        }
    }
}

/// Something that happened, reported once. A host that misses one catches up from the status
/// flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Boot { reset_reason: u16 },
    OvercurrentCutoff { peak_a: u16 },
    LowBattWarning { percent: u8 },
    LowBattCritical { countdown_s: u16 },
    LowBattRecovered { percent: u8 },
    LowBattCutoff { percent: u8 },
    CommandCutoff,
    CutoffHeldRegen { cause: CutoffReason },
    HwFault,
    Restored { previous: CutoffReason },
    PresetChanged { preset_id: u8 },
}

impl Event {
    /// Event code on CAN (`punderworks.power.Event.event`).
    pub fn code(&self) -> u8 {
        match self {
            Event::Boot { .. } => 1,
            Event::OvercurrentCutoff { .. } => 2,
            Event::LowBattWarning { .. } => 3,
            Event::LowBattCritical { .. } => 4,
            Event::LowBattRecovered { .. } => 5,
            Event::LowBattCutoff { .. } => 6,
            Event::CommandCutoff => 7,
            Event::CutoffHeldRegen { .. } => 8,
            Event::HwFault => 9,
            Event::Restored { .. } => 10,
            Event::PresetChanged { .. } => 11,
        }
    }

    /// Event argument, as sent on CAN and serial.
    pub fn argument(&self) -> u16 {
        match *self {
            Event::Boot { reset_reason } => reset_reason,
            Event::OvercurrentCutoff { peak_a } => peak_a,
            Event::LowBattWarning { percent }
            | Event::LowBattRecovered { percent }
            | Event::LowBattCutoff { percent } => percent as u16,
            Event::LowBattCritical { countdown_s } => countdown_s,
            Event::CommandCutoff | Event::HwFault => 0,
            Event::CutoffHeldRegen { cause } => cause.code() as u16,
            Event::Restored { previous } => previous.code() as u16,
            Event::PresetChanged { preset_id } => preset_id as u16,
        }
    }

    /// Event name on serial.
    pub fn name(&self) -> &'static str {
        match self {
            Event::Boot { .. } => "BOOT",
            Event::OvercurrentCutoff { .. } => "OVERCURRENT_CUTOFF",
            Event::LowBattWarning { .. } => "LOW_BATT_WARNING",
            Event::LowBattCritical { .. } => "LOW_BATT_CRITICAL",
            Event::LowBattRecovered { .. } => "LOW_BATT_RECOVERED",
            Event::LowBattCutoff { .. } => "LOW_BATT_CUTOFF",
            Event::CommandCutoff => "COMMAND_CUTOFF",
            Event::CutoffHeldRegen { .. } => "CUTOFF_HELD_REGEN",
            Event::HwFault => "HW_FAULT",
            Event::Restored { .. } => "RESTORED",
            Event::PresetChanged { .. } => "PRESET_CHANGED",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_bits_match_the_design() {
        let all = StatusFlags {
            load_on: true,
            cutoff: true,
            hw_fault: true,
            regen: true,
            cutoff_pending_regen: true,
            low_batt_warning: true,
            low_batt_critical: true,
            unconfigured: true,
            sensor_fault: true,
            capacity_learned: true,
            cutoff_reason: CutoffReason::Lm5060Fault,
        };
        assert_eq!(all.to_word(), 0x43FF);
        assert_eq!(StatusFlags::default().to_word(), 0);
    }

    #[test]
    fn flags_round_trip() {
        let flags = StatusFlags {
            cutoff: true,
            regen: true,
            cutoff_reason: CutoffReason::LowBattery,
            ..Default::default()
        };
        assert_eq!(StatusFlags::from_word(flags.to_word()), flags);
    }

    #[test]
    fn reserved_bits_and_unknown_reasons_are_ignored() {
        let flags = StatusFlags::from_word(0xF000 | 0x0E00 | StatusFlags::LOAD_ON);
        assert!(flags.load_on);
        assert_eq!(flags.cutoff_reason, CutoffReason::None);
    }

    #[test]
    fn reason_codes_round_trip() {
        for code in 0..=4 {
            assert_eq!(CutoffReason::from_code(code).unwrap().code(), code);
        }
        assert_eq!(CutoffReason::from_code(5), None);
    }

    #[test]
    fn event_codes_and_names_are_unique() {
        let events = [
            Event::Boot { reset_reason: 0 },
            Event::OvercurrentCutoff { peak_a: 0 },
            Event::LowBattWarning { percent: 0 },
            Event::LowBattCritical { countdown_s: 0 },
            Event::LowBattRecovered { percent: 0 },
            Event::LowBattCutoff { percent: 0 },
            Event::CommandCutoff,
            Event::CutoffHeldRegen {
                cause: CutoffReason::None,
            },
            Event::HwFault,
            Event::Restored {
                previous: CutoffReason::None,
            },
            Event::PresetChanged { preset_id: 0 },
        ];
        for (i, a) in events.iter().enumerate() {
            assert_eq!(a.code() as usize, i + 1);
            for b in &events[i + 1..] {
                assert_ne!(a.name(), b.name());
            }
        }
    }

    #[test]
    fn event_arguments() {
        assert_eq!(Event::LowBattCritical { countdown_s: 30 }.argument(), 30);
        assert_eq!(
            Event::CutoffHeldRegen {
                cause: CutoffReason::Command
            }
            .argument(),
            3
        );
        assert_eq!(
            Event::Restored {
                previous: CutoffReason::Overcurrent
            }
            .argument(),
            1
        );
        assert_eq!(Event::CommandCutoff.argument(), 0);
    }
}
