//! The PunderWorks CAN bit timing: 1 Mbit/s, sampling at 80 % (PunderCAN docs/design.md).
//!
//! 80 % is the one sample point every PunderWorks node can share: the ESP32-S3 and C3 TWAI reach
//! it with 20 time quanta (1 + 15 + 4), and 87.5 % isn't usable on them. The firmware builds its
//! `esp_hal::canfd::Timing` from [`BUS`] and checks it against esp-hal's limits at compile time.

/// One set of nominal bit timing values, as the ESP32-C5 TWAI (CTU CAN FD) takes them: the
/// prescaler is the divider itself, and every segment is in time quanta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitTiming {
    pub prescaler: u8,
    pub propagation_segment: u8,
    pub phase_segment_1: u8,
    pub phase_segment_2: u8,
    pub sync_jump_width: u8,
}

/// The TWAI function clock: the 80 MHz PLL (esp-hal's default `ClockSource::PllF80m`).
pub const CLOCK_HZ: u32 = 80_000_000;

/// 80 MHz / 4 = 20 MHz quanta, 20 tq per bit (1 + 10 + 5 + 4): 1 Mbit/s, sampling at 16/20 = 80 %.
/// SJW 3 matches the S3/C3 setting.
pub const BUS: BitTiming = BitTiming {
    prescaler: 4,
    propagation_segment: 10,
    phase_segment_1: 5,
    phase_segment_2: 4,
    sync_jump_width: 3,
};

// The resynchronization jump can't exceed either phase segment.
const _: () = assert!(
    BUS.sync_jump_width <= BUS.phase_segment_1 && BUS.sync_jump_width <= BUS.phase_segment_2
);

impl BitTiming {
    /// Time quanta per bit, including the sync segment.
    pub const fn quanta(&self) -> u32 {
        1 + self.propagation_segment as u32
            + self.phase_segment_1 as u32
            + self.phase_segment_2 as u32
    }

    pub const fn bit_rate(&self, clock_hz: u32) -> u32 {
        clock_hz / (self.prescaler as u32 * self.quanta())
    }

    /// Where the bit is sampled, in per mille of the bit time.
    pub const fn sample_point_permille(&self) -> u32 {
        (1 + self.propagation_segment as u32 + self.phase_segment_1 as u32) * 1_000 / self.quanta()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_is_one_mbit_sampling_at_80_percent() {
        assert_eq!(BUS.quanta(), 20);
        assert_eq!(BUS.bit_rate(CLOCK_HZ), 1_000_000);
        assert_eq!(
            CLOCK_HZ % (BUS.prescaler as u32 * BUS.quanta()),
            0,
            "exact, no rounding"
        );
        assert_eq!(BUS.sample_point_permille(), 800);
    }

    #[test]
    fn the_old_timing_sampled_at_81_percent() {
        let old = BitTiming {
            prescaler: 5,
            propagation_segment: 7,
            phase_segment_1: 5,
            phase_segment_2: 3,
            sync_jump_width: 3,
        };
        assert_eq!(old.bit_rate(CLOCK_HZ), 1_000_000);
        assert_eq!(old.sample_point_permille(), 812);
    }
}
