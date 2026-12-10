//! DroneCAN (UAVCAN v0) bit-level serialization.
//!
//! Fields are packed back to back with no alignment. A value of `n` bits goes out as its
//! little-endian bytes, most significant bit of each byte first, with the last partial byte
//! contributing only its low `n % 8` bits. This matches libcanard's `canardEncodeScalar` and
//! `canardDecodeScalar`, which every DroneCAN node (ArduPilot, Amidala's dronecan_dsdlc code) uses.

/// A payload did not decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The payload ended before the last field.
    Truncated,
    /// A dynamic array claims more elements than its type allows.
    ArrayTooLong,
    /// A union tag names no field.
    BadUnionTag,
}

/// Writes fields into a zeroed buffer. Writing past the end sets [`BitWriter::overflowed`]
/// rather than panicking; [`BitWriter::finish`] reports it.
pub struct BitWriter<'a> {
    buf: &'a mut [u8],
    bit: usize,
    overflow: bool,
}

impl<'a> BitWriter<'a> {
    /// Starts at bit 0 and zeroes `buf`, so skipped (void) bits read as 0.
    pub fn new(buf: &'a mut [u8]) -> Self {
        buf.fill(0);
        Self {
            buf,
            bit: 0,
            overflow: false,
        }
    }

    /// Writes the low `len` bits of `value` (1–64). Signed values are passed as their
    /// two's-complement bits (`v as u64`).
    pub fn write(&mut self, value: u64, len: u8) {
        debug_assert!((1..=64).contains(&len));
        let bytes = value.to_le_bytes();
        let full = (len / 8) as usize;
        for &byte in &bytes[..full] {
            self.put_bits(byte, 8);
        }
        let rem = len % 8;
        if rem != 0 {
            self.put_bits(bytes[full], rem);
        }
    }

    pub fn write_bool(&mut self, value: bool) {
        self.write(value as u64, 1);
    }

    /// Leaves `len` bits as zero (a `voidN` field).
    pub fn skip(&mut self, len: usize) {
        self.bit += len;
        if self.bit > self.buf.len() * 8 {
            self.overflow = true;
        }
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.put_bits(b, 8);
        }
    }

    /// A dynamic `uint8[<=N]` array: a `len_bits` length prefix unless tail array optimization
    /// applies (`tao`: the array is the last field of the top-level type), then the bytes.
    pub fn write_dynamic_bytes(&mut self, bytes: &[u8], len_bits: u8, tao: bool) {
        if !tao {
            self.write(bytes.len() as u64, len_bits);
        }
        self.write_bytes(bytes);
    }

    pub fn bit_len(&self) -> usize {
        self.bit
    }

    pub fn overflowed(&self) -> bool {
        self.overflow
    }

    /// Bytes written (the bit length rounded up), or `None` if the buffer was too small.
    pub fn finish(self) -> Option<usize> {
        if self.overflow {
            None
        } else {
            Some(self.bit.div_ceil(8))
        }
    }

    /// Writes the low `n` bits of `v`, most significant first.
    fn put_bits(&mut self, v: u8, n: u8) {
        for k in (0..n).rev() {
            let byte = self.bit / 8;
            if byte >= self.buf.len() {
                self.overflow = true;
                return;
            }
            let mask = 0x80u8 >> (self.bit % 8);
            if (v >> k) & 1 != 0 {
                self.buf[byte] |= mask;
            } else {
                self.buf[byte] &= !mask;
            }
            self.bit += 1;
        }
    }
}

/// Reads fields back out of a payload.
pub struct BitReader<'a> {
    buf: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, bit: 0 }
    }

    /// Reads an unsigned `len`-bit value (1–64).
    pub fn read(&mut self, len: u8) -> Result<u64, DecodeError> {
        debug_assert!((1..=64).contains(&len));
        if self.remaining_bits() < len as usize {
            return Err(DecodeError::Truncated);
        }
        let mut bytes = [0u8; 8];
        let full = (len / 8) as usize;
        for byte in bytes.iter_mut().take(full) {
            *byte = self.get_bits(8);
        }
        let rem = len % 8;
        if rem != 0 {
            bytes[full] = self.get_bits(rem);
        }
        Ok(u64::from_le_bytes(bytes))
    }

    /// Reads a signed `len`-bit value (2–64), sign-extended.
    pub fn read_signed(&mut self, len: u8) -> Result<i64, DecodeError> {
        let raw = self.read(len)?;
        let shift = 64 - len as u32;
        Ok(((raw << shift) as i64) >> shift)
    }

    pub fn read_bool(&mut self) -> Result<bool, DecodeError> {
        Ok(self.read(1)? != 0)
    }

    pub fn skip(&mut self, len: usize) -> Result<(), DecodeError> {
        if self.remaining_bits() < len {
            return Err(DecodeError::Truncated);
        }
        self.bit += len;
        Ok(())
    }

    /// Fills `out` with consecutive bytes.
    pub fn read_bytes(&mut self, out: &mut [u8]) -> Result<(), DecodeError> {
        if self.remaining_bits() < out.len() * 8 {
            return Err(DecodeError::Truncated);
        }
        for b in out.iter_mut() {
            *b = self.get_bits(8);
        }
        Ok(())
    }

    /// The length of a dynamic `uint8[<=max]` array: its `len_bits` prefix, or with tail array
    /// optimization every whole byte left in the payload.
    pub fn read_dynamic_len(
        &mut self,
        max: usize,
        len_bits: u8,
        tao: bool,
    ) -> Result<usize, DecodeError> {
        let len = if tao {
            self.remaining_bits() / 8
        } else {
            self.read(len_bits)? as usize
        };
        if len > max {
            return Err(DecodeError::ArrayTooLong);
        }
        Ok(len)
    }

    pub fn remaining_bits(&self) -> usize {
        (self.buf.len() * 8).saturating_sub(self.bit)
    }

    fn get_bits(&mut self, n: u8) -> u8 {
        let mut v = 0u8;
        for _ in 0..n {
            let bit = (self.buf[self.bit / 8] >> (7 - self.bit % 8)) & 1;
            v = (v << 1) | bit;
            self.bit += 1;
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors from libcanard's tests/test_scalar_encoding.cpp.

    const DECODE_BUF: [u8; 7] = [
        0b1010_0101,
        0b1100_0011,
        0b1110_0111,
        0b0111_1110,
        0b0101_0101,
        0b1010_1010,
        0b1110_1000,
    ];

    fn read_at(bit: usize, len: u8) -> Result<u64, DecodeError> {
        let mut r = BitReader::new(&DECODE_BUF);
        r.skip(bit)?;
        r.read(len)
    }

    fn read_signed_at(bit: usize, len: u8) -> i64 {
        let mut r = BitReader::new(&DECODE_BUF);
        r.skip(bit).unwrap();
        r.read_signed(len).unwrap()
    }

    #[test]
    fn decodes_libcanard_vectors() {
        assert_eq!(read_at(0, 8), Ok(0b1010_0101));
        assert_eq!(read_at(4, 8), Ok(0b0101_1100));
        assert_eq!(read_at(4, 4), Ok(0b0000_0101));
        assert_eq!(read_at(9, 1), Ok(1));
        assert_eq!(read_at(10, 1), Ok(0));
        assert_eq!(
            read_at(24, 32),
            Ok(0b1110_1000_1010_1010_0101_0101_0111_1110)
        );
        assert_eq!(
            read_at(21, 32),
            Ok(0b0101_1101_1011_0101_1100_1010_1110_1111)
        );
        assert_eq!(read_at(21, 30), Ok(0b01_0111_1011_0101_1100_1010_1110_1111));
        assert_eq!(read_at(25, 32), Err(DecodeError::Truncated));
    }

    #[test]
    fn decodes_libcanard_signed_vectors() {
        assert_eq!(read_signed_at(16, 3), -1);
        assert_eq!(read_signed_at(2, 3), -4);
        assert_eq!(read_signed_at(0, 8), -91);
        assert_eq!(read_signed_at(0, 16), -15451);
        assert_eq!(read_signed_at(0, 15), -7771);
    }

    #[test]
    fn encodes_libcanard_vectors() {
        // libcanard writes at absolute offsets, overwriting earlier bits. Replay its sequence
        // with a fresh writer per write, copying only the bits each one wrote.
        let mut buf = [0u8; 32];
        let put = |buf: &mut [u8; 32], offset: usize, value: u64, len: u8| {
            let mut tmp = [0u8; 32];
            let mut w = BitWriter::new(&mut tmp);
            w.skip(offset);
            w.write(value, len);
            let end = offset + len as usize;
            for bit in offset..end {
                let mask = 0x80u8 >> (bit % 8);
                buf[bit / 8] = (buf[bit / 8] & !mask) | (tmp[bit / 8] & mask);
            }
        };
        put(&mut buf, 0, 123, 8);
        assert_eq!(buf[0], 123);
        assert_eq!(buf[1], 0);
        put(&mut buf, 5, 0b1111, 4);
        assert_eq!(buf[0], 123 | 0b111);
        assert_eq!(buf[1], 0b1000_0000);
        put(&mut buf, 9, (-1i16) as u16 as u64, 15);
        assert_eq!(buf[0], 123 | 0b111);
        assert_eq!(buf[1], 0b1111_1111);
        assert_eq!(buf[2], 0b1111_1111);
        assert_eq!(buf[3], 0);
        let s64: i64 =
            0b0000_0001_0010_0011_1011_1100_0110_0111_1000_1001_1010_1011_1100_1101_1110_1111;
        put(&mut buf, 16, s64 as u64, 60);
        assert_eq!(
            buf[..10],
            [
                123 | 0b111,
                0b1111_1111,
                0b1110_1111,
                0b1100_1101,
                0b1010_1011,
                0b1000_1001,
                0b0110_0111,
                0b1011_1100,
                0b0010_0011,
                0b0001_0000,
            ]
        );
    }

    #[test]
    fn round_trips_odd_widths() {
        let mut buf = [0u8; 16];
        let mut w = BitWriter::new(&mut buf);
        w.write(0b10, 2);
        w.write(0b101, 3);
        w.write(0x7FF, 11);
        w.write((-3i64) as u64, 7);
        w.write(0xACCE551B1E, 40);
        w.write_bool(true);
        assert_eq!(w.finish(), Some(8));
        let mut r = BitReader::new(&buf[..8]);
        assert_eq!(r.read(2), Ok(0b10));
        assert_eq!(r.read(3), Ok(0b101));
        assert_eq!(r.read(11), Ok(0x7FF));
        assert_eq!(r.read_signed(7), Ok(-3));
        assert_eq!(r.read(40), Ok(0xACCE551B1E));
        assert_eq!(r.read_bool(), Ok(true));
    }

    #[test]
    fn writer_reports_overflow() {
        let mut buf = [0u8; 2];
        let mut w = BitWriter::new(&mut buf);
        w.write(0xFFFF, 16);
        assert!(!w.overflowed());
        w.write(1, 1);
        assert_eq!(w.finish(), None);
    }

    #[test]
    fn dynamic_arrays_with_and_without_tao() {
        let mut buf = [0u8; 8];
        let mut w = BitWriter::new(&mut buf);
        w.write_dynamic_bytes(b"abc", 5, false);
        w.write_dynamic_bytes(b"xy", 7, true);
        let n = w.finish().unwrap();
        // 5 + 24 + 16 bits = 45 bits = 6 bytes.
        assert_eq!(n, 6);
        let mut r = BitReader::new(&buf[..n]);
        let len = r.read_dynamic_len(31, 5, false).unwrap();
        assert_eq!(len, 3);
        let mut a = [0u8; 3];
        r.read_bytes(&mut a).unwrap();
        assert_eq!(&a, b"abc");
        // TAO: whole bytes left (the 3 padding bits don't count).
        assert_eq!(r.read_dynamic_len(92, 7, true), Ok(2));
        assert_eq!(
            r.read_dynamic_len(1, 7, true),
            Err(DecodeError::ArrayTooLong)
        );
    }
}
