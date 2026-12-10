//! `uavcan.equipment.power`: BatteryInfo and CircuitStatus.

use super::{Bytes, Message, Payload, len_bits, read_f16, write_f16};
use crate::dronecan::bits::{BitReader, BitWriter, DecodeError};

// ---------------------------------------------------------------------------------------------
// 1092 BatteryInfo

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BatteryInfo {
    /// Kelvin.
    pub temperature: f32,
    /// Volts.
    pub voltage: f32,
    /// Amps; positive is discharge.
    pub current: f32,
    /// Watts.
    pub average_power_10sec: f32,
    pub remaining_capacity_wh: f32,
    pub full_charge_capacity_wh: f32,
    pub hours_to_full_charge: f32,
    /// 11 bits; `STATUS_FLAG_*`.
    pub status_flags: u16,
    /// 7 bits.
    pub state_of_health_pct: u8,
    /// 7 bits.
    pub state_of_charge_pct: u8,
    /// 7 bits.
    pub state_of_charge_pct_stdev: u8,
    pub battery_id: u8,
    pub model_instance_id: u32,
    pub model_name: Bytes<31>,
}

impl BatteryInfo {
    pub const STATUS_FLAG_IN_USE: u16 = 1;
    pub const STATUS_FLAG_CHARGING: u16 = 2;
    pub const STATUS_FLAG_CHARGED: u16 = 4;
    pub const STATUS_FLAG_TEMP_HOT: u16 = 8;
    pub const STATUS_FLAG_TEMP_COLD: u16 = 16;
    pub const STATUS_FLAG_OVERLOAD: u16 = 32;
    pub const STATUS_FLAG_BAD_BATTERY: u16 = 64;
    pub const STATUS_FLAG_NEED_SERVICE: u16 = 128;
    pub const STATUS_FLAG_BMS_ERROR: u16 = 256;
    pub const STATE_OF_HEALTH_UNKNOWN: u8 = 127;
    pub const STATE_OF_CHARGE_UNKNOWN: u8 = 127;
}

impl Payload for BatteryInfo {
    const MAX_SIZE: usize = 55;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        for v in [
            self.temperature,
            self.voltage,
            self.current,
            self.average_power_10sec,
            self.remaining_capacity_wh,
            self.full_charge_capacity_wh,
            self.hours_to_full_charge,
        ] {
            write_f16(w, v);
        }
        w.write(self.status_flags as u64, 11);
        w.write(self.state_of_health_pct as u64, 7);
        w.write(self.state_of_charge_pct as u64, 7);
        w.write(self.state_of_charge_pct_stdev as u64, 7);
        w.write(self.battery_id as u64, 8);
        w.write(self.model_instance_id as u64, 32);
        self.model_name.encode_bits(w, len_bits(31), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            temperature: read_f16(r)?,
            voltage: read_f16(r)?,
            current: read_f16(r)?,
            average_power_10sec: read_f16(r)?,
            remaining_capacity_wh: read_f16(r)?,
            full_charge_capacity_wh: read_f16(r)?,
            hours_to_full_charge: read_f16(r)?,
            status_flags: r.read(11)? as u16,
            state_of_health_pct: r.read(7)? as u8,
            state_of_charge_pct: r.read(7)? as u8,
            state_of_charge_pct_stdev: r.read(7)? as u8,
            battery_id: r.read(8)? as u8,
            model_instance_id: r.read(32)? as u32,
            model_name: Bytes::decode_bits(r, len_bits(31), tao)?,
        })
    }
}

impl Message for BatteryInfo {
    const ID: u16 = 1092;
    const SIGNATURE: u64 = 0x249C_2654_8A71_1966;
}

// ---------------------------------------------------------------------------------------------
// 1091 CircuitStatus

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CircuitStatus {
    pub circuit_id: u16,
    /// Volts.
    pub voltage: f32,
    /// Amps.
    pub current: f32,
    /// `ERROR_FLAG_*`.
    pub error_flags: u8,
}

impl CircuitStatus {
    pub const ERROR_FLAG_OVERVOLTAGE: u8 = 1;
    pub const ERROR_FLAG_UNDERVOLTAGE: u8 = 2;
    pub const ERROR_FLAG_OVERCURRENT: u8 = 4;
    pub const ERROR_FLAG_UNDERCURRENT: u8 = 8;
}

impl Payload for CircuitStatus {
    const MAX_SIZE: usize = 7;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.circuit_id as u64, 16);
        write_f16(w, self.voltage);
        write_f16(w, self.current);
        w.write(self.error_flags as u64, 8);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            circuit_id: r.read(16)? as u16,
            voltage: read_f16(r)?,
            current: read_f16(r)?,
            error_flags: r.read(8)? as u8,
        })
    }
}

impl Message for CircuitStatus {
    const ID: u16 = 1091;
    const SIGNATURE: u64 = 0x8313_D33D_0DDD_A115;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dronecan::types::test_util::round_trip;

    #[test]
    fn circuit_status_layout() {
        let s = CircuitStatus {
            circuit_id: 2,
            voltage: 24.5,
            current: -1.0,
            error_flags: CircuitStatus::ERROR_FLAG_OVERCURRENT,
        };
        // 24.5 = 0x4E20 and -1.0 = 0xBC00 in float16, little-endian.
        assert_eq!(round_trip(&s), [2, 0, 0x20, 0x4E, 0x00, 0xBC, 4]);
    }

    #[test]
    fn battery_info_layout() {
        let b = BatteryInfo {
            temperature: f32::NAN,
            voltage: 24.5,
            current: 1.0,
            average_power_10sec: 24.5,
            remaining_capacity_wh: 0.0,
            full_charge_capacity_wh: 0.0,
            hours_to_full_charge: 0.0,
            status_flags: BatteryInfo::STATUS_FLAG_IN_USE,
            state_of_health_pct: BatteryInfo::STATE_OF_HEALTH_UNKNOWN,
            state_of_charge_pct: 87,
            state_of_charge_pct_stdev: 5,
            battery_id: 1,
            model_instance_id: 0,
            model_name: "FLEX 24V tool pack".into(),
        };
        let mut buf = [0u8; BatteryInfo::MAX_SIZE];
        let n = b.encode(&mut buf).unwrap();
        let bytes = &buf[..n];
        // 7 float16 (14 bytes) + 11 + 7 + 7 + 7 bits (4 bytes) + 1 + 4 + 18-byte name (TAO).
        assert_eq!(n, 14 + 4 + 1 + 4 + 18);
        assert_eq!(&bytes[..2], &[0xFF, 0x7F]); // NaN
        assert_eq!(&bytes[2..4], &[0x20, 0x4E]);
        // status_flags 1 in 11 bits: low byte 0x01, then the high 3 bits (000) MSB-first, then
        // SOH 127 (1111111), SOC 87 (1010111), stdev 5 (0000101).
        let packed = u32::from_be_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
        assert_eq!(packed, 0x01 << 24 | 127 << 14 | 87 << 7 | 5);
        assert_eq!(bytes[18], 1);
        assert_eq!(&bytes[23..], b"FLEX 24V tool pack");

        let back = BatteryInfo::decode(bytes).unwrap();
        assert!(back.temperature.is_nan());
        assert_eq!(
            BatteryInfo {
                temperature: 0.0,
                ..back
            },
            BatteryInfo {
                temperature: 0.0,
                ..b
            }
        );
    }

    #[test]
    fn battery_info_max_size() {
        let b = BatteryInfo {
            model_name: Bytes::from_slice(&[b'x'; 31]),
            ..Default::default()
        };
        let mut buf = [0u8; BatteryInfo::MAX_SIZE];
        assert_eq!(b.encode(&mut buf), Some(BatteryInfo::MAX_SIZE - 1));
        round_trip(&b);
    }
}
