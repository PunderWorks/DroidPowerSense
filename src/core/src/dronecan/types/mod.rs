//! The DroneCAN data types the board sends and serves, with their serialization.
//!
//! Each type mirrors its `.uavcan` definition field for field (the standard ones from the DroneCAN
//! DSDL repository, the PunderWorks ones from `dsdl/punderworks/`). Payloads are encoded as for
//! classic CAN, with tail array optimization: a dynamic array that is the last field of the
//! top-level type has no length prefix.

pub mod file;
pub mod power;
pub mod protocol;
pub mod punderworks;

use super::bits::{BitReader, BitWriter, DecodeError};

/// A serializable payload: a message, or one side of a service.
pub trait Payload: Sized {
    /// Largest encoded size in bytes, counting every length prefix (as dronecan_dsdlc's
    /// `*_MAX_SIZE`).
    const MAX_SIZE: usize;

    /// `tao` is true when this payload is the top-level type, false when nested.
    fn encode_bits(&self, w: &mut BitWriter<'_>, tao: bool);

    fn decode_bits(r: &mut BitReader<'_>, tao: bool) -> Result<Self, DecodeError>;

    /// Encodes into `buf`; returns the payload length, or `None` if `buf` is too small.
    fn encode(&self, buf: &mut [u8]) -> Option<usize> {
        let mut w = BitWriter::new(buf);
        self.encode_bits(&mut w, true);
        w.finish()
    }

    fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        Self::decode_bits(&mut BitReader::new(payload), true)
    }
}

/// A broadcast message type.
pub trait Message: Payload {
    const ID: u16;
    const SIGNATURE: u64;
}

/// A service type.
pub trait Service {
    const ID: u8;
    const SIGNATURE: u64;
    type Request: Payload;
    type Response: Payload;
}

/// A `uint8[<=N]` array: fixed storage, variable length.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bytes<const N: usize> {
    len: usize,
    data: [u8; N],
}

impl<const N: usize> Bytes<N> {
    pub const fn new() -> Self {
        Self {
            len: 0,
            data: [0; N],
        }
    }

    /// The first `N` bytes of `bytes`. Truncation keeps names short rather than failing; every
    /// name the board sends is checked to fit by a test.
    pub fn from_slice(bytes: &[u8]) -> Self {
        let mut out = Self::new();
        let n = bytes.len().min(N);
        out.data[..n].copy_from_slice(&bytes[..n]);
        out.len = n;
        out
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.data[..self.len]
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn encode_bits(&self, w: &mut BitWriter<'_>, len_bits: u8, tao: bool) {
        w.write_dynamic_bytes(self.as_slice(), len_bits, tao);
    }

    pub(crate) fn decode_bits(
        r: &mut BitReader<'_>,
        len_bits: u8,
        tao: bool,
    ) -> Result<Self, DecodeError> {
        let len = r.read_dynamic_len(N, len_bits, tao)?;
        let mut out = Self::new();
        r.read_bytes(&mut out.data[..len])?;
        out.len = len;
        Ok(out)
    }
}

impl<const N: usize> Default for Bytes<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> core::fmt::Debug for Bytes<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match core::str::from_utf8(self.as_slice()) {
            Ok(s) => write!(f, "{s:?}"),
            Err(_) => write!(f, "{:?}", self.as_slice()),
        }
    }
}

impl<const N: usize> From<&str> for Bytes<N> {
    fn from(s: &str) -> Self {
        Self::from_slice(s.as_bytes())
    }
}

/// Bits needed for the length prefix of a `[<=max]` array (pydronecan: `max_size.bit_length()`).
pub(crate) const fn len_bits(max: usize) -> u8 {
    (usize::BITS - max.leading_zeros()) as u8
}

pub(crate) fn write_f16(w: &mut BitWriter<'_>, v: f32) {
    w.write(super::float16::from_f32(v) as u64, 16);
}

pub(crate) fn read_f16(r: &mut BitReader<'_>) -> Result<f32, DecodeError> {
    Ok(super::float16::to_f32(r.read(16)? as u16))
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::Payload;

    /// Encodes, checks the size against `MAX_SIZE`, decodes and returns the bytes.
    pub fn round_trip<T: Payload + PartialEq + core::fmt::Debug>(value: &T) -> Vec<u8> {
        let mut buf = vec![0u8; T::MAX_SIZE];
        let n = value.encode(&mut buf).expect("fits MAX_SIZE");
        let bytes = buf[..n].to_vec();
        assert_eq!(&T::decode(&bytes).expect("decodes"), value);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_prefix_widths() {
        assert_eq!(len_bits(31), 5);
        assert_eq!(len_bits(80), 7);
        assert_eq!(len_bits(92), 7);
        assert_eq!(len_bits(128), 8);
        assert_eq!(len_bits(255), 8);
    }

    #[test]
    fn bytes_truncate_and_debug() {
        let b = Bytes::<4>::from("abcdef");
        assert_eq!(b.as_slice(), b"abcd");
        assert_eq!(b.len(), 4);
        assert!(!b.is_empty());
        assert!(Bytes::<4>::default().is_empty());
        assert_eq!(format!("{b:?}"), "\"abcd\"");
        assert_eq!(
            format!("{:?}", Bytes::<2>::from_slice(&[0xFF, 0xFE])),
            "[255, 254]"
        );
    }
}
