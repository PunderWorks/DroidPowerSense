//! Test images, shared by the update tests.

use sha2::{Digest, Sha256};

use super::descriptor::AppDescriptor;
use super::image::{CHECKSUM_SEED, HEADER_LEN, MAGIC};

/// Builds an image the way espflash lays one out.
pub fn image(chip: u16, segments: &[&[u8]], hash: bool) -> Vec<u8> {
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

/// A descriptor's 80 bytes, as they sit in an image.
pub fn descriptor_bytes(d: &AppDescriptor) -> [u8; 80] {
    // SAFETY: AppDescriptor is repr(C), 80 bytes, with no padding (the offsets are asserted).
    unsafe { core::mem::transmute(*d) }
}

/// An ESP32-C5 image `len_hint` bytes long or a little more, carrying `descriptors` (at 4-byte
/// aligned offsets, as the linker places them).
pub fn app_image(descriptors: &[AppDescriptor], len_hint: usize) -> Vec<u8> {
    let mut seg = Vec::new();
    for d in descriptors {
        seg.extend_from_slice(&descriptor_bytes(d));
    }
    let mut i = 0u32;
    while seg.len() < len_hint {
        seg.push((i.wrapping_mul(2_654_435_761) >> 24) as u8);
        i += 1;
    }
    image(super::image::CHIP_ID_ESP32C5, &[&seg], true)
}
