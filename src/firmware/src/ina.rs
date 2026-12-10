//! INA237 over I²C: register reads and writes only. Register words and unit conversions come
//! from `dps_core::ina237`, which is host-tested.

use dps_core::ina237::{self, Settings, reg};
use esp_hal::{Blocking, i2c::master::I2c};

// The fields are only read through `Debug`, in log messages.
#[allow(dead_code)]
#[derive(Debug)]
pub enum Error {
    Bus(esp_hal::i2c::master::Error),
    /// MANUFACTURER_ID didn't read back "TI": wrong part, wrong address or a bus fault.
    WrongManufacturer(u16),
}

impl From<esp_hal::i2c::master::Error> for Error {
    fn from(e: esp_hal::i2c::master::Error) -> Self {
        Error::Bus(e)
    }
}

/// One set of readings.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub vbus_mv: u32,
    pub current_ma: i32,
    pub die_temp_mc: i32,
}

pub struct Ina237<'d> {
    i2c: I2c<'d, Blocking>,
    settings: Settings,
}

impl<'d> Ina237<'d> {
    pub fn new(i2c: I2c<'d, Blocking>, settings: Settings) -> Self {
        Self { i2c, settings }
    }

    fn read16(&mut self, register: u8) -> Result<u16, Error> {
        let mut buf = [0u8; 2];
        self.i2c
            .write_read(ina237::ADDRESS, &[register], &mut buf)?;
        Ok(u16::from_be_bytes(buf))
    }

    fn write16(&mut self, register: u8, value: u16) -> Result<(), Error> {
        let [hi, lo] = value.to_be_bytes();
        self.i2c.write(ina237::ADDRESS, &[register, hi, lo])?;
        Ok(())
    }

    /// Checks the part, then writes the configuration and the overcurrent limit.
    pub fn init(&mut self, overcurrent_limit_ma: u32) -> Result<(), Error> {
        let id = self.read16(reg::MANUFACTURER_ID)?;
        if id != ina237::MANUFACTURER_ID_TI {
            return Err(Error::WrongManufacturer(id));
        }
        let s = self.settings;
        self.write16(reg::CONFIG, s.config_word())?;
        self.write16(reg::ADC_CONFIG, s.adc_config_word())?;
        self.write16(reg::SHUNT_CAL, s.shunt_cal())?;
        self.write16(reg::SOVL, s.sovl_for_limit_ma(overcurrent_limit_ma))?;
        self.write16(reg::DIAG_ALRT, ina237::DIAG_ALRT_CONFIG)?;
        // After a software reset the INA237 keeps its state, possibly a latched alert.
        self.clear_alert()
    }

    /// Rewrites the overcurrent limit (`OC_LIMIT_A` changed).
    pub fn set_overcurrent_limit(&mut self, limit_ma: u32) -> Result<(), Error> {
        let sovl = self.settings.sovl_for_limit_ma(limit_ma);
        self.write16(reg::SOVL, sovl)
    }

    /// Reads DIAG_ALRT, which releases a latched ALERT.
    pub fn clear_alert(&mut self) -> Result<(), Error> {
        self.read16(reg::DIAG_ALRT).map(|_| ())
    }

    /// Reads the result registers. Reading DIAG_ALRT also clears a latched alert.
    pub fn sample(&mut self) -> Result<Sample, Error> {
        let vbus = self.read16(reg::VBUS)?;
        let current = self.read16(reg::CURRENT)?;
        let temp = self.read16(reg::DIETEMP)?;
        // Releases a latched ALERT: the controller already holds an overcurrent cutoff.
        self.read16(reg::DIAG_ALRT)?;
        Ok(Sample {
            vbus_mv: ina237::vbus_mv(vbus),
            current_ma: self.settings.current_ma(current),
            die_temp_mc: ina237::die_temp_mc(temp),
        })
    }
}
