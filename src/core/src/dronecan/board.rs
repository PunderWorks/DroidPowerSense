//! What this board puts in each DroneCAN message (firmware-design.md, *DroneCAN* and *Identity*):
//! the mapping from board state to message fields, kept here so the firmware only fills in
//! measurements and sends.

use crate::circuit::CircuitId;
use crate::preset::{PRESETS, Preset};
use crate::status::{self, CutoffReason, StatusFlags};
use crate::update::SECTOR_SIZE;
use pundercan::dronecan::node;
use pundercan::dronecan::types::Bytes;
use pundercan::dronecan::types::power::{BatteryInfo, CircuitStatus};
use pundercan::dronecan::types::protocol::{GetNodeInfoResponse, Health, NodeStatus, mode};
use pundercan::dronecan::types::punderworks::power::{
    BoardStatus, Event, GetBatteryPresetResponse,
};
use pundercan::update::descriptor::AppDescriptor;
use pundercan::update::image::CHIP_ID_ESP32C5;
use pundercan::update::transfer;

/// GetNodeInfo `name`.
pub const NODE_NAME: &str = "com.punderworks.droidpowersense";
/// GetNodeInfo `hardware_version`: the PCB revision.
pub const HARDWARE_VERSION: (u8, u8) = (1, 1);

/// This build's PunderWorks app descriptor: the node name and the hardware it runs on (this
/// revision only), with the software version and commit the firmware gives. The firmware places
/// it in `.flash.appdesc.punderworks`; GetNodeInfo reports from it, so the two can't disagree.
pub const fn app_descriptor(software: (u8, u8, u8), vcs_commit: u32) -> AppDescriptor {
    AppDescriptor::new(
        NODE_NAME,
        HARDWARE_VERSION.0,
        HARDWARE_VERSION.1,
        HARDWARE_VERSION.1,
        software.0,
        software.1,
        software.2,
        vcs_commit,
    )
}

/// What an update checks a received image's descriptor against. `rollback`: the bootloader was
/// built with rollback.
pub const fn update_board(rollback: bool) -> transfer::Board {
    transfer::Board {
        chip_id: CHIP_ID_ESP32C5,
        name: NODE_NAME.as_bytes(),
        hw_major: HARDWARE_VERSION.0,
        hw_minor: HARDWARE_VERSION.1,
        rollback,
    }
}

/// OK; WARNING on low battery or unconfigured; ERROR on cutoff, fault or sensor fault.
pub fn health(flags: &StatusFlags) -> Health {
    if flags.cutoff || flags.hw_fault || flags.sensor_fault {
        Health::Error
    } else if flags.low_batt_warning || flags.low_batt_critical || flags.unconfigured {
        Health::Warning
    } else {
        Health::Ok
    }
}

pub fn node_status(uptime_sec: u32, flags: &StatusFlags) -> NodeStatus {
    NodeStatus {
        uptime_sec,
        health: health(flags),
        mode: mode::OPERATIONAL,
        sub_mode: 0,
        vendor_specific_status_code: flags.to_word(),
    }
}

/// A firmware update's part in NodeStatus: mode SOFTWARE_UPDATE while one runs, and health at
/// least WARNING for a while after one fails.
pub use node::with_update;

/// The GetNodeInfo response: the software version and commit from this build's descriptor, this
/// board's name and hardware version; `unique_id` the eFuse MAC, zero-padded.
pub fn node_info(
    status: NodeStatus,
    descriptor: &AppDescriptor,
    unique_id: [u8; 16],
) -> GetNodeInfoResponse {
    node::node_info(status, descriptor, HARDWARE_VERSION, unique_id, NODE_NAME)
}

/// The OTA slot an update writes, at `address` with `size` bytes, erased a sector at a time.
pub const fn update_slot(address: u32, size: u32) -> transfer::Slot {
    transfer::Slot {
        address,
        size,
        sector_size: SECTOR_SIZE,
    }
}

/// CircuitStatus for the load side: OVERCURRENT after an overcurrent cutoff, UNDERVOLTAGE while
/// low battery is critical.
pub fn circuit_status(
    circuit: CircuitId,
    vout_mv: u32,
    current_ma: i32,
    flags: &StatusFlags,
) -> CircuitStatus {
    let mut error_flags = 0;
    if flags.cutoff_reason == CutoffReason::Overcurrent {
        error_flags |= CircuitStatus::ERROR_FLAG_OVERCURRENT;
    }
    if flags.low_batt_critical {
        error_flags |= CircuitStatus::ERROR_FLAG_UNDERVOLTAGE;
    }
    CircuitStatus {
        circuit_id: circuit.number() as u16,
        voltage: vout_mv as f32 / 1000.0,
        current: current_ma as f32 / 1000.0,
        error_flags,
    }
}

/// The measurements behind a BatteryInfo.
#[derive(Clone, Copy, Debug)]
pub struct BatteryReading {
    pub battery_mv: u32,
    pub current_ma: i32,
    /// Mean power over the last 10 s.
    pub average_power_mw: i32,
    /// From the battery estimator; `None` when unconfigured.
    pub percent: Option<u8>,
    /// The capacity in use, configured or learned; 0 = unknown.
    pub capacity_mah: u32,
}

/// BatteryInfo for the pack. Energy is the capacity times the preset's mid-curve voltage (halfway
/// between full and empty, about the nominal cell voltage); it's NaN with no capacity or preset.
pub fn battery_info(
    circuit: CircuitId,
    preset: Option<&Preset>,
    reading: &BatteryReading,
    flags: &StatusFlags,
) -> BatteryInfo {
    let mut status_flags = 0;
    if flags.load_on {
        status_flags |= BatteryInfo::STATUS_FLAG_IN_USE;
    }
    if flags.cutoff_reason == CutoffReason::Overcurrent {
        status_flags |= BatteryInfo::STATUS_FLAG_OVERLOAD;
    }
    let full_wh = match preset {
        Some(p) if reading.capacity_mah > 0 => {
            let mid_v = (p.full_mv() + p.empty_mv()) as f32 / 2000.0;
            reading.capacity_mah as f32 / 1000.0 * mid_v
        }
        _ => f32::NAN,
    };
    let remaining_wh = match reading.percent {
        Some(pct) => full_wh * pct as f32 / 100.0,
        None => f32::NAN,
    };
    BatteryInfo {
        temperature: f32::NAN,
        voltage: reading.battery_mv as f32 / 1000.0,
        current: reading.current_ma as f32 / 1000.0,
        average_power_10sec: reading.average_power_mw as f32 / 1000.0,
        remaining_capacity_wh: remaining_wh,
        full_charge_capacity_wh: full_wh,
        hours_to_full_charge: 0.0,
        status_flags,
        state_of_health_pct: BatteryInfo::STATE_OF_HEALTH_UNKNOWN,
        state_of_charge_pct: reading
            .percent
            .map_or(BatteryInfo::STATE_OF_CHARGE_UNKNOWN, |p| p.min(100)),
        // The estimate is good to roughly 5 % at rest; there's no better figure yet.
        state_of_charge_pct_stdev: 5,
        battery_id: circuit.number(),
        model_instance_id: 0,
        model_name: preset.map_or(Bytes::new(), |p| p.name.into()),
    }
}

pub fn event(circuit: CircuitId, e: &status::Event) -> Event {
    Event {
        circuit_id: circuit.number(),
        event: e.code(),
        argument: e.argument(),
    }
}

pub fn board_status(
    circuit: CircuitId,
    flags: &StatusFlags,
    preset_id: u8,
    die_temp_mc: i32,
    vbat_adc_mv: u32,
) -> BoardStatus {
    BoardStatus {
        circuit_id: circuit.number(),
        status_flags: flags.to_word(),
        preset_id,
        board_temp_c: (die_temp_mc / 1000).clamp(i8::MIN as i32, i8::MAX as i32) as i8,
        vbat_adc: vbat_adc_mv as f32 / 1000.0,
    }
}

/// Catalog entry `index`; past the end, only `index` and `count` are set and the name is empty.
pub fn battery_preset(index: u8) -> GetBatteryPresetResponse {
    let count = PRESETS.len() as u8;
    match PRESETS.get(index as usize) {
        Some(p) => GetBatteryPresetResponse {
            index,
            count,
            preset_id: p.id,
            chemistry: p.chemistry as u8,
            cells: p.cells,
            full_v: p.full_mv() as f32 / 1000.0,
            empty_v: p.empty_mv() as f32 / 1000.0,
            name: p.name.into(),
        },
        None => GetBatteryPresetResponse {
            index,
            count,
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset;
    use pundercan::dronecan::types::protocol::SoftwareVersion;

    fn flags() -> StatusFlags {
        StatusFlags {
            load_on: true,
            ..Default::default()
        }
    }

    #[test]
    fn node_info_identity() {
        let mut id = [0u8; 16];
        id[..6].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        let desc = app_descriptor((0, 3, 7), 0x1a2b_3c4d);
        let info = node_info(node_status(42, &flags()), &desc, id);
        assert_eq!(info.status.uptime_sec, 42);
        assert_eq!(
            (info.software_version.major, info.software_version.minor),
            (0, 3)
        );
        assert_eq!(
            info.software_version.optional_field_flags,
            SoftwareVersion::FLAG_VCS_COMMIT
        );
        assert_eq!(info.software_version.vcs_commit, 0x1a2b_3c4d);
        assert_eq!(
            (info.hardware_version.major, info.hardware_version.minor),
            HARDWARE_VERSION
        );
        assert_eq!(info.hardware_version.unique_id, id);
        assert!(info.hardware_version.certificate_of_authenticity.is_empty());
        assert_eq!(info.name.as_slice(), NODE_NAME.as_bytes());
    }

    #[test]
    fn the_descriptor_fits_this_board() {
        let desc = app_descriptor((1, 2, 3), 7);
        assert!(desc.is_valid());
        let b = update_board(true);
        assert!(desc.fits(b.name, b.hw_major, b.hw_minor));
        assert_eq!(desc.board_name(), NODE_NAME.as_bytes());
        assert!(!desc.fits_hardware(HARDWARE_VERSION.0, HARDWARE_VERSION.1 + 1));
        assert_eq!(b.chip_id, CHIP_ID_ESP32C5);
    }

    #[test]
    fn the_update_slot_is_erased_a_sector_at_a_time() {
        let slot = update_slot(0x1_0000, 0x1F_0000);
        assert_eq!((slot.address, slot.size), (0x1_0000, 0x1F_0000));
        assert_eq!(slot.sector_size, 0x1000);
    }

    #[test]
    fn an_update_shows_in_node_status() {
        let ok = node_status(5, &flags());
        let s = with_update(ok, true, false);
        assert_eq!((s.mode, s.health), (mode::SOFTWARE_UPDATE, Health::Ok));
        let s = with_update(ok, false, true);
        assert_eq!((s.mode, s.health), (mode::OPERATIONAL, Health::Warning));
        assert_eq!(with_update(ok, false, false), ok);
        // A worse health stays.
        let cut = node_status(
            5,
            &StatusFlags {
                cutoff: true,
                ..flags()
            },
        );
        assert_eq!(with_update(cut, false, true).health, Health::Error);
    }

    #[test]
    fn health_levels() {
        assert_eq!(health(&flags()), Health::Ok);
        for f in [
            StatusFlags {
                low_batt_warning: true,
                ..flags()
            },
            StatusFlags {
                low_batt_critical: true,
                ..flags()
            },
            StatusFlags {
                unconfigured: true,
                ..flags()
            },
        ] {
            assert_eq!(health(&f), Health::Warning);
        }
        for f in [
            StatusFlags {
                cutoff: true,
                ..flags()
            },
            StatusFlags {
                hw_fault: true,
                ..flags()
            },
            StatusFlags {
                sensor_fault: true,
                low_batt_warning: true,
                ..flags()
            },
        ] {
            assert_eq!(health(&f), Health::Error);
        }
    }

    #[test]
    fn node_status_carries_the_flags() {
        let f = StatusFlags {
            unconfigured: true,
            ..flags()
        };
        let s = node_status(42, &f);
        assert_eq!(s.uptime_sec, 42);
        assert_eq!(s.mode, mode::OPERATIONAL);
        assert_eq!(s.vendor_specific_status_code, f.to_word());
        assert_eq!(s.health, Health::Warning);
    }

    #[test]
    fn circuit_status_error_flags() {
        let s = circuit_status(CircuitId::Two, 24_100, -1500, &flags());
        assert_eq!(s.circuit_id, 2);
        assert_eq!(s.voltage, 24.1);
        assert_eq!(s.current, -1.5);
        assert_eq!(s.error_flags, 0);
        let f = StatusFlags {
            cutoff: true,
            load_on: false,
            cutoff_reason: CutoffReason::Overcurrent,
            low_batt_critical: true,
            ..flags()
        };
        assert_eq!(
            circuit_status(CircuitId::One, 0, 0, &f).error_flags,
            CircuitStatus::ERROR_FLAG_OVERCURRENT | CircuitStatus::ERROR_FLAG_UNDERVOLTAGE
        );
    }

    fn reading() -> BatteryReading {
        BatteryReading {
            battery_mv: 23_000,
            current_ma: 800,
            average_power_mw: 18_400,
            percent: Some(60),
            capacity_mah: 4000,
        }
    }

    #[test]
    fn battery_info_configured() {
        let p = preset::by_id(2).unwrap();
        let b = battery_info(CircuitId::One, Some(p), &reading(), &flags());
        assert!(b.temperature.is_nan());
        assert_eq!(b.voltage, 23.0);
        assert_eq!(b.current, 0.8);
        assert_eq!(b.average_power_10sec, 18.4);
        // 6S Li-ion: full 24.6 V, empty 19.2 V, mid 21.9 V; 4 Ah x 21.9 V = 87.6 Wh.
        assert!((b.full_charge_capacity_wh - 87.6).abs() < 0.01);
        assert!((b.remaining_capacity_wh - 87.6 * 0.6).abs() < 0.01);
        assert_eq!(b.status_flags, BatteryInfo::STATUS_FLAG_IN_USE);
        assert_eq!(b.state_of_charge_pct, 60);
        assert_eq!(b.state_of_health_pct, 127);
        assert_eq!(b.battery_id, 1);
        assert_eq!(b.model_name.as_slice(), p.name.as_bytes());
    }

    #[test]
    fn battery_info_unconfigured_or_no_capacity() {
        let r = BatteryReading {
            percent: None,
            ..reading()
        };
        let b = battery_info(CircuitId::Two, None, &r, &flags());
        assert_eq!(b.state_of_charge_pct, BatteryInfo::STATE_OF_CHARGE_UNKNOWN);
        assert!(b.full_charge_capacity_wh.is_nan());
        assert!(b.remaining_capacity_wh.is_nan());
        assert!(b.model_name.is_empty());
        assert_eq!(b.battery_id, 2);

        let r = BatteryReading {
            capacity_mah: 0,
            ..reading()
        };
        let b = battery_info(CircuitId::One, preset::by_id(1), &r, &flags());
        assert_eq!(b.state_of_charge_pct, 60);
        assert!(b.full_charge_capacity_wh.is_nan());
    }

    #[test]
    fn battery_info_overload_after_overcurrent() {
        let f = StatusFlags {
            load_on: false,
            cutoff: true,
            cutoff_reason: CutoffReason::Overcurrent,
            ..Default::default()
        };
        let b = battery_info(CircuitId::One, preset::by_id(1), &reading(), &f);
        assert_eq!(b.status_flags, BatteryInfo::STATUS_FLAG_OVERLOAD);
    }

    #[test]
    fn event_and_board_status() {
        let e = event(
            CircuitId::Two,
            &status::Event::LowBattCritical { countdown_s: 30 },
        );
        assert_eq!(
            e,
            Event {
                circuit_id: 2,
                event: 4,
                argument: 30
            }
        );

        let f = flags();
        let s = board_status(CircuitId::One, &f, 2, 41_500, 24_610);
        assert_eq!(s.circuit_id, 1);
        assert_eq!(s.status_flags, f.to_word());
        assert_eq!(s.preset_id, 2);
        assert_eq!(s.board_temp_c, 41);
        assert_eq!(s.vbat_adc, 24.61);
        assert_eq!(
            board_status(CircuitId::One, &f, 0, 200_000, 0).board_temp_c,
            127
        );
        assert_eq!(
            board_status(CircuitId::One, &f, 0, -200_000, 0).board_temp_c,
            -128
        );
    }

    #[test]
    fn preset_catalog() {
        for (i, p) in PRESETS.iter().enumerate() {
            let r = battery_preset(i as u8);
            assert_eq!(r.index, i as u8);
            assert_eq!(r.count, PRESETS.len() as u8);
            assert_eq!(r.preset_id, p.id);
            assert_eq!(r.chemistry, p.chemistry as u8);
            assert_eq!(r.cells, p.cells);
            assert_eq!(r.full_v, p.full_mv() as f32 / 1000.0);
            // Every name fits uint8[<=31] (and BatteryInfo's uint8[<32]) untruncated.
            assert_eq!(r.name.as_slice(), p.name.as_bytes());
        }
        let past = battery_preset(PRESETS.len() as u8);
        assert_eq!(past.count, PRESETS.len() as u8);
        assert_eq!(past.preset_id, 0);
        assert!(past.name.is_empty());
    }

    #[test]
    fn chemistry_codes_match_the_dsdl() {
        assert_eq!(
            preset::Chemistry::LiIon as u8,
            GetBatteryPresetResponse::CHEM_LIION
        );
        assert_eq!(
            preset::Chemistry::LiPo as u8,
            GetBatteryPresetResponse::CHEM_LIPO
        );
        assert_eq!(
            preset::Chemistry::LiFePo4 as u8,
            GetBatteryPresetResponse::CHEM_LIFEPO4
        );
    }

    #[test]
    fn node_name_fits() {
        assert!(NODE_NAME.len() <= 80);
    }
}
