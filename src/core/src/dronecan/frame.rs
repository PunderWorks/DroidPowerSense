//! CAN frames, 29-bit identifiers and tail bytes.

/// Message and service transfers. Anonymous messages (source node 0) aren't used: every DPS board
/// has a static node ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransferKind {
    Message,
    Request,
    Response,
}

/// Lower numbers win arbitration. These are libcanard's named levels.
pub mod priority {
    pub const HIGHEST: u8 = 0;
    pub const HIGH: u8 = 8;
    pub const MEDIUM: u8 = 16;
    pub const LOW: u8 = 24;
    pub const LOWEST: u8 = 31;
}

/// Everything in a frame's 29-bit identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// 0–31.
    pub priority: u8,
    pub kind: TransferKind,
    /// 16 bits for messages, 8 for services.
    pub data_type_id: u16,
    /// 1–127.
    pub source: u8,
    /// The addressed node for services; 0 for messages.
    pub destination: u8,
}

impl Header {
    pub fn message(priority: u8, data_type_id: u16, source: u8) -> Self {
        Self {
            priority,
            kind: TransferKind::Message,
            data_type_id,
            source,
            destination: 0,
        }
    }

    /// A request this node sends to `destination`.
    pub fn request(priority: u8, service_id: u8, source: u8, destination: u8) -> Self {
        Self {
            priority,
            kind: TransferKind::Request,
            data_type_id: service_id as u16,
            source,
            destination,
        }
    }

    /// The response header for a request this node received.
    pub fn response_to(request: &Header) -> Self {
        Self {
            priority: request.priority,
            kind: TransferKind::Response,
            data_type_id: request.data_type_id,
            source: request.destination,
            destination: request.source,
        }
    }

    pub fn can_id(&self) -> u32 {
        let prio = ((self.priority & 0x1F) as u32) << 24;
        let source = (self.source & 0x7F) as u32;
        match self.kind {
            TransferKind::Message => prio | (self.data_type_id as u32) << 8 | source,
            TransferKind::Request | TransferKind::Response => {
                let request = (self.kind == TransferKind::Request) as u32;
                prio | ((self.data_type_id & 0xFF) as u32) << 16
                    | request << 15
                    | ((self.destination & 0x7F) as u32) << 8
                    | 1 << 7
                    | source
            }
        }
    }

    pub fn from_can_id(id: u32) -> Self {
        let priority = ((id >> 24) & 0x1F) as u8;
        let source = (id & 0x7F) as u8;
        if id & (1 << 7) == 0 {
            let mut data_type_id = ((id >> 8) & 0xFFFF) as u16;
            if source == 0 {
                // Anonymous: only the low 2 bits are the type ID.
                data_type_id &= 0x3;
            }
            Self::message(priority, data_type_id, source)
        } else {
            Self {
                priority,
                kind: if id & (1 << 15) != 0 {
                    TransferKind::Request
                } else {
                    TransferKind::Response
                },
                data_type_id: ((id >> 16) & 0xFF) as u16,
                source,
                destination: ((id >> 8) & 0x7F) as u8,
            }
        }
    }
}

/// The last byte of every frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TailByte {
    pub start: bool,
    pub end: bool,
    pub toggle: bool,
    /// 0–31.
    pub transfer_id: u8,
}

impl TailByte {
    pub fn to_byte(self) -> u8 {
        (self.start as u8) << 7
            | (self.end as u8) << 6
            | (self.toggle as u8) << 5
            | (self.transfer_id & 0x1F)
    }

    pub fn from_byte(b: u8) -> Self {
        Self {
            start: b & 0x80 != 0,
            end: b & 0x40 != 0,
            toggle: b & 0x20 != 0,
            transfer_id: b & 0x1F,
        }
    }
}

/// A classic CAN 2.0B extended frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// 29-bit identifier.
    pub id: u32,
    pub data: [u8; 8],
    /// 0–8.
    pub len: u8,
}

impl Frame {
    /// `None` if `data` is longer than 8 bytes.
    pub fn new(id: u32, data: &[u8]) -> Option<Self> {
        if data.len() > 8 {
            return None;
        }
        let mut frame = Self {
            id: id & 0x1FFF_FFFF,
            data: [0; 8],
            len: data.len() as u8,
        };
        frame.data[..data.len()].copy_from_slice(data);
        Some(frame)
    }

    pub fn data(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }

    pub fn header(&self) -> Header {
        Header::from_can_id(self.id)
    }

    pub fn tail(&self) -> Option<TailByte> {
        self.data().last().map(|&b| TailByte::from_byte(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_id_layout() {
        // NodeStatus from node 61 at medium priority.
        let h = Header::message(priority::MEDIUM, 341, 61);
        assert_eq!(h.can_id(), 16 << 24 | 341 << 8 | 61);
        assert_eq!(Header::from_can_id(h.can_id()), h);
    }

    #[test]
    fn service_id_layout() {
        let request = Header {
            priority: priority::LOW,
            kind: TransferKind::Request,
            data_type_id: 11,
            source: 10,
            destination: 61,
        };
        let id = request.can_id();
        assert_eq!(id, 24 << 24 | 11 << 16 | 1 << 15 | 61 << 8 | 1 << 7 | 10);
        assert_eq!(Header::from_can_id(id), request);

        let response = Header::response_to(&request);
        assert_eq!(response.source, 61);
        assert_eq!(response.destination, 10);
        assert_eq!(
            response.can_id(),
            24 << 24 | 11 << 16 | 10 << 8 | 1 << 7 | 61
        );
        assert_eq!(Header::from_can_id(response.can_id()), response);
    }

    #[test]
    fn anonymous_message_type_id_is_two_bits() {
        let id = 16 << 24 | 0xABCD << 8;
        let h = Header::from_can_id(id);
        assert_eq!(h.kind, TransferKind::Message);
        assert_eq!(h.data_type_id, 0xABCD & 0x3);
    }

    #[test]
    fn tail_byte_round_trip() {
        let t = TailByte {
            start: true,
            end: false,
            toggle: true,
            transfer_id: 17,
        };
        assert_eq!(t.to_byte(), 0x80 | 0x20 | 17);
        assert_eq!(TailByte::from_byte(t.to_byte()), t);
        assert_eq!(TailByte::from_byte(0xC5).transfer_id, 5);
    }

    #[test]
    fn frame_limits() {
        assert!(Frame::new(1, &[0; 9]).is_none());
        let f = Frame::new(0xFFFF_FFFF, &[1, 2, 3]).unwrap();
        assert_eq!(f.id, 0x1FFF_FFFF);
        assert_eq!(f.data(), &[1, 2, 3]);
        assert_eq!(f.tail(), Some(TailByte::from_byte(3)));
        assert_eq!(Frame::new(1, &[]).unwrap().tail(), None);
    }
}
