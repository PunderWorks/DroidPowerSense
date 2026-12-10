//! `punderworks.power`: the DroidPowerSense vendor types, defined in `dsdl/punderworks/power/`.
//!
//! The signatures are checked against those `.uavcan` files by `tests/dsdl_signatures.rs`, so a
//! change to a definition that isn't mirrored here fails the tests.

use super::{Bytes, Message, Payload, Service, len_bits, read_f16, write_f16};
use crate::dronecan::bits::{BitReader, BitWriter, DecodeError};

// ---------------------------------------------------------------------------------------------
// 20600 Event

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    pub circuit_id: u8,
    /// Event code (`status::Event::code`).
    pub event: u8,
    pub argument: u16,
}

impl Payload for Event {
    const MAX_SIZE: usize = 4;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.circuit_id as u64, 8);
        w.write(self.event as u64, 8);
        w.write(self.argument as u64, 16);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            circuit_id: r.read(8)? as u8,
            event: r.read(8)? as u8,
            argument: r.read(16)? as u16,
        })
    }
}

impl Message for Event {
    const ID: u16 = 20600;
    const SIGNATURE: u64 = 0x50A5_2C45_A550_3BD1;
}

// ---------------------------------------------------------------------------------------------
// 20601 BoardStatus

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoardStatus {
    pub circuit_id: u8,
    pub status_flags: u16,
    pub preset_id: u8,
    /// Celsius.
    pub board_temp_c: i8,
    /// Volts, from the IO6 divider.
    pub vbat_adc: f32,
}

impl Payload for BoardStatus {
    const MAX_SIZE: usize = 7;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.circuit_id as u64, 8);
        w.write(self.status_flags as u64, 16);
        w.write(self.preset_id as u64, 8);
        w.write(self.board_temp_c as u8 as u64, 8);
        write_f16(w, self.vbat_adc);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            circuit_id: r.read(8)? as u8,
            status_flags: r.read(16)? as u16,
            preset_id: r.read(8)? as u8,
            board_temp_c: r.read_signed(8)? as i8,
            vbat_adc: read_f16(r)?,
        })
    }
}

impl Message for BoardStatus {
    const ID: u16 = 20601;
    const SIGNATURE: u64 = 0x1B0A_60DB_0716_77B7;
}

// ---------------------------------------------------------------------------------------------
// 220 Command

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandRequest {
    pub command: u8,
}

impl CommandRequest {
    pub const CUTOFF: u8 = 1;
    pub const RESTORE: u8 = 2;
}

impl Payload for CommandRequest {
    const MAX_SIZE: usize = 1;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.command as u64, 8);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            command: r.read(8)? as u8,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandResponse {
    pub result: u8,
    pub status_flags: u16,
}

impl CommandResponse {
    pub const RESULT_OK: u8 = 0;
    pub const RESULT_PENDING_REGEN: u8 = 1;
    pub const RESULT_REJECTED: u8 = 2;
}

impl Payload for CommandResponse {
    const MAX_SIZE: usize = 3;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.result as u64, 8);
        w.write(self.status_flags as u64, 16);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            result: r.read(8)? as u8,
            status_flags: r.read(16)? as u16,
        })
    }
}

pub struct Command;

impl Service for Command {
    const ID: u8 = 220;
    const SIGNATURE: u64 = 0x5337_2AA6_3BFF_A665;
    type Request = CommandRequest;
    type Response = CommandResponse;
}

// ---------------------------------------------------------------------------------------------
// 221 GetBatteryPreset

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GetBatteryPresetRequest {
    pub index: u8,
}

impl Payload for GetBatteryPresetRequest {
    const MAX_SIZE: usize = 1;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.index as u64, 8);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            index: r.read(8)? as u8,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GetBatteryPresetResponse {
    pub index: u8,
    pub count: u8,
    pub preset_id: u8,
    /// `CHEM_*`, the same codes as `preset::Chemistry`.
    pub chemistry: u8,
    pub cells: u8,
    /// Volts.
    pub full_v: f32,
    /// Volts.
    pub empty_v: f32,
    pub name: Bytes<31>,
}

impl GetBatteryPresetResponse {
    pub const CHEM_LIION: u8 = 1;
    pub const CHEM_LIPO: u8 = 2;
    pub const CHEM_LIFEPO4: u8 = 3;
}

impl Payload for GetBatteryPresetResponse {
    const MAX_SIZE: usize = 41;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        w.write(self.index as u64, 8);
        w.write(self.count as u64, 8);
        w.write(self.preset_id as u64, 8);
        w.write(self.chemistry as u64, 8);
        w.write(self.cells as u64, 8);
        write_f16(w, self.full_v);
        write_f16(w, self.empty_v);
        self.name.encode_bits(w, len_bits(31), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            index: r.read(8)? as u8,
            count: r.read(8)? as u8,
            preset_id: r.read(8)? as u8,
            chemistry: r.read(8)? as u8,
            cells: r.read(8)? as u8,
            full_v: read_f16(r)?,
            empty_v: read_f16(r)?,
            name: Bytes::decode_bits(r, len_bits(31), tao)?,
        })
    }
}

pub struct GetBatteryPreset;

impl Service for GetBatteryPreset {
    const ID: u8 = 221;
    const SIGNATURE: u64 = 0xEED4_47E0_DF4D_CAB3;
    type Request = GetBatteryPresetRequest;
    type Response = GetBatteryPresetResponse;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dronecan::types::test_util::round_trip;

    #[test]
    fn event_layout() {
        let e = Event {
            circuit_id: 2,
            event: 4,
            argument: 30,
        };
        assert_eq!(round_trip(&e), [2, 4, 30, 0]);
    }

    #[test]
    fn board_status_layout() {
        let s = BoardStatus {
            circuit_id: 1,
            status_flags: 0x2043,
            preset_id: 2,
            board_temp_c: -5,
            vbat_adc: 24.5,
        };
        assert_eq!(round_trip(&s), [1, 0x43, 0x20, 2, 0xFB, 0x20, 0x4E]);
    }

    #[test]
    fn command_layout() {
        assert_eq!(
            round_trip(&CommandRequest {
                command: CommandRequest::RESTORE
            }),
            [2]
        );
        let r = CommandResponse {
            result: CommandResponse::RESULT_PENDING_REGEN,
            status_flags: 0x0011,
        };
        assert_eq!(round_trip(&r), [1, 0x11, 0]);
    }

    #[test]
    fn get_battery_preset_layout() {
        assert_eq!(round_trip(&GetBatteryPresetRequest { index: 1 }), [1]);
        let r = GetBatteryPresetResponse {
            index: 1,
            count: 5,
            preset_id: 2,
            chemistry: GetBatteryPresetResponse::CHEM_LIION,
            cells: 6,
            full_v: 24.5,
            empty_v: 19.25,
            name: "FLEX 24V tool pack".into(),
        };
        let bytes = round_trip(&r);
        assert_eq!(&bytes[..7], &[1, 5, 2, 1, 6, 0x20, 0x4E]);
        assert_eq!(&bytes[9..], b"FLEX 24V tool pack");
        let mut buf = [0u8; GetBatteryPresetResponse::MAX_SIZE];
        let long = GetBatteryPresetResponse {
            name: Bytes::from_slice(&[b'x'; 31]),
            ..r
        };
        assert_eq!(
            long.encode(&mut buf),
            Some(GetBatteryPresetResponse::MAX_SIZE - 1)
        );
    }
}
