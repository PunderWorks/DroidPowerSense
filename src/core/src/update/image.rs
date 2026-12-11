//! Checks an ESP application image (the `.bin` espflash writes) as it streams in, the way ESP-IDF's
//! `esp_image_verify` does for what matters here: the header, the chip, the segment layout, the
//! XOR checksum and the appended SHA-256.
//!
//! esp-bootloader-esp-idf has no `esp_ota_end`, so DPS checks a received image itself before
//! selecting its slot. The bootloader checks it again at boot.
//!
//! The layout (ESP-IDF `esp_app_format.h`):
//! - a 24-byte header: magic `0xE9`, the segment count, flash settings, the entry point, then an
//!   extended part with the chip ID (bytes 12–13) and `hash_appended` (byte 23);
//! - each segment: an 8-byte header (load address, data length), then the data;
//! - zero padding so the checksum byte ends on a 16-byte boundary, then the checksum: `0xEF` XORed
//!   with every byte of segment data;
//! - with `hash_appended`, the SHA-256 of everything before it.

use sha2::{Digest, Sha256};

/// ESP-IDF's `ESP_IMAGE_HEADER_MAGIC`.
const MAGIC: u8 = 0xE9;
/// ESP-IDF's `ESP_IMAGE_MAX_SEGMENTS`.
const MAX_SEGMENTS: u8 = 16;
const HEADER_LEN: usize = 24;
const SEGMENT_HEADER_LEN: usize = 8;
const CHECKSUM_SEED: u8 = 0xEF;
const HASH_LEN: usize = 32;

/// The ESP32-C5's chip ID in the image header (espflash `Chip::id`).
pub const CHIP_ID_ESP32C5: u16 = 23;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    BadMagic,
    /// Built for another chip.
    WrongChip(u16),
    BadSegmentCount(u8),
    /// Without an appended SHA-256 there is nothing to check the data against.
    NoHash,
    /// Longer than the slot.
    TooLarge,
    /// Ended before the image did.
    Truncated,
    /// More bytes after the image.
    TrailingData,
    BadChecksum,
    BadHash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Header,
    SegmentHeader { left: u8 },
    SegmentData { left_after: u8, remaining: u32 },
    Padding,
    Checksum,
    Hash,
    Done,
    Failed(ImageError),
}

#[derive(Clone, Debug)]
pub struct ImageCheck {
    chip_id: u16,
    max_len: u32,
    state: State,
    pos: u32,
    /// Collects the header, a segment header or the hash.
    buf: [u8; HASH_LEN],
    buf_len: usize,
    checksum: u8,
    sha: Sha256,
}

impl ImageCheck {
    /// Checks an image for `chip_id` that must fit in `max_len` bytes (the slot).
    pub fn new(chip_id: u16, max_len: u32) -> Self {
        Self {
            chip_id,
            max_len,
            state: State::Header,
            pos: 0,
            buf: [0; HASH_LEN],
            buf_len: 0,
            checksum: CHECKSUM_SEED,
            sha: Sha256::new(),
        }
    }

    /// Feeds the next bytes. After an error, further bytes are ignored.
    pub fn feed(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            if matches!(self.state, State::Failed(_)) {
                return;
            }
            if self.pos as usize + data.len() > self.max_len as usize {
                self.state = State::Failed(ImageError::TooLarge);
                return;
            }
            // May consume nothing when it only changes state (a zero-length pad).
            let used = self.step(data);
            self.pos += used as u32;
            data = &data[used..];
        }
    }

    /// Consumes some of `data` in the current state; returns how many bytes.
    fn step(&mut self, data: &[u8]) -> usize {
        match self.state {
            State::Header => {
                let n = self.collect(data, HEADER_LEN);
                if self.buf_len == HEADER_LEN {
                    self.buf_len = 0;
                    self.state = self.check_header();
                }
                n
            }
            State::SegmentHeader { left } => {
                let n = self.collect(data, SEGMENT_HEADER_LEN);
                if self.buf_len == SEGMENT_HEADER_LEN {
                    self.buf_len = 0;
                    let len =
                        u32::from_le_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]);
                    self.state = State::SegmentData {
                        left_after: left - 1,
                        remaining: len,
                    };
                    if len == 0 {
                        self.state = Self::after_segment(left - 1);
                    }
                }
                n
            }
            State::SegmentData {
                left_after,
                remaining,
            } => {
                let n = data.len().min(remaining as usize);
                let chunk = &data[..n];
                self.checksum = chunk.iter().fold(self.checksum, |c, &b| c ^ b);
                self.sha.update(chunk);
                let remaining = remaining - n as u32;
                self.state = if remaining == 0 {
                    Self::after_segment(left_after)
                } else {
                    State::SegmentData {
                        left_after,
                        remaining,
                    }
                };
                n
            }
            State::Padding => {
                // Pad so the checksum byte's offset + 1 is a multiple of 16.
                let to_checksum = (15 - self.pos % 16) as usize;
                let n = data.len().min(to_checksum);
                self.sha.update(&data[..n]);
                if n == to_checksum {
                    self.state = State::Checksum;
                }
                n
            }
            State::Checksum => {
                self.sha.update(&data[..1]);
                self.state = if data[0] == self.checksum {
                    State::Hash
                } else {
                    State::Failed(ImageError::BadChecksum)
                };
                1
            }
            State::Hash => {
                let n = (HASH_LEN - self.buf_len).min(data.len());
                self.buf[self.buf_len..self.buf_len + n].copy_from_slice(&data[..n]);
                self.buf_len += n;
                if self.buf_len == HASH_LEN {
                    let digest = self.sha.clone().finalize();
                    self.state = if digest.as_slice() == self.buf {
                        State::Done
                    } else {
                        State::Failed(ImageError::BadHash)
                    };
                }
                n
            }
            State::Done => {
                self.state = State::Failed(ImageError::TrailingData);
                data.len()
            }
            State::Failed(_) => data.len(),
        }
    }

    /// Collects a header (24 or 8 bytes) into `buf`, hashing it; returns how many bytes it took.
    fn collect(&mut self, data: &[u8], want: usize) -> usize {
        let n = (want - self.buf_len).min(data.len());
        self.sha.update(&data[..n]);
        self.buf[self.buf_len..self.buf_len + n].copy_from_slice(&data[..n]);
        self.buf_len += n;
        n
    }

    fn check_header(&self) -> State {
        let h = &self.buf;
        let chip = u16::from_le_bytes([h[12], h[13]]);
        if h[0] != MAGIC {
            State::Failed(ImageError::BadMagic)
        } else if !(1..=MAX_SEGMENTS).contains(&h[1]) {
            State::Failed(ImageError::BadSegmentCount(h[1]))
        } else if chip != self.chip_id {
            State::Failed(ImageError::WrongChip(chip))
        } else if h[23] != 1 {
            State::Failed(ImageError::NoHash)
        } else {
            State::SegmentHeader { left: h[1] }
        }
    }

    /// After a segment: the next one, or the padding before the checksum (which may be empty).
    fn after_segment(left: u8) -> State {
        if left > 0 {
            State::SegmentHeader { left }
        } else {
            State::Padding
        }
    }

    /// The image length once it is complete and correct.
    pub fn finish(&self) -> Result<u32, ImageError> {
        match self.state {
            State::Done => Ok(self.pos),
            State::Failed(e) => Err(e),
            _ => Err(ImageError::Truncated),
        }
    }

    /// Bytes fed so far.
    pub fn len(&self) -> u32 {
        self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.pos == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds an image the way espflash lays one out.
    fn image(chip: u16, segments: &[&[u8]], hash: bool) -> Vec<u8> {
        let mut img = vec![MAGIC, segments.len() as u8, 2, 0x20];
        img.extend_from_slice(&0x4080_0000u32.to_le_bytes()); // entry
        img.extend_from_slice(&[0xEE, 0, 0, 0]); // wp pin, drive settings
        img.extend_from_slice(&chip.to_le_bytes());
        img.extend_from_slice(&[0; 9]);
        img.push(hash as u8);
        assert_eq!(img.len(), HEADER_LEN);
        let mut checksum = CHECKSUM_SEED;
        for (i, seg) in segments.iter().enumerate() {
            img.extend_from_slice(&(0x4200_0000u32 + i as u32 * 0x1000).to_le_bytes());
            img.extend_from_slice(&(seg.len() as u32).to_le_bytes());
            img.extend_from_slice(seg);
            checksum = seg.iter().fold(checksum, |c, &b| c ^ b);
        }
        while img.len() % 16 != 15 {
            img.push(0);
        }
        img.push(checksum);
        if hash {
            let digest = Sha256::digest(&img);
            img.extend_from_slice(digest.as_slice());
        }
        img
    }

    fn check(img: &[u8], chunk: usize) -> Result<u32, ImageError> {
        let mut c = ImageCheck::new(CHIP_ID_ESP32C5, 0x1F_0000);
        for piece in img.chunks(chunk) {
            c.feed(piece);
        }
        c.finish()
    }

    fn sample() -> Vec<u8> {
        let a: Vec<u8> = (0..1000u32).map(|i| (i * 13) as u8).collect();
        let b: Vec<u8> = (0..36u32).map(|i| (i * 7 + 1) as u8).collect();
        image(CHIP_ID_ESP32C5, &[&a, &b, &[]], true)
    }

    #[test]
    fn accepts_a_good_image_in_any_chunking() {
        let img = sample();
        for chunk in [1, 2, 7, 24, 256, img.len()] {
            assert_eq!(check(&img, chunk), Ok(img.len() as u32), "chunk {chunk}");
        }
    }

    #[test]
    fn handles_an_image_needing_no_padding() {
        // 24 + 8 + 7 = 39; one more segment byte puts the checksum at offset 47 (47 % 16 == 15).
        for len in 0..20 {
            let seg = vec![0x5A; len];
            let img = image(CHIP_ID_ESP32C5, &[&seg], true);
            assert_eq!(check(&img, 5), Ok(img.len() as u32), "segment of {len}");
        }
    }

    #[test]
    fn rejects_corruption_anywhere() {
        let good = sample();
        let mut data = good.clone();
        data[100] ^= 1; // segment data: checksum (and hash) wrong
        assert_eq!(check(&data, 64), Err(ImageError::BadChecksum));
        let mut pad = good.clone();
        let at = good.len() - HASH_LEN - 2; // padding: only the hash catches it
        pad[at] ^= 1;
        assert_eq!(check(&pad, 64), Err(ImageError::BadHash));
        let mut hash = good.clone();
        *hash.last_mut().unwrap() ^= 1;
        assert_eq!(check(&hash, 64), Err(ImageError::BadHash));
    }

    #[test]
    fn rejects_bad_headers() {
        let mut img = sample();
        img[0] = 0xE8;
        assert_eq!(check(&img, 64), Err(ImageError::BadMagic));
        let img = image(13, &[&[1, 2, 3, 4]], true); // ESP32-C6
        assert_eq!(check(&img, 64), Err(ImageError::WrongChip(13)));
        let img = image(CHIP_ID_ESP32C5, &[&[1, 2, 3, 4]], false);
        assert_eq!(check(&img, 64), Err(ImageError::NoHash));
        let mut img = sample();
        img[1] = 0;
        assert_eq!(check(&img, 64), Err(ImageError::BadSegmentCount(0)));
    }

    #[test]
    fn rejects_short_long_and_oversized() {
        let img = sample();
        assert_eq!(check(&img[..img.len() - 1], 64), Err(ImageError::Truncated));
        let mut long = img.clone();
        long.push(0);
        assert_eq!(check(&long, 64), Err(ImageError::TrailingData));
        let mut c = ImageCheck::new(CHIP_ID_ESP32C5, img.len() as u32 - 1);
        c.feed(&img);
        assert_eq!(c.finish(), Err(ImageError::TooLarge));
    }

    /// Checks a real image from `espflash save-image`, when one is given:
    /// `DPS_IMAGE=path/to/dps.bin cargo test -p dps-core real_image -- --ignored`.
    #[test]
    #[ignore]
    fn real_image() {
        let path = std::env::var("DPS_IMAGE").expect("DPS_IMAGE");
        let img = std::fs::read(path).unwrap();
        assert_eq!(check(&img, 256), Ok(img.len() as u32));
    }
}
