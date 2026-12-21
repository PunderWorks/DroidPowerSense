//! DroneCAN over the TWAI controller (CAN 2.0B, 1 Mbps). Framing, reassembly and every payload
//! come from `dps_core::dronecan`; this sends and receives frames.

use core::sync::atomic::{AtomicBool, Ordering};

use dps_core::controller::CommandResult;
use dps_core::dronecan::{self, RX_CAPACITY, board, param};
use dps_core::schedule::Periodic;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::Async;
use esp_hal::canfd::{CanFdRx, CanFdTx, ErrorState, ExtendedId, Frame, Id};
use log::{info, warn};
use pundercan::dronecan::frame::{Header, TransferKind, priority};
use pundercan::dronecan::rx::Reassembler;
use pundercan::dronecan::tx::{self, TransferId};
use pundercan::dronecan::types::file::BeginFirmwareUpdate;
use pundercan::dronecan::types::power::{BatteryInfo, CircuitStatus};
use pundercan::dronecan::types::protocol::{
    ExecuteOpcode, GetNodeInfo, GetSet, NodeStatus, RestartNode, RestartNodeResponse,
};
use pundercan::dronecan::types::punderworks::power::{
    BoardStatus, Command, CommandRequest, CommandResponse, Event, GetBatteryPreset,
};
use pundercan::dronecan::types::{Message, Payload, Service};
use static_cell::StaticCell;

use crate::shared::{self, EventSubscriber};
use crate::update;
use crate::watchdog;

/// Set while transmits fail, so the log reports the change rather than every frame.
static FAILING: AtomicBool = AtomicBool::new(false);

/// The transmit half, shared by the receive task (responses) and the publisher.
pub type Tx = Mutex<NoopRawMutex, CanFdTx<'static, Async>>;

static TX: StaticCell<Tx> = StaticCell::new();

/// Long enough for the RestartNode response to go out.
const REBOOT_DELAY: Duration = Duration::from_millis(20);

/// Incoming transfers in progress at once (one per remote node and type).
const RX_SLOTS: usize = 4;

/// Big enough for the largest payload sent: GetNodeInfo's response.
const TX_BUF: usize = 384;

/// Shares the transmit half between the two tasks. Call once.
pub fn init_tx(can: CanFdTx<'static, Async>) -> &'static Tx {
    TX.init(Mutex::new(can))
}

/// Sends one transfer. A frame the bus doesn't take (no other node, bus off) drops the rest.
async fn send(tx: &Tx, header: &Header, transfer_id: u8, signature: u64, payload: &[u8]) {
    let mut tx = tx.lock().await;
    for f in tx::frames(header, transfer_id, signature, payload) {
        let Some(id) = ExtendedId::new(f.id) else {
            return;
        };
        let Ok(frame) = Frame::new(id, f.data()) else {
            return;
        };
        if let Err(e) = tx.transmit_async(&frame).await {
            let state = tx.error_state();
            if state == ErrorState::BusOff {
                tx.request_bus_off_recovery();
            }
            update::TX_FAILURES.fetch_add(1, Ordering::Relaxed);
            if !FAILING.swap(true, Ordering::Relaxed) {
                warn!("CAN transmit failed ({e:?}, {state:?}); is another node on the bus?");
            }
            return;
        }
    }
    if FAILING.swap(false, Ordering::Relaxed) {
        info!("CAN transmitting again");
    }
}

async fn publish<M: Message>(tx: &Tx, msg: &M, prio: u8, transfer_id: &mut TransferId) {
    let mut buf = [0u8; TX_BUF];
    let Some(n) = msg.encode(&mut buf) else {
        return;
    };
    let header = Header::message(prio, M::ID, shared::node_id());
    send(
        tx,
        &header,
        transfer_id.take_next(),
        M::SIGNATURE,
        &buf[..n],
    )
    .await;
}

/// Sends a request to `destination` (a firmware update's `file.GetInfo` and `file.Read`, at
/// priority 24 as PunderCAN's design gives).
pub async fn request<S: Service>(tx: &Tx, destination: u8, transfer_id: u8, request: &S::Request) {
    let mut buf = [0u8; TX_BUF];
    let Some(n) = request.encode(&mut buf) else {
        return;
    };
    let header = Header::request(priority::LOW, S::ID, shared::node_id(), destination);
    send(tx, &header, transfer_id, S::SIGNATURE, &buf[..n]).await;
}

async fn respond<S: Service>(tx: &Tx, request: &Header, transfer_id: u8, response: &S::Response) {
    let mut buf = [0u8; TX_BUF];
    let Some(n) = response.encode(&mut buf) else {
        return;
    };
    send(
        tx,
        &Header::response_to(request),
        transfer_id,
        S::SIGNATURE,
        &buf[..n],
    )
    .await;
}

fn uptime_sec() -> u32 {
    (shared::now_ms() / 1000) as u32
}

/// Receives frames: serves this node's requests, passes responses to the update and NodeStatus
/// to the image confirmer.
#[embassy_executor::task]
pub async fn rx(mut rx: CanFdRx<'static, Async>, tx: &'static Tx) {
    let mut reassembler = Reassembler::<RX_SLOTS, RX_CAPACITY>::new(shared::node_id());
    loop {
        let frame = rx.receive_async().await;
        let Id::Extended(id) = frame.id() else {
            continue;
        };
        if frame.is_fd() {
            continue;
        }
        let Some(frame) = pundercan::dronecan::frame::Frame::new(id.as_raw(), frame.payload())
        else {
            continue;
        };
        let now = shared::now_ms() as u32;
        let Ok(Some(t)) = reassembler.accept(&frame, now, dronecan::accepted_signature) else {
            continue;
        };
        match t.header.kind {
            TransferKind::Message => update::heard_node_status(t.header.source),
            TransferKind::Response => {
                if let Ok(id) = u8::try_from(t.header.data_type_id) {
                    update::response(t.header.source, t.transfer_id, id, t.payload);
                }
            }
            TransferKind::Request => {
                let (header, transfer_id, (payload, len)) =
                    (t.header, t.transfer_id, copy(t.payload));
                serve(tx, &header, transfer_id, &payload[..len]).await;
            }
        }
    }
}

/// The reassembler lends its buffer only until the next frame; serving awaits, so copy.
fn copy(payload: &[u8]) -> ([u8; RX_CAPACITY], usize) {
    let mut buf = [0u8; RX_CAPACITY];
    let n = payload.len().min(RX_CAPACITY);
    buf[..n].copy_from_slice(&payload[..n]);
    (buf, n)
}

async fn serve(tx: &Tx, header: &Header, tid: u8, payload: &[u8]) {
    let Ok(id) = u8::try_from(header.data_type_id) else {
        return;
    };
    match id {
        GetNodeInfo::ID => {
            let status = update::node_status(uptime_sec());
            let info = board::node_info(status, &crate::DESCRIPTOR, shared::unique_id());
            respond::<GetNodeInfo>(tx, header, tid, &info).await;
        }
        GetSet::ID => {
            let Ok(req) = <GetSet as Service>::Request::decode(payload) else {
                return;
            };
            let (response, changed) = shared::with(|c| param::get_set(c.params_mut(), &req));
            respond::<GetSet>(tx, header, tid, &response).await;
            if let Some(id) = changed {
                shared::apply_param(id);
            }
        }
        ExecuteOpcode::ID => {
            let Ok(req) = <ExecuteOpcode as Service>::Request::decode(payload) else {
                return;
            };
            let ok = match param::opcode(&req) {
                Some(param::Opcode::Save) => shared::save().await,
                Some(param::Opcode::Erase) => shared::erase().await,
                None => false,
            };
            respond::<ExecuteOpcode>(tx, header, tid, &param::execute_opcode_response(ok)).await;
        }
        RestartNode::ID => {
            let Ok(req) = <RestartNode as Service>::Request::decode(payload) else {
                return;
            };
            let ok = req.is_valid();
            respond::<RestartNode>(tx, header, tid, &RestartNodeResponse { ok }).await;
            if ok {
                shared::reboot(REBOOT_DELAY).await;
            }
        }
        Command::ID => {
            let Ok(req) = CommandRequest::decode(payload) else {
                return;
            };
            let result = match req.command {
                CommandRequest::CUTOFF => match shared::cutoff() {
                    CommandResult::Done => CommandResponse::RESULT_OK,
                    CommandResult::PendingRegen => CommandResponse::RESULT_PENDING_REGEN,
                },
                CommandRequest::RESTORE => {
                    shared::restore().await;
                    CommandResponse::RESULT_OK
                }
                _ => CommandResponse::RESULT_REJECTED,
            };
            let status_flags = shared::with(|c| c.flags().to_word());
            let response = CommandResponse {
                result,
                status_flags,
            };
            respond::<Command>(tx, header, tid, &response).await;
        }
        BeginFirmwareUpdate::ID => {
            let Ok(req) = <BeginFirmwareUpdate as Service>::Request::decode(payload) else {
                return;
            };
            let response = update::begin(header.source, &req).await;
            respond::<BeginFirmwareUpdate>(tx, header, tid, &response).await;
        }
        GetBatteryPreset::ID => {
            let Ok(req) = <GetBatteryPreset as Service>::Request::decode(payload) else {
                return;
            };
            respond::<GetBatteryPreset>(tx, header, tid, &board::battery_preset(req.index)).await;
        }
        _ => {}
    }
}

/// Publishes the periodic messages and events.
#[embassy_executor::task]
pub async fn publisher(tx: &'static Tx, mut events: EventSubscriber) {
    let mut node_status = (Periodic::new(), TransferId::default());
    let mut battery_info = (Periodic::new(), TransferId::default());
    let mut circuit_status = (Periodic::new(), TransferId::default());
    let mut board_status = (Periodic::new(), TransferId::default());
    let mut event_tid = TransferId::default();
    info!("DroneCAN node {}", shared::node_id());
    loop {
        watchdog::beat(watchdog::Task::CanTx);
        let fast = shared::with(|c| c.params().can_fast_rate_hz);
        let deadline = [
            node_status.0.deadline(1),
            battery_info.0.deadline(1),
            circuit_status.0.deadline(fast),
            board_status.0.deadline(1),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(u64::MAX);
        let wait = Timer::at(Instant::from_millis(deadline));
        match select(events.next_message_pure(), wait).await {
            Either::First((_, event)) => {
                let circuit = shared::with(|c| c.circuit());
                let msg: Event = board::event(circuit, &event);
                publish(tx, &msg, priority::HIGH, &mut event_tid).await;
            }
            Either::Second(()) => {
                let now = shared::now_ms();
                if circuit_status.0.poll(now, fast) {
                    let msg: CircuitStatus = shared::with(|c| c.circuit_status());
                    publish(tx, &msg, priority::MEDIUM, &mut circuit_status.1).await;
                }
                if battery_info.0.poll(now, 1) {
                    let msg: BatteryInfo = shared::with(|c| c.battery_info());
                    publish(tx, &msg, priority::MEDIUM, &mut battery_info.1).await;
                }
                if node_status.0.poll(now, 1) {
                    let msg: NodeStatus = update::node_status(uptime_sec());
                    publish(tx, &msg, priority::LOW, &mut node_status.1).await;
                }
                if board_status.0.poll(now, 1) {
                    let msg: BoardStatus = shared::with(|c| c.board_status());
                    publish(tx, &msg, priority::LOW, &mut board_status.1).await;
                }
            }
        }
    }
}
