//! `uavcan.protocol.file`: the services a firmware update over CAN uses (firmware-design.md and
//! docs/firmware-update-over-can.md). DPS serves `BeginFirmwareUpdate` and is a client of `GetInfo`
//! and `Read`, with Amidala as the file server.

use super::super::bits::{BitReader, BitWriter, DecodeError};
use super::{Bytes, Payload, Service, len_bits};

/// `uavcan.protocol.file.Path`: `uint8[<=200] path`. Nested; it is the last field of every request
/// here, so it takes tail array optimization when the request is the top-level type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Path {
    pub path: Bytes<200>,
}

impl Path {
    const MAX_LEN: usize = 200;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        self.path.encode_bits(w, len_bits(Self::MAX_LEN), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            path: Bytes::decode_bits(r, len_bits(Self::MAX_LEN), tao)?,
        })
    }
}

impl From<&[u8]> for Path {
    fn from(bytes: &[u8]) -> Self {
        Self {
            path: Bytes::from_slice(bytes),
        }
    }
}

/// `uavcan.protocol.file.Error`: `int16 value`, an errno-style code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Error {
    pub value: i16,
}

impl Error {
    pub const OK: i16 = 0;
    pub const UNKNOWN_ERROR: i16 = 32767;
    pub const NOT_FOUND: i16 = 2;
    pub const IO_ERROR: i16 = 5;
    pub const ACCESS_DENIED: i16 = 13;
    pub const IS_DIRECTORY: i16 = 21;
    pub const INVALID_VALUE: i16 = 22;
    pub const FILE_TOO_LARGE: i16 = 27;
    pub const OUT_OF_SPACE: i16 = 28;
    pub const NOT_IMPLEMENTED: i16 = 38;

    pub fn is_ok(&self) -> bool {
        self.value == Self::OK
    }

    fn encode_bits(&self, w: &mut BitWriter<'_>) {
        w.write(self.value as u16 as u64, 16);
    }

    fn decode_bits(r: &mut BitReader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            value: r.read_signed(16)? as i16,
        })
    }
}

/// `uavcan.protocol.file.EntryType`: `uint8 flags`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryType {
    pub flags: u8,
}

impl EntryType {
    pub const FLAG_FILE: u8 = 1;
    pub const FLAG_DIRECTORY: u8 = 2;
    pub const FLAG_SYMLINK: u8 = 4;
    pub const FLAG_READABLE: u8 = 8;
    pub const FLAG_WRITEABLE: u8 = 16;

    /// A regular file that can be read.
    pub fn is_readable_file(&self) -> bool {
        self.flags & Self::FLAG_FILE != 0 && self.flags & Self::FLAG_READABLE != 0
    }
}

// ---------------------------------------------------------------------------------------------
// 40 BeginFirmwareUpdate

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BeginFirmwareUpdateRequest {
    /// The file server's node ID; 0 means the caller.
    pub source_node_id: u8,
    pub image_file_remote_path: Path,
}

impl Payload for BeginFirmwareUpdateRequest {
    const MAX_SIZE: usize = 202;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        w.write(self.source_node_id as u64, 8);
        self.image_file_remote_path.encode_bits(w, tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            source_node_id: r.read(8)? as u8,
            image_file_remote_path: Path::decode_bits(r, tao)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BeginFirmwareUpdateResponse {
    pub error: u8,
    pub optional_error_message: Bytes<127>,
}

impl BeginFirmwareUpdateResponse {
    pub const ERROR_OK: u8 = 0;
    /// Can't update in the current mode or state.
    pub const ERROR_INVALID_MODE: u8 = 1;
    /// An update is already running.
    pub const ERROR_IN_PROGRESS: u8 = 2;
    pub const ERROR_UNKNOWN: u8 = 255;
}

impl Payload for BeginFirmwareUpdateResponse {
    const MAX_SIZE: usize = 129;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        w.write(self.error as u64, 8);
        self.optional_error_message
            .encode_bits(w, len_bits(127), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            error: r.read(8)? as u8,
            optional_error_message: Bytes::decode_bits(r, len_bits(127), tao)?,
        })
    }
}

pub struct BeginFirmwareUpdate;

impl Service for BeginFirmwareUpdate {
    const ID: u8 = 40;
    const SIGNATURE: u64 = 0xB7D7_25DF_7272_4126;
    type Request = BeginFirmwareUpdateRequest;
    type Response = BeginFirmwareUpdateResponse;
}

// ---------------------------------------------------------------------------------------------
// 45 GetInfo

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GetInfoRequest {
    pub path: Path,
}

impl Payload for GetInfoRequest {
    const MAX_SIZE: usize = 201;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        self.path.encode_bits(w, tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            path: Path::decode_bits(r, tao)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GetInfoResponse {
    /// 40 bits.
    pub size: u64,
    pub error: Error,
    pub entry_type: EntryType,
}

impl Payload for GetInfoResponse {
    const MAX_SIZE: usize = 8;

    fn encode_bits(&self, w: &mut BitWriter<'_>, _tao: bool) {
        w.write(self.size, 40);
        self.error.encode_bits(w);
        w.write(self.entry_type.flags as u64, 8);
    }

    fn decode_bits(r: &mut BitReader<'_>, _tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            size: r.read(40)?,
            error: Error::decode_bits(r)?,
            entry_type: EntryType {
                flags: r.read(8)? as u8,
            },
        })
    }
}

pub struct GetInfo;

impl Service for GetInfo {
    const ID: u8 = 45;
    const SIGNATURE: u64 = 0x5004_891E_E8A2_7531;
    type Request = GetInfoRequest;
    type Response = GetInfoResponse;
}

// ---------------------------------------------------------------------------------------------
// 48 Read

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadRequest {
    /// 40 bits.
    pub offset: u64,
    pub path: Path,
}

impl Payload for ReadRequest {
    const MAX_SIZE: usize = 206;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        w.write(self.offset, 40);
        self.path.encode_bits(w, tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            offset: r.read(40)?,
            path: Path::decode_bits(r, tao)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadResponse {
    pub error: Error,
    /// Up to [`ReadResponse::MAX_DATA`] bytes; fewer means the end of the file.
    pub data: Bytes<256>,
}

impl ReadResponse {
    pub const MAX_DATA: usize = 256;
}

impl Payload for ReadResponse {
    const MAX_SIZE: usize = 260;

    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool) {
        self.error.encode_bits(w);
        self.data.encode_bits(w, len_bits(Self::MAX_DATA), tao);
    }

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError> {
        Ok(Self {
            error: Error::decode_bits(r)?,
            data: Bytes::decode_bits(r, len_bits(Self::MAX_DATA), tao)?,
        })
    }
}

pub struct Read;

impl Service for Read {
    const ID: u8 = 48;
    const SIGNATURE: u64 = 0x8DCD_CA93_9F33_F678;
    type Request = ReadRequest;
    type Response = ReadResponse;
}

#[cfg(test)]
mod tests {
    use super::super::test_util::round_trip;
    use super::*;

    fn path(s: &str) -> Path {
        Path::from(s.as_bytes())
    }

    #[test]
    fn read_request_with_a_two_byte_path_is_one_frame() {
        // PunderCAN's image path is two bytes ("f" and a digit): with tail array optimization the
        // request is the 40-bit offset and the bytes, 7 bytes, one classic CAN frame.
        let bytes = round_trip(&ReadRequest {
            offset: 0x01_0203_0405,
            path: path("f3"),
        });
        assert_eq!(bytes, [0x05, 0x04, 0x03, 0x02, 0x01, b'f', b'3']);
    }

    #[test]
    fn read_response_round_trips_full_and_short() {
        let full = ReadResponse {
            error: Error::default(),
            data: Bytes::from_slice(&[0xA5; 256]),
        };
        let bytes = round_trip(&full);
        assert_eq!(
            bytes.len(),
            2 + 256,
            "error, then the data with no length prefix"
        );
        let short = ReadResponse {
            error: Error {
                value: Error::NOT_FOUND,
            },
            data: Bytes::from_slice(b"end"),
        };
        let bytes = round_trip(&short);
        assert_eq!(bytes, [2, 0, b'e', b'n', b'd']);
    }

    #[test]
    fn error_is_signed() {
        let r = GetInfoResponse {
            size: 206_112,
            error: Error { value: -1 },
            entry_type: EntryType {
                flags: EntryType::FLAG_FILE | EntryType::FLAG_READABLE,
            },
        };
        let bytes = round_trip(&r);
        assert_eq!(&bytes[5..7], &[0xFF, 0xFF]);
        assert!(r.entry_type.is_readable_file());
        assert!(
            !EntryType {
                flags: EntryType::FLAG_FILE
            }
            .is_readable_file()
        );
    }

    #[test]
    fn begin_firmware_update_round_trips() {
        let bytes = round_trip(&BeginFirmwareUpdateRequest {
            source_node_id: 0,
            image_file_remote_path: path("f1"),
        });
        assert_eq!(bytes, [0, b'f', b'1']);
        let bytes = round_trip(&BeginFirmwareUpdateResponse {
            error: BeginFirmwareUpdateResponse::ERROR_INVALID_MODE,
            optional_error_message: "load cut off".into(),
        });
        assert_eq!(bytes[0], 1);
        assert_eq!(&bytes[1..], b"load cut off");
    }

    #[test]
    fn nested_path_keeps_its_length_prefix() {
        // Encoded as a non-top-level type, the path's array carries its 8-bit length.
        let mut buf = [0u8; BeginFirmwareUpdateRequest::MAX_SIZE];
        let mut w = BitWriter::new(&mut buf);
        BeginFirmwareUpdateRequest {
            source_node_id: 7,
            image_file_remote_path: path("ab"),
        }
        .encode_bits(&mut w, false);
        let n = w.finish().unwrap();
        assert_eq!(&buf[..n], &[7, 2, b'a', b'b']);
    }
}
