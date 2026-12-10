//! The two DroneCAN checksums.

/// The multi-frame transfer CRC: CRC-16-CCITT-FALSE (poly 0x1021, init 0xFFFF), first fed the
/// data type signature (8 bytes, little-endian) and then the payload. Single-frame transfers
/// carry no CRC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferCrc(u16);

impl TransferCrc {
    pub const fn new() -> Self {
        Self(0xFFFF)
    }

    /// A CRC already fed `signature`, ready for the payload.
    pub fn for_signature(signature: u64) -> Self {
        let mut crc = Self::new();
        crc.add(&signature.to_le_bytes());
        crc
    }

    pub fn add(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= (byte as u16) << 8;
            for _ in 0..8 {
                self.0 = if self.0 & 0x8000 != 0 {
                    (self.0 << 1) ^ 0x1021
                } else {
                    self.0 << 1
                };
            }
        }
    }

    pub fn value(self) -> u16 {
        self.0
    }
}

impl Default for TransferCrc {
    fn default() -> Self {
        Self::new()
    }
}

/// CRC-64-WE, the hash behind DSDL data type signatures (poly 0x42F0E1EBA9EA3693, init and xor-out
/// all ones). Used by the signature tests to check the constants against the `.uavcan` files.
#[derive(Clone, Copy, Debug)]
pub struct Crc64We(u64);

impl Crc64We {
    const POLY: u64 = 0x42F0_E1EB_A9EA_3693;

    pub fn new() -> Self {
        Self(u64::MAX)
    }

    /// Continues from a finished value (`extend_from` in pydronecan's `Signature`).
    pub fn extend(value: u64) -> Self {
        Self(value ^ u64::MAX)
    }

    pub fn add(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= (byte as u64) << 56;
            for _ in 0..8 {
                self.0 = if self.0 & (1 << 63) != 0 {
                    (self.0 << 1) ^ Self::POLY
                } else {
                    self.0 << 1
                };
            }
        }
    }

    pub fn value(self) -> u64 {
        self.0 ^ u64::MAX
    }
}

impl Default for Crc64We {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_crc_matches_libcanard() {
        // libcanard tests/test_crc.cpp.
        let mut crc = TransferCrc::new();
        crc.add(b"1");
        crc.add(b"2");
        crc.add(b"3");
        assert_eq!(crc.value(), 0x5BCE);
        crc.add(b"456789");
        assert_eq!(crc.value(), 0x29B1);
    }

    #[test]
    fn crc64we_check_value() {
        // pydronecan dsdl/signature.py self-check (the catalogue check value for "123456789").
        let mut crc = Crc64We::new();
        crc.add(b"123");
        crc.add(b"456789");
        assert_eq!(crc.value(), 0x62EC_59E3_F1A4_F00A);
    }

    #[test]
    fn crc64we_extend_continues() {
        let mut a = Crc64We::new();
        a.add(b"123");
        let mut b = Crc64We::extend(a.value());
        b.add(b"456789");
        assert_eq!(b.value(), 0x62EC_59E3_F1A4_F00A);
    }
}
