//! The serial protocol (firmware-design.md, *Serial*): `$DPS,...*HH` lines out, plain-word
//! commands in.
//!
//! The firmware feeds received bytes to a [`LineBuffer`], [`parse`]s each line, and passes the
//! command to [`handle`], which answers the parameter commands itself and returns an [`Effect`]
//! for the ones that need the hardware (save, cutoff, reboot…). Every line it sends is built here.

use core::fmt::{self, Write};

use crate::params::{DEFS, Kind, ParamId, Params, SetError, Value};
use crate::preset::{PRESETS, Preset};
use crate::status::Event;

/// Longest line either way, including `\n`. The longest the board sends is a `B` line with a
/// 31-byte preset name, under 100 bytes.
pub const MAX_LINE: usize = 128;

/// NMEA-style checksum: XOR of every byte.
pub fn checksum(body: &[u8]) -> u8 {
    body.iter().fold(0, |acc, b| acc ^ b)
}

struct Cursor<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl Write for Cursor<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        let dst = self.buf.get_mut(self.len..end).ok_or(fmt::Error)?;
        dst.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Writes `$DPS,<body>*HH\n` into `buf`; returns its length, or `None` if it doesn't fit.
pub fn line(buf: &mut [u8], body: fmt::Arguments<'_>) -> Option<usize> {
    let mut c = Cursor { buf, len: 0 };
    c.write_str("$DPS,").ok()?;
    c.write_fmt(body).ok()?;
    let sum = checksum(&c.buf[1..c.len]);
    writeln!(c, "*{sum:02X}").ok()?;
    Some(c.len)
}

/// A state of charge, or `-` when unknown.
struct Soc(Option<u8>);

impl fmt::Display for Soc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(p) => write!(f, "{p}"),
            None => f.write_str("-"),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(v) => write!(f, "{v}"),
            Value::Real(v) => write!(f, "{v}"),
        }
    }
}

/// The fast status line, at `SERIAL_RATE_HZ`.
pub struct StatusLine {
    pub circuit: u8,
    pub uptime_ms: u64,
    pub vbat_mv: u32,
    pub vout_mv: u32,
    pub current_ma: i32,
    pub soc: Option<u8>,
    pub flags: u16,
}

pub fn status_line(buf: &mut [u8], s: &StatusLine) -> Option<usize> {
    line(
        buf,
        format_args!(
            "S,{},{},{},{},{},{},{:04X}",
            s.circuit,
            s.uptime_ms,
            s.vbat_mv,
            s.vout_mv,
            s.current_ma,
            Soc(s.soc),
            s.flags
        ),
    )
}

/// The battery detail line, at 1 Hz.
pub struct BatteryLine<'a> {
    pub circuit: u8,
    /// `None` when unconfigured: id 0, name `-`.
    pub preset: Option<&'a Preset>,
    pub soc: Option<u8>,
    pub rest_mv: u32,
    /// The capacity in use, configured or learned (`CAPACITY_LEARNED` says which); 0 = unknown.
    pub capacity_mah: u32,
    pub used_mah: i32,
    pub resistance_mohm: u32,
    pub board_c: i32,
}

pub fn battery_line(buf: &mut [u8], b: &BatteryLine<'_>) -> Option<usize> {
    let (id, name) = b.preset.map_or((0, "-"), |p| (p.id, p.name));
    line(
        buf,
        format_args!(
            "B,{},{},{},{},{},{},{},{},{}",
            b.circuit,
            id,
            name,
            Soc(b.soc),
            b.rest_mv,
            b.capacity_mah,
            b.used_mah,
            b.resistance_mohm,
            b.board_c
        ),
    )
}

pub fn event_line(buf: &mut [u8], circuit: u8, uptime_ms: u64, e: &Event) -> Option<usize> {
    line(
        buf,
        format_args!("E,{circuit},{uptime_ms},{},{}", e.name(), e.argument()),
    )
}

/// Catalog entry `index`, or `None` past the end.
pub fn preset_line(buf: &mut [u8], index: usize) -> Option<usize> {
    let p = PRESETS.get(index)?;
    line(
        buf,
        format_args!(
            "P,{index},{},{},{},{},{},{},{}",
            PRESETS.len(),
            p.id,
            p.chemistry.name(),
            p.cells,
            p.full_mv(),
            p.empty_mv(),
            p.name
        ),
    )
}

pub fn param_line(buf: &mut [u8], params: &Params, id: ParamId) -> Option<usize> {
    let d = id.def();
    line(
        buf,
        format_args!(
            "PARAM,{},{},{},{},{}",
            d.name,
            params.get(id),
            d.default,
            d.min,
            d.max
        ),
    )
}

/// `unique_id` is sent as lowercase hex.
pub fn info_line(
    buf: &mut [u8],
    circuit: u8,
    node_id: u8,
    fw_version: &str,
    hw_version: (u8, u8),
    unique_id: &[u8],
) -> Option<usize> {
    struct Hex<'a>(&'a [u8]);
    impl fmt::Display for Hex<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
        }
    }
    line(
        buf,
        format_args!(
            "INFO,{circuit},{node_id},{fw_version},{}.{},{}",
            hw_version.0,
            hw_version.1,
            Hex(unique_id)
        ),
    )
}

pub fn ok_line(buf: &mut [u8], cmd: &str, detail: Option<&str>) -> Option<usize> {
    match detail {
        Some(d) => line(buf, format_args!("OK,{cmd},{d}")),
        None => line(buf, format_args!("OK,{cmd}")),
    }
}

/// Why a command was refused, as sent in `ERR,<cmd>,<reason>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrReason {
    /// Unknown command or parameter.
    Unknown,
    /// Missing, extra or malformed arguments, or a value of the wrong type.
    BadValue,
    Checksum,
    /// Value outside the parameter's range.
    Range,
    /// The flash write failed (`SAVE`, `DEFAULTS`).
    Flash,
}

impl ErrReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrReason::Unknown => "UNKNOWN",
            ErrReason::BadValue => "BAD_VALUE",
            ErrReason::Checksum => "CHECKSUM",
            ErrReason::Range => "RANGE",
            ErrReason::Flash => "FLASH",
        }
    }
}

pub fn err_line(buf: &mut [u8], cmd: &str, reason: ErrReason) -> Option<usize> {
    line(buf, format_args!("ERR,{cmd},{}", reason.as_str()))
}

// ---------------------------------------------------------------------------------------------
// Receiving

/// Collects received bytes into lines. `\r` is dropped; a line longer than `N` is discarded
/// whole and reported once its `\n` arrives.
pub struct LineBuffer<const N: usize> {
    buf: [u8; N],
    len: usize,
    overflow: bool,
    /// The previous call returned a line; clear before storing more.
    returned: bool,
    /// The previous byte was `\r`: a `\n` now completes a `\r\n` pair, not a second line.
    after_cr: bool,
}

/// A line was longer than the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overflow;

impl<const N: usize> LineBuffer<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
            overflow: false,
            returned: false,
            after_cr: false,
        }
    }

    /// Adds one byte; returns the line (without its end) when this byte ends one.
    ///
    /// A line ends at `\r` or `\n`: a WCB ends what it forwards with `\r` alone. The `\n` of a
    /// `\r\n` pair is skipped, so it doesn't end a second, empty line.
    pub fn push(&mut self, byte: u8) -> Option<Result<&[u8], Overflow>> {
        if self.returned {
            self.len = 0;
            self.returned = false;
        }
        let pair_end = core::mem::replace(&mut self.after_cr, byte == b'\r') && byte == b'\n';
        match byte {
            b'\n' if pair_end => None,
            b'\r' | b'\n' => {
                self.returned = true;
                if core::mem::take(&mut self.overflow) {
                    Some(Err(Overflow))
                } else {
                    Some(Ok(&self.buf[..self.len]))
                }
            }
            _ if self.overflow => None,
            _ if self.len == N => {
                self.overflow = true;
                None
            }
            _ => {
                self.buf[self.len] = byte;
                self.len += 1;
                None
            }
        }
    }
}

impl<const N: usize> Default for LineBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A host command.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Info,
    Presets,
    Params,
    Get(ParamId),
    Set(ParamId, Value),
    Save,
    Defaults,
    Cutoff,
    Restore,
    Reboot,
}

impl Command {
    /// The word used in `OK` and `ERR` replies.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Info => "INFO",
            Command::Presets => "PRESETS",
            Command::Params => "PARAMS",
            Command::Get(_) => "GET",
            Command::Set(..) => "SET",
            Command::Save => "SAVE",
            Command::Defaults => "DEFAULTS",
            Command::Cutoff => "CUTOFF",
            Command::Restore => "RESTORE",
            Command::Reboot => "REBOOT",
        }
    }
}

/// A command that can't be run, with the word to name it by in the `ERR` reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejected<'a> {
    pub cmd: &'a str,
    pub reason: ErrReason,
}

const WORDS: [&str; 10] = [
    "INFO", "PRESETS", "PARAMS", "GET", "SET", "SAVE", "DEFAULTS", "CUTOFF", "RESTORE", "REBOOT",
];

/// Parses a received line. `Ok(None)` for a blank line. Commands and parameter names are
/// case-insensitive; a trailing `*HH` must match the XOR of the bytes before it.
pub fn parse(raw: &[u8]) -> Result<Option<Command>, Rejected<'_>> {
    let text = core::str::from_utf8(raw).map_err(|_| Rejected {
        cmd: "?",
        reason: ErrReason::Unknown,
    })?;
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let (body, sum) = match text.rsplit_once('*') {
        Some((body, sum)) => (body, Some(sum)),
        None => (text, None),
    };
    let mut words = body.split_whitespace();
    let word = words.next().unwrap_or("");
    let cmd = WORDS
        .iter()
        .find(|w| w.eq_ignore_ascii_case(word))
        .copied()
        .unwrap_or(if word.is_empty() || word.contains(',') {
            "?"
        } else {
            word
        });
    let reject = |reason| Rejected { cmd, reason };

    if let Some(sum) = sum {
        let ok = sum.len() == 2
            && u8::from_str_radix(sum, 16).is_ok_and(|s| s == checksum(body.as_bytes()));
        if !ok {
            return Err(reject(ErrReason::Checksum));
        }
    }

    let args: [Option<&str>; 3] = [words.next(), words.next(), words.next()];
    let arg_count = args.iter().flatten().count();
    let param = |name: Option<&str>| {
        name.and_then(ParamId::from_name)
            .ok_or(reject(ErrReason::Unknown))
    };
    let no_args = |c: Command| {
        if arg_count == 0 {
            Ok(Some(c))
        } else {
            Err(reject(ErrReason::BadValue))
        }
    };

    match cmd {
        "INFO" => no_args(Command::Info),
        "PRESETS" => no_args(Command::Presets),
        "PARAMS" => no_args(Command::Params),
        "SAVE" => no_args(Command::Save),
        "DEFAULTS" => no_args(Command::Defaults),
        "CUTOFF" => no_args(Command::Cutoff),
        "RESTORE" => no_args(Command::Restore),
        "REBOOT" => no_args(Command::Reboot),
        "GET" => match arg_count {
            1 => Ok(Some(Command::Get(param(args[0])?))),
            _ => Err(reject(ErrReason::BadValue)),
        },
        "SET" => {
            if arg_count != 2 {
                return Err(reject(ErrReason::BadValue));
            }
            let id = param(args[0])?;
            let value = parse_value(args[1].unwrap_or(""), id.def().kind)
                .ok_or(reject(ErrReason::BadValue))?;
            Ok(Some(Command::Set(id, value)))
        }
        _ => Err(reject(ErrReason::Unknown)),
    }
}

/// An integer, or for a real parameter also a decimal.
fn parse_value(s: &str, kind: Kind) -> Option<Value> {
    if let Ok(v) = s.parse::<i64>() {
        return Some(Value::Int(v));
    }
    match kind {
        Kind::Real => s
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(Value::Real),
        Kind::Int => None,
    }
}

/// What the firmware must do after [`handle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing; any reply has been sent.
    None,
    /// `SET` changed this parameter: apply it (and for `BATT_PRESET`, send `PRESET_CHANGED`).
    /// For `SERIAL_BAUD`, switch after the reply has gone out.
    ParamChanged(ParamId),
    /// `DEFAULTS` reset every parameter: apply them all. Not yet saved.
    ParamsReset,
    /// Reply with [`info_line`].
    Info,
    /// Save the parameters, then reply `OK,SAVE` or `ERR,SAVE,FLASH`.
    Save,
    /// Request a non-emergency cutoff, then reply `OK,CUTOFF` or `OK,CUTOFF,PENDING_REGEN`.
    Cutoff,
    /// Restore, then reply `OK,RESTORE`.
    Restore,
    /// Reply `OK,REBOOT`, let it drain, and restart.
    Reboot,
}

/// Runs `cmd`, sending each reply line to `send`. Parameter and catalog commands are answered
/// here; the rest come back as an [`Effect`].
pub fn handle(cmd: &Command, params: &mut Params, mut send: impl FnMut(&[u8])) -> Effect {
    let mut buf = [0u8; MAX_LINE];
    let mut emit = |n: Option<usize>, buf: &[u8]| {
        if let Some(n) = n {
            send(&buf[..n]);
        }
    };
    match *cmd {
        Command::Presets => {
            for i in 0..PRESETS.len() {
                let n = preset_line(&mut buf, i);
                emit(n, &buf);
            }
            let n = ok_line(&mut buf, cmd.name(), None);
            emit(n, &buf);
            Effect::None
        }
        Command::Params => {
            for d in &DEFS {
                let n = param_line(&mut buf, params, d.id);
                emit(n, &buf);
            }
            let n = ok_line(&mut buf, cmd.name(), None);
            emit(n, &buf);
            Effect::None
        }
        Command::Get(id) => {
            let n = param_line(&mut buf, params, id);
            emit(n, &buf);
            Effect::None
        }
        Command::Set(id, value) => match params.set(id, value) {
            Ok(changed) => {
                let n = param_line(&mut buf, params, id);
                emit(n, &buf);
                if changed {
                    Effect::ParamChanged(id)
                } else {
                    Effect::None
                }
            }
            Err(e) => {
                let reason = match e {
                    SetError::BadValue => ErrReason::BadValue,
                    SetError::Range => ErrReason::Range,
                };
                let n = err_line(&mut buf, cmd.name(), reason);
                emit(n, &buf);
                Effect::None
            }
        },
        Command::Defaults => {
            *params = Params::default();
            let n = ok_line(&mut buf, cmd.name(), None);
            emit(n, &buf);
            Effect::ParamsReset
        }
        Command::Info => Effect::Info,
        Command::Save => Effect::Save,
        Command::Cutoff => Effect::Cutoff,
        Command::Restore => Effect::Restore,
        Command::Reboot => Effect::Reboot,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset;
    use crate::status::CutoffReason;

    fn text(f: impl FnOnce(&mut [u8]) -> Option<usize>) -> String {
        let mut buf = [0u8; MAX_LINE];
        let n = f(&mut buf).expect("fits");
        String::from_utf8(buf[..n].to_vec()).unwrap()
    }

    /// Checks the frame and checksum of a board line; returns its body.
    fn body(line: &str) -> &str {
        let inner = line.strip_prefix('$').unwrap().strip_suffix('\n').unwrap();
        let (body, sum) = inner.rsplit_once('*').unwrap();
        assert_eq!(sum, format!("{:02X}", checksum(body.as_bytes())), "{line}");
        body
    }

    #[test]
    fn checksum_matches_nmea() {
        // A well-known NMEA sentence and its checksum.
        assert_eq!(
            checksum(b"GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,"),
            0x47
        );
    }

    #[test]
    fn status_line_fields() {
        let l = text(|b| {
            status_line(
                b,
                &StatusLine {
                    circuit: 1,
                    uptime_ms: 123_456,
                    vbat_mv: 24_610,
                    vout_mv: 24_550,
                    current_ma: -1_250,
                    soc: Some(87),
                    flags: 0x0021,
                },
            )
        });
        assert_eq!(body(&l), "DPS,S,1,123456,24610,24550,-1250,87,0021");
        let l = text(|b| {
            status_line(
                b,
                &StatusLine {
                    circuit: 2,
                    uptime_ms: 0,
                    vbat_mv: 0,
                    vout_mv: 0,
                    current_ma: 0,
                    soc: None,
                    flags: 0x0080,
                },
            )
        });
        assert_eq!(body(&l), "DPS,S,2,0,0,0,0,-,0080");
    }

    #[test]
    fn battery_line_fields() {
        let mut b = BatteryLine {
            circuit: 1,
            preset: preset::by_id(2),
            soc: Some(60),
            rest_mv: 23_100,
            capacity_mah: 4000,
            used_mah: 1520,
            resistance_mohm: 130,
            board_c: 41,
        };
        assert_eq!(
            body(&text(|buf| battery_line(buf, &b))),
            "DPS,B,1,2,FLEX 24V tool pack,60,23100,4000,1520,130,41"
        );
        b.preset = None;
        b.soc = None;
        assert_eq!(
            body(&text(|buf| battery_line(buf, &b))),
            "DPS,B,1,0,-,-,23100,4000,1520,130,41"
        );
    }

    #[test]
    fn longest_battery_line_fits() {
        let b = BatteryLine {
            circuit: 2,
            preset: Some(&Preset {
                id: 255,
                name: "1234567890123456789012345678901",
                chemistry: preset::Chemistry::LiFePo4,
                cells: 8,
            }),
            soc: Some(100),
            rest_mv: u32::MAX,
            capacity_mah: u32::MAX,
            used_mah: i32::MIN,
            resistance_mohm: u32::MAX,
            board_c: i32::MIN,
        };
        assert!(text(|buf| battery_line(buf, &b)).len() <= MAX_LINE);
    }

    #[test]
    fn event_line_fields() {
        let l = text(|b| event_line(b, 2, 5000, &Event::LowBattCritical { countdown_s: 30 }));
        assert_eq!(body(&l), "DPS,E,2,5000,LOW_BATT_CRITICAL,30");
        let l = text(|b| {
            event_line(
                b,
                1,
                9,
                &Event::Restored {
                    previous: CutoffReason::Command,
                },
            )
        });
        assert_eq!(body(&l), "DPS,E,1,9,RESTORED,3");
    }

    #[test]
    fn preset_lines() {
        assert_eq!(
            body(&text(|b| preset_line(b, 1))),
            "DPS,P,1,5,2,LIION,6,24600,19200,FLEX 24V tool pack"
        );
        assert_eq!(
            body(&text(|b| preset_line(b, 4))),
            "DPS,P,4,5,5,LIFEPO4,8,27200,23200,8S LiFePO4 24V"
        );
        assert_eq!(preset_line(&mut [0u8; MAX_LINE], PRESETS.len()), None);
        for p in &PRESETS {
            assert!(!p.name.contains(',') && !p.name.contains('*'));
        }
    }

    #[test]
    fn param_lines() {
        let mut p = Params::default();
        assert_eq!(
            body(&text(|b| param_line(b, &p, ParamId::OcLimitA))),
            "DPS,PARAM,OC_LIMIT_A,40,40,5,60"
        );
        p.set(ParamId::OcLimitA, Value::Real(32.5)).unwrap();
        assert_eq!(
            body(&text(|b| param_line(b, &p, ParamId::OcLimitA))),
            "DPS,PARAM,OC_LIMIT_A,32.5,40,5,60"
        );
        assert_eq!(
            body(&text(|b| param_line(b, &p, ParamId::SerialBaud))),
            "DPS,PARAM,SERIAL_BAUD,115200,115200,9600,1000000"
        );
    }

    #[test]
    fn info_ok_err_lines() {
        let l = text(|b| info_line(b, 2, 62, "0.1.0", (1, 1), &[0xAA, 0x0B, 0xCC]));
        assert_eq!(body(&l), "DPS,INFO,2,62,0.1.0,1.1,aa0bcc");
        assert_eq!(body(&text(|b| ok_line(b, "SAVE", None))), "DPS,OK,SAVE");
        assert_eq!(
            body(&text(|b| ok_line(b, "CUTOFF", Some("PENDING_REGEN")))),
            "DPS,OK,CUTOFF,PENDING_REGEN"
        );
        assert_eq!(
            body(&text(|b| err_line(b, "SET", ErrReason::Range))),
            "DPS,ERR,SET,RANGE"
        );
        for r in [
            ErrReason::Unknown,
            ErrReason::BadValue,
            ErrReason::Checksum,
            ErrReason::Flash,
        ] {
            assert!(!r.as_str().is_empty());
        }
    }

    #[test]
    fn line_too_long_for_buffer() {
        assert_eq!(ok_line(&mut [0u8; 10], "SAVE", None), None);
        // "$DPS,OK,SAVE*HH\n" is 16 bytes: the checksum and newline must fit too.
        assert_eq!(ok_line(&mut [0u8; 15], "SAVE", None), None);
        assert_eq!(ok_line(&mut [0u8; 16], "SAVE", None), Some(16));
    }

    #[test]
    fn line_buffer_splits_lines() {
        let mut lb = LineBuffer::<16>::new();
        let mut lines = Vec::new();
        for &b in b"INFO\nGET X\n\n" {
            if let Some(r) = lb.push(b) {
                lines.push(r.map(|l| l.to_vec()));
            }
        }
        assert_eq!(
            lines,
            vec![Ok(b"INFO".to_vec()), Ok(b"GET X".to_vec()), Ok(Vec::new())]
        );
    }

    fn lines<const N: usize>(input: &[u8]) -> Vec<Result<Vec<u8>, Overflow>> {
        let mut lb = LineBuffer::<N>::new();
        input
            .iter()
            .filter_map(|&b| lb.push(b).map(|r| r.map(|l| l.to_vec())))
            .collect()
    }

    #[test]
    fn line_buffer_ends_a_line_at_cr_alone() {
        // How a WCB forwards: `\r` only.
        assert_eq!(
            lines::<16>(b"INFO\rGET X\r"),
            vec![Ok(b"INFO".to_vec()), Ok(b"GET X".to_vec())]
        );
    }

    #[test]
    fn line_buffer_skips_the_lf_of_a_crlf_pair() {
        assert_eq!(
            lines::<16>(b"INFO\r\nSAVE\r\n"),
            vec![Ok(b"INFO".to_vec()), Ok(b"SAVE".to_vec())]
        );
        // Only the `\n` straight after a `\r`: a blank line after the pair still ends one.
        assert_eq!(
            lines::<16>(b"INFO\r\n\r"),
            vec![Ok(b"INFO".to_vec()), Ok(Vec::new())]
        );
        // `\n\r` is two line ends.
        assert_eq!(
            lines::<16>(b"INFO\n\r"),
            vec![Ok(b"INFO".to_vec()), Ok(Vec::new())]
        );
    }

    #[test]
    fn line_buffer_overflow_ends_at_either_line_end() {
        assert_eq!(
            lines::<4>(b"TOOLONG\rOK\r"),
            vec![Err(Overflow), Ok(b"OK".to_vec())]
        );
        assert_eq!(
            lines::<4>(b"TOOLONG\r\nOK\r\n"),
            vec![Err(Overflow), Ok(b"OK".to_vec())]
        );
    }

    #[test]
    fn line_buffer_overflow_discards_the_line() {
        let mut lb = LineBuffer::<4>::new();
        let mut out = Vec::new();
        for &b in b"TOOLONG\nOK\n" {
            if let Some(r) = lb.push(b) {
                out.push(r.map(|l| l.to_vec()));
            }
        }
        assert_eq!(out, vec![Err(Overflow), Ok(b"OK".to_vec())]);
        // Exactly N bytes fit.
        let mut lb = LineBuffer::<4>::default();
        let mut last = None;
        for &b in b"ABCD\n" {
            last = lb.push(b).map(|r| r.map(|l| l.to_vec()));
        }
        assert_eq!(last, Some(Ok(b"ABCD".to_vec())));
    }

    #[test]
    fn parses_every_command() {
        let cases: [(&str, Command); 10] = [
            ("INFO", Command::Info),
            ("presets", Command::Presets),
            ("PARAMS", Command::Params),
            ("GET batt_preset", Command::Get(ParamId::BattPreset)),
            (
                "SET BATT_PRESET 2",
                Command::Set(ParamId::BattPreset, Value::Int(2)),
            ),
            ("SAVE", Command::Save),
            ("DEFAULTS", Command::Defaults),
            ("CUTOFF", Command::Cutoff),
            ("RESTORE", Command::Restore),
            ("  REBOOT  ", Command::Reboot),
        ];
        for (line, cmd) in cases {
            assert_eq!(parse(line.as_bytes()), Ok(Some(cmd)), "{line}");
            assert!(WORDS.contains(&cmd.name()));
        }
        assert_eq!(parse(b""), Ok(None));
        assert_eq!(parse(b"   "), Ok(None));
    }

    #[test]
    fn parses_values() {
        assert_eq!(
            parse(b"SET OC_LIMIT_A 32.5"),
            Ok(Some(Command::Set(ParamId::OcLimitA, Value::Real(32.5))))
        );
        assert_eq!(
            parse(b"SET OC_LIMIT_A 30"),
            Ok(Some(Command::Set(ParamId::OcLimitA, Value::Int(30))))
        );
        let bad = Err(Rejected {
            cmd: "SET",
            reason: ErrReason::BadValue,
        });
        assert_eq!(parse(b"SET BATT_PRESET 2.5"), bad);
        assert_eq!(parse(b"SET BATT_PRESET two"), bad);
        assert_eq!(parse(b"SET OC_LIMIT_A inf"), bad);
        assert_eq!(parse(b"SET OC_LIMIT_A NaN"), bad);
        assert_eq!(parse(b"SET BATT_PRESET"), bad);
        assert_eq!(parse(b"SET BATT_PRESET 1 2"), bad);
    }

    #[test]
    fn rejects_unknown_and_malformed() {
        let r = |cmd, reason| Err(Rejected { cmd, reason });
        assert_eq!(parse(b"FROB"), r("FROB", ErrReason::Unknown));
        assert_eq!(parse(b"A,B"), r("?", ErrReason::Unknown));
        assert_eq!(parse(&[0xFF, 0xFE]), r("?", ErrReason::Unknown));
        assert_eq!(parse(b"GET NOPE"), r("GET", ErrReason::Unknown));
        assert_eq!(parse(b"SET NOPE 1"), r("SET", ErrReason::Unknown));
        assert_eq!(parse(b"GET"), r("GET", ErrReason::BadValue));
        assert_eq!(parse(b"INFO now"), r("INFO", ErrReason::BadValue));
    }

    #[test]
    fn optional_checksum() {
        let sum = checksum(b"SET BATT_PRESET 2");
        let good = format!("SET BATT_PRESET 2*{sum:02X}");
        assert_eq!(
            parse(good.as_bytes()),
            Ok(Some(Command::Set(ParamId::BattPreset, Value::Int(2))))
        );
        let lower = format!("SET BATT_PRESET 2*{sum:02x}");
        assert!(parse(lower.as_bytes()).is_ok());
        let bad = format!("SET BATT_PRESET 2*{:02X}", sum ^ 1);
        let checksum_err = Err(Rejected {
            cmd: "SET",
            reason: ErrReason::Checksum,
        });
        assert_eq!(parse(bad.as_bytes()), checksum_err);
        assert_eq!(parse(b"SET BATT_PRESET 2*"), checksum_err);
        assert_eq!(parse(b"SET BATT_PRESET 2*ZZ"), checksum_err);
        assert_eq!(parse(b"SET BATT_PRESET 2*123"), checksum_err);
    }

    fn run(cmd: Command, params: &mut Params) -> (Effect, Vec<String>) {
        let mut out = Vec::new();
        let effect = handle(&cmd, params, |l| {
            out.push(body(core::str::from_utf8(l).unwrap()).to_owned())
        });
        (effect, out)
    }

    #[test]
    fn handles_presets_and_params() {
        let mut p = Params::default();
        let (e, out) = run(Command::Presets, &mut p);
        assert_eq!(e, Effect::None);
        assert_eq!(out.len(), PRESETS.len() + 1);
        assert!(out[0].starts_with("DPS,P,0,5,1,LIION,5,"));
        assert_eq!(out.last().unwrap(), "DPS,OK,PRESETS");

        let (_, out) = run(Command::Params, &mut p);
        assert_eq!(out.len(), DEFS.len() + 1);
        assert_eq!(out[0], "DPS,PARAM,BATT_PRESET,0,0,0,5");
        assert_eq!(out.last().unwrap(), "DPS,OK,PARAMS");

        let (_, out) = run(Command::Get(ParamId::CanNodeId), &mut p);
        assert_eq!(out, ["DPS,PARAM,CAN_NODE_ID,0,0,0,125"]);
    }

    #[test]
    fn handles_set() {
        let mut p = Params::default();
        let (e, out) = run(Command::Set(ParamId::BattPreset, Value::Int(2)), &mut p);
        assert_eq!(e, Effect::ParamChanged(ParamId::BattPreset));
        assert_eq!(out, ["DPS,PARAM,BATT_PRESET,2,0,0,5"]);
        assert_eq!(p.batt_preset, 2);

        let (e, out) = run(Command::Set(ParamId::BattPreset, Value::Int(2)), &mut p);
        assert_eq!(e, Effect::None);
        assert_eq!(out.len(), 1);

        let (e, out) = run(Command::Set(ParamId::BattPreset, Value::Int(9)), &mut p);
        assert_eq!(e, Effect::None);
        assert_eq!(out, ["DPS,ERR,SET,RANGE"]);
        assert_eq!(p.batt_preset, 2);

        let (_, out) = run(Command::Set(ParamId::BattPreset, Value::Real(1.5)), &mut p);
        assert_eq!(out, ["DPS,ERR,SET,BAD_VALUE"]);
    }

    #[test]
    fn handles_defaults_and_hardware_commands() {
        let mut p = Params::default();
        p.set(ParamId::BattPreset, Value::Int(3)).unwrap();
        let (e, out) = run(Command::Defaults, &mut p);
        assert_eq!(e, Effect::ParamsReset);
        assert_eq!(out, ["DPS,OK,DEFAULTS"]);
        assert_eq!(p, Params::default());

        for (cmd, effect) in [
            (Command::Info, Effect::Info),
            (Command::Save, Effect::Save),
            (Command::Cutoff, Effect::Cutoff),
            (Command::Restore, Effect::Restore),
            (Command::Reboot, Effect::Reboot),
        ] {
            let (e, out) = run(cmd, &mut p);
            assert_eq!(e, effect);
            assert!(
                out.is_empty(),
                "{cmd:?} replies itself only via the firmware"
            );
        }
    }
}
