//! State the tasks share, and the actions CAN and serial both trigger.

use core::cell::RefCell;
use core::sync::atomic::{AtomicU8, Ordering};

use dps_core::controller::{CommandResult, Controller, Events, HardwareChange};
use dps_core::params::{ParamId, Params};
use dps_core::status::Event;
use embassy_sync::blocking_mutex::{Mutex as BlockingMutex, raw::CriticalSectionRawMutex};
use embassy_sync::mutex::Mutex;
use embassy_sync::pubsub::{PubSubChannel, Subscriber};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use log::{info, warn};

use crate::cutoff;
use crate::storage::Storage;

static CONTROLLER: BlockingMutex<CriticalSectionRawMutex, RefCell<Option<Controller>>> =
    BlockingMutex::new(RefCell::new(None));

/// An event and the uptime it happened at, for the serial `E` line.
pub type Stamped = (u64, Event);

/// Events for the serial and CAN publishers. A slow subscriber loses the oldest; the status
/// flags still carry the state.
pub static EVENTS: PubSubChannel<CriticalSectionRawMutex, Stamped, 8, 2, 0> = PubSubChannel::new();

/// One of the two [`EVENTS`] subscribers: serial and CAN. Made at boot, before the BOOT event.
pub type EventSubscriber = Subscriber<'static, CriticalSectionRawMutex, Stamped, 8, 2, 0>;

pub static STORAGE: Mutex<CriticalSectionRawMutex, Option<Storage>> = Mutex::new(None);

/// A new overcurrent limit for the sampler to write to the INA237, in mA.
pub static OC_LIMIT_MA: Signal<CriticalSectionRawMutex, u32> = Signal::new();

/// A new UART baud rate.
pub static SERIAL_BAUD: Signal<CriticalSectionRawMutex, u32> = Signal::new();

/// The DroneCAN node ID, fixed at boot.
pub static NODE_ID: AtomicU8 = AtomicU8::new(0);

/// How long RESTORE holds PWR_CUTOFF high to release an LM5060 fault latch.
const RESTORE_PULSE: Duration = Duration::from_millis(20);

pub fn now_ms() -> u64 {
    Instant::now().as_millis()
}

pub fn init(controller: Controller) {
    CONTROLLER.lock(|c| c.borrow_mut().replace(controller));
}

/// Runs `f` on the controller. Keep `f` short: interrupts wait while it runs.
pub fn with<R>(f: impl FnOnce(&mut Controller) -> R) -> R {
    CONTROLLER.lock(|c| f(c.borrow_mut().as_mut().expect("controller set at boot")))
}

pub fn node_id() -> u8 {
    NODE_ID.load(Ordering::Relaxed)
}

pub fn emit(events: Events) {
    events.iter().for_each(emit_one);
}

pub fn emit_one(e: Event) {
    info!("event {} {}", e.name(), e.argument());
    EVENTS
        .immediate_publisher()
        .publish_immediate((now_ms(), e));
}

/// The ESP32-C5 eFuse MAC, zero-padded to DroneCAN's 16-byte unique ID.
pub fn unique_id() -> [u8; 16] {
    let mut id = [0u8; 16];
    let mac = esp_hal::efuse::base_mac_address();
    let mac = mac.as_bytes();
    id[..mac.len()].copy_from_slice(mac);
    id
}

// --- Actions -------------------------------------------------------------------------------------

/// A non-emergency cutoff (serial `CUTOFF`, DroneCAN Command).
pub fn cutoff() -> CommandResult {
    let (result, events) = with(|c| {
        let out = c.command_cutoff();
        cutoff::drive(c.cutoff_output());
        out
    });
    emit(events);
    result
}

/// Clears a cutoff or LM5060 fault: PWR_CUTOFF high for [`RESTORE_PULSE`], then low.
pub async fn restore() {
    cutoff::hold_high(true);
    cutoff::drive(true);
    Timer::after(RESTORE_PULSE).await;
    let events = with(|c| c.restore(now_ms()));
    emit(events);
    cutoff::hold_high(false);
    with(|c| cutoff::drive(c.cutoff_output()));
}

/// Applies a parameter the host has changed.
pub fn apply_param(id: ParamId) {
    let (events, change) = with(|c| c.apply_param(id));
    emit(events);
    apply_hardware(change);
}

/// Applies every parameter after `DEFAULTS` or ERASE. `previous` is what they were before.
pub fn apply_all_params(previous: &Params) {
    let (events, changes) = with(|c| c.reset_params(previous));
    emit(events);
    changes.into_iter().for_each(apply_hardware);
}

fn apply_hardware(change: HardwareChange) {
    match change {
        HardwareChange::None => {}
        HardwareChange::OvercurrentLimit { ma } => OC_LIMIT_MA.signal(ma),
        HardwareChange::SerialBaud(baud) => SERIAL_BAUD.signal(baud),
        HardwareChange::AfterReboot => info!("takes effect after a reboot"),
    }
}

/// Saves the parameters to flash.
pub async fn save() -> bool {
    let params = with(|c| *c.params());
    let mut storage = STORAGE.lock().await;
    let Some(storage) = storage.as_mut() else {
        return false;
    };
    storage
        .save(&params)
        .inspect_err(|e| warn!("flash save failed: {e:?}"))
        .is_ok()
}

/// ERASE: back to the defaults, and the saved record removed.
pub async fn erase() -> bool {
    let previous = with(|c| core::mem::take(c.params_mut()));
    apply_all_params(&previous);
    let mut storage = STORAGE.lock().await;
    let Some(storage) = storage.as_mut() else {
        return false;
    };
    storage
        .erase()
        .inspect_err(|e| warn!("flash erase failed: {e:?}"))
        .is_ok()
}

/// Restarts after `delay`, long enough for a reply to go out.
pub async fn reboot(delay: Duration) -> ! {
    info!("rebooting");
    Timer::after(delay).await;
    esp_hal::system::software_reset()
}
