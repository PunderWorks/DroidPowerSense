//! DroidPowerSense firmware, ESP32-C5.
//!
//! Brings up the peripherals and runs the tasks around `dps_core::controller::Controller`:
//!
//! - [`sampler`]: INA237, battery ADC and PWR_PGOOD every 20 ms; drives PWR_CUTOFF; the switch
//!   LED.
//! - [`cutoff`]: on an INA237 ALERT, cuts the load off at once, in hardware (ETM) and from the
//!   interrupt.
//! - [`uart`]: the serial protocol on J8.
//! - [`can`]: DroneCAN at 1 Mbps.
//! - [`storage`]: the parameters in flash, and the OTA slots and update marker.
//! - [`update`]: firmware updates over CAN, and confirming or rolling back a new image.
//! - [`watchdog`]: resets the board if a task stops; the cutoff state carries over the reset.
//!
//! Logs go to the module's USB-C (USB-Serial-JTAG). Run it with `cargo flash`.

#![no_std]
#![no_main]

mod can;
mod cutoff;
mod ina;
mod sampler;
mod shared;
mod storage;
mod uart;
mod update;
mod watchdog;

use core::sync::atomic::Ordering;

use dps_core::circuit::CircuitId;
use dps_core::controller::Controller;
use dps_core::dronecan::board;
use dps_core::ina237::Settings;
use dps_core::status::Event;
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::Async;
use esp_hal::analog::adc::{Adc, AdcCalCurve, AdcConfig, Attenuation, Error as AdcError};
use esp_hal::canfd::{CanFd, ClockSource, Config as CanConfig, NOMINAL_TIMING_LIMITS, Timing};
use esp_hal::flash::{Config as FlashConfig, Flash};
use esp_hal::gpio::{Input, InputConfig, Io, Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::rtc_cntl::SocResetReason;
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::Uart;
use log::{error, info, warn};
use pundercan::dronecan::bit_timing;
use pundercan::update::descriptor::AppDescriptor;
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

/// The PunderWorks app descriptor (PunderCAN docs/design.md, "Firmware update"): what an updater
/// matches this image by. `.flash.appdesc.*` follows ESP-IDF's 256-byte descriptor, so it lands at
/// image offset 0x120. GetNodeInfo reports from it.
#[used]
#[unsafe(link_section = ".flash.appdesc.punderworks")]
pub static DESCRIPTOR: AppDescriptor = board::app_descriptor(
    (
        parse_u8(env!("CARGO_PKG_VERSION_MAJOR")),
        parse_u8(env!("CARGO_PKG_VERSION_MINOR")),
        parse_u8(env!("CARGO_PKG_VERSION_PATCH")),
    ),
    parse_hex(env!("DPS_VCS_COMMIT")),
);

const fn parse_u8(s: &str) -> u8 {
    let b = s.as_bytes();
    let mut n: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        assert!(b[i].is_ascii_digit());
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    assert!(n <= 255);
    n as u8
}

const fn parse_hex(s: &str) -> u32 {
    let b = s.as_bytes();
    assert!(b.len() == 8);
    let mut n: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        let d = match b[i] {
            b'0'..=b'9' => b[i] - b'0',
            b'a'..=b'f' => b[i] - b'a' + 10,
            b'A'..=b'F' => b[i] - b'A' + 10,
            _ => panic!("not hex"),
        };
        n = (n << 4) | d as u32;
        i += 1;
    }
    n
}

/// The PunderWorks bus timing from dps-core: 1 Mbit/s from the 80 MHz PLL, prescaler 4, 20 time
/// quanta (1 + 10 + 5 + 4), sampling at 80 %. Host-tested there; checked against esp-hal here.
const CAN_TIMING: Timing = {
    let t = bit_timing::ESP32C5;
    Timing {
        baud_rate_prescaler: t.prescaler,
        propagation_segment: t.propagation_segment,
        phase_segment_1: t.phase_segment_1,
        phase_segment_2: t.phase_segment_2,
        sync_jump_width: t.sync_jump_width,
    }
};
const _: () = {
    assert!(CAN_TIMING.is_valid(&NOMINAL_TIMING_LIMITS));
    assert!(CAN_TIMING.bit_rate(bit_timing::ESP32C5_CLOCK_HZ) == 1_000_000);
    assert!(CAN_TIMING.sample_point_permille() == 800);
};

static CAN: StaticCell<CanFd<'static, Async>> = StaticCell::new();

#[esp_hal::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    let p = esp_hal::init(esp_hal::Config::default());
    let timg0 = TimerGroup::new(p.TIMG0);
    esp_rtos::start(timg0.timer0);

    // A cutoff from before a reset stands until RESTORE or a power cycle of the remote switch.
    let reset_reason = esp_hal::system::reset_reason();
    let latched =
        cutoff::latched_at_boot(matches!(reset_reason, Some(SocResetReason::ChipPowerOn)));

    // IO1 PWR_CUTOFF: high = load off. Low keeps the load on, as the pull-down did through boot,
    // unless a cutoff carried over the reset. Its pad is held while high, so after a reset it may
    // still be held: set the level, then take or release the hold to match.
    let mut pwr_cutoff = Output::new(
        p.GPIO1,
        Level::from(latched.cutoff.is_some()),
        OutputConfig::default(),
    );
    pwr_cutoff.set_pad_hold(latched.cutoff.is_some());

    info!(
        "DroidPowerSense {}, reset: {reset_reason:?}",
        env!("CARGO_PKG_VERSION")
    );
    if !latched.is_empty() {
        warn!("cutoff carried over the reset: {latched:?}");
    }
    // IO12 lit remote-switch LED: on, as its pull-up leaves it.
    let switch_led = Output::new(p.GPIO12, Level::High, OutputConfig::default());
    // IO0 PWR_PGOOD (low = load on and OK) and IO4 INA_ALERT (active low) have board pull-ups.
    let pgood = Input::new(p.GPIO0, InputConfig::default());
    let alert = Input::new(p.GPIO4, InputConfig::default());
    let circuit = CircuitId::from_io7(Input::new(p.GPIO7, InputConfig::default()).is_high());

    // The overcurrent path: ALERT (IO4) falling sets PWR_CUTOFF (IO1) high in hardware (ETM), and
    // the interrupt records it. Armed before anything slow (the flash load), to keep the window
    // after a reset with only the LM5060 and the fuse as short as possible.
    cutoff::init_hardware_path(p.GPIO_SD, p.ETM);
    let mut io = Io::new(p.IO_MUX);
    cutoff::init(&mut io, pwr_cutoff, alert);
    // The INA237 keeps its settings through a reset of the ESP32, and its ALERT is latched: an
    // overcurrent while the board was resetting or booting leaves ALERT low, with no falling edge
    // left for the ETM path or the interrupt to see. Act on it now, before the INA237 init below
    // releases the latch. The sampler records it like any other trip.
    cutoff::poll_alert();

    // Parameters.
    let mut storage = Flash::new(p.FLASH, FlashConfig::default())
        .inspect_err(|e| error!("flash unavailable: {e:?}"))
        .ok()
        .and_then(|flash| {
            storage::Storage::new(flash)
                .inspect_err(|e| error!("parameter storage unavailable: {e:?}"))
                .ok()
        });
    let params = match storage.as_mut().map(|s| s.load()) {
        Some((params, Ok(()))) => {
            info!("parameters loaded from flash");
            params
        }
        Some((params, Err(e))) => {
            warn!("no saved parameters ({e:?}); using defaults");
            params
        }
        None => Default::default(),
    };
    if let Ok(mut slot) = shared::STORAGE.try_lock() {
        *slot = storage;
    }
    // A new image (after an update) must confirm itself before the next reset, or it rolls back.
    let confirming = update::start_confirming().await;

    let node_id = circuit.node_id(params.can_node_id);
    shared::NODE_ID.store(node_id, Ordering::Relaxed);
    info!("circuit {}, CAN node ID {node_id}", circuit.number());
    let mut controller = Controller::new(circuit, params, shared::now_ms());
    controller.resume(&latched);
    shared::init(controller);

    // IO6 VBAT_ADC: VSW_CTRL ÷ 11, up to about 2.9 V at 32 V, inside the 11 dB range (0–3.3 V).
    let adc = (|| {
        let mut config = AdcConfig::new();
        let pin = config.enable_pin_with_cal::<_, AdcCalCurve<_>>(p.GPIO6, Attenuation::_11dB)?;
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
    let ina_ok = match ina.init(params.oc_limit_ma()) {
        Ok(()) => {
            info!("INA237 configured");
            true
        }
        Err(e) => {
            error!("INA237 init failed: {e:?}");
            false
        }
    };

    // UART1 on J8: TX IO5, RX IO10. SERIAL_BAUD is range-checked, so its config is valid.
    let (uart_rx, uart_tx) = Uart::new(p.UART1, uart::config(params.serial_baud))
        .expect("valid UART config")
        .with_tx(p.GPIO5)
        .with_rx(p.GPIO10)
        .into_async()
        .split();
    let uart_tx = uart::init_tx(uart_tx);

    // TWAI: TX IO8, RX IO9.
    let can = match CanFd::new(
        p.TWAI0,
        CanConfig::default()
            .with_clock_source(ClockSource::PllF80m)
            .with_nominal_timing(CAN_TIMING),
    ) {
        Ok(can) => {
            let mut can = can.with_rx(p.GPIO9).with_tx(p.GPIO8).into_async();
            match can.start() {
                Ok(()) => Some(can),
                Err(e) => {
                    error!("CAN start failed: {e:?}");
                    None
                }
            }
        }
        Err(e) => {
            error!("CAN config failed: {e:?}");
            None
        }
    };

    let serial_events = shared::EVENTS.subscriber().expect("serial subscriber");
    let can_events = shared::EVENTS.subscriber().expect("CAN subscriber");

    let sampler = sampler::Sampler {
        ina,
        ina_ok,
        adc,
        pgood,
    };
    watchdog::watch(watchdog::Task::Sampler);
    watchdog::watch(watchdog::Task::SerialTx);
    spawner.spawn(sampler::run(sampler).unwrap());
    spawner.spawn(sampler::led(switch_led).unwrap());
    spawner.spawn(uart::rx(uart_rx, uart_tx).unwrap());
    spawner.spawn(uart::tx(uart_tx, serial_events).unwrap());
    let can_up = can.is_some();
    if let Some(can) = can {
        let (can_rx, can_tx) = CAN.init(can).split();
        let can_tx = can::init_tx(can_tx);
        spawner.spawn(can::rx(can_rx, can_tx).unwrap());
        watchdog::watch(watchdog::Task::CanTx);
        spawner.spawn(can::publisher(can_tx, can_events).unwrap());
        spawner.spawn(update::run(can_tx).unwrap());
    }
    if confirming {
        spawner.spawn(update::confirm(can_up, ina_ok).unwrap());
    }

    spawner.spawn(watchdog::feeder(TimerGroup::new(p.TIMG1).wdt).unwrap());

    let reset_reason = reset_reason.map_or(0, |r| r as u16);
    shared::emit_one(Event::Boot { reset_reason });

    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}
