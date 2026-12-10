//! IEEE 754 half-precision conversion, bit-for-bit as libcanard does it
//! (`canardConvertNativeFloatToFloat16` / `canardConvertFloat16ToNativeFloat`): round to nearest,
//! overflow to infinity, NaN to 0x7FFF.

pub fn from_f32(value: f32) -> u16 {
    const F32_INF: u32 = 255 << 23;
    const F16_INF: u32 = 31 << 23;
    const MAGIC: u32 = 15 << 23;
    const ROUND_MASK: u32 = 0xFFFF_F000;

    let bits = value.to_bits();
    let sign = bits & 0x8000_0000;
    let mut u = bits ^ sign;
    let out = if u >= F32_INF {
        if u > F32_INF { 0x7FFF } else { 0x7C00 }
    } else {
        u &= ROUND_MASK;
        u = (f32::from_bits(u) * f32::from_bits(MAGIC)).to_bits();
        u = u.wrapping_sub(ROUND_MASK);
        if u > F16_INF {
            u = F16_INF;
        }
        (u >> 13) as u16
    };
    out | (sign >> 16) as u16
}

pub fn to_f32(value: u16) -> f32 {
    const MAGIC: u32 = (254 - 15) << 23;
    const WAS_INF_NAN: u32 = (127 + 16) << 23;

    let mut f = f32::from_bits(((value & 0x7FFF) as u32) << 13) * f32::from_bits(MAGIC);
    if f >= f32::from_bits(WAS_INF_NAN) {
        f = f32::from_bits(f.to_bits() | (255 << 23));
    }
    f32::from_bits(f.to_bits() | (((value & 0x8000) as u32) << 16))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors from libcanard's tests/test_float16.cpp.

    #[test]
    fn from_native() {
        assert_eq!(from_f32(0.0), 0b0000_0000_0000_0000);
        assert_eq!(from_f32(1.0), 0b0011_1100_0000_0000);
        assert_eq!(from_f32(-2.0), 0b1100_0000_0000_0000);
        assert_eq!(from_f32(999_999.0), 0b0111_1100_0000_0000);
        assert_eq!(from_f32(-65519.0), 0b1111_1011_1111_1111);
        assert_eq!(from_f32(f32::NAN), 0b0111_1111_1111_1111);
    }

    #[test]
    fn to_native() {
        assert_eq!(to_f32(0b0000_0000_0000_0000), 0.0);
        assert_eq!(to_f32(0b0011_1100_0000_0000), 1.0);
        assert_eq!(to_f32(0b1100_0000_0000_0000), -2.0);
        assert_eq!(to_f32(0b1111_1011_1111_1111), -65504.0);
        assert!(to_f32(0b0111_1100_0000_0000).is_infinite());
        assert!(to_f32(0b0111_1111_1111_1111).is_nan());
    }

    #[test]
    fn back_and_forth() {
        let mut x = -1000.0f32;
        while x <= 1000.0 {
            assert_eq!(to_f32(from_f32(x)), x);
            x += 0.5;
        }
    }

    #[test]
    fn rounds_to_nearest() {
        // Near 24 V, float16 steps are 1/64 V.
        assert_eq!(to_f32(from_f32(24.61)), 24.609375);
        assert_eq!(to_f32(from_f32(24.62)), 24.625);
    }
}
