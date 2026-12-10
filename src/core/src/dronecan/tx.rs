//! Splitting a transfer into CAN frames.
//!
//! A payload of up to 7 bytes goes in one frame with no CRC. A longer one is preceded by the
//! 2-byte transfer CRC (little-endian) and the stream is cut into 7-byte pieces, each followed by
//! a tail byte: start-of-transfer on the first, end-of-transfer on the last, and a toggle bit that
//! alternates from 0.

use super::crc::TransferCrc;
use super::frame::{Frame, Header, TailByte};

/// The 5-bit transfer ID a node keeps per outgoing message type (and per request type and
/// destination). Responses reuse the request's ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferId(u8);

impl TransferId {
    pub fn new(value: u8) -> Self {
        Self(value & 0x1F)
    }

    pub fn value(self) -> u8 {
        self.0
    }

    /// Returns the current ID and advances to the next, wrapping after 31.
    pub fn take_next(&mut self) -> u8 {
        let id = self.0;
        self.0 = (self.0 + 1) & 0x1F;
        id
    }
}

/// The frames of one transfer, in order.
pub struct Frames<'a> {
    can_id: u32,
    transfer_id: u8,
    payload: &'a [u8],
    crc: [u8; 2],
    /// Position in the CRC-prefixed stream (multi-frame) or 0/1 (single frame: done or not).
    pos: usize,
    multi: bool,
    toggle: bool,
    done: bool,
}

/// Frames for `payload`, sent with `header` and `transfer_id`. `signature` is the data type
/// signature, needed only for multi-frame transfers.
pub fn frames<'a>(
    header: &Header,
    transfer_id: u8,
    signature: u64,
    payload: &'a [u8],
) -> Frames<'a> {
    let multi = payload.len() > 7;
    let crc = if multi {
        let mut crc = TransferCrc::for_signature(signature);
        crc.add(payload);
        crc.value().to_le_bytes()
    } else {
        [0, 0]
    };
    Frames {
        can_id: header.can_id(),
        transfer_id: transfer_id & 0x1F,
        payload,
        crc,
        pos: 0,
        multi,
        toggle: false,
        done: false,
    }
}

impl Frames<'_> {
    fn stream_len(&self) -> usize {
        self.payload.len() + 2
    }

    fn stream_byte(&self, i: usize) -> u8 {
        if i < 2 {
            self.crc[i]
        } else {
            self.payload[i - 2]
        }
    }
}

impl Iterator for Frames<'_> {
    type Item = Frame;

    fn next(&mut self) -> Option<Frame> {
        if self.done {
            return None;
        }
        let mut data = [0u8; 8];
        if !self.multi {
            let n = self.payload.len();
            data[..n].copy_from_slice(self.payload);
            data[n] = TailByte {
                start: true,
                end: true,
                toggle: false,
                transfer_id: self.transfer_id,
            }
            .to_byte();
            self.done = true;
            return Frame::new(self.can_id, &data[..n + 1]);
        }
        let start = self.pos == 0;
        let n = (self.stream_len() - self.pos).min(7);
        for (k, slot) in data.iter_mut().take(n).enumerate() {
            *slot = self.stream_byte(self.pos + k);
        }
        self.pos += n;
        let end = self.pos == self.stream_len();
        data[n] = TailByte {
            start,
            end,
            toggle: self.toggle,
            transfer_id: self.transfer_id,
        }
        .to_byte();
        self.toggle = !self.toggle;
        self.done = end;
        Frame::new(self.can_id, &data[..n + 1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dronecan::frame::{TailByte, priority};

    const SIG: u64 = 0x0123_4567_89AB_CDEF;

    fn header() -> Header {
        Header::message(priority::MEDIUM, 1092, 61)
    }

    #[test]
    fn transfer_id_wraps() {
        let mut t = TransferId::new(30);
        assert_eq!(t.take_next(), 30);
        assert_eq!(t.take_next(), 31);
        assert_eq!(t.take_next(), 0);
        assert_eq!(TransferId::new(37).value(), 5);
    }

    #[test]
    fn single_frame() {
        let f: Vec<Frame> = frames(&header(), 3, SIG, &[1, 2, 3, 4, 5, 6, 7]).collect();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].data(), &[1, 2, 3, 4, 5, 6, 7, 0xC0 | 3]);
        assert_eq!(f[0].id, header().can_id());
    }

    #[test]
    fn empty_payload_is_one_tail_byte() {
        let f: Vec<Frame> = frames(&header(), 0, SIG, &[]).collect();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].data(), &[0xC0]);
    }

    #[test]
    fn eight_bytes_need_two_frames() {
        let payload = [10, 11, 12, 13, 14, 15, 16, 17];
        let f: Vec<Frame> = frames(&header(), 9, SIG, &payload).collect();
        let mut crc = TransferCrc::for_signature(SIG);
        crc.add(&payload);
        let [lo, hi] = crc.value().to_le_bytes();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].data(), &[lo, hi, 10, 11, 12, 13, 14, 0x80 | 9]);
        assert_eq!(f[1].data(), &[15, 16, 17, 0x40 | 0x20 | 9]);
    }

    #[test]
    fn long_transfer_toggles_and_ends() {
        let payload: Vec<u8> = (0..55).collect();
        let f: Vec<Frame> = frames(&header(), 31, SIG, &payload).collect();
        // 57 stream bytes in 7-byte pieces: 9 frames.
        assert_eq!(f.len(), 9);
        for (i, frame) in f.iter().enumerate() {
            let t = frame.tail().unwrap();
            assert_eq!(t.start, i == 0);
            assert_eq!(t.end, i == f.len() - 1);
            assert_eq!(t.toggle, i % 2 == 1);
            assert_eq!(t.transfer_id, 31);
        }
        let stream: Vec<u8> = f
            .iter()
            .flat_map(|fr| fr.data()[..fr.data().len() - 1].to_vec())
            .collect();
        assert_eq!(&stream[2..], &payload[..]);
        assert!(TailByte::from_byte(*f[8].data().last().unwrap()).end);
    }
}
