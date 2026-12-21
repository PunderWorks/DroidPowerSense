//! Firmware updates over CAN: the update task, and confirming or rolling back the image after
//! the restart into it. The rules are `dps_core::update` (transfer, confirm); this carries out
//! their steps on the bus and in flash.

use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering};

use dps_core::dronecan::RX_CAPACITY;
use dps_core::dronecan::board;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::{Mutex as BlockingMutex, raw::CriticalSectionRawMutex};
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use log::{error, info, warn};
use pundercan::dronecan::types::file::{
    BeginFirmwareUpdateRequest, BeginFirmwareUpdateResponse, GetInfo, GetInfoRequest, Read,
    ReadRequest,
};
use pundercan::dronecan::types::{Payload, Service};
use pundercan::update::confirm::{Action, BusHealth, Confirmer, State};
use pundercan::update::transfer::{Step, Update};

use crate::can::{self, Tx};
use crate::shared;

/// The bootloader was built with rollback (`build.rs`); without it, updates are refused.
const ROLLBACK: bool = matches!(env!("DPS_ROLLBACK").as_bytes(), b"true");

/// How often the update steps while waiting for a response (timeouts are 500 ms).
const STEP_EVERY: Duration = Duration::from_millis(20);

static UPDATE: BlockingMutex<CriticalSectionRawMutex, RefCell<Option<Update>>> =
    BlockingMutex::new(RefCell::new(None));

/// A `GetInfo` or `Read` response, from the receive task to the update task.
pub struct Response {
    source: u8,
    transfer_id: u8,
    service_id: u8,
    payload: [u8; RX_CAPACITY],
    len: usize,
}

static RESPONSES: Channel<CriticalSectionRawMutex, Response, 2> = Channel::new();

/// An update was accepted: the task starts stepping.
static STARTED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

fn with_update<R>(f: impl FnOnce(&mut Update) -> R) -> Option<R> {
    UPDATE.lock(|u| u.borrow_mut().as_mut().map(f))
}

/// NodeStatus with the update's part: mode SOFTWARE_UPDATE while one runs, WARNING after one
/// fails.
pub fn node_status(uptime_sec: u32) -> pundercan::dronecan::types::protocol::NodeStatus {
    let status = shared::with(|c| c.node_status(uptime_sec));
    let now = shared::now_ms();
    let (updating, failed) =
        with_update(|u| (u.in_progress(), u.warning(now))).unwrap_or((false, false));
    board::with_update(status, updating, failed)
}

/// Answers `BeginFirmwareUpdate` from `caller`.
pub async fn begin(caller: u8, req: &BeginFirmwareUpdateRequest) -> BeginFirmwareUpdateResponse {
    // Until this image is confirmed, the other slot holds the image a rollback goes back to.
    if CONFIRMER.lock(|c| c.borrow().is_some_and(|c| c.state() == State::Waiting)) {
        return BeginFirmwareUpdateResponse {
            error: BeginFirmwareUpdateResponse::ERROR_INVALID_MODE,
            optional_error_message: "image not confirmed yet".into(),
        };
    }
    if UPDATE.lock(|u| u.borrow().is_none()) {
        let slot = {
            let mut storage = shared::STORAGE.lock().await;
            storage.as_mut().map(|s| s.next_slot())
        };
        match slot {
            Some(Ok(slot)) => {
                info!("update slot {:#x}, {} bytes", slot.address, slot.size);
                UPDATE.lock(|u| {
                    u.borrow_mut()
                        .get_or_insert_with(|| Update::new(board::update_board(ROLLBACK), slot));
                });
            }
            failed => {
                error!("no OTA slot to update: {failed:?}");
                return BeginFirmwareUpdateResponse {
                    error: BeginFirmwareUpdateResponse::ERROR_UNKNOWN,
                    optional_error_message: "no OTA slot".into(),
                };
            }
        }
    }
    let load = shared::with(|c| c.update_load(shared::now_ms()).conditions());
    let resp = with_update(|u| u.begin(caller, req, load)).expect("made above");
    if resp.error == BeginFirmwareUpdateResponse::ERROR_OK {
        info!("firmware update from node {caller}");
        STARTED.signal(());
    } else {
        warn!(
            "firmware update refused: {}",
            core::str::from_utf8(resp.optional_error_message.as_slice()).unwrap_or("?")
        );
    }
    resp
}

/// A response for the update, from the receive task. Dropped if the update task is behind: the
/// request then times out and is sent again.
pub fn response(source: u8, transfer_id: u8, service_id: u8, payload: &[u8]) {
    let mut r = Response {
        source,
        transfer_id,
        service_id,
        payload: [0; RX_CAPACITY],
        len: payload.len().min(RX_CAPACITY),
    };
    r.payload[..r.len].copy_from_slice(&payload[..r.len]);
    let _ = RESPONSES.try_send(r);
}

/// Carries out the update's steps.
#[embassy_executor::task]
pub async fn run(tx: &'static Tx) {
    loop {
        STARTED.wait().await;
        RESPONSES.clear();
        while with_update(|u| u.in_progress()).unwrap_or(false) {
            step(tx).await;
            if let Either::First(r) = select(RESPONSES.receive(), Timer::after(STEP_EVERY)).await {
                handle(r).await;
            }
        }
        if let Some(Some(why)) = with_update(|u| u.failure()) {
            warn!("firmware update failed: {why:?}");
        }
    }
}

async fn handle(r: Response) {
    let now = shared::now_ms();
    let payload = &r.payload[..r.len];
    if r.service_id == GetInfo::ID {
        if let Ok(resp) = <GetInfo as Service>::Response::decode(payload) {
            with_update(|u| u.on_info(r.source, r.transfer_id, &resp, now));
        }
    } else if r.service_id == Read::ID {
        let Ok(resp) = <Read as Service>::Response::decode(payload) else {
            return;
        };
        let Some(Some(address)) = with_update(|u| u.on_read(r.source, r.transfer_id, &resp, now))
        else {
            return;
        };
        let ok = {
            let mut storage = shared::STORAGE.lock().await;
            storage
                .as_mut()
                .is_some_and(|s| s.write_slot(address, resp.data.as_slice()).is_ok())
        };
        if !ok {
            with_update(|u| u.flash_failed(shared::now_ms()));
        }
    }
}

/// Runs every step due now.
async fn step(tx: &Tx) {
    loop {
        let now = shared::now_ms();
        let load = shared::with(|c| c.update_load(now).conditions());
        let Some(Some(step)) = with_update(|u| u.poll(load, now)) else {
            return;
        };
        match step {
            Step::GetInfo {
                server,
                transfer_id,
                path,
            } => {
                can::request::<GetInfo>(tx, server, transfer_id, &GetInfoRequest { path }).await;
            }
            Step::Read {
                server,
                transfer_id,
                offset,
                path,
            } => {
                can::request::<Read>(tx, server, transfer_id, &ReadRequest { offset, path }).await;
            }
            Step::Erase { address } => {
                let ok = flash(|s| s.erase_slot(address)).await;
                if !ok {
                    with_update(|u| u.flash_failed(shared::now_ms()));
                }
            }
            Step::Finish { marker } => {
                info!("firmware image received and checked; switching to it");
                if flash(|s| s.activate(&marker)).await {
                    with_update(|u| u.activated(shared::now_ms()));
                } else {
                    with_update(|u| u.flash_failed(shared::now_ms()));
                }
            }
            Step::Restart => shared::reboot(Duration::from_millis(0)).await,
        }
    }
}

/// Runs `f` on the flash; false if there is no flash or `f` failed.
async fn flash<T>(
    f: impl FnOnce(&mut crate::storage::Storage) -> Result<T, crate::storage::Error>,
) -> bool {
    let mut storage = shared::STORAGE.lock().await;
    match storage.as_mut().map(f) {
        Some(Ok(_)) => true,
        Some(Err(e)) => {
            error!("update flash access failed: {e:?}");
            false
        }
        None => false,
    }
}

// --- After the restart ---------------------------------------------------------------------------

static CONFIRMER: BlockingMutex<CriticalSectionRawMutex, RefCell<Option<Confirmer>>> =
    BlockingMutex::new(RefCell::new(None));

/// Frames the CAN controller failed to send, for "transmit works".
pub static TX_FAILURES: AtomicU32 = AtomicU32::new(0);

/// At boot, after the flash is ready: whether the running image needs confirming. True if
/// [`confirm`] must run.
pub async fn start_confirming() -> bool {
    let mut storage = shared::STORAGE.lock().await;
    let Some(storage) = storage.as_mut() else {
        error!("no flash: can't check the image's OTA state");
        return false;
    };
    let facts = match storage.boot_facts() {
        Ok(f) => f,
        Err(e) => {
            error!("can't read the OTA state: {e:?}");
            return false;
        }
    };
    let (confirmer, clear) = Confirmer::begin(facts, shared::now_ms());
    if clear && let Err(e) = storage.clear_marker() {
        warn!("can't clear a stale update marker: {e:?}");
    }
    let waiting = confirmer.state() == State::Waiting;
    if waiting {
        match confirmer.source_node() {
            Some(node) => info!("new image from node {node}: confirming once the bus works"),
            None => info!("new image: confirming once the board checks pass"),
        }
    }
    CONFIRMER.lock(|c| c.borrow_mut().replace(confirmer));
    waiting
}

/// A NodeStatus arrived from `node`.
pub fn heard_node_status(node: u8) {
    let now = shared::now_ms();
    CONFIRMER.lock(|c| {
        if let Some(c) = c.borrow_mut().as_mut() {
            c.heard_node_status(node, now);
        }
    });
}

/// Confirms the running image or rolls it back. `can_up`: CAN started (NodeStatus going out);
/// `board_ok`: the INA237 answered at init (the cutoff path is armed before this runs).
#[embassy_executor::task]
pub async fn confirm(can_up: bool, board_ok: bool) {
    let mut failures = TX_FAILURES.load(Ordering::Relaxed);
    loop {
        Timer::after(Duration::from_secs(1)).await;
        let now_failures = TX_FAILURES.load(Ordering::Relaxed);
        let bus = BusHealth {
            online: can_up,
            transmit_ok: can_up && now_failures == failures,
        };
        failures = now_failures;
        let now = shared::now_ms();
        let action = CONFIRMER.lock(|c| {
            c.borrow_mut()
                .as_mut()
                .map_or(Action::Nothing, |c| c.tick(bus, board_ok, now))
        });
        match action {
            Action::Nothing => continue,
            Action::Confirm => {
                let ok = flash(|s| {
                    s.clear_marker()?;
                    s.set_running_valid(true)
                })
                .await;
                if ok {
                    info!("new image confirmed");
                } else {
                    error!("can't confirm the new image; it rolls back at the next reset");
                }
                return;
            }
            Action::RollBack => {
                error!("new image not confirmed in time; rolling back");
                flash(|s| {
                    s.clear_marker()?;
                    s.set_running_valid(false)
                })
                .await;
                // Restarting even if the state write failed: still pending, the bootloader
                // aborts it.
                shared::reboot(Duration::from_millis(20)).await;
            }
        }
    }
}
