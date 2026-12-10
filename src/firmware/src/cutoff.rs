//! PWR_CUTOFF (IO1) and the INA237 ALERT interrupt (IO4).
//!
//! An overcurrent alert drives PWR_CUTOFF high from the interrupt handler, without waiting for a
//! task, and flags it for the sampler, which then records the cutoff in the controller. Until it
//! has, [`drive`] refuses to turn the load back on, so a sample taken just before the alert can't
//! undo the cutoff.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use esp_hal::gpio::{Event, Input, Io, Level, Output};
use esp_hal::handler;

static PINS: Mutex<RefCell<Option<Pins>>> = Mutex::new(RefCell::new(None));

/// Set by the interrupt handler; taken by the sampler.
static TRIPPED: AtomicBool = AtomicBool::new(false);

/// Set while RESTORE pulses PWR_CUTOFF high.
static HOLD_HIGH: AtomicBool = AtomicBool::new(false);

/// Wakes the sampler when the alert fires.
pub static ALERT: Signal<CriticalSectionRawMutex, ()> = Signal::new();

struct Pins {
    cutoff: Output<'static>,
    alert: Input<'static>,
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
    pins.cutoff.set_high();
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

/// Keeps PWR_CUTOFF high, whatever [`drive`] is asked, while `hold` is true.
pub fn hold_high(hold: bool) {
    HOLD_HIGH.store(hold, Ordering::Release);
}

/// Drives PWR_CUTOFF: true = high = load off. Won't drive it low while an alert is pending or
/// during a RESTORE pulse.
pub fn drive(cutoff: bool) {
    critical_section::with(|cs| {
        if let Some(pins) = PINS.borrow_ref_mut(cs).as_mut() {
            if !cutoff && (TRIPPED.load(Ordering::Acquire) || HOLD_HIGH.load(Ordering::Acquire)) {
                return;
            }
            pins.cutoff.set_level(Level::from(cutoff));
        }
    });
}
