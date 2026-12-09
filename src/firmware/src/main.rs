//! DroidPowerSense firmware, ESP32-C5.
//!
//! Bring-up stage: initialise the board's peripherals and log what they read, once a second, over
//! the module's USB-C (USB-Serial-JTAG). Run it with `cargo flash`.
//!
//! Not yet implemented: overcurrent cutoff, battery level, CAN and serial. The INA237 alert is
//! armed and its state is logged, but nothing acts on it yet. The LM5060 still switches the load
//! on by itself, as it does with no firmware at all.

#![no_std]
#![no_main]

mod ina;

use dps_core::{circuit::CircuitId, ina237::Settings, vbat};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::{
    analog::adc::{Adc, AdcCalCurve, AdcConfig, Attenuation, Error as AdcError},
    gpio::{Input, InputConfig, Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    peripherals::ADC1,
    time::Rate,
    timer::timg::TimerGroup,
};
use log::{error, info, warn};

esp_bootloader_esp_idf::esp_app_desc!();

/// Overcurrent limit armed in the INA237 (firmware-design.md: `OC_LIMIT_A` default).
const OVERCURRENT_LIMIT_MA: u32 = 40_000;

#[esp_hal::main]
async fn main(_spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    let p = esp_hal::init(esp_hal::Config::default());
    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0);

    info!("DroidPowerSense {} bring-up", env!("CARGO_PKG_VERSION"));

    // IO1 PWR_CUTOFF: high = load off. Drive it low so the load stays on, matching the pull-down.
    let _pwr_cutoff = Output::new(p.GPIO1, Level::Low, OutputConfig::default());
    // IO12 lit remote-switch LED: on, as its pull-up leaves it.
    let _switch_led = Output::new(p.GPIO12, Level::High, OutputConfig::default());
    // IO0 PWR_PGOOD (low = load on and OK) and IO4 INA_ALERT (active low) have board pull-ups.
    let pgood = Input::new(p.GPIO0, InputConfig::default());
    let alert = Input::new(p.GPIO4, InputConfig::default());

    let circuit = CircuitId::from_io7(Input::new(p.GPIO7, InputConfig::default()).is_high());
    info!(
        "circuit {} (CAN node ID {} by default)",
        circuit.number(),
        circuit.node_id(0)
    );

    // IO6 VBAT_ADC: VSW_CTRL ÷ 11, up to about 2.9 V at 32 V, inside the 11 dB range (0–3.3 V).
    let mut vbat_adc = (|| {
        let mut config = AdcConfig::new();
        let pin =
            config.enable_pin_with_cal::<_, AdcCalCurve<ADC1>>(p.GPIO6, Attenuation::_11dB)?;
        Ok::<_, AdcError>((Adc::new(p.ADC1, config)?, pin))
    })()
    .inspect_err(|e| error!("ADC init failed: {e:?}"))
    .ok();

    let i2c = I2c::new(
        p.I2C0,
        I2cConfig::default().with_frequency(Rate::from_khz(400)),
    )
    .expect("valid I2C config")
    .with_sda(p.GPIO2)
    .with_scl(p.GPIO3);
    let mut ina = ina::Ina237::new(i2c, Settings::BOARD);
    let mut ina_ok = match ina.init(OVERCURRENT_LIMIT_MA) {
        Ok(()) => {
            info!("INA237 found and configured");
            true
        }
        Err(e) => {
            error!("INA237 init failed: {e:?}");
            false
        }
    };

    loop {
        let pin_mv = vbat_adc.as_mut().map(|(adc, pin)| {
            loop {
                match adc.read_oneshot(pin) {
                    Ok(mv) => break mv as u32,
                    Err(nb::Error::WouldBlock) => continue,
                    Err(nb::Error::Other(e)) => {
                        warn!("ADC read failed: {e:?}");
                        break 0;
                    }
                }
            }
        });
        if let Some(pin_mv) = pin_mv {
            info!(
                "battery ≈ {} mV (IO6 {} mV, VSW_CTRL {} mV)",
                vbat::battery_mv(pin_mv, vbat::DEFAULT_DIODE_DROP_MV),
                pin_mv,
                vbat::vsw_ctrl_mv(pin_mv)
            );
        }

        if !ina_ok {
            ina_ok = ina.init(OVERCURRENT_LIMIT_MA).is_ok();
        }
        if ina_ok {
            match ina.sample() {
                Ok(s) => info!(
                    "VOUT {} mV, current {} mA, INA237 {}.{:03} °C, diag {:?}",
                    s.vbus_mv,
                    s.current_ma,
                    s.die_temp_mc / 1000,
                    (s.die_temp_mc % 1000).unsigned_abs(),
                    s.diag
                ),
                Err(e) => {
                    error!("INA237 read failed: {e:?}");
                    ina_ok = false;
                }
            }
        }

        info!(
            "PWR_PGOOD {} (low = load on), INA_ALERT {} (low = alert)",
            level(pgood.is_high()),
            level(alert.is_high())
        );

        Timer::after(Duration::from_secs(1)).await;
    }
}

fn level(high: bool) -> &'static str {
    if high { "high" } else { "low" }
}
