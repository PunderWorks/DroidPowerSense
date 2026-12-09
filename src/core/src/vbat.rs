//! Battery voltage from the IO6 ADC.
//!
//! IO6 reads VSW_CTRL through a 100 k / 10 k divider (÷ 11). VSW_CTRL is the battery voltage minus
//! the D_SW (B160) Schottky drop, so the battery voltage is VSW_CTRL plus that drop. The ADC path
//! works with the load switched off, which is when the INA237's VBUS (on VOUT) reads 0 V.

/// R_VBAT_TOP + R_VBAT_BOT over R_VBAT_BOT: (100 k + 10 k) / 10 k.
pub const DIVIDER_RATIO: u32 = 11;

/// Default D_SW forward drop at the board's own supply current, until the bench measures it.
pub const DEFAULT_DIODE_DROP_MV: u32 = 300;

/// VSW_CTRL in millivolts from the calibrated IO6 pin voltage.
pub fn vsw_ctrl_mv(pin_mv: u32) -> u32 {
    pin_mv.saturating_mul(DIVIDER_RATIO)
}

/// Battery voltage in millivolts: VSW_CTRL plus the D_SW drop. A pin reading of 0 means no
/// battery (or the remote switch is off and the board is running from USB), so it stays 0 rather
/// than reporting the diode drop as a battery.
pub fn battery_mv(pin_mv: u32, diode_drop_mv: u32) -> u32 {
    if pin_mv == 0 {
        return 0;
    }
    vsw_ctrl_mv(pin_mv).saturating_add(diode_drop_mv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divider_scales_by_eleven() {
        assert_eq!(vsw_ctrl_mv(2_000), 22_000);
    }

    #[test]
    fn full_scale_32v_fits_the_adc_range() {
        // 32 V at the board is about 2.9 V at the pin, inside ATTEN3's 0–3.3 V range.
        let pin_mv = 32_000 / DIVIDER_RATIO;
        assert!(pin_mv < 3_300);
    }

    #[test]
    fn battery_adds_the_diode_drop() {
        assert_eq!(battery_mv(2_000, 300), 22_300);
    }

    #[test]
    fn zero_pin_reading_is_no_battery() {
        assert_eq!(battery_mv(0, 300), 0);
    }

    #[test]
    fn does_not_overflow() {
        assert_eq!(vsw_ctrl_mv(u32::MAX), u32::MAX);
        assert_eq!(battery_mv(u32::MAX, 300), u32::MAX);
    }
}
