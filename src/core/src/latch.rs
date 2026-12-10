//! The cutoff state kept across a reset, so that only `RESTORE` or a power cycle of the remote
//! switch brings the load back (firmware-design.md, *Protection*, *Resets*).
//!
//! The firmware keeps an [`encode`]d copy in RTC memory, which survives watchdog, software and
//! brownout resets but not a power-on reset. At boot, [`after_reset`] turns it back into the state
//! to resume.

use crate::status::CutoffReason;

/// What the cutoff controller had decided when the board reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Latched {
    /// The load is cut off, for this reason.
    pub cutoff: Option<CutoffReason>,
    /// A non-emergency cutoff is waiting for regen to end.
    pub pending: Option<CutoffReason>,
}

impl Latched {
    pub fn is_empty(&self) -> bool {
        self.cutoff.is_none() && self.pending.is_none()
    }
}

/// Bytes of an encoded record.
pub const SIZE: usize = 8;

const MAGIC: [u8; 4] = *b"DPSL";

pub fn encode(latched: &Latched) -> [u8; SIZE] {
    let code = |r: Option<CutoffReason>| r.map_or(0, CutoffReason::code);
    let mut b = [0u8; SIZE];
    b[..4].copy_from_slice(&MAGIC);
    b[4] = code(latched.cutoff);
    b[5] = code(latched.pending);
    b[7] = checksum(&b[..7]);
    b
}

/// The record, or `None` if it isn't one: RTC memory holds whatever it held before.
pub fn decode(bytes: &[u8; SIZE]) -> Option<Latched> {
    if bytes[..4] != MAGIC || bytes[6] != 0 || bytes[7] != checksum(&bytes[..7]) {
        return None;
    }
    let reason = |code: u8| -> Option<Option<CutoffReason>> {
        match CutoffReason::from_code(code)? {
            CutoffReason::None => Some(None),
            // An LM5060 fault latches in the LM5060 itself; the firmware only reports it.
            CutoffReason::Lm5060Fault => None,
            r => Some(Some(r)),
        }
    };
    Some(Latched {
        cutoff: reason(bytes[4])?,
        pending: reason(bytes[5])?,
    })
}

/// The state to resume at boot. A power-on reset (the remote switch cycled, or first power)
/// clears it, as does a record that doesn't check out.
pub fn after_reset(record: &[u8; SIZE], power_on: bool) -> Latched {
    if power_on {
        return Latched::default();
    }
    decode(record).unwrap_or_default()
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0xA5, |acc, &b| acc.rotate_left(1) ^ b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latched(cutoff: Option<CutoffReason>, pending: Option<CutoffReason>) -> Latched {
        Latched { cutoff, pending }
    }

    #[test]
    fn round_trips() {
        for l in [
            Latched::default(),
            latched(Some(CutoffReason::Overcurrent), None),
            latched(Some(CutoffReason::LowBattery), None),
            latched(Some(CutoffReason::Command), None),
            latched(None, Some(CutoffReason::Command)),
            latched(None, Some(CutoffReason::LowBattery)),
        ] {
            assert_eq!(decode(&encode(&l)), Some(l), "{l:?}");
        }
    }

    #[test]
    fn a_power_on_reset_clears_it() {
        let record = encode(&latched(Some(CutoffReason::Overcurrent), None));
        assert_eq!(after_reset(&record, true), Latched::default());
        assert_eq!(
            after_reset(&record, false).cutoff,
            Some(CutoffReason::Overcurrent)
        );
    }

    #[test]
    fn garbage_is_no_record() {
        assert_eq!(decode(&[0; SIZE]), None);
        assert_eq!(decode(&[0xFF; SIZE]), None);
        assert_eq!(after_reset(&[0x5A; SIZE], false), Latched::default());
    }

    #[test]
    fn any_flipped_bit_is_rejected() {
        let good = encode(&latched(Some(CutoffReason::LowBattery), None));
        for byte in 0..SIZE {
            for bit in 0..8 {
                let mut bad = good;
                bad[byte] ^= 1 << bit;
                assert_eq!(decode(&bad), None, "byte {byte} bit {bit}");
            }
        }
    }

    #[test]
    fn unknown_or_fault_reasons_are_rejected() {
        for code in [CutoffReason::Lm5060Fault.code(), 9] {
            let mut b = encode(&Latched::default());
            b[4] = code;
            b[7] = checksum(&b[..7]);
            assert_eq!(decode(&b), None, "code {code}");
        }
    }
}
