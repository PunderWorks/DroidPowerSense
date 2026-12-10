//! PWR_CUTOFF (IO1) and the INA237 ALERT (IO4).
//!
//! An overcurrent alert cuts the load off twice over:
//! - **In hardware:** an ETM channel links ALERT's falling edge to a GPIO task that sets
//!   PWR_CUTOFF high, with no CPU involved. It works even while a flash write holds off
//!   interrupts.
//! - **In the interrupt handler:** which also sets PWR_CUTOFF high, and flags the alert for the
//!   sampler, which then records the cutoff in the controller.
//!
//! Until the sampler has recorded it, [`drive`] refuses to turn the load back on, so a sample
//! taken just before the alert can't undo the cutoff. It also refuses while ALERT is low.
//!
//! **Across a reset** (watchdog, panic, brownout, `REBOOT`), the cutoff stands until `RESTORE` or a
//! power cycle of the remote switch:
//! - while the load is off, the IO1 pad is held high, so it stays high through the reset and the
//!   boot instead of falling to the pull-down's level;
//! - the controller's cutoff state is kept in RTC memory ([`dps_core::latch`]), and restored at
//!   boot.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use dps_core::controller::Controller;
use dps_core::latch::{self, Latched};
use dps_core::status::CutoffReason;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use esp_hal::gpio::{Event, Input, Io, Level, Output};
use esp_hal::peripherals::{ETM, GPIO_SD, PCR};
use esp_hal::{handler, ram};

static PINS: Mutex<RefCell<Option<Pins>>> = Mutex::new(RefCell::new(None));

/// Set by the interrupt handler; taken by the sampler.
static TRIPPED: AtomicBool = AtomicBool::new(false);

/// Set while RESTORE pulses PWR_CUTOFF high.
static PULSING: AtomicBool = AtomicBool::new(false);

/// The encoded [`Latched`] state. RTC memory keeps it across every reset but a power-on one.
#[ram(unstable(rtc_fast, persistent))]
static mut LATCH: [u8; latch::SIZE] = [0; latch::SIZE];

/// The cutoff state to resume at boot. Call once, before anything stores a new one.
pub fn latched_at_boot(power_on: bool) -> Latched {
    // SAFETY: read once at boot, before any task or interrupt that writes it exists.
    let record = unsafe { core::ptr::addr_of!(LATCH).read_volatile() };
    latch::after_reset(&record, power_on)
}

fn store(latched: &Latched) {
    // SAFETY: always called inside a critical section, so writers never overlap.
    unsafe { core::ptr::addr_of_mut!(LATCH).write_volatile(latch::encode(latched)) };
}

/// Wakes the sampler when the alert fires.
pub static ALERT: Signal<CriticalSectionRawMutex, ()> = Signal::new();

struct Pins {
    cutoff: Output<'static>,
    alert: Input<'static>,
}

/// GPIO ETM channel (0–7) and SoC ETM channel (0–49) used for the link.
const GPIO_ETM_CHANNEL: u8 = 0;
const SOC_ETM_CHANNEL: u8 = 0;
/// IO4, INA_ALERT.
const ALERT_GPIO: u8 = 4;
/// Event and task IDs for the C5, from ESP-IDF `soc/esp32c5/include/soc/soc_etm_source.h`:
/// `GPIO_EVT_CH0_FALL_EDGE` = 9 and `GPIO_TASK_CH0_SET` = 1, one more per channel.
const EVENT_GPIO_FALL_EDGE: u8 = 9 + GPIO_ETM_CHANNEL;
const TASK_GPIO_SET: u8 = 1 + GPIO_ETM_CHANNEL;

/// Links ALERT's falling edge to setting PWR_CUTOFF high, in hardware.
///
/// esp-hal 1.3 has no ETM driver for the C5 (esp-hal issue 5167; the C5's GPIO task registers
/// pack five pins each, not the four the driver assumes), so this writes the registers as
/// ESP-IDF's `etm_ll.h` and `gpio_etm_ll.h` for the C5 do.
///
/// The pins stay with their `Output` and `Input` drivers: the event only reads IO4, and the task
/// sets IO1's bit in the GPIO output register that `Output` writes, so software can still drive
/// it low again. Takes the two peripherals so nothing else uses them.
pub fn init_hardware_path(_gpio_sd: GPIO_SD<'static>, _etm: ETM<'static>) {
    // ETM bus clock on, then a reset (etm_ll_enable_bus_clock, etm_ll_reset_register). The GPIO
    // ETM registers are in GPIO_EXT, whose clock esp-hal keeps on.
    let pcr = PCR::regs();
    pcr.etm_conf().modify(|_, w| w.etm_clk_en().set_bit());
    pcr.etm_conf().modify(|_, w| w.etm_rst_en().set_bit());
    pcr.etm_conf().modify(|_, w| w.etm_rst_en().clear_bit());

    let gpio = GPIO_SD::regs();
    // Event: GPIO ETM channel 0 watches IO4 (gpio_ll_etm_event_channel_set_gpio and
    // gpio_ll_etm_enable_event_channel).
    gpio.etm_event_ch_cfg(GPIO_ETM_CHANNEL as usize)
        .modify(|_, w| unsafe {
            w.etm_ch0_event_sel()
                .bits(ALERT_GPIO)
                .etm_ch0_event_en()
                .set_bit()
        });
    // Task: IO1 follows GPIO ETM task channel 0 (gpio_ll_etm_gpio_set_task_channel and
    // gpio_ll_etm_enable_task_gpio). IO1 is field 1 of ETM_TASK_P0_CFG.
    gpio.etm_task_p0_cfg().modify(|_, w| unsafe {
        w.etm_task_gpio1_sel()
            .bits(GPIO_ETM_CHANNEL)
            .etm_task_gpio1_en()
            .set_bit()
    });

    // The link: SoC ETM channel 0, event to task (etm_ll_channel_set_event, _set_task and
    // etm_ll_enable_channel).
    let etm = ETM::regs();
    let ch = etm.ch(SOC_ETM_CHANNEL as usize);
    ch.evt_id()
        .write(|w| unsafe { w.evt_id().bits(EVENT_GPIO_FALL_EDGE) });
    ch.task_id()
        .write(|w| unsafe { w.task_id().bits(TASK_GPIO_SET) });
    etm.ch_ena_ad0_set()
        .write(|w| w.ch_set(SOC_ETM_CHANNEL).set_bit());
}

/// Takes the pins and arms the alert interrupt.
pub fn init(io: &mut Io<'_>, cutoff: Output<'static>, mut alert: Input<'static>) {
    io.set_interrupt_handler(on_gpio_interrupt);
    critical_section::with(|cs| {
        alert.listen(Event::FallingEdge);
        PINS.borrow_ref_mut(cs).replace(Pins { cutoff, alert });
    });
}

#[handler]
fn on_gpio_interrupt() {
    critical_section::with(|cs| {
        let mut pins = PINS.borrow_ref_mut(cs);
        let Some(pins) = pins.as_mut() else {
            return;
        };
        if pins.alert.is_interrupt_set() {
            pins.alert.clear_interrupt();
            trip(pins);
        }
    });
}

fn trip(pins: &mut Pins) {
    set(pins, true);
    store(&Latched {
        cutoff: Some(CutoffReason::Overcurrent),
        pending: None,
    });
    TRIPPED.store(true, Ordering::Release);
    ALERT.signal(());
}

/// Backup for a missed edge (an alert already low when the interrupt was armed): if ALERT is
/// low, trips as the handler would.
pub fn poll_alert() {
    critical_section::with(|cs| {
        if let Some(pins) = PINS.borrow_ref_mut(cs).as_mut()
            && pins.alert.is_low()
            && !TRIPPED.load(Ordering::Acquire)
        {
            trip(pins);
        }
    });
}

/// True once per alert, when the controller should record an overcurrent cutoff.
pub fn take_tripped() -> bool {
    TRIPPED.swap(false, Ordering::AcqRel)
}

/// Keeps PWR_CUTOFF high, whatever [`drive`] is asked, while `pulsing` is true.
pub fn pulse(pulsing: bool) {
    PULSING.store(pulsing, Ordering::Release);
}

/// Drives PWR_CUTOFF as the controller says and keeps its cutoff state for after a reset. Call
/// whenever the controller's cutoff may have changed.
pub fn apply(c: &Controller) {
    critical_section::with(|_| {
        drive(c.cutoff_output());
        let mut latched = c.latched();
        if TRIPPED.load(Ordering::Acquire) {
            // The interrupt has cut the load off, and the sampler hasn't recorded it yet.
            latched.cutoff = Some(CutoffReason::Overcurrent);
        }
        store(&latched);
    });
}

/// Sets the level, holding the pad while it is high so the load stays off through a reset. A held
/// pad ignores the driver: the level is set first, then the hold taken or released.
fn set(pins: &mut Pins, cutoff: bool) {
    pins.cutoff.set_level(Level::from(cutoff));
    pins.cutoff.set_pad_hold(cutoff);
}

/// Drives PWR_CUTOFF: true = high = load off. Won't drive it low while ALERT is low, while an
/// alert is waiting for the sampler, or during a RESTORE pulse.
///
/// The ALERT check covers an alert during a critical section: ETM has already cut the load off,
/// but the handler, and so the flag, waits until the section ends.
pub fn drive(cutoff: bool) {
    critical_section::with(|cs| {
        if let Some(pins) = PINS.borrow_ref_mut(cs).as_mut() {
            let keep_off = TRIPPED.load(Ordering::Acquire)
                || PULSING.load(Ordering::Acquire)
                || pins.alert.is_low();
            if !cutoff && keep_off {
                return;
            }
            set(pins, cutoff);
        }
    });
}
