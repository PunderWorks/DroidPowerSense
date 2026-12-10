//! The parameter table (firmware-design.md, *Parameters*): names, types, defaults and ranges,
//! shared by DroneCAN `param.GetSet` and the serial `GET`/`SET`, and the format they're saved in.
//!
//! A change takes effect at once; it's kept across a reboot only after a save.

use crate::low_battery;
use crate::preset::PRESETS;

/// Every parameter, in table order (the `param.GetSet` index).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamId {
    BattPreset,
    BattCapacityMah,
    OcLimitA,
    LowbattAction,
    LowbattCountdownS,
    CanNodeId,
    CanFastRateHz,
    SerialBaud,
    SerialRateHz,
}

/// A parameter value. Integer parameters hold `Int`, real ones `Real`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Real(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Real,
}

/// A parameter's name, type, default and inclusive range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Def {
    pub id: ParamId,
    pub name: &'static str,
    pub kind: Kind,
    pub default: Value,
    pub min: Value,
    pub max: Value,
}

const fn int(id: ParamId, name: &'static str, default: i64, min: i64, max: i64) -> Def {
    Def {
        id,
        name,
        kind: Kind::Int,
        default: Value::Int(default),
        min: Value::Int(min),
        max: Value::Int(max),
    }
}

const fn real(id: ParamId, name: &'static str, default: f32, min: f32, max: f32) -> Def {
    Def {
        id,
        name,
        kind: Kind::Real,
        default: Value::Real(default),
        min: Value::Real(min),
        max: Value::Real(max),
    }
}

/// The table, in index order.
pub const DEFS: [Def; 9] = [
    int(
        ParamId::BattPreset,
        "BATT_PRESET",
        0,
        0,
        PRESETS.len() as i64,
    ),
    int(ParamId::BattCapacityMah, "BATT_CAPACITY_MAH", 0, 0, 100_000),
    real(ParamId::OcLimitA, "OC_LIMIT_A", 40.0, 5.0, 60.0),
    int(ParamId::LowbattAction, "LOWBATT_ACTION", 1, 0, 1),
    int(
        ParamId::LowbattCountdownS,
        "LOWBATT_COUNTDOWN_S",
        30,
        5,
        120,
    ),
    int(ParamId::CanNodeId, "CAN_NODE_ID", 0, 0, 125),
    int(ParamId::CanFastRateHz, "CAN_FAST_RATE_HZ", 20, 0, 50),
    int(
        ParamId::SerialBaud,
        "SERIAL_BAUD",
        115_200,
        9_600,
        1_000_000,
    ),
    int(ParamId::SerialRateHz, "SERIAL_RATE_HZ", 5, 0, 50),
];

impl ParamId {
    pub fn def(self) -> &'static Def {
        &DEFS[self.index()]
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(index: usize) -> Option<Self> {
        DEFS.get(index).map(|d| d.id)
    }

    /// Case-insensitive.
    pub fn from_name(name: &str) -> Option<Self> {
        DEFS.iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
            .map(|d| d.id)
    }

    pub fn name(self) -> &'static str {
        self.def().name
    }
}

/// Why a value wasn't set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetError {
    /// A real value for an integer parameter, or not a number.
    BadValue,
    /// Outside the parameter's range.
    Range,
}

/// The current parameter values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub batt_preset: u8,
    pub batt_capacity_mah: u32,
    pub oc_limit_a: f32,
    /// true = countdown then cutoff; false = warn only.
    pub lowbatt_cutoff: bool,
    pub lowbatt_countdown_s: u16,
    pub can_node_id: u8,
    pub can_fast_rate_hz: u8,
    pub serial_baud: u32,
    pub serial_rate_hz: u8,
}

impl Default for Params {
    fn default() -> Self {
        let mut p = Params {
            batt_preset: 0,
            batt_capacity_mah: 0,
            oc_limit_a: 0.0,
            lowbatt_cutoff: false,
            lowbatt_countdown_s: 0,
            can_node_id: 0,
            can_fast_rate_hz: 0,
            serial_baud: 0,
            serial_rate_hz: 0,
        };
        for d in &DEFS {
            p.store(d.id, d.default);
        }
        p
    }
}

impl Params {
    pub fn get(&self, id: ParamId) -> Value {
        match id {
            ParamId::BattPreset => Value::Int(self.batt_preset as i64),
            ParamId::BattCapacityMah => Value::Int(self.batt_capacity_mah as i64),
            ParamId::OcLimitA => Value::Real(self.oc_limit_a),
            ParamId::LowbattAction => Value::Int(self.lowbatt_cutoff as i64),
            ParamId::LowbattCountdownS => Value::Int(self.lowbatt_countdown_s as i64),
            ParamId::CanNodeId => Value::Int(self.can_node_id as i64),
            ParamId::CanFastRateHz => Value::Int(self.can_fast_rate_hz as i64),
            ParamId::SerialBaud => Value::Int(self.serial_baud as i64),
            ParamId::SerialRateHz => Value::Int(self.serial_rate_hz as i64),
        }
    }

    /// Sets `id` after checking its type and range. An integer is accepted for a real
    /// parameter; a whole-number real is accepted for an integer one. Returns whether the value
    /// changed.
    pub fn set(&mut self, id: ParamId, value: Value) -> Result<bool, SetError> {
        let def = id.def();
        let value = match (def.kind, value) {
            (Kind::Int, Value::Int(v)) => Value::Int(v),
            (Kind::Int, Value::Real(v)) if v.is_finite() && v == (v as i64) as f32 => {
                Value::Int(v as i64)
            }
            (Kind::Int, Value::Real(_)) => return Err(SetError::BadValue),
            (Kind::Real, Value::Real(v)) if v.is_nan() => return Err(SetError::BadValue),
            (Kind::Real, Value::Real(v)) => Value::Real(v),
            (Kind::Real, Value::Int(v)) => Value::Real(v as f32),
        };
        let in_range = match (value, def.min, def.max) {
            (Value::Int(v), Value::Int(lo), Value::Int(hi)) => (lo..=hi).contains(&v),
            (Value::Real(v), Value::Real(lo), Value::Real(hi)) => (lo..=hi).contains(&v),
            _ => false,
        };
        if !in_range {
            return Err(SetError::Range);
        }
        let changed = self.get(id) != value;
        self.store(id, value);
        Ok(changed)
    }

    /// Writes a value already checked against the table.
    fn store(&mut self, id: ParamId, value: Value) {
        let i = match value {
            Value::Int(v) => v,
            Value::Real(_) => 0,
        };
        match id {
            ParamId::BattPreset => self.batt_preset = i as u8,
            ParamId::BattCapacityMah => self.batt_capacity_mah = i as u32,
            ParamId::OcLimitA => {
                if let Value::Real(v) = value {
                    self.oc_limit_a = v;
                }
            }
            ParamId::LowbattAction => self.lowbatt_cutoff = i != 0,
            ParamId::LowbattCountdownS => self.lowbatt_countdown_s = i as u16,
            ParamId::CanNodeId => self.can_node_id = i as u8,
            ParamId::CanFastRateHz => self.can_fast_rate_hz = i as u8,
            ParamId::SerialBaud => self.serial_baud = i as u32,
            ParamId::SerialRateHz => self.serial_rate_hz = i as u8,
        }
    }

    /// `OC_LIMIT_A` in mA, for the INA237 SOVL limit.
    pub fn oc_limit_ma(&self) -> u32 {
        (self.oc_limit_a * 1000.0) as u32
    }

    pub fn low_battery_config(&self) -> low_battery::Config {
        low_battery::Config {
            cutoff: self.lowbatt_cutoff,
            countdown_s: self.lowbatt_countdown_s,
        }
    }
}

/// The saved form of [`Params`], and the two flash slots that keep it.
///
/// Record layout: magic `DPSP`, a format version byte, a count, a save sequence number (u32
/// little-endian; version 2 on), then per parameter its index (1 byte) and value (4 bytes
/// little-endian: an `i32`, or an `f32`'s bits), then a CRC-32 of everything before it. Keyed by
/// index so a later firmware with more parameters still reads an older record; a missing, unknown
/// or out-of-range entry keeps its default.
///
/// Slots: each save goes to the slot not holding the newest record, so losing power mid-save
/// leaves the previous record intact.
pub mod storage {

    use super::{DEFS, Kind, ParamId, Params, Value};

    const MAGIC: [u8; 4] = *b"DPSP";
    /// 2 adds the sequence number; 1 (no sequence number) still loads.
    const VERSION: u8 = 2;
    const HEADER_V1: usize = 6;
    const HEADER: usize = 10;
    const ENTRY: usize = 5;

    /// Bytes [`encode`] needs.
    pub const SIZE: usize = HEADER + DEFS.len() * ENTRY + 4;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum LoadError {
        /// Never saved (erased flash, or another record).
        NoRecord,
        Corrupt,
        UnknownVersion,
    }

    /// A decoded record.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Record {
        pub params: Params,
        /// Counts saves; the higher of two records is the newer.
        pub seq: u32,
    }

    /// Writes `params` as save number `seq`; returns the record length, or `None` if `buf` is
    /// under [`SIZE`].
    pub fn encode(params: &Params, seq: u32, buf: &mut [u8]) -> Option<usize> {
        let buf = buf.get_mut(..SIZE)?;
        buf[..4].copy_from_slice(&MAGIC);
        buf[4] = VERSION;
        buf[5] = DEFS.len() as u8;
        buf[6..HEADER].copy_from_slice(&seq.to_le_bytes());
        for (i, def) in DEFS.iter().enumerate() {
            let at = HEADER + i * ENTRY;
            let raw = match params.get(def.id) {
                Value::Int(v) => (v as i32).to_le_bytes(),
                Value::Real(v) => v.to_bits().to_le_bytes(),
            };
            buf[at] = i as u8;
            buf[at + 1..at + ENTRY].copy_from_slice(&raw);
        }
        let crc = crc32(&buf[..SIZE - 4]);
        buf[SIZE - 4..].copy_from_slice(&crc.to_le_bytes());
        Some(SIZE)
    }

    /// Reads a record. Entries that don't fit the current table are skipped (left at default).
    pub fn decode(bytes: &[u8]) -> Result<Record, LoadError> {
        if bytes.len() < HEADER_V1 || bytes[..4] != MAGIC {
            return Err(LoadError::NoRecord);
        }
        let header = match bytes[4] {
            1 => HEADER_V1,
            VERSION => HEADER,
            _ => return Err(LoadError::UnknownVersion),
        };
        let len = header + bytes[5] as usize * ENTRY + 4;
        let record = bytes.get(..len).ok_or(LoadError::Corrupt)?;
        let (body, crc) = record.split_at(len - 4);
        if crc32(body).to_le_bytes() != crc {
            return Err(LoadError::Corrupt);
        }
        let seq = match body[6..header] {
            [a, b, c, d] => u32::from_le_bytes([a, b, c, d]),
            _ => 0,
        };
        let mut params = Params::default();
        let (entries, _) = body[header..].as_chunks::<ENTRY>();
        for &[index, b0, b1, b2, b3] in entries {
            let Some(id) = ParamId::from_index(index as usize) else {
                continue;
            };
            let raw = [b0, b1, b2, b3];
            let value = match id.def().kind {
                Kind::Int => Value::Int(i32::from_le_bytes(raw) as i64),
                Kind::Real => Value::Real(f32::from_bits(u32::from_le_bytes(raw))),
            };
            let _ = params.set(id, value);
        }
        Ok(Record { params, seq })
    }

    /// Where the next save goes, and its sequence number.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Slots {
        /// 0 or 1.
        pub next: usize,
        pub seq: u32,
    }

    impl Slots {
        /// Call after a save to [`Slots::next`] succeeds. After a failed save, try the same slot
        /// again: the other still holds the last good record.
        pub fn saved(&mut self) {
            self.next ^= 1;
            self.seq = self.seq.wrapping_add(1);
        }
    }

    /// What [`load`] found.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Loaded {
        /// The newest valid record's parameters, or the defaults.
        pub params: Params,
        /// Why there was no valid record. A slot that failed while the other loaded isn't an
        /// error: it is where the next save goes.
        pub result: Result<(), LoadError>,
        pub slots: Slots,
    }

    /// Loads the newer valid record of the two slots.
    pub fn load(slots: [&[u8]; 2]) -> Loaded {
        let [a, b] = slots.map(decode);
        let newest = match (a, b) {
            (Ok(a), Ok(b)) if newer(b.seq, a.seq) => Some((1, b)),
            (Ok(a), _) => Some((0, a)),
            (_, Ok(b)) => Some((1, b)),
            _ => None,
        };
        match newest {
            Some((slot, record)) => Loaded {
                params: record.params,
                result: Ok(()),
                slots: Slots {
                    next: slot ^ 1,
                    seq: record.seq.wrapping_add(1),
                },
            },
            None => {
                let errors = [a, b].map(|r| r.err());
                let error = [LoadError::Corrupt, LoadError::UnknownVersion]
                    .into_iter()
                    .find(|e| errors.contains(&Some(*e)))
                    .unwrap_or(LoadError::NoRecord);
                Loaded {
                    params: Params::default(),
                    result: Err(error),
                    slots: Slots::default(),
                }
            }
        }
    }

    /// `a` is a later save than `b`, allowing for the counter wrapping.
    fn newer(a: u32, b: u32) -> bool {
        (a.wrapping_sub(b) as i32) > 0
    }

    /// CRC-32 (IEEE 802.3, reflected, poly 0xEDB88320).
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn custom() -> Params {
            let mut p = Params::default();
            p.set(ParamId::BattPreset, Value::Int(2)).unwrap();
            p.set(ParamId::BattCapacityMah, Value::Int(5000)).unwrap();
            p.set(ParamId::OcLimitA, Value::Real(32.5)).unwrap();
            p.set(ParamId::LowbattAction, Value::Int(0)).unwrap();
            p.set(ParamId::SerialBaud, Value::Int(1_000_000)).unwrap();
            p
        }

        #[test]
        fn crc32_check_value() {
            assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        }

        fn encoded(params: &Params, seq: u32) -> [u8; SIZE] {
            let mut buf = [0u8; SIZE];
            assert_eq!(encode(params, seq, &mut buf), Some(SIZE));
            buf
        }

        #[test]
        fn round_trip() {
            let buf = encoded(&custom(), 7);
            assert_eq!(
                decode(&buf),
                Ok(Record {
                    params: custom(),
                    seq: 7
                })
            );
        }

        #[test]
        fn trailing_bytes_are_ignored() {
            // A flash read returns the whole sector; erased flash is 0xFF.
            let mut buf = [0xFFu8; 256];
            encode(&custom(), 1, &mut buf).unwrap();
            assert_eq!(decode(&buf).unwrap().params, custom());
        }

        #[test]
        fn small_buffer() {
            assert_eq!(encode(&custom(), 0, &mut [0u8; SIZE - 1]), None);
        }

        #[test]
        fn erased_flash_gives_defaults() {
            let erased = [0xFF; 64];
            let loaded = load([&erased, &erased]);
            assert_eq!(loaded.params, Params::default());
            assert_eq!(loaded.result, Err(LoadError::NoRecord));
            assert_eq!(loaded.slots, Slots::default());
            assert_eq!(decode(&[]), Err(LoadError::NoRecord));
        }

        #[test]
        fn corruption_is_detected() {
            let buf = encoded(&custom(), 3);
            for i in 4..SIZE {
                let mut bad = buf;
                bad[i] ^= 0x10;
                let r = decode(&bad);
                assert!(
                    matches!(r, Err(LoadError::Corrupt) | Err(LoadError::UnknownVersion)),
                    "byte {i}: {r:?}"
                );
            }
            assert_eq!(decode(&buf[..SIZE - 1]), Err(LoadError::Corrupt));
        }

        #[test]
        fn unknown_version() {
            let mut buf = encoded(&custom(), 0);
            buf[4] = 3;
            assert_eq!(decode(&buf), Err(LoadError::UnknownVersion));
        }

        #[test]
        fn saves_alternate_slots_and_the_newest_loads() {
            let mut flash = [[0xFFu8; SIZE]; 2];
            let mut slots = load([&flash[0], &flash[1]]).slots;
            for preset in 1..=5 {
                let mut p = Params::default();
                p.set(ParamId::BattPreset, Value::Int(preset)).unwrap();
                encode(&p, slots.seq, &mut flash[slots.next]).unwrap();
                slots.saved();
                let loaded = load([&flash[0], &flash[1]]);
                assert_eq!(loaded.params.batt_preset, preset as u8);
                assert_eq!(loaded.result, Ok(()));
                assert_eq!(loaded.slots, slots, "the next save goes to the older slot");
            }
        }

        #[test]
        fn a_save_cut_short_keeps_the_previous_record() {
            let mut flash = [encoded(&custom(), 4), [0xFF; SIZE]];
            let slots = load([&flash[0], &flash[1]]).slots;
            assert_eq!(slots.next, 1);
            // Power fails partway through writing slot 1: its erase finished, the write didn't.
            let newer = encoded(&Params::default(), slots.seq);
            flash[1][..SIZE / 2].copy_from_slice(&newer[..SIZE / 2]);
            let loaded = load([&flash[0], &flash[1]]);
            assert_eq!(loaded.params, custom());
            assert_eq!(loaded.result, Ok(()));
            assert_eq!(loaded.slots.next, 1, "the next save retries slot 1");
        }

        #[test]
        fn both_slots_bad() {
            let mut corrupt = encoded(&custom(), 1);
            corrupt[SIZE - 1] ^= 1;
            let erased = [0xFF; SIZE];
            let loaded = load([&erased, &corrupt]);
            assert_eq!(loaded.params, Params::default());
            assert_eq!(loaded.result, Err(LoadError::Corrupt));
        }

        #[test]
        fn the_sequence_number_may_wrap() {
            let older = encoded(&Params::default(), u32::MAX);
            let newer = encoded(&custom(), 0);
            let loaded = load([&newer, &older]);
            assert_eq!(loaded.params, custom());
            assert_eq!(loaded.slots, Slots { next: 1, seq: 1 });
        }

        #[test]
        fn a_version_1_record_still_loads() {
            let v1 = record_v1(&[(0, 3i32.to_le_bytes())]);
            assert_eq!(decode(&v1).unwrap().seq, 0);
            let loaded = load([&v1, &[0xFF; SIZE]]);
            assert_eq!(loaded.params.batt_preset, 3);
            assert_eq!(loaded.slots, Slots { next: 1, seq: 1 });
        }

        /// A version 1 record (no sequence number), built by hand.
        fn record_v1(entries: &[(u8, [u8; 4])]) -> Vec<u8> {
            let mut v = b"DPSP".to_vec();
            v.push(1);
            v.push(entries.len() as u8);
            for (i, raw) in entries {
                v.push(*i);
                v.extend_from_slice(raw);
            }
            let crc = crc32(&v);
            v.extend_from_slice(&crc.to_le_bytes());
            v
        }

        /// Builds a record by hand from (index, raw value) entries.
        fn record(entries: &[(u8, [u8; 4])]) -> Vec<u8> {
            let mut v = b"DPSP".to_vec();
            v.push(VERSION);
            v.push(entries.len() as u8);
            v.extend_from_slice(&0u32.to_le_bytes());
            for (i, raw) in entries {
                v.push(*i);
                v.extend_from_slice(raw);
            }
            let crc = crc32(&v);
            v.extend_from_slice(&crc.to_le_bytes());
            v
        }

        #[test]
        fn older_and_newer_records() {
            // An older record with only BATT_PRESET: the rest default.
            let p = decode(&record(&[(0, 3i32.to_le_bytes())])).unwrap().params;
            assert_eq!(p.batt_preset, 3);
            assert_eq!(p.oc_limit_a, 40.0);
            // A newer record with an index this firmware doesn't know: skipped.
            let p = decode(&record(&[(0, 4i32.to_le_bytes()), (200, [1, 2, 3, 4])]))
                .unwrap()
                .params;
            assert_eq!(p.batt_preset, 4);
        }

        #[test]
        fn out_of_range_entries_keep_their_default() {
            let p = decode(&record(&[
                (0, 99i32.to_le_bytes()),
                (2, 500.0f32.to_bits().to_le_bytes()),
            ]))
            .unwrap()
            .params;
            assert_eq!(p, Params::default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_table() {
        let p = Params::default();
        for d in &DEFS {
            assert_eq!(p.get(d.id), d.default, "{}", d.name);
        }
        assert_eq!(p.batt_preset, 0);
        assert_eq!(p.oc_limit_a, 40.0);
        assert!(p.lowbatt_cutoff);
        assert_eq!(p.lowbatt_countdown_s, 30);
        assert_eq!(p.serial_baud, 115_200);
    }

    #[test]
    fn table_is_in_index_order() {
        for (i, d) in DEFS.iter().enumerate() {
            assert_eq!(d.id.index(), i);
            assert_eq!(ParamId::from_index(i), Some(d.id));
            assert_eq!(ParamId::from_name(d.name), Some(d.id));
            assert_eq!(d.id.name(), d.name);
            assert!(d.name.len() <= 92 && !d.name.contains(','));
        }
        assert_eq!(ParamId::from_index(DEFS.len()), None);
        assert_eq!(ParamId::from_name("batt_preset"), Some(ParamId::BattPreset));
        assert_eq!(ParamId::from_name("NOPE"), None);
    }

    #[test]
    fn preset_range_covers_the_catalog() {
        let mut p = Params::default();
        assert_eq!(
            p.set(ParamId::BattPreset, Value::Int(PRESETS.len() as i64)),
            Ok(true)
        );
        assert_eq!(
            p.set(ParamId::BattPreset, Value::Int(PRESETS.len() as i64 + 1)),
            Err(SetError::Range)
        );
    }

    #[test]
    fn set_checks_range_and_reports_change() {
        let mut p = Params::default();
        assert_eq!(p.set(ParamId::LowbattCountdownS, Value::Int(60)), Ok(true));
        assert_eq!(p.set(ParamId::LowbattCountdownS, Value::Int(60)), Ok(false));
        assert_eq!(
            p.set(ParamId::LowbattCountdownS, Value::Int(4)),
            Err(SetError::Range)
        );
        assert_eq!(
            p.set(ParamId::LowbattCountdownS, Value::Int(121)),
            Err(SetError::Range)
        );
        assert_eq!(p.lowbatt_countdown_s, 60);
        assert_eq!(
            p.set(ParamId::CanNodeId, Value::Int(-1)),
            Err(SetError::Range)
        );
        assert_eq!(
            p.set(ParamId::SerialBaud, Value::Int(i64::MAX)),
            Err(SetError::Range)
        );
    }

    #[test]
    fn set_converts_between_kinds() {
        let mut p = Params::default();
        assert_eq!(p.set(ParamId::OcLimitA, Value::Int(30)), Ok(true));
        assert_eq!(p.oc_limit_a, 30.0);
        assert_eq!(
            p.set(ParamId::OcLimitA, Value::Real(60.5)),
            Err(SetError::Range)
        );
        assert_eq!(
            p.set(ParamId::OcLimitA, Value::Real(f32::NAN)),
            Err(SetError::BadValue)
        );
        assert_eq!(
            p.set(ParamId::OcLimitA, Value::Real(f32::INFINITY)),
            Err(SetError::Range)
        );
        assert_eq!(p.set(ParamId::BattPreset, Value::Real(2.0)), Ok(true));
        assert_eq!(p.batt_preset, 2);
        assert_eq!(
            p.set(ParamId::BattPreset, Value::Real(2.5)),
            Err(SetError::BadValue)
        );
        assert_eq!(
            p.set(ParamId::BattPreset, Value::Real(f32::NAN)),
            Err(SetError::BadValue)
        );
    }

    #[test]
    fn derived_settings() {
        let mut p = Params::default();
        p.set(ParamId::OcLimitA, Value::Real(32.5)).unwrap();
        assert_eq!(p.oc_limit_ma(), 32_500);
        p.set(ParamId::LowbattAction, Value::Int(0)).unwrap();
        p.set(ParamId::LowbattCountdownS, Value::Int(45)).unwrap();
        let c = p.low_battery_config();
        assert!(!c.cutoff);
        assert_eq!(c.countdown_s, 45);
    }
}
