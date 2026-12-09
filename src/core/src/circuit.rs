//! Circuit identity: which of a droid's two power circuits this board serves.
//!
//! IO7 has a 10 k pull-up. High (no jumper) is circuit 1; low (jumper on) is circuit 2. Every
//! message the board sends carries the circuit ID (firmware-design.md, *Identity*).

/// The power circuit this board serves, read from the IO7 jumper at boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CircuitId {
    One,
    Two,
}

/// The DroneCAN node ID used when `CAN_NODE_ID` is 0: this base plus the circuit ID.
pub const AUTO_NODE_ID_BASE: u8 = 60;

/// Highest DroneCAN node ID a node may use (126 and 127 are reserved for tools).
pub const MAX_NODE_ID: u8 = 125;

impl CircuitId {
    /// The circuit selected by the IO7 level: high (pulled up, no jumper) is circuit 1.
    pub fn from_io7(level_high: bool) -> Self {
        if level_high {
            CircuitId::One
        } else {
            CircuitId::Two
        }
    }

    /// The circuit number as reported in messages: 1 or 2.
    pub fn number(self) -> u8 {
        match self {
            CircuitId::One => 1,
            CircuitId::Two => 2,
        }
    }

    /// The DroneCAN node ID for this board. `configured` is the `CAN_NODE_ID` parameter: 0 means
    /// automatic (60 + circuit ID); 1–125 is used as given. Anything above 125 falls back to
    /// automatic, since a node can't take a reserved ID.
    pub fn node_id(self, configured: u8) -> u8 {
        match configured {
            1..=MAX_NODE_ID => configured,
            _ => AUTO_NODE_ID_BASE + self.number(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io7_high_is_circuit_one() {
        assert_eq!(CircuitId::from_io7(true), CircuitId::One);
        assert_eq!(CircuitId::from_io7(false), CircuitId::Two);
    }

    #[test]
    fn numbers_are_one_and_two() {
        assert_eq!(CircuitId::One.number(), 1);
        assert_eq!(CircuitId::Two.number(), 2);
    }

    #[test]
    fn automatic_node_ids_differ_by_circuit() {
        assert_eq!(CircuitId::One.node_id(0), 61);
        assert_eq!(CircuitId::Two.node_id(0), 62);
    }

    #[test]
    fn configured_node_id_overrides_circuit() {
        assert_eq!(CircuitId::One.node_id(1), 1);
        assert_eq!(CircuitId::Two.node_id(125), 125);
    }

    #[test]
    fn reserved_node_ids_fall_back_to_automatic() {
        assert_eq!(CircuitId::One.node_id(126), 61);
        assert_eq!(CircuitId::Two.node_id(255), 62);
    }
}
