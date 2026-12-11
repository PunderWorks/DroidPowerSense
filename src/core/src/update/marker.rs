//! The update marker (PunderCAN docs/design.md, "Rollback"): written just before DPS switches to an
//! image it received over CAN, so the new image knows it came over CAN and which node sent it.
//!
//! It lives alone in the flash sector at [`ADDRESS`] (the third sector of the `nvs` partition; the
//! parameter record uses the first two), and survives every kind of reset. Writing it means erasing
//! that sector and programming [`Marker::encode`]; clearing it means erasing the sector. An erased
//! sector reads as no marker.

use crate::crc::crc32;

/// Flash address of the marker's sector.
pub const ADDRESS: u32 = 0xB000;
/// The sector the marker owns; erase it whole.
pub const SECTOR_SIZE: u32 = 0x1000;
/// Bytes [`Marker::encode`] writes and [`Marker::decode`] reads.
pub const SIZE: usize = 16;

const MAGIC: [u8; 4] = *b"DPUM";

/// The slot an update wrote and the node that sent it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marker {
    /// Flash address of the OTA slot the new image was written to.
    pub slot_address: u32,
    /// The node to hear from before confirming: `BeginFirmwareUpdate`'s `source_node_id`, or the
    /// node that sent the request when that is 0.
    pub source_node: u8,
}

impl Marker {
    /// Layout: magic "DPUM", slot address (u32 LE), source node, 3 zero bytes, CRC-32 of the
    /// first 12 bytes (u32 LE).
    pub fn encode(&self) -> [u8; SIZE] {
        let mut b = [0u8; SIZE];
        b[..4].copy_from_slice(&MAGIC);
        b[4..8].copy_from_slice(&self.slot_address.to_le_bytes());
        b[8] = self.source_node;
        let crc = crc32(&b[..12]);
        b[12..].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// The marker in `bytes` (at least [`SIZE`] long), or `None` for erased flash, a torn write
    /// or anything else that isn't a whole marker.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let b = bytes.get(..SIZE)?;
        if b[..4] != MAGIC || b[9..12] != [0; 3] {
            return None;
        }
        if crc32(&b[..12]).to_le_bytes() != b[12..16] {
            return None;
        }
        let source_node = b[8];
        if !(1..=127).contains(&source_node) {
            return None;
        }
        Some(Self {
            slot_address: u32::from_le_bytes(b[4..8].try_into().ok()?),
            source_node,
        })
    }
}

/// The marker sector must stay inside `nvs` (0x9000..0xD000) and clear of the parameter record.
const _: () = assert!(ADDRESS >= 0xB000 && ADDRESS + SECTOR_SIZE <= 0xD000);

#[cfg(test)]
mod tests {
    use super::*;

    const M: Marker = Marker {
        slot_address: 0x20_0000,
        source_node: 10,
    };

    #[test]
    fn round_trips() {
        assert_eq!(Marker::decode(&M.encode()), Some(M));
        // A whole sector read decodes from its start.
        let mut sector = vec![0xFF; SECTOR_SIZE as usize];
        sector[..SIZE].copy_from_slice(&M.encode());
        assert_eq!(Marker::decode(&sector), Some(M));
    }

    #[test]
    fn erased_or_short_is_none() {
        assert_eq!(Marker::decode(&[0xFF; SIZE]), None);
        assert_eq!(Marker::decode(&M.encode()[..SIZE - 1]), None);
    }

    #[test]
    fn any_flipped_bit_is_none() {
        let good = M.encode();
        for byte in 0..SIZE {
            for bit in 0..8 {
                let mut b = good;
                b[byte] ^= 1 << bit;
                assert_eq!(Marker::decode(&b), None, "byte {byte} bit {bit}");
            }
        }
    }

    #[test]
    fn rejects_an_impossible_source_node() {
        for node in [0, 128, 255] {
            let m = Marker {
                source_node: node,
                ..M
            };
            assert_eq!(Marker::decode(&m.encode()), None, "node {node}");
        }
    }
}
