//! `uavcan.protocol`: node status, node info, restart and parameters.

use super::{Bytes, Message, Payload, Service, len_bits};
use crate::dronecan::bits::{BitReader, BitWriter, DecodeError};

// ---------------------------------------------------------------------------------------------
// 341 NodeStatus

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Health {
    #[default]
    Ok = 0,
    Warning = 1,
    Error = 2,
    Critical = 3,
}

impl Health {
    fn from_bits(v: u64) -> Self {
        match v & 0x3 {
            0 => Health::Ok,
            1 => Health::Warning,
            2 => Health::Error,
            _ => Health::Critical,
        }
    }
}

/// `NodeStatus.mode` values.
pub mod mode {
    pub const OPERATIONAL: u8 = 0;
    pub const INITIALIZATION: u8 = 1;
    pub const MAINTENANCE: u8 = 2;
    pub const SOFTWARE_UPDATE: u8 = 3;
    pub const OFFLINE: u8 = 7;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeStatus {
    pub uptime_sec: u32,
    pub health: Health,
    /// 3 bits; see [`mode`].
    pub mode: u8,
    /// 3 bits.
    pub sub_mode: u8,
    /// DPS: the status flags word.
    pub vendor_specific_status_code: u16,
}

impl NodeStatus {
    /// Publish at least this often; a node silent for 3 s is offline.
    pub const MAX_BROADCASTING_PERIOD_MS: u32 = 1000;
    pub const OFFLINE_TIMEOUT_MS: u32 = 3000;
}

impl Payload for NodeStatus {
    const MAX_SIZE: usize = 7;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.uptime_sec as u64, 32);
        w.write(self.health as u64, 2);
        w.write(self.mode as u64, 3);
        w.write(self.sub_mode as u64, 3);
        w.write(self.vendor_specific_status_code as u64, 16);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            uptime_sec: r.read(32)? as u32,
            health: Health::from_bits(r.read(2)?),
            mode: r.read(3)? as u8,
            sub_mode: r.read(3)? as u8,
            vendor_specific_status_code: r.read(16)? as u16,
        })
    }
}

impl Message for NodeStatus {
    const ID: u16 = 341;
    const SIGNATURE: u64 = 0x0F08_68D0_C1A7_C6F1;
}

// ---------------------------------------------------------------------------------------------
// 1 GetNodeInfo

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoftwareVersion {
    pub major: u8,
    pub minor: u8,
    /// [`SoftwareVersion::FLAG_VCS_COMMIT`] | [`SoftwareVersion::FLAG_IMAGE_CRC`]
    pub optional_field_flags: u8,
    pub vcs_commit: u32,
    pub image_crc: u64,
}

impl SoftwareVersion {
    pub const FLAG_VCS_COMMIT: u8 = 1;
    pub const FLAG_IMAGE_CRC: u8 = 2;

    fn encode_bits(&self, w: &mut BitWriter<'_>) {
        w.write(self.major as u64, 8);
        w.write(self.minor as u64, 8);
        w.write(self.optional_field_flags as u64, 8);
        w.write(self.vcs_commit as u64, 32);
        w.write(self.image_crc, 64);
    }

    fn decode_bits(r: &mut BitReader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            major: r.read(8)? as u8,
            minor: r.read(8)? as u8,
            optional_field_flags: r.read(8)? as u8,
            vcs_commit: r.read(32)? as u32,
            image_crc: r.read(64)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardwareVersion {
    pub major: u8,
    pub minor: u8,
    /// DPS: the ESP32-C5 eFuse MAC, zero-padded.
    pub unique_id: [u8; 16],
    pub certificate_of_authenticity: Bytes<255>,
}

impl HardwareVersion {
    fn encode_bits(&self, w: &mut BitWriter<'_>) {
        w.write(self.major as u64, 8);
        w.write(self.minor as u64, 8);
        w.write_bytes(&self.unique_id);
        self.certificate_of_authenticity
            .encode_bits(w, len_bits(255), false);
    }

    fn decode_bits(r: &mut BitReader<'_>) -> Result<Self, DecodeError> {
        let major = r.read(8)? as u8;
        let minor = r.read(8)? as u8;
        let mut unique_id = [0u8; 16];
        r.read_bytes(&mut unique_id)?;
        Ok(Self {
            major,
            minor,
            unique_id,
            certificate_of_authenticity: Bytes::decode_bits(r, len_bits(255), false)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GetNodeInfoRequest;

impl Payload for GetNodeInfoRequest {
    const MAX_SIZE: usize = 0;

    fn encode_bits(&self, _w: &mut BitWriter<'_>, _tao: bool) {}

    fn decode_bits(_r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GetNodeInfoResponse {
    pub status: NodeStatus,
    pub software_version: SoftwareVersion,
    pub hardware_version: HardwareVersion,
    pub name: Bytes<80>,
}

impl Payload for GetNodeInfoResponse {
    const MAX_SIZE: usize = 377;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        self.status.encode_bits(w, false);
        self.software_version.encode_bits(w);
        self.hardware_version.encode_bits(w);
        self.name.encode_bits(w, len_bits(80), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            status: NodeStatus::decode_bits(r, false)?,
            software_version: SoftwareVersion::decode_bits(r)?,
            hardware_version: HardwareVersion::decode_bits(r)?,
            name: Bytes::decode_bits(r, len_bits(80), tao)?,
        })
    }
}

pub struct GetNodeInfo;

impl Service for GetNodeInfo {
    const ID: u8 = 1;
    const SIGNATURE: u64 = 0xEE46_8A81_21C4_6A9E;
    type Request = GetNodeInfoRequest;
    type Response = GetNodeInfoResponse;
}

// ---------------------------------------------------------------------------------------------
// 5 RestartNode

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestartNodeRequest {
    /// 40 bits; must equal [`RestartNodeRequest::MAGIC_NUMBER`].
    pub magic_number: u64,
}

impl RestartNodeRequest {
    pub const MAGIC_NUMBER: u64 = 0xAC_CE55_1B1E;

    pub fn is_valid(&self) -> bool {
        self.magic_number == Self::MAGIC_NUMBER
    }
}

impl Payload for RestartNodeRequest {
    const MAX_SIZE: usize = 5;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.magic_number, 40);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            magic_number: r.read(40)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestartNodeResponse {
    pub ok: bool,
}

impl Payload for RestartNodeResponse {
    const MAX_SIZE: usize = 1;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write_bool(self.ok);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self { ok: r.read_bool()? })
    }
}

pub struct RestartNode;

impl Service for RestartNode {
    const ID: u8 = 5;
    const SIGNATURE: u64 = 0x569E_0539_4A30_17F0;
    type Request = RestartNodeRequest;
    type Response = RestartNodeResponse;
}

// ---------------------------------------------------------------------------------------------
// param.Value / param.NumericValue

/// `uavcan.protocol.param.Value`: a 3-bit union tag, then the field.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Empty,
    Integer(i64),
    Real(f32),
    Boolean(u8),
    String(Bytes<128>),
}

impl Value {
    fn encode_bits(&self, w: &mut BitWriter<'_>) {
        match self {
            Value::Empty => w.write(0, 3),
            Value::Integer(v) => {
                w.write(1, 3);
                w.write(*v as u64, 64);
            }
            Value::Real(v) => {
                w.write(2, 3);
                w.write(v.to_bits() as u64, 32);
            }
            Value::Boolean(v) => {
                w.write(3, 3);
                w.write(*v as u64, 8);
            }
            Value::String(s) => {
                w.write(4, 3);
                s.encode_bits(w, len_bits(128), false);
            }
        }
    }

    fn decode_bits(r: &mut BitReader<'_>) -> Result<Self, DecodeError> {
        Ok(match r.read(3)? {
            0 => Value::Empty,
            1 => Value::Integer(r.read(64)? as i64),
            2 => Value::Real(f32::from_bits(r.read(32)? as u32)),
            3 => Value::Boolean(r.read(8)? as u8),
            4 => Value::String(Bytes::decode_bits(r, len_bits(128), false)?),
            _ => return Err(DecodeError::BadUnionTag),
        })
    }
}

/// `uavcan.protocol.param.NumericValue`: a 2-bit union tag, then the field.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum NumericValue {
    #[default]
    Empty,
    Integer(i64),
    Real(f32),
}

impl NumericValue {
    fn encode_bits(&self, w: &mut BitWriter<'_>) {
        match self {
            NumericValue::Empty => w.write(0, 2),
            NumericValue::Integer(v) => {
                w.write(1, 2);
                w.write(*v as u64, 64);
            }
            NumericValue::Real(v) => {
                w.write(2, 2);
                w.write(v.to_bits() as u64, 32);
            }
        }
    }

    fn decode_bits(r: &mut BitReader<'_>) -> Result<Self, DecodeError> {
        Ok(match r.read(2)? {
            0 => NumericValue::Empty,
            1 => NumericValue::Integer(r.read(64)? as i64),
            2 => NumericValue::Real(f32::from_bits(r.read(32)? as u32)),
            _ => return Err(DecodeError::BadUnionTag),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// 11 param.GetSet

/// Read a parameter by `name` (or by `index` when the name is empty), and set it first when
/// `value` isn't empty.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GetSetRequest {
    /// 13 bits.
    pub index: u16,
    pub value: Value,
    pub name: Bytes<92>,
}

impl Payload for GetSetRequest {
    const MAX_SIZE: usize = 224;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        w.write(self.index as u64, 13);
        self.value.encode_bits(w);
        self.name.encode_bits(w, len_bits(92), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            index: r.read(13)? as u16,
            value: Value::decode_bits(r)?,
            name: Bytes::decode_bits(r, len_bits(92), tao)?,
        })
    }
}

/// The parameter after any set. An empty name means no such parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GetSetResponse {
    pub value: Value,
    pub default_value: Value,
    pub max_value: NumericValue,
    pub min_value: NumericValue,
    pub name: Bytes<92>,
}

impl Payload for GetSetResponse {
    const MAX_SIZE: usize = 371;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        w.skip(5);
        self.value.encode_bits(w);
        w.skip(5);
        self.default_value.encode_bits(w);
        w.skip(6);
        self.max_value.encode_bits(w);
        w.skip(6);
        self.min_value.encode_bits(w);
        self.name.encode_bits(w, len_bits(92), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        r.skip(5)?;
        let value = Value::decode_bits(r)?;
        r.skip(5)?;
        let default_value = Value::decode_bits(r)?;
        r.skip(6)?;
        let max_value = NumericValue::decode_bits(r)?;
        r.skip(6)?;
        let min_value = NumericValue::decode_bits(r)?;
        Ok(Self {
            value,
            default_value,
            max_value,
            min_value,
            name: Bytes::decode_bits(r, len_bits(92), tao)?,
        })
    }
}

pub struct GetSet;

impl Service for GetSet {
    const ID: u8 = 11;
    const SIGNATURE: u64 = 0xA7B6_22F9_39D1_A4D5;
    type Request = GetSetRequest;
    type Response = GetSetResponse;
}

// ---------------------------------------------------------------------------------------------
// 10 param.ExecuteOpcode

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExecuteOpcodeRequest {
    /// [`ExecuteOpcodeRequest::SAVE`] or [`ExecuteOpcodeRequest::ERASE`].
    pub opcode: u8,
    /// 48 bits; reserved, 0.
    pub argument: i64,
}

impl ExecuteOpcodeRequest {
    pub const SAVE: u8 = 0;
    pub const ERASE: u8 = 1;
}

impl Payload for ExecuteOpcodeRequest {
    const MAX_SIZE: usize = 7;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.opcode as u64, 8);
        w.write(self.argument as u64, 48);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            opcode: r.read(8)? as u8,
            argument: r.read_signed(48)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExecuteOpcodeResponse {
    /// 48 bits.
    pub argument: i64,
    pub ok: bool,
}

impl Payload for ExecuteOpcodeResponse {
    const MAX_SIZE: usize = 7;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.argument as u64, 48);
        w.write_bool(self.ok);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            argument: r.read_signed(48)?,
            ok: r.read_bool()?,
        })
    }
}

pub struct ExecuteOpcode;

impl Service for ExecuteOpcode {
    const ID: u8 = 10;
    const SIGNATURE: u64 = 0x3B13_1AC5_EB69_D2CD;
    type Request = ExecuteOpcodeRequest;
    type Response = ExecuteOpcodeResponse;
}

#[cfg(test)]
// Binary literals are grouped by field, not by nibble.
#[allow(clippy::unusual_byte_groupings)]
mod tests {
    use super::*;
    use crate::dronecan::types::test_util::round_trip;

    #[test]
    fn node_status_layout() {
        let s = NodeStatus {
            uptime_sec: 0x0102_0304,
            health: Health::Warning,
            mode: mode::MAINTENANCE,
            sub_mode: 5,
            vendor_specific_status_code: 0x30A1,
        };
        // uptime LE, then health(2) mode(3) sub_mode(3) packed MSB-first, then the code LE.
        assert_eq!(
            round_trip(&s),
            [0x04, 0x03, 0x02, 0x01, 0b01_010_101, 0xA1, 0x30]
        );
    }

    #[test]
    fn get_node_info_round_trip() {
        let mut unique_id = [0u8; 16];
        unique_id[..6].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        let r = GetNodeInfoResponse {
            status: NodeStatus {
                uptime_sec: 12,
                ..Default::default()
            },
            software_version: SoftwareVersion {
                major: 0,
                minor: 1,
                optional_field_flags: SoftwareVersion::FLAG_VCS_COMMIT,
                vcs_commit: 0x948e39c,
                image_crc: 0,
            },
            hardware_version: HardwareVersion {
                major: 1,
                minor: 1,
                unique_id,
                certificate_of_authenticity: Bytes::new(),
            },
            name: "com.punderworks.droidpowersense".into(),
        };
        let bytes = round_trip(&r);
        // 7 + 15 + (2 + 16 + 1) + 31 name bytes with no length prefix (TAO).
        assert_eq!(bytes.len(), 72);
        assert_eq!(&bytes[41..], b"com.punderworks.droidpowersense");
        assert_eq!(round_trip(&GetNodeInfoRequest), Vec::<u8>::new());
    }

    #[test]
    fn get_node_info_max_size() {
        let r = GetNodeInfoResponse {
            hardware_version: HardwareVersion {
                certificate_of_authenticity: Bytes::from_slice(&[7; 255]),
                ..Default::default()
            },
            name: Bytes::from_slice(&[b'x'; 80]),
            ..Default::default()
        };
        let mut buf = [0u8; GetNodeInfoResponse::MAX_SIZE];
        // TAO drops the name's 7-bit length, so the largest payload is a byte under MAX_SIZE.
        assert_eq!(r.encode(&mut buf), Some(GetNodeInfoResponse::MAX_SIZE - 1));
    }

    #[test]
    fn restart_node() {
        let req = RestartNodeRequest {
            magic_number: RestartNodeRequest::MAGIC_NUMBER,
        };
        assert!(req.is_valid());
        assert_eq!(round_trip(&req), [0x1E, 0x1B, 0x55, 0xCE, 0xAC]);
        assert!(!RestartNodeRequest { magic_number: 1 }.is_valid());
        assert_eq!(round_trip(&RestartNodeResponse { ok: true }), [0x80]);
    }

    #[test]
    fn get_set_request_by_name() {
        let req = GetSetRequest {
            index: 0,
            value: Value::Empty,
            name: "BATT_PRESET".into(),
        };
        let bytes = round_trip(&req);
        // 13-bit index + 3-bit tag fill two bytes; the name follows with no length (TAO).
        assert_eq!(bytes.len(), 2 + 11);
        assert_eq!(&bytes[..2], &[0, 0]);
        assert_eq!(&bytes[2..], b"BATT_PRESET");
    }

    #[test]
    fn get_set_request_set_integer() {
        let req = GetSetRequest {
            index: 3,
            value: Value::Integer(2),
            name: "BATT_PRESET".into(),
        };
        let bytes = round_trip(&req);
        // index 3 in 13 bits: low byte 0x03 first, then the high 5 bits (0) and tag 1 (001).
        assert_eq!(&bytes[..2], &[0x03, 0b00000_001]);
        assert_eq!(&bytes[2..10], &2i64.to_le_bytes());
    }

    #[test]
    fn get_set_values_round_trip() {
        for value in [
            Value::Empty,
            Value::Integer(-5),
            Value::Real(40.5),
            Value::Boolean(1),
            Value::String("hello".into()),
        ] {
            round_trip(&GetSetRequest {
                index: 8191,
                value,
                name: "X".into(),
            });
        }
        let resp = GetSetResponse {
            value: Value::Real(40.0),
            default_value: Value::Real(40.0),
            max_value: NumericValue::Real(60.0),
            min_value: NumericValue::Real(5.0),
            name: "OC_LIMIT_A".into(),
        };
        let bytes = round_trip(&resp);
        // 5 void + 3 tag, 32; 5 + 3, 32; 6 + 2, 32; 6 + 2, 32; name.
        assert_eq!(bytes.len(), 4 * 5 + 10);
        assert_eq!(bytes[0], 2);
        assert_eq!(&bytes[1..5], &40.0f32.to_le_bytes());
        assert_eq!(bytes[10], 2);
        assert_eq!(&bytes[20..], b"OC_LIMIT_A");

        let int = GetSetResponse {
            value: Value::Integer(2),
            default_value: Value::Integer(0),
            max_value: NumericValue::Integer(5),
            min_value: NumericValue::Integer(0),
            name: "BATT_PRESET".into(),
        };
        round_trip(&int);
        round_trip(&GetSetResponse::default());
    }

    #[test]
    fn get_set_max_sizes() {
        let req = GetSetRequest {
            index: 0,
            value: Value::String(Bytes::from_slice(&[b'a'; 128])),
            name: Bytes::from_slice(&[b'n'; 92]),
        };
        let mut buf = [0u8; GetSetRequest::MAX_SIZE];
        assert_eq!(req.encode(&mut buf), Some(GetSetRequest::MAX_SIZE - 1));

        let resp = GetSetResponse {
            value: Value::String(Bytes::from_slice(&[b'a'; 128])),
            default_value: Value::String(Bytes::from_slice(&[b'b'; 128])),
            max_value: NumericValue::Integer(i64::MAX),
            min_value: NumericValue::Integer(i64::MIN),
            name: Bytes::from_slice(&[b'n'; 92]),
        };
        let mut buf = [0u8; GetSetResponse::MAX_SIZE];
        assert_eq!(resp.encode(&mut buf), Some(GetSetResponse::MAX_SIZE - 1));
        assert_eq!(
            GetSetResponse::decode(&buf[..GetSetResponse::MAX_SIZE - 1]),
            Ok(resp)
        );
    }

    #[test]
    fn bad_union_tags() {
        // Value tag 5 (101) after a 13-bit index.
        assert_eq!(
            GetSetRequest::decode(&[0, 0b00000_101]),
            Err(DecodeError::BadUnionTag)
        );
        // NumericValue tag 3 (11) in max_value. Bytes: value Empty, default Empty, then 6 void
        // bits and the tag.
        assert_eq!(
            GetSetResponse::decode(&[0, 0, 0b000000_11]),
            Err(DecodeError::BadUnionTag)
        );
    }

    #[test]
    fn truncated_payloads() {
        assert_eq!(NodeStatus::decode(&[0; 6]), Err(DecodeError::Truncated));
        assert_eq!(
            GetSetRequest::decode(&[0x03, 0b001, 0, 0]),
            Err(DecodeError::Truncated)
        );
        assert_eq!(GetSetResponse::decode(&[0]), Err(DecodeError::Truncated));
    }

    #[test]
    fn execute_opcode() {
        let req = ExecuteOpcodeRequest {
            opcode: ExecuteOpcodeRequest::ERASE,
            argument: -2,
        };
        let bytes = round_trip(&req);
        assert_eq!(bytes, [1, 0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        let resp = ExecuteOpcodeResponse {
            argument: 0,
            ok: true,
        };
        assert_eq!(round_trip(&resp), [0, 0, 0, 0, 0, 0, 0x80]);
    }
}
