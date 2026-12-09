//! INA237 register map, configuration words and unit conversions.
//!
//! References are to the INA237 datasheet (SBOSA20A, PCB/datasheets/INA237.pdf): register map
//! Table 7-3, field descriptions Tables 7-5 to 7-20, and current and power calculations §8.1.2.
//! The I²C transfers themselves are in the firmware; this module only builds and decodes words.

/// I²C address with A1 = A0 = GND (Table 7-2).
pub const ADDRESS: u8 = 0x40;

/// MANUFACTURER_ID reads back "TI" in ASCII (Table 7-20).
pub const MANUFACTURER_ID_TI: u16 = 0x5449;

/// R_SHUNT on the board: 1 mΩ between VSW_OUT and VOUT.
pub const BOARD_SHUNT_MICRO_OHM: u32 = 1_000;

/// Register addresses (Table 7-3).
pub mod reg {
    pub const CONFIG: u8 = 0x00;
    pub const ADC_CONFIG: u8 = 0x01;
    pub const SHUNT_CAL: u8 = 0x02;
    pub const VSHUNT: u8 = 0x04;
    pub const VBUS: u8 = 0x05;
    pub const DIETEMP: u8 = 0x06;
    pub const CURRENT: u8 = 0x07;
    /// 24 bits wide; every other register is 16.
    pub const POWER: u8 = 0x08;
    pub const DIAG_ALRT: u8 = 0x0B;
    pub const SOVL: u8 = 0x0C;
    pub const SUVL: u8 = 0x0D;
    pub const BOVL: u8 = 0x0E;
    pub const BUVL: u8 = 0x0F;
    pub const TEMP_LIMIT: u8 = 0x10;
    pub const PWR_LIMIT: u8 = 0x11;
    pub const MANUFACTURER_ID: u8 = 0x3E;
}

/// Shunt full-scale range (CONFIG.ADCRANGE, Table 7-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdcRange {
    /// ±163.84 mV, 5 µV per LSB. With the 1 mΩ shunt: ±163.84 A.
    Wide = 0,
    /// ±40.96 mV, 1.25 µV per LSB. With the 1 mΩ shunt: ±40.96 A.
    Narrow = 1,
}

impl AdcRange {
    /// Shunt-voltage LSB (VSHUNT, SOVL, SUVL) in nanovolts.
    pub fn shunt_lsb_nv(self) -> u32 {
        match self {
            AdcRange::Wide => 5_000,
            AdcRange::Narrow => 1_250,
        }
    }
}

/// Operating mode (ADC_CONFIG.MODE, Table 7-6). Only the modes the firmware uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Shutdown = 0x0,
    /// Continuous bus voltage, shunt voltage and temperature.
    ContinuousAll = 0xF,
}

/// Conversion time for one channel (ADC_CONFIG.VBUSCT / VSHCT / VTCT, Table 7-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversionTime {
    Us50 = 0,
    Us84 = 1,
    Us150 = 2,
    Us280 = 3,
    Us540 = 4,
    Us1052 = 5,
    Us2074 = 6,
    Us4120 = 7,
}

impl ConversionTime {
    pub fn micros(self) -> u32 {
        match self {
            ConversionTime::Us50 => 50,
            ConversionTime::Us84 => 84,
            ConversionTime::Us150 => 150,
            ConversionTime::Us280 => 280,
            ConversionTime::Us540 => 540,
            ConversionTime::Us1052 => 1_052,
            ConversionTime::Us2074 => 2_074,
            ConversionTime::Us4120 => 4_120,
        }
    }
}

/// Samples averaged per result register update (ADC_CONFIG.AVG, Table 7-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Averaging {
    X1 = 0,
    X4 = 1,
    X16 = 2,
    X64 = 3,
    X128 = 4,
    X256 = 5,
    X512 = 6,
    X1024 = 7,
}

impl Averaging {
    pub fn count(self) -> u32 {
        match self {
            Averaging::X1 => 1,
            Averaging::X4 => 4,
            Averaging::X16 => 16,
            Averaging::X64 => 64,
            Averaging::X128 => 128,
            Averaging::X256 => 256,
            Averaging::X512 => 512,
            Averaging::X1024 => 1_024,
        }
    }
}

/// Everything needed to configure the INA237 and convert its readings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub adc_range: AdcRange,
    pub mode: Mode,
    pub vbus_ct: ConversionTime,
    pub vshunt_ct: ConversionTime,
    pub temp_ct: ConversionTime,
    pub averaging: Averaging,
    /// CURRENT register LSB in microamps (CURRENT_LSB, §8.1.2).
    pub current_lsb_ua: u32,
    pub shunt_micro_ohm: u32,
}

impl Settings {
    /// The board's settings (firmware-design.md, *Overcurrent*).
    ///
    /// - Wide range: the full scale is ±163.84 A with the 1 mΩ shunt, CURRENT_LSB 5 mA, and
    ///   SHUNT_CAL 4096 (the reset value).
    /// - 540 µs per channel, so one cycle of all three is about 1.6 ms. With SLOWALERT = 0 the
    ///   overcurrent limit is compared on every shunt conversion, well inside the 5 ms budget.
    /// - 16× averaging for the result registers (about 26 ms per update). This doesn't slow the
    ///   alert, which compares non-averaged values.
    pub const BOARD: Settings = Settings {
        adc_range: AdcRange::Wide,
        mode: Mode::ContinuousAll,
        vbus_ct: ConversionTime::Us540,
        vshunt_ct: ConversionTime::Us540,
        temp_ct: ConversionTime::Us540,
        averaging: Averaging::X16,
        current_lsb_ua: 5_000,
        shunt_micro_ohm: BOARD_SHUNT_MICRO_OHM,
    };

    /// CONFIG word: ADCRANGE only; no reset, no conversion delay (Table 7-5).
    pub fn config_word(&self) -> u16 {
        (self.adc_range as u16) << 4
    }

    /// ADC_CONFIG word (Table 7-6).
    pub fn adc_config_word(&self) -> u16 {
        (self.mode as u16) << 12
            | (self.vbus_ct as u16) << 9
            | (self.vshunt_ct as u16) << 6
            | (self.temp_ct as u16) << 3
            | self.averaging as u16
    }

    /// Time for one conversion of every enabled channel, before averaging, in microseconds.
    pub fn cycle_micros(&self) -> u32 {
        self.vbus_ct.micros() + self.vshunt_ct.micros() + self.temp_ct.micros()
    }

    /// SHUNT_CAL (§8.1.2 Equation 1): 819.2 × 10⁶ × CURRENT_LSB × R_SHUNT, times 4 for the narrow
    /// range. In microamps and microohms that is CURRENT_LSB × R_SHUNT × 8192 / 10⁷. Saturates
    /// at the 15-bit field maximum.
    pub fn shunt_cal(&self) -> u16 {
        let base = self.current_lsb_ua as u64 * self.shunt_micro_ohm as u64 * 8_192 / 10_000_000;
        let scaled = match self.adc_range {
            AdcRange::Wide => base,
            AdcRange::Narrow => base * 4,
        };
        scaled.min(0x7FFF) as u16
    }

    /// SOVL word for an overcurrent limit in milliamps (Table 7-14). The shunt voltage is
    /// I × R; in microvolts that's mA × µΩ / 1000. Saturates at the largest positive value, which
    /// is also the reset value (alert disabled in practice).
    pub fn sovl_for_limit_ma(&self, limit_ma: u32) -> u16 {
        let shunt_nv = limit_ma as u64 * self.shunt_micro_ohm as u64;
        let lsbs = shunt_nv / self.adc_range.shunt_lsb_nv() as u64;
        lsbs.min(i16::MAX as u64) as u16
    }

    /// Current in milliamps from the CURRENT register (§8.1.2 Equation 3). Positive is discharge
    /// (battery to load); negative is regen.
    pub fn current_ma(&self, raw: u16) -> i32 {
        (raw as i16 as i64 * self.current_lsb_ua as i64 / 1_000) as i32
    }

    /// Shunt voltage in microvolts from VSHUNT (Table 7-8).
    pub fn shunt_uv(&self, raw: u16) -> i32 {
        (raw as i16 as i64 * self.adc_range.shunt_lsb_nv() as i64 / 1_000) as i32
    }

    /// Power in milliwatts from the 24-bit POWER register (§8.1.2 Equation 4):
    /// 0.2 × CURRENT_LSB × POWER, so mW = POWER × CURRENT_LSB[µA] / 5000.
    pub fn power_mw(&self, raw24: u32) -> u32 {
        ((raw24 & 0x00FF_FFFF) as u64 * self.current_lsb_ua as u64 / 5_000) as u32
    }
}

/// VBUS (on VOUT, the load side) in millivolts: 3.125 mV per LSB, rounded (Table 7-9).
pub fn vbus_mv(raw: u16) -> u32 {
    // Two's complement but always positive per the datasheet; clamp a glitch to 0.
    let value = (raw as i16).max(0) as u32;
    (value * 3_125 + 500) / 1_000
}

/// Die temperature in millidegrees Celsius: bits 15–4, two's complement, 125 m°C per LSB
/// (Table 7-10).
pub fn die_temp_mc(raw: u16) -> i32 {
    ((raw as i16) >> 4) as i32 * 125
}

/// DIAG_ALRT bits (Table 7-13).
pub mod diag {
    pub const ALATCH: u16 = 1 << 15;
    pub const CNVR: u16 = 1 << 14;
    pub const SLOWALERT: u16 = 1 << 13;
    pub const APOL: u16 = 1 << 12;
    pub const MATHOF: u16 = 1 << 9;
    pub const TMPOL: u16 = 1 << 7;
    pub const SHNTOL: u16 = 1 << 6;
    pub const SHNTUL: u16 = 1 << 5;
    pub const BUSOL: u16 = 1 << 4;
    pub const BUSUL: u16 = 1 << 3;
    pub const POL: u16 = 1 << 2;
    pub const CNVRF: u16 = 1 << 1;
    pub const MEMSTAT: u16 = 1 << 0;
}

/// DIAG_ALRT word the firmware writes: latched alert (so an overcurrent can't be missed),
/// active-low, comparing every conversion (not the average).
pub const DIAG_ALRT_CONFIG: u16 = diag::ALATCH;

/// The flags read back from DIAG_ALRT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagFlags {
    pub math_overflow: bool,
    pub over_temperature: bool,
    pub shunt_over_limit: bool,
    pub shunt_under_limit: bool,
    pub bus_over_limit: bool,
    pub bus_under_limit: bool,
    pub power_over_limit: bool,
    pub conversion_ready: bool,
    /// False means the device's trim memory failed its checksum.
    pub memory_ok: bool,
}

impl DiagFlags {
    pub fn from_word(word: u16) -> Self {
        let bit = |mask: u16| word & mask != 0;
        DiagFlags {
            math_overflow: bit(diag::MATHOF),
            over_temperature: bit(diag::TMPOL),
            shunt_over_limit: bit(diag::SHNTOL),
            shunt_under_limit: bit(diag::SHNTUL),
            bus_over_limit: bit(diag::BUSOL),
            bus_under_limit: bit(diag::BUSUL),
            power_over_limit: bit(diag::POL),
            conversion_ready: bit(diag::CNVRF),
            memory_ok: bit(diag::MEMSTAT),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: Settings = Settings::BOARD;

    #[test]
    fn board_shunt_cal_is_the_reset_value() {
        // firmware-requirements.md: CURRENT_LSB 5 mA with 1 mΩ gives 4096 (0x1000).
        assert_eq!(B.shunt_cal(), 0x1000);
    }

    #[test]
    fn narrow_range_quadruples_shunt_cal() {
        let s = Settings {
            adc_range: AdcRange::Narrow,
            current_lsb_ua: 1_250,
            ..B
        };
        assert_eq!(s.shunt_cal(), 4 * 1_024);
    }

    #[test]
    fn shunt_cal_saturates_at_15_bits() {
        let s = Settings {
            current_lsb_ua: 1_000_000,
            ..B
        };
        assert_eq!(s.shunt_cal(), 0x7FFF);
    }

    #[test]
    fn sovl_for_40_amps() {
        // firmware-requirements.md: 40 A × 1 mΩ = 40 mV → 8000 (0x1F40).
        assert_eq!(B.sovl_for_limit_ma(40_000), 0x1F40);
    }

    #[test]
    fn sovl_narrow_range_uses_finer_lsb() {
        let s = Settings {
            adc_range: AdcRange::Narrow,
            ..B
        };
        assert_eq!(s.sovl_for_limit_ma(10_000), 8_000);
    }

    #[test]
    fn sovl_saturates_at_largest_positive() {
        assert_eq!(B.sovl_for_limit_ma(1_000_000), 0x7FFF);
    }

    #[test]
    fn config_word_sets_only_adcrange() {
        assert_eq!(B.config_word(), 0x0000);
        let s = Settings {
            adc_range: AdcRange::Narrow,
            ..B
        };
        assert_eq!(s.config_word(), 0x0010);
    }

    #[test]
    fn adc_config_word_packs_fields() {
        // MODE F, VBUSCT 4, VSHCT 4, VTCT 4, AVG 2.
        assert_eq!(B.adc_config_word(), 0xF000 | 4 << 9 | 4 << 6 | 4 << 3 | 2);
    }

    #[test]
    fn reset_adc_config_round_trips() {
        // The datasheet reset value is FB68h: MODE F, all 1052 µs, AVG 1.
        let s = Settings {
            vbus_ct: ConversionTime::Us1052,
            vshunt_ct: ConversionTime::Us1052,
            temp_ct: ConversionTime::Us1052,
            averaging: Averaging::X1,
            ..B
        };
        assert_eq!(s.adc_config_word(), 0xFB68);
    }

    #[test]
    fn board_cycle_meets_the_overcurrent_budget() {
        assert!(B.cycle_micros() < 5_000);
    }

    #[test]
    fn current_is_signed() {
        assert_eq!(B.current_ma(2), 10);
        assert_eq!(B.current_ma(0xFFFE), -10); // -2 LSB: regen
        assert_eq!(B.current_ma(0x7FFF), 163_835); // full scale
    }

    #[test]
    fn shunt_voltage_is_signed() {
        assert_eq!(B.shunt_uv(8_000), 40_000);
        assert_eq!(B.shunt_uv(0xFFFF), -5);
    }

    #[test]
    fn power_conversion() {
        // 0.2 × 5 mA × 1000 = 1 W.
        assert_eq!(B.power_mw(1_000), 1_000);
        // Only 24 bits count.
        assert_eq!(B.power_mw(0xFF00_0000 | 1_000), 1_000);
    }

    #[test]
    fn vbus_conversion() {
        assert_eq!(vbus_mv(0), 0);
        assert_eq!(vbus_mv(8_000), 25_000);
        assert_eq!(vbus_mv(1), 3); // 3.125 rounds to 3
        assert_eq!(vbus_mv(0x8000), 0); // a negative glitch clamps to 0
    }

    #[test]
    fn die_temperature_conversion() {
        assert_eq!(die_temp_mc((25 * 8) << 4), 25_000);
        assert_eq!(die_temp_mc(((-10i16 * 8) << 4) as u16), -10_000);
    }

    #[test]
    fn diag_flags_decode() {
        let flags = DiagFlags::from_word(diag::ALATCH | diag::SHNTOL | diag::MEMSTAT);
        assert!(flags.shunt_over_limit);
        assert!(flags.memory_ok);
        assert!(!flags.shunt_under_limit);
        assert!(!flags.math_overflow);
        assert!(!DiagFlags::from_word(0).memory_ok);
    }

    #[test]
    fn diag_alert_config_latches_active_low_on_raw_values() {
        assert_ne!(DIAG_ALRT_CONFIG & diag::ALATCH, 0);
        assert_eq!(
            DIAG_ALRT_CONFIG & (diag::APOL | diag::SLOWALERT | diag::CNVR),
            0
        );
    }
}
