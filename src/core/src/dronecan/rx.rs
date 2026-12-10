//! Reassembling incoming transfers.
//!
//! The board receives service requests addressed to it (some, like `param.GetSet` with a name,
//! span several frames) and ignores everything else. Each multi-frame transfer in progress holds a
//! slot keyed by (kind, data type, source node). This follows libcanard's receive logic for a
//! single interface: a start frame (re)starts its slot, later frames must carry the same transfer
//! ID and the expected toggle, a transfer idle for 2 s is dropped, and the CRC is checked at the
//! end.

use super::crc::TransferCrc;
use super::frame::{Frame, Header, TransferKind};

/// A transfer is abandoned when its next frame is this late (libcanard's TRANSFER_TIMEOUT).
pub const TRANSFER_TIMEOUT_MS: u32 = 2000;

/// A complete transfer. `payload` borrows the reassembler's buffer until the next frame.
#[derive(Debug, PartialEq, Eq)]
pub struct Transfer<'a> {
    pub header: Header,
    pub transfer_id: u8,
    pub payload: &'a [u8],
}

/// Why a frame was dropped. None of these need more than a counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxError {
    /// No tail byte.
    EmptyFrame,
    /// A continuation frame with no transfer in progress (its start was missed or timed out).
    MissedStart,
    WrongToggle,
    UnexpectedTransferId,
    /// A multi-frame start too short to hold the CRC and any payload.
    ShortFrame,
    /// Longer than the slot buffer.
    TooLong,
    BadCrc,
    /// Every slot is busy with a live transfer.
    NoSlot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    kind: TransferKind,
    data_type_id: u16,
    source: u8,
}

struct Slot<const CAP: usize> {
    key: Option<Key>,
    transfer_id: u8,
    next_toggle: bool,
    last_ms: u32,
    expected_crc: u16,
    crc: TransferCrc,
    len: usize,
    buf: [u8; CAP],
}

impl<const CAP: usize> Slot<CAP> {
    const EMPTY: Self = Self {
        key: None,
        transfer_id: 0,
        next_toggle: false,
        last_ms: 0,
        expected_crc: 0,
        crc: TransferCrc::new(),
        len: 0,
        buf: [0; CAP],
    };

    fn stale(&self, now_ms: u32) -> bool {
        now_ms.wrapping_sub(self.last_ms) > TRANSFER_TIMEOUT_MS
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), RxError> {
        if self.len + bytes.len() > CAP {
            self.key = None;
            return Err(RxError::TooLong);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        self.crc.add(bytes);
        Ok(())
    }
}

/// `SLOTS` multi-frame transfers in progress at once, each up to `CAP` payload bytes.
pub struct Reassembler<const SLOTS: usize, const CAP: usize> {
    local_node_id: u8,
    slots: [Slot<CAP>; SLOTS],
    single: [u8; 7],
}

impl<const SLOTS: usize, const CAP: usize> Reassembler<SLOTS, CAP> {
    pub fn new(local_node_id: u8) -> Self {
        Self {
            local_node_id,
            slots: [const { Slot::EMPTY }; SLOTS],
            single: [0; 7],
        }
    }

    /// Feeds one received frame. `signature` returns the data type signature for transfers this
    /// node wants (by header), or `None` to ignore them. Service transfers addressed to another
    /// node are ignored too. Returns the transfer when this frame completes one.
    pub fn accept(
        &mut self,
        frame: &Frame,
        now_ms: u32,
        signature: impl Fn(&Header) -> Option<u64>,
    ) -> Result<Option<Transfer<'_>>, RxError> {
        let header = frame.header();
        let tail = frame.tail().ok_or(RxError::EmptyFrame)?;
        if header.kind != TransferKind::Message && header.destination != self.local_node_id {
            return Ok(None);
        }
        let Some(sig) = signature(&header) else {
            return Ok(None);
        };
        let data = &frame.data()[..frame.data().len() - 1];

        if tail.start && tail.end {
            self.single[..data.len()].copy_from_slice(data);
            return Ok(Some(Transfer {
                header,
                transfer_id: tail.transfer_id,
                payload: &self.single[..data.len()],
            }));
        }

        let key = Key {
            kind: header.kind,
            data_type_id: header.data_type_id,
            source: header.source,
        };

        if tail.start {
            if data.len() <= 2 {
                return Err(RxError::ShortFrame);
            }
            if tail.toggle {
                return Err(RxError::WrongToggle);
            }
            let i = self.slot_for_start(key, now_ms).ok_or(RxError::NoSlot)?;
            let slot = &mut self.slots[i];
            slot.key = Some(key);
            slot.transfer_id = tail.transfer_id;
            slot.next_toggle = true;
            slot.last_ms = now_ms;
            slot.expected_crc = u16::from_le_bytes([data[0], data[1]]);
            slot.crc = TransferCrc::for_signature(sig);
            slot.len = 0;
            slot.push(&data[2..])?;
            return Ok(None);
        }

        let i = self
            .slots
            .iter()
            .position(|s| s.key == Some(key))
            .ok_or(RxError::MissedStart)?;
        let slot = &mut self.slots[i];
        if slot.stale(now_ms) {
            slot.key = None;
            return Err(RxError::MissedStart);
        }
        if tail.transfer_id != slot.transfer_id {
            return Err(RxError::UnexpectedTransferId);
        }
        if tail.toggle != slot.next_toggle {
            return Err(RxError::WrongToggle);
        }
        slot.push(data)?;
        slot.last_ms = now_ms;
        slot.next_toggle = !slot.next_toggle;
        if !tail.end {
            return Ok(None);
        }
        slot.key = None;
        if slot.crc.value() != slot.expected_crc {
            return Err(RxError::BadCrc);
        }
        Ok(Some(Transfer {
            header,
            transfer_id: tail.transfer_id,
            payload: &slot.buf[..slot.len],
        }))
    }

    /// The slot already used by `key`, else a free or stale one.
    fn slot_for_start(&self, key: Key, now_ms: u32) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.key == Some(key))
            .or_else(|| self.slots.iter().position(|s| s.key.is_none()))
            .or_else(|| self.slots.iter().position(|s| s.stale(now_ms)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dronecan::frame::priority;
    use crate::dronecan::tx::frames;

    const ME: u8 = 61;
    const SIG: u64 = 0xA7B6_22F9_39D1_A4D5;

    fn request(source: u8, dtid: u16) -> Header {
        Header {
            priority: priority::MEDIUM,
            kind: TransferKind::Request,
            data_type_id: dtid,
            source,
            destination: ME,
        }
    }

    fn want_all(_: &Header) -> Option<u64> {
        Some(SIG)
    }

    fn payload(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + 3) as u8).collect()
    }

    /// Feeds every frame; returns the payload of the transfer the last one completed.
    fn feed(rx: &mut Reassembler<2, 256>, fs: &[Frame], now: u32) -> Option<Vec<u8>> {
        let mut out = None;
        for f in fs {
            out = rx
                .accept(f, now, want_all)
                .unwrap()
                .map(|t| t.payload.to_vec());
        }
        out
    }

    #[test]
    fn single_frame_transfer() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let fs: Vec<Frame> = frames(&request(10, 221), 4, SIG, &[3]).collect();
        let t = rx.accept(&fs[0], 0, want_all).unwrap().unwrap();
        assert_eq!(t.payload, &[3]);
        assert_eq!(t.transfer_id, 4);
        assert_eq!(t.header, request(10, 221));
    }

    #[test]
    fn multi_frame_round_trip() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        for n in [8, 13, 14, 100, 224] {
            let p = payload(n);
            let fs: Vec<Frame> = frames(&request(10, 11), 7, SIG, &p).collect();
            assert_eq!(feed(&mut rx, &fs, 0), Some(p), "{n} bytes");
        }
    }

    #[test]
    fn interleaved_sources_use_separate_slots() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let a = payload(20);
        let b: Vec<u8> = payload(30).iter().map(|x| x ^ 0xFF).collect();
        let fa: Vec<Frame> = frames(&request(10, 11), 1, SIG, &a).collect();
        let fb: Vec<Frame> = frames(&request(20, 11), 2, SIG, &b).collect();
        let mut done = Vec::new();
        for i in 0..fa.len().max(fb.len()) {
            for f in [fa.get(i), fb.get(i)].into_iter().flatten() {
                if let Some(t) = rx.accept(f, 0, want_all).unwrap() {
                    done.push(t.payload.to_vec());
                }
            }
        }
        assert_eq!(done, vec![a, b]);
    }

    #[test]
    fn ignores_other_destinations_and_unwanted_types() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let mut h = request(10, 11);
        h.destination = 62;
        let f = frames(&h, 0, SIG, &[1]).next().unwrap();
        assert_eq!(rx.accept(&f, 0, want_all), Ok(None));
        let f = frames(&request(10, 99), 0, SIG, &[1]).next().unwrap();
        assert_eq!(rx.accept(&f, 0, |_| None), Ok(None));
    }

    #[test]
    fn bad_crc_is_rejected() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let p = payload(20);
        let mut fs: Vec<Frame> = frames(&request(10, 11), 0, SIG, &p).collect();
        fs[1].data[0] ^= 1;
        let last = fs.pop().unwrap();
        assert_eq!(feed(&mut rx, &fs, 0), None);
        assert_eq!(rx.accept(&last, 0, want_all), Err(RxError::BadCrc));
    }

    #[test]
    fn wrong_signature_fails_crc() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let p = payload(20);
        let fs: Vec<Frame> = frames(&request(10, 11), 0, SIG ^ 1, &p).collect();
        let (last, rest) = fs.split_last().unwrap();
        feed(&mut rx, rest, 0);
        assert_eq!(rx.accept(last, 0, want_all), Err(RxError::BadCrc));
    }

    #[test]
    fn missed_start_and_wrong_toggle() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let fs: Vec<Frame> = frames(&request(10, 11), 0, SIG, &payload(30)).collect();
        assert_eq!(rx.accept(&fs[1], 0, want_all), Err(RxError::MissedStart));
        rx.accept(&fs[0], 0, want_all).unwrap();
        assert_eq!(rx.accept(&fs[2], 0, want_all), Err(RxError::WrongToggle));
    }

    #[test]
    fn unexpected_transfer_id() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let a: Vec<Frame> = frames(&request(10, 11), 0, SIG, &payload(30)).collect();
        let b: Vec<Frame> = frames(&request(10, 11), 1, SIG, &payload(30)).collect();
        rx.accept(&a[0], 0, want_all).unwrap();
        assert_eq!(
            rx.accept(&b[1], 0, want_all),
            Err(RxError::UnexpectedTransferId)
        );
    }

    #[test]
    fn a_new_start_restarts_the_slot() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let a: Vec<Frame> = frames(&request(10, 11), 0, SIG, &payload(30)).collect();
        let b = payload(40);
        let fb: Vec<Frame> = frames(&request(10, 11), 1, SIG, &b).collect();
        rx.accept(&a[0], 0, want_all).unwrap();
        rx.accept(&a[1], 0, want_all).unwrap();
        assert_eq!(feed(&mut rx, &fb, 0), Some(b));
    }

    #[test]
    fn stale_transfers_time_out() {
        let mut rx = Reassembler::<2, 256>::new(ME);
        let fs: Vec<Frame> = frames(&request(10, 11), 0, SIG, &payload(30)).collect();
        rx.accept(&fs[0], 1000, want_all).unwrap();
        assert_eq!(
            rx.accept(&fs[1], 1000 + TRANSFER_TIMEOUT_MS + 1, want_all),
            Err(RxError::MissedStart)
        );
    }

    #[test]
    fn slots_run_out_until_one_goes_stale() {
        let mut rx = Reassembler::<1, 256>::new(ME);
        let a: Vec<Frame> = frames(&request(10, 11), 0, SIG, &payload(30)).collect();
        let b: Vec<Frame> = frames(&request(20, 11), 0, SIG, &payload(30)).collect();
        rx.accept(&a[0], 0, want_all).unwrap();
        assert_eq!(rx.accept(&b[0], 100, want_all), Err(RxError::NoSlot));
        assert_eq!(
            rx.accept(&b[0], TRANSFER_TIMEOUT_MS + 1, want_all),
            Ok(None)
        );
    }

    #[test]
    fn too_long_and_short_frames() {
        let mut rx = Reassembler::<1, 16>::new(ME);
        let fs: Vec<Frame> = frames(&request(10, 11), 0, SIG, &payload(30)).collect();
        rx.accept(&fs[0], 0, want_all).unwrap();
        rx.accept(&fs[1], 0, want_all).unwrap();
        assert_eq!(rx.accept(&fs[2], 0, want_all), Err(RxError::TooLong));

        let short = Frame::new(request(10, 11).can_id(), &[0x12, 0x34, 0x80]).unwrap();
        assert_eq!(rx.accept(&short, 0, want_all), Err(RxError::ShortFrame));
        let empty = Frame::new(request(10, 11).can_id(), &[]).unwrap();
        assert_eq!(rx.accept(&empty, 0, want_all), Err(RxError::EmptyFrame));
    }
}
