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

/// Payload capacity for incoming transfers: the largest request the board serves
/// (`param.GetSet`).
pub const RX_CAPACITY: usize = <types::protocol::GetSetRequest as types::Payload>::MAX_SIZE;

/// The data type signature of each request this node serves, for [`rx::Reassembler::accept`].
/// Everything else (other nodes' messages, responses, unknown services) is ignored.
pub fn served_request_signature(header: &Header) -> Option<u64> {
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
    fn rx_capacity_fits_get_set() {
        assert_eq!(RX_CAPACITY, 224);
    }
}
