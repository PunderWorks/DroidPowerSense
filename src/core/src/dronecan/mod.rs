//! DroneCAN (UAVCAN v0) on classic CAN 2.0B: framing, serialization and the board's data types.
//!
//! - [`bit_timing`]: the PunderWorks bus timing, 1 Mbit/s sampling at 80 %.
//! - [`bits`], [`float16`], [`crc`]: the wire encoding, matching libcanard bit for bit.
//! - [`frame`]: 29-bit identifiers and tail bytes; [`tx`] splits a transfer into frames and
//!   [`rx`] reassembles incoming ones.
//! - [`types`]: the messages and services, standard and `punderworks.power`.
//! - [`board`]: what this board puts in each message.
//!
//! The protocol is specified in firmware-design.md, *DroneCAN*; the vendor definitions are in
//! `dsdl/punderworks/`.

pub mod bit_timing;
pub mod bits;
pub mod board;
pub mod crc;
pub mod float16;
pub mod frame;
pub mod param;
pub mod rx;
pub mod tx;
pub mod types;

use frame::{Header, TransferKind};
use types::Service;

/// Payload capacity for incoming transfers: the largest the board accepts, a `file.Read` response
/// during a firmware update (larger than any request it serves).
pub const RX_CAPACITY: usize = max(
    <types::protocol::GetSetRequest as types::Payload>::MAX_SIZE,
    max(
        <types::file::ReadResponse as types::Payload>::MAX_SIZE,
        <types::file::BeginFirmwareUpdateRequest as types::Payload>::MAX_SIZE,
    ),
);

const fn max(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// The data type signature of each request this node serves, for [`rx::Reassembler::accept`].
/// Everything else (other nodes' messages, responses, unknown services) is ignored.
pub fn served_request_signature(header: &Header) -> Option<u64> {
    use types::file::BeginFirmwareUpdate;
    use types::protocol::{ExecuteOpcode, GetNodeInfo, GetSet, RestartNode};
    use types::punderworks::{Command, GetBatteryPreset};

    if header.kind != TransferKind::Request {
        return None;
    }
    let id = u8::try_from(header.data_type_id).ok()?;
    [
        (GetNodeInfo::ID, GetNodeInfo::SIGNATURE),
        (ExecuteOpcode::ID, ExecuteOpcode::SIGNATURE),
        (GetSet::ID, GetSet::SIGNATURE),
        (RestartNode::ID, RestartNode::SIGNATURE),
        (Command::ID, Command::SIGNATURE),
        (GetBatteryPreset::ID, GetBatteryPreset::SIGNATURE),
        (BeginFirmwareUpdate::ID, BeginFirmwareUpdate::SIGNATURE),
    ]
    .into_iter()
    .find(|&(service_id, _)| service_id == id)
    .map(|(_, signature)| signature)
}

/// The data type signature of each message this node listens to: NodeStatus, so that a new image
/// can hear the node that sent it (`update::confirm`).
pub fn heard_message_signature(header: &Header) -> Option<u64> {
    use types::Message;
    use types::protocol::NodeStatus;

    (header.kind == TransferKind::Message && header.data_type_id == NodeStatus::ID)
        .then_some(NodeStatus::SIGNATURE)
}

/// Everything this node takes in: the requests it serves, the responses it waits for as a
/// client, and the messages it listens to. For [`rx::Reassembler::accept`].
pub fn accepted_signature(header: &Header) -> Option<u64> {
    served_request_signature(header)
        .or_else(|| client_response_signature(header))
        .or_else(|| heard_message_signature(header))
}

/// The data type signature of each response this node waits for as a client: `file.GetInfo` and
/// `file.Read`, from the file server during a firmware update. Whether a response matches a request
/// actually in flight (node, transfer ID) is the update's business, not the reassembler's.
pub fn client_response_signature(header: &Header) -> Option<u64> {
    use types::file::{GetInfo, Read};

    if header.kind != TransferKind::Response {
        return None;
    }
    let id = u8::try_from(header.data_type_id).ok()?;
    [
        (GetInfo::ID, GetInfo::SIGNATURE),
        (Read::ID, Read::SIGNATURE),
    ]
    .into_iter()
    .find(|&(service_id, _)| service_id == id)
    .map(|(_, signature)| signature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use frame::priority;
    use types::Message;
    use types::protocol::{GetNodeInfo, GetSet, NodeStatus};
    use types::punderworks::GetBatteryPreset;

    fn request(id: u8) -> Header {
        Header {
            priority: priority::MEDIUM,
            kind: TransferKind::Request,
            data_type_id: id as u16,
            source: 10,
            destination: 61,
        }
    }

    #[test]
    fn serves_its_requests_only() {
        assert_eq!(
            served_request_signature(&request(GetSet::ID)),
            Some(GetSet::SIGNATURE)
        );
        assert_eq!(
            served_request_signature(&request(GetNodeInfo::ID)),
            Some(GetNodeInfo::SIGNATURE)
        );
        assert_eq!(
            served_request_signature(&request(GetBatteryPreset::ID)),
            Some(GetBatteryPreset::SIGNATURE)
        );
        assert_eq!(served_request_signature(&request(2)), None);
        let response = Header {
            kind: TransferKind::Response,
            ..request(GetSet::ID)
        };
        assert_eq!(served_request_signature(&response), None);
        let message = Header::message(priority::MEDIUM, NodeStatus::ID, 10);
        assert_eq!(served_request_signature(&message), None);
    }

    #[test]
    fn hears_node_status_and_takes_everything_it_uses() {
        use types::file::Read;
        use types::protocol::GetNodeInfo;
        let status = Header::message(priority::LOW, NodeStatus::ID, 10);
        assert_eq!(
            heard_message_signature(&status),
            Some(NodeStatus::SIGNATURE)
        );
        assert_eq!(accepted_signature(&status), Some(NodeStatus::SIGNATURE));
        let other = Header::message(priority::LOW, 1092, 10);
        assert_eq!(accepted_signature(&other), None);
        let read = Header {
            kind: TransferKind::Response,
            ..request(Read::ID)
        };
        assert_eq!(accepted_signature(&read), Some(Read::SIGNATURE));
        assert_eq!(
            accepted_signature(&request(GetNodeInfo::ID)),
            Some(GetNodeInfo::SIGNATURE)
        );
        // A NodeStatus-numbered service is not the message.
        assert_eq!(heard_message_signature(&request(85)), None);
    }

    #[test]
    fn client_responses_are_file_get_info_and_read_only() {
        use types::file::{GetInfo, Read};
        let response = |id| Header {
            kind: TransferKind::Response,
            ..request(id)
        };
        assert_eq!(
            client_response_signature(&response(Read::ID)),
            Some(Read::SIGNATURE)
        );
        assert_eq!(
            client_response_signature(&response(GetInfo::ID)),
            Some(GetInfo::SIGNATURE)
        );
        assert_eq!(client_response_signature(&response(GetSet::ID)), None);
        assert_eq!(client_response_signature(&request(Read::ID)), None);
    }

    #[test]
    fn serves_begin_firmware_update() {
        use types::file::BeginFirmwareUpdate;
        assert_eq!(
            served_request_signature(&request(BeginFirmwareUpdate::ID)),
            Some(BeginFirmwareUpdate::SIGNATURE)
        );
    }

    #[test]
    fn rx_capacity_fits_a_full_file_read_response() {
        assert_eq!(RX_CAPACITY, 260);
    }
}
