//! Reads the INA237, the battery ADC and PWR_PGOOD every [`PERIOD`], runs the controller and
//! drives PWR_CUTOFF; and blinks the switch LED.

use dps_core::controller::{InaReading, Measurements};
use embassy_futures::select::{Either3, select3};
use embassy_time::{Duration, Ticker};
use esp_hal::Blocking;
use esp_hal::analog::adc::{Adc, AdcCalCurve, AdcPin};
use esp_hal::gpio::{Input, Output};
use esp_hal::peripherals::{ADC1, GPIO6};
use log::{error, info, warn};

use crate::cutoff;
use crate::ina::Ina237;
use crate::shared::{self, OC_LIMIT_MA};
use crate::watchdog;

/// The INA237 makes a new reading about every 26 ms (Settings::BOARD).
const PERIOD: Duration = Duration::from_millis(20);

pub type VbatAdc = (
    Adc<'static, ADC1<'static>, Blocking>,
    AdcPin<GPIO6<'static>, ADC1<'static>, AdcCalCurve<ADC1<'static>>>,
);

pub struct Sampler {
    pub ina: Ina237<'static>,
    pub ina_ok: bool,
    pub adc: Option<VbatAdc>,
    pub pgood: Input<'static>,
}

impl Sampler {
    fn read_ina(&mut self) -> Option<InaReading> {
        if !self.ina_ok {
            let limit = shared::with(|c| c.params().oc_limit_ma());
            self.ina_ok = self.ina.init(limit).is_ok();
            if self.ina_ok {
                info!("INA237 configured");
            }
        }
        if !self.ina_ok {
            return None;
        }
        match self.ina.sample() {
            Ok(s) => Some(InaReading {
                vbus_mv: s.vbus_mv,
                current_ma: s.current_ma,
                die_temp_mc: s.die_temp_mc,
            }),
            Err(e) => {
                error!("INA237 read failed: {e:?}");
                self.ina_ok = false;
                None
            }
        }
    }

    fn read_vbat_pin(&mut self) -> Option<u32> {
        let (adc, pin) = self.adc.as_mut()?;
        loop {
            match adc.read_oneshot(pin) {
                Ok(mv) => return Some(mv as u32),
                Err(nb::Error::WouldBlock) => continue,
                Err(nb::Error::Other(e)) => {
                    warn!("ADC read failed: {e:?}");
                    return None;
                }
            }
        }
    }

    fn tick(&mut self) {
        watchdog::beat(watchdog::Task::Sampler);
        let ina = self.read_ina();
        let m = Measurements {
            now_ms: shared::now_ms(),
            ina,
            vbat_pin_mv: self.read_vbat_pin(),
            pgood_high: self.pgood.is_high(),
        };
        let (overcurrent, events) = shared::with(|c| {
            // Taken inside the lock, so nothing can drive the load on between the alert and the
            // controller knowing; recorded before the sample, so the sample sees the cutoff.
            let overcurrent =
                cutoff::take_tripped().then(|| c.on_overcurrent(ina.map_or(0, |r| r.current_ma)));
            let events = c.on_sample(&m);
            cutoff::apply(c);
            (overcurrent, events)
        });
        if let Some(e) = overcurrent {
            shared::emit_one(e);
        }
        shared::emit(events);
        // Reading the INA237 above released a latched ALERT; if it is low again, act on it.
        cutoff::poll_alert();
    }
}

#[embassy_executor::task]
pub async fn run(mut sampler: Sampler) {
    let mut ticker = Ticker::every(PERIOD);
    loop {
        match select3(ticker.next(), cutoff::ALERT.wait(), OC_LIMIT_MA.wait()).await {
            Either3::First(()) | Either3::Second(()) => sampler.tick(),
            Either3::Third(ma) => {
                if sampler.ina_ok
                    && let Err(e) = sampler.ina.set_overcurrent_limit(ma)
                {
                    error!("INA237 limit write failed: {e:?}");
                    sampler.ina_ok = false;
                }
                // Otherwise the next init writes it.
            }
        }
    }
}

/// The lit remote-switch LED (IO12).
#[embassy_executor::task]
pub async fn led(mut pin: Output<'static>) {
    let mut ticker = Ticker::every(Duration::from_millis(25));
    loop {
        let on = shared::with(|c| c.led_on(shared::now_ms()));
        pin.set_level(on.into());
        ticker.next().await;
    }
}
