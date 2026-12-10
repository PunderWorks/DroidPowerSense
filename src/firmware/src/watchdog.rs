//! The hardware watchdog (TIMG1's MWDT). It is fed only while every periodic task keeps checking
//! in ([`dps_core::liveness`]), so a stuck task resets the board, and the cutoff state carries
//! over the reset (`cutoff.rs`).

use core::cell::RefCell;

use dps_core::liveness::Liveness;
use embassy_sync::blocking_mutex::{Mutex, raw::CriticalSectionRawMutex};
use embassy_time::{Duration, Timer};
use esp_hal::peripherals::TIMG1;
use esp_hal::time::Duration as HalDuration;
use esp_hal::timer::timg::{MwdtStage, Wdt};
use log::error;

use crate::shared;

/// The tasks that must keep checking in.
#[derive(Clone, Copy, Debug)]
pub enum Task {
    /// Every 20 ms.
    Sampler,
    /// At least once a second (the `B` line).
    SerialTx,
    /// At least once a second (NodeStatus), when CAN is up.
    CanTx,
}

const TASKS: usize = 3;

static LIVENESS: Mutex<CriticalSectionRawMutex, RefCell<Liveness<TASKS>>> =
    Mutex::new(RefCell::new(Liveness::new()));

/// A task checking in later than this counts as stuck. The slowest wakes at least once a second.
const MAX_AGE_MS: u64 = 3_000;
/// How often the feeder checks.
const FEED_EVERY: Duration = Duration::from_millis(500);
/// The watchdog resets the board this long after the last feed.
const TIMEOUT_SECS: u64 = 5;

/// Starts watching `task`. Call before spawning it.
pub fn watch(task: Task) {
    LIVENESS.lock(|l| l.borrow_mut().watch(task as usize, shared::now_ms()));
}

/// `task` is alive.
pub fn beat(task: Task) {
    LIVENESS.lock(|l| l.borrow_mut().beat(task as usize, shared::now_ms()));
}

/// Arms the watchdog and feeds it while every watched task is alive.
#[embassy_executor::task]
pub async fn feeder(mut wdt: Wdt<TIMG1<'static>>) {
    wdt.set_timeout(MwdtStage::Stage0, HalDuration::from_secs(TIMEOUT_SECS));
    wdt.enable();
    let mut reported = false;
    loop {
        match LIVENESS.lock(|l| l.borrow().stalled(shared::now_ms(), MAX_AGE_MS)) {
            None => {
                wdt.feed();
                reported = false;
            }
            Some(task) if !reported => {
                error!("task {task} stopped checking in; the watchdog will reset the board");
                reported = true;
            }
            Some(_) => {}
        }
        Timer::after(FEED_EVERY).await;
    }
}
