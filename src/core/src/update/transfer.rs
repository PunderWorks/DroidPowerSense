//! Receiving a firmware image over CAN (PunderCAN docs/design.md, "Firmware update"; DPS's
//! docs/firmware-update-over-can.md), as plain logic the firmware drives.
//!
//! 1. [`Update::begin`] answers `BeginFirmwareUpdate`: it refuses when rollback is off in this
//!    build, the load is cut off or not idle, low battery is critical, or an update is already
//!    running.
//! 2. `file.GetInfo` for the size, which must fit the slot.
//! 3. `file.Read` from offset 0, one request in flight, each with [`TRIES`] tries of
//!    [`TIMEOUT_MS`], until a response carries fewer than 256 bytes. Each flash sector is erased
//!    before the read that fills it is sent, never with a read in flight: an erase stalls the CPU
//!    for longer than a response takes to arrive.
//! 4. The image is checked as it streams in: the ESP image format ([`super::image`]) and exactly
//!    one PunderWorks app descriptor for this board and hardware ([`super::descriptor`]).
//! 5. [`Step::Finish`]: the firmware writes the update marker and only then selects the slot.
//! 6. [`Step::Restart`] once the load is idle and not cut off, at least [`RESTART_DELAY_MS`]
//!    later so the last NodeStatus goes out. The restart waits for both; it never gives up. So an
//!    update never restarts through a cutoff, which would rely on the pad hold.
//!
//! The firmware calls [`Update::poll`] until it returns `None`, carrying out each [`Step`], and
//! passes responses in. A failure ends the update with the old image still running; the node then
//! reports health WARNING for [`WARNING_MS`]. A load cutoff before the slot is selected also ends
//! it.

use super::descriptor::Scanner;
use super::image::{CHIP_ID_ESP32C5, ImageCheck, ImageError};
use super::marker::Marker;
use crate::dronecan::types::file::{
    BeginFirmwareUpdateRequest, BeginFirmwareUpdateResponse, GetInfoResponse, Path, ReadResponse,
};

/// How long to wait for each response.
pub const TIMEOUT_MS: u64 = 500;
/// Tries per request (reads are idempotent).
pub const TRIES: u8 = 3;
/// Flash erase unit.
pub const SECTOR_SIZE: u32 = 0x1000;
/// The pause between selecting the slot and restarting, so the last NodeStatus goes out.
pub const RESTART_DELAY_MS: u64 = 100;
/// How long health stays WARNING after a failed update.
pub const WARNING_MS: u64 = 10_000;

const CHUNK: u32 = ReadResponse::MAX_DATA as u32;
const _: () = assert!(SECTOR_SIZE.is_multiple_of(CHUNK));

/// What the board is and how it is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Board {
    /// The node name an image's descriptor must carry.
    pub name: &'static [u8],
    pub hw_major: u8,
    pub hw_minor: u8,
    /// The bootloader was built with rollback (a build-time fact).
    pub rollback: bool,
}

/// The OTA slot the image goes into (the one not running).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Flash address.
    pub address: u32,
    pub size: u32,
}

/// The load, as protection sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Load {
    /// Under 2 A for 5 s ([`super::idle::IdleTracker`]).
    pub idle: bool,
    /// The load is cut off, or a cutoff is waiting for regen to end.
    pub cut_off: bool,
    /// Low battery is critical: refuse to start (an update already running goes on).
    pub battery_critical: bool,
}

/// What the firmware does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send `file.GetInfo` for `path` to `server`.
    GetInfo {
        server: u8,
        transfer_id: u8,
        path: Path,
    },
    /// Erase the flash sector at `address`, then call [`Update::flash_failed`] if it failed.
    Erase { address: u32 },
    /// Send `file.Read` for `path` at `offset` to `server`.
    Read {
        server: u8,
        transfer_id: u8,
        offset: u64,
        path: Path,
    },
    /// The image is in the slot and checked: write `marker`, then set the slot's OTA state to New
    /// and select it; then call [`Update::activated`] (or [`Update::flash_failed`]).
    Finish { marker: Marker },
    /// Restart now.
    Restart,
}

/// Why an update ended without switching images.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// `GetInfo` answered with this error.
    InfoError(i16),
    /// The path isn't a readable file.
    NotAFile,
    /// The file is empty or larger than the slot.
    BadSize(u64),
    /// `Read` answered with this error.
    ReadError(i16),
    /// No response after [`TRIES`] tries.
    Timeout,
    /// The reads didn't add up to the size `GetInfo` gave.
    SizeMismatch,
    Image(ImageError),
    /// No PunderWorks app descriptor, or more than one.
    DescriptorCount(u32),
    /// The descriptor is for another board or other hardware.
    WrongBoard,
    /// An erase or write failed.
    Flash,
    /// The load was cut off.
    CutOff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Request {
    transfer_id: u8,
    sent_ms: u64,
    tries: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Off,
    Info {
        req: Option<Request>,
    },
    Reading {
        size: u32,
        offset: u32,
        erased_to: u32,
        req: Option<Request>,
    },
    /// Checked; [`Step::Finish`] next.
    Checked,
    /// Waiting for [`Update::activated`].
    Activating,
    Restarting {
        since_ms: u64,
    },
    Failed {
        at_ms: u64,
        why: Failure,
    },
}

/// One firmware update, from `BeginFirmwareUpdate` to the restart.
#[derive(Clone, Debug)]
pub struct Update {
    board: Board,
    slot: Slot,
    phase: Phase,
    server: u8,
    path: Path,
    next_transfer_id: u8,
    image: ImageCheck,
    descriptors: Scanner,
}

impl Update {
    pub fn new(board: Board, slot: Slot) -> Self {
        Self {
            board,
            slot,
            phase: Phase::Off,
            server: 0,
            path: Path::default(),
            next_transfer_id: 0,
            image: ImageCheck::new(CHIP_ID_ESP32C5, slot.size),
            descriptors: Scanner::default(),
        }
    }

    /// Answers `BeginFirmwareUpdate` from node `caller`.
    pub fn begin(
        &mut self,
        caller: u8,
        req: &BeginFirmwareUpdateRequest,
        load: Load,
    ) -> BeginFirmwareUpdateResponse {
        use BeginFirmwareUpdateResponse as R;
        let refuse = |error, why: &str| R {
            error,
            optional_error_message: why.into(),
        };
        if self.in_progress() {
            return refuse(R::ERROR_IN_PROGRESS, "update in progress");
        }
        if !self.board.rollback {
            return refuse(R::ERROR_INVALID_MODE, "rollback disabled in this build");
        }
        if load.cut_off {
            return refuse(R::ERROR_INVALID_MODE, "load is cut off");
        }
        if !load.idle {
            return refuse(R::ERROR_INVALID_MODE, "load not idle");
        }
        if load.battery_critical {
            return refuse(R::ERROR_INVALID_MODE, "battery critical");
        }
        let server = match req.source_node_id {
            0 => caller,
            n => n,
        };
        if !(1..=127).contains(&server) || req.image_file_remote_path.path.is_empty() {
            return refuse(R::ERROR_UNKNOWN, "bad source node or path");
        }
        *self = Self {
            phase: Phase::Info { req: None },
            server,
            path: req.image_file_remote_path,
            next_transfer_id: self.next_transfer_id,
            ..Self::new(self.board, self.slot)
        };
        R {
            error: R::ERROR_OK,
            optional_error_message: Default::default(),
        }
    }

    /// The next thing to do, or `None` to wait (for a response, or for the load to go idle).
    pub fn poll(&mut self, load: Load, now_ms: u64) -> Option<Step> {
        if load.cut_off
            && matches!(
                self.phase,
                Phase::Info { .. } | Phase::Reading { .. } | Phase::Checked
            )
        {
            self.fail(Failure::CutOff, now_ms);
            return None;
        }
        match self.phase {
            Phase::Info { req } => {
                let transfer_id = self.request(req, now_ms)?;
                self.phase = Phase::Info {
                    req: Some(self.sent(req, transfer_id, now_ms)),
                };
                Some(Step::GetInfo {
                    server: self.server,
                    transfer_id,
                    path: self.path,
                })
            }
            Phase::Reading {
                size,
                offset,
                erased_to,
                req,
            } => {
                if req.is_none() && offset >= erased_to && offset < size {
                    // The next read starts a sector: erase it first, with nothing in flight. Not
                    // past the end: the empty read that ends a file filling its last sector
                    // writes nothing, and the sector after a full slot isn't the slot's.
                    self.phase = Phase::Reading {
                        size,
                        offset,
                        erased_to: offset + SECTOR_SIZE,
                        req,
                    };
                    return Some(Step::Erase {
                        address: self.slot.address + offset,
                    });
                }
                let transfer_id = self.request(req, now_ms)?;
                self.phase = Phase::Reading {
                    size,
                    offset,
                    erased_to,
                    req: Some(self.sent(req, transfer_id, now_ms)),
                };
                Some(Step::Read {
                    server: self.server,
                    transfer_id,
                    offset: offset as u64,
                    path: self.path,
                })
            }
            Phase::Checked => {
                self.phase = Phase::Activating;
                Some(Step::Finish {
                    marker: Marker {
                        slot_address: self.slot.address,
                        source_node: self.server,
                    },
                })
            }
            Phase::Restarting { since_ms }
                if load.idle
                    && !load.cut_off
                    && now_ms.saturating_sub(since_ms) >= RESTART_DELAY_MS =>
            {
                Some(Step::Restart)
            }
            _ => None,
        }
    }

    /// A `GetInfo` response from `server`.
    pub fn on_info(&mut self, server: u8, transfer_id: u8, resp: &GetInfoResponse, now_ms: u64) {
        let Phase::Info { req } = self.phase else {
            return;
        };
        if !self.expected(server, transfer_id, req) {
            return;
        }
        if !resp.error.is_ok() {
            return self.fail(Failure::InfoError(resp.error.value), now_ms);
        }
        if !resp.entry_type.is_readable_file() {
            return self.fail(Failure::NotAFile, now_ms);
        }
        if resp.size == 0 || resp.size > self.slot.size as u64 {
            return self.fail(Failure::BadSize(resp.size), now_ms);
        }
        self.phase = Phase::Reading {
            size: resp.size as u32,
            offset: 0,
            erased_to: 0,
            req: None,
        };
    }

    /// A `Read` response from `server`. Returns the flash address to write its data at, if it is
    /// to be written; write it before polling again, and call [`Update::flash_failed`] if that
    /// fails.
    pub fn on_read(
        &mut self,
        server: u8,
        transfer_id: u8,
        resp: &ReadResponse,
        now_ms: u64,
    ) -> Option<u32> {
        let Phase::Reading {
            size,
            offset,
            erased_to,
            req,
        } = self.phase
        else {
            return None;
        };
        if !self.expected(server, transfer_id, req) {
            return None;
        }
        if !resp.error.is_ok() {
            self.fail(Failure::ReadError(resp.error.value), now_ms);
            return None;
        }
        let data = resp.data.as_slice();
        let end = offset + data.len() as u32;
        if end > size {
            self.fail(Failure::SizeMismatch, now_ms);
            return None;
        }
        self.image.feed(data);
        self.descriptors.feed(data);
        self.phase = Phase::Reading {
            size,
            offset: end,
            erased_to,
            req: None,
        };
        if data.len() < CHUNK as usize {
            self.check(end == size, now_ms);
        }
        (!data.is_empty()).then_some(self.slot.address + offset)
    }

    /// The marker is written and the slot selected.
    pub fn activated(&mut self, now_ms: u64) {
        if self.phase == Phase::Activating {
            self.phase = Phase::Restarting { since_ms: now_ms };
        }
    }

    /// An erase, a write, or writing the marker or selecting the slot failed.
    pub fn flash_failed(&mut self, now_ms: u64) {
        if self.in_progress() {
            self.fail(Failure::Flash, now_ms);
        }
    }

    /// From `BeginFirmwareUpdate` accepted to the restart: NodeStatus mode SOFTWARE_UPDATE.
    pub fn in_progress(&self) -> bool {
        !matches!(self.phase, Phase::Off | Phase::Failed { .. })
    }

    /// Bytes received so far, while reading.
    pub fn received(&self) -> u32 {
        match self.phase {
            Phase::Reading { offset, .. } => offset,
            _ => 0,
        }
    }

    /// Why the last update failed, if it did.
    pub fn failure(&self) -> Option<Failure> {
        match self.phase {
            Phase::Failed { why, .. } => Some(why),
            _ => None,
        }
    }

    /// Health WARNING: an update failed within the last [`WARNING_MS`].
    pub fn warning(&self, now_ms: u64) -> bool {
        matches!(self.phase, Phase::Failed { at_ms, .. } if now_ms.saturating_sub(at_ms) < WARNING_MS)
    }

    /// The last read is in (`all_of_it`: as many bytes as `GetInfo` said): check what came.
    fn check(&mut self, all_of_it: bool, now_ms: u64) {
        let why =
            if !all_of_it {
                Failure::SizeMismatch
            } else if let Err(e) = self.image.finish() {
                Failure::Image(e)
            } else if self.descriptors.count() != 1 {
                Failure::DescriptorCount(self.descriptors.count())
            } else if !self.descriptors.found().is_some_and(|(d, _)| {
                d.fits(self.board.name, self.board.hw_major, self.board.hw_minor)
            }) {
                Failure::WrongBoard
            } else {
                self.phase = Phase::Checked;
                return;
            };
        self.fail(why, now_ms);
    }

    /// The transfer ID for the request to send now, or `None` to keep waiting. Fails the update
    /// when the last try timed out.
    fn request(&mut self, req: Option<Request>, now_ms: u64) -> Option<u8> {
        if let Some(r) = req {
            if now_ms.saturating_sub(r.sent_ms) < TIMEOUT_MS {
                return None;
            }
            if r.tries >= TRIES {
                self.fail(Failure::Timeout, now_ms);
                return None;
            }
        }
        let id = self.next_transfer_id;
        self.next_transfer_id = (id + 1) & 31;
        Some(id)
    }

    fn sent(&self, req: Option<Request>, transfer_id: u8, now_ms: u64) -> Request {
        Request {
            transfer_id,
            sent_ms: now_ms,
            tries: req.map_or(0, |r| r.tries) + 1,
        }
    }

    /// The response to the request in flight: from the server, with its transfer ID. A late
    /// answer to an earlier try is dropped.
    fn expected(&self, server: u8, transfer_id: u8, req: Option<Request>) -> bool {
        server == self.server && req.is_some_and(|r| r.transfer_id == transfer_id)
    }

    fn fail(&mut self, why: Failure, now_ms: u64) {
        self.phase = Phase::Failed { at_ms: now_ms, why };
    }
}

#[cfg(test)]
mod tests {
    use super::super::descriptor::AppDescriptor;
    use super::super::testing::app_image;
    use super::*;
    use crate::dronecan::types::Bytes;
    use crate::dronecan::types::file::{EntryType, Error};
    use BeginFirmwareUpdateResponse as R;

    const AMIDALA: u8 = 10;
    const BOARD: Board = Board {
        name: b"com.punderworks.dps",
        hw_major: 1,
        hw_minor: 0,
        rollback: true,
    };
    const SLOT: Slot = Slot {
        address: 0x20_0000,
        size: 0x1F_0000,
    };
    const IDLE: Load = Load {
        idle: true,
        cut_off: false,
        battery_critical: false,
    };
    const BUSY: Load = Load {
        idle: false,
        ..IDLE
    };
    const CUT: Load = Load {
        cut_off: true,
        ..IDLE
    };

    fn dps(name: &str, hw_major: u8) -> AppDescriptor {
        AppDescriptor::new(name, hw_major, 0, 2, 0, 2, 0, 0xabcd)
    }

    fn good_image(len: usize) -> Vec<u8> {
        app_image(&[dps("com.punderworks.dps", 1)], len)
    }

    fn begin_req(source: u8) -> BeginFirmwareUpdateRequest {
        BeginFirmwareUpdateRequest {
            source_node_id: source,
            image_file_remote_path: Path::from(&b"fw/dps.bin"[..]),
        }
    }

    fn info(size: u64) -> GetInfoResponse {
        GetInfoResponse {
            size,
            error: Error { value: Error::OK },
            entry_type: EntryType {
                flags: EntryType::FLAG_FILE | EntryType::FLAG_READABLE,
            },
        }
    }

    fn read_resp(data: &[u8]) -> ReadResponse {
        ReadResponse {
            error: Error { value: Error::OK },
            data: Bytes::from_slice(data),
        }
    }

    /// The firmware and the file server, simulated.
    struct Sim {
        u: Update,
        file: Vec<u8>,
        /// GetInfo's size, if not the file's.
        size: Option<u64>,
        flash: Vec<u8>,
        erased: Vec<bool>,
        in_flight: Option<(u8, Step)>,
        now: u64,
        load: Load,
        marker: Option<Marker>,
        steps: Vec<Step>,
        /// Requests to leave unanswered (each counts down one).
        drop: u32,
    }

    impl Sim {
        fn new(file: Vec<u8>) -> Self {
            Self::in_slot(file, SLOT)
        }

        fn in_slot(file: Vec<u8>, slot: Slot) -> Self {
            Self {
                u: Update::new(BOARD, slot),
                file,
                size: None,
                flash: vec![0xFF; slot.size as usize],
                erased: vec![false; (slot.size / SECTOR_SIZE) as usize],
                in_flight: None,
                now: 0,
                load: IDLE,
                marker: None,
                steps: Vec::new(),
                drop: 0,
            }
        }

        fn begin(&mut self) -> BeginFirmwareUpdateResponse {
            self.u.begin(AMIDALA, &begin_req(0), self.load)
        }

        /// Runs every step due now; then answers the request in flight, if any.
        fn step(&mut self) {
            while let Some(step) = self.u.poll(self.load, self.now) {
                self.steps.push(step);
                match step {
                    Step::Erase { address } => {
                        assert!(self.in_flight.is_none(), "erase with a read in flight");
                        let off = (address - SLOT.address) as usize;
                        assert_eq!(off % SECTOR_SIZE as usize, 0);
                        assert!(!self.erased[off / SECTOR_SIZE as usize], "erased twice");
                        self.erased[off / SECTOR_SIZE as usize] = true;
                    }
                    Step::GetInfo {
                        server,
                        transfer_id,
                        ..
                    }
                    | Step::Read {
                        server,
                        transfer_id,
                        ..
                    } => {
                        assert_eq!(server, AMIDALA);
                        self.in_flight = Some((transfer_id, step));
                    }
                    Step::Finish { marker } => {
                        self.marker = Some(marker);
                        self.u.activated(self.now);
                    }
                    Step::Restart => return,
                }
            }
            let Some((tid, req)) = self.in_flight.take() else {
                return;
            };
            if self.drop > 0 {
                self.drop -= 1;
                return;
            }
            match req {
                Step::GetInfo { .. } => {
                    let size = self.size.unwrap_or(self.file.len() as u64);
                    self.u.on_info(AMIDALA, tid, &info(size), self.now);
                }
                Step::Read { offset, .. } => {
                    let start = (offset as usize).min(self.file.len());
                    let end = (start + 256).min(self.file.len());
                    let resp = read_resp(&self.file[start..end]);
                    if let Some(addr) = self.u.on_read(AMIDALA, tid, &resp, self.now) {
                        let off = (addr - SLOT.address) as usize;
                        let data = resp.data.as_slice();
                        for (i, &b) in data.iter().enumerate() {
                            assert!(self.erased[(off + i) / SECTOR_SIZE as usize], "unerased");
                            assert_eq!(self.flash[off + i], 0xFF, "written twice");
                            self.flash[off + i] = b;
                        }
                    }
                }
                _ => unreachable!(),
            }
        }

        /// Steps every 10 ms until a restart is asked for or the update ends; true on restart.
        fn run(&mut self, until_ms: u64) -> bool {
            while self.now <= until_ms {
                self.step();
                if self.steps.last() == Some(&Step::Restart) {
                    return true;
                }
                if !self.u.in_progress() {
                    return false;
                }
                self.now += 10;
            }
            false
        }
    }

    #[test]
    fn transfers_checks_and_restarts() {
        // Sizes around chunk and sector edges, including an exact multiple of 256 (ended by an
        // empty read).
        let mut sizes = vec![];
        let mut hint = 3_000;
        while sizes.len() < 6 {
            let img = good_image(hint);
            if img.len().is_multiple_of(256) || sizes.len() % 2 == 1 {
                sizes.push(hint);
            }
            hint += 1;
        }
        assert!(
            sizes
                .iter()
                .any(|&h| good_image(h).len().is_multiple_of(256))
        );
        for hint in sizes.into_iter().chain([20_000]) {
            let img = good_image(hint);
            let mut sim = Sim::new(img.clone());
            assert_eq!(sim.begin().error, R::ERROR_OK);
            assert!(sim.u.in_progress());
            assert!(
                sim.run(60_000),
                "len {} failed: {:?}",
                img.len(),
                sim.u.failure()
            );
            assert_eq!(&sim.flash[..img.len()], &img[..]);
            assert_eq!(
                sim.marker,
                Some(Marker {
                    slot_address: SLOT.address,
                    source_node: AMIDALA,
                })
            );
            let sectors = img.len().div_ceil(SECTOR_SIZE as usize);
            let erases = sim.erased.iter().filter(|&&e| e).count();
            assert_eq!(erases, sectors, "len {}", img.len());
        }
    }

    #[test]
    fn an_image_filling_the_slot_erases_only_the_slot() {
        let img = (8_000..9_000)
            .map(good_image)
            .find(|i| i.len() == 2 * SECTOR_SIZE as usize)
            .unwrap();
        let slot = Slot {
            address: SLOT.address,
            size: img.len() as u32,
        };
        // The simulated flash is the slot: an erase past it would index out of range.
        let mut sim = Sim::in_slot(img.clone(), slot);
        sim.begin();
        assert!(sim.run(60_000), "{:?}", sim.u.failure());
        assert_eq!(sim.flash, img);
    }

    #[test]
    fn source_node_names_the_server() {
        let mut u = Update::new(BOARD, SLOT);
        assert_eq!(u.begin(AMIDALA, &begin_req(42), IDLE).error, R::ERROR_OK);
        assert!(matches!(
            u.poll(IDLE, 0),
            Some(Step::GetInfo { server: 42, .. })
        ));
    }

    #[test]
    fn refuses_when_it_should() {
        let refused = |board: Board, load: Load| {
            let mut u = Update::new(board, SLOT);
            let r = u.begin(AMIDALA, &begin_req(0), load);
            assert!(!u.in_progress());
            (r.error, r.optional_error_message)
        };
        let no_rollback = Board {
            rollback: false,
            ..BOARD
        };
        assert_eq!(
            refused(no_rollback, IDLE),
            (
                R::ERROR_INVALID_MODE,
                "rollback disabled in this build".into()
            )
        );
        assert_eq!(refused(BOARD, CUT).0, R::ERROR_INVALID_MODE);
        assert_eq!(refused(BOARD, BUSY).0, R::ERROR_INVALID_MODE);
        let critical = Load {
            battery_critical: true,
            ..IDLE
        };
        assert_eq!(refused(BOARD, critical).0, R::ERROR_INVALID_MODE);

        let mut u = Update::new(BOARD, SLOT);
        let empty = BeginFirmwareUpdateRequest {
            source_node_id: 0,
            image_file_remote_path: Path::default(),
        };
        assert_eq!(u.begin(AMIDALA, &empty, IDLE).error, R::ERROR_UNKNOWN);
        assert_eq!(u.begin(0, &begin_req(0), IDLE).error, R::ERROR_UNKNOWN);
        assert_eq!(u.begin(AMIDALA, &begin_req(0), IDLE).error, R::ERROR_OK);
        assert_eq!(
            u.begin(AMIDALA, &begin_req(0), IDLE).error,
            R::ERROR_IN_PROGRESS
        );
    }

    #[test]
    fn retries_then_gives_up() {
        // Two dropped requests: the third try works.
        let mut sim = Sim::new(good_image(3_000));
        sim.begin();
        sim.drop = 2;
        assert!(sim.run(60_000));
        // Three dropped: the update fails after three tries of 500 ms.
        let mut sim = Sim::new(good_image(3_000));
        sim.begin();
        sim.drop = 3;
        assert!(!sim.run(60_000));
        assert_eq!(sim.u.failure(), Some(Failure::Timeout));
        assert!((1_500..1_600).contains(&sim.now), "failed at {}", sim.now);
        let tids: Vec<u8> = sim
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::GetInfo { transfer_id, .. } => Some(*transfer_id),
                _ => None,
            })
            .collect();
        assert_eq!(tids, [0, 1, 2], "each try gets a new transfer ID");
    }

    #[test]
    fn ignores_stray_responses() {
        let mut u = Update::new(BOARD, SLOT);
        u.begin(AMIDALA, &begin_req(0), IDLE);
        let Some(Step::GetInfo { transfer_id, .. }) = u.poll(IDLE, 0) else {
            panic!()
        };
        // Another node, a stale transfer ID, and a read response: all dropped.
        u.on_info(AMIDALA + 1, transfer_id, &info(10), 10);
        u.on_info(AMIDALA, transfer_id + 1, &info(10), 10);
        assert_eq!(u.on_read(AMIDALA, transfer_id, &read_resp(&[1]), 10), None);
        assert_eq!(u.poll(IDLE, 20), None, "still waiting");
        // A late answer to the first try, after the retry went out.
        assert!(matches!(u.poll(IDLE, 500), Some(Step::GetInfo { .. })));
        u.on_info(AMIDALA, transfer_id, &info(10), 510);
        assert_eq!(u.received(), 0);
        assert_eq!(u.poll(IDLE, 520), None);
    }

    #[test]
    fn bad_info_fails() {
        let fails = |resp: GetInfoResponse| {
            let mut u = Update::new(BOARD, SLOT);
            u.begin(AMIDALA, &begin_req(0), IDLE);
            let Some(Step::GetInfo { transfer_id, .. }) = u.poll(IDLE, 0) else {
                panic!()
            };
            u.on_info(AMIDALA, transfer_id, &resp, 10);
            assert!(!u.in_progress());
            u.failure()
        };
        let mut err = info(100);
        err.error.value = Error::NOT_FOUND;
        assert_eq!(fails(err), Some(Failure::InfoError(Error::NOT_FOUND)));
        let mut dir = info(100);
        dir.entry_type.flags = EntryType::FLAG_DIRECTORY | EntryType::FLAG_READABLE;
        assert_eq!(fails(dir), Some(Failure::NotAFile));
        assert_eq!(fails(info(0)), Some(Failure::BadSize(0)));
        let big = SLOT.size as u64 + 1;
        assert_eq!(fails(info(big)), Some(Failure::BadSize(big)));
    }

    #[test]
    fn a_file_not_matching_its_size_fails() {
        for (size, file_len) in [(5_000u64, 6_000usize), (6_000, 5_000)] {
            let mut sim = Sim::new(vec![0xE9; file_len]);
            sim.size = Some(size);
            sim.begin();
            assert!(!sim.run(60_000));
            assert_eq!(
                sim.u.failure(),
                Some(Failure::SizeMismatch),
                "{size} {file_len}"
            );
        }
    }

    #[test]
    fn a_read_error_fails() {
        let mut u = Update::new(BOARD, SLOT);
        u.begin(AMIDALA, &begin_req(0), IDLE);
        let Some(Step::GetInfo { transfer_id, .. }) = u.poll(IDLE, 0) else {
            panic!()
        };
        u.on_info(AMIDALA, transfer_id, &info(1000), 10);
        assert!(matches!(u.poll(IDLE, 20), Some(Step::Erase { .. })));
        let Some(Step::Read { transfer_id, .. }) = u.poll(IDLE, 20) else {
            panic!()
        };
        let mut resp = read_resp(&[]);
        resp.error.value = Error::IO_ERROR;
        assert_eq!(u.on_read(AMIDALA, transfer_id, &resp, 30), None);
        assert_eq!(u.failure(), Some(Failure::ReadError(Error::IO_ERROR)));
    }

    #[test]
    fn bad_images_fail_before_switching() {
        let mut corrupt = good_image(3_000);
        corrupt[1_000] ^= 1;
        let cases = [
            (corrupt, Failure::Image(ImageError::BadChecksum)),
            (app_image(&[], 3_000), Failure::DescriptorCount(0)),
            (
                app_image(
                    &[dps("com.punderworks.dps", 1), dps("com.punderworks.dps", 1)],
                    3_000,
                ),
                Failure::DescriptorCount(2),
            ),
            (
                app_image(&[dps("com.punderworks.body", 1)], 3_000),
                Failure::WrongBoard,
            ),
            (
                app_image(&[dps("com.punderworks.dps", 2)], 3_000),
                Failure::WrongBoard,
            ),
        ];
        for (img, why) in cases {
            let mut sim = Sim::new(img);
            sim.begin();
            assert!(!sim.run(60_000));
            assert_eq!(sim.u.failure(), Some(why));
            assert_eq!(sim.marker, None, "{why:?}: no marker, no switch");
        }
    }

    #[test]
    fn a_cutoff_ends_it_until_the_slot_is_selected() {
        let mut sim = Sim::new(good_image(20_000));
        sim.begin();
        while sim.u.received() < 5_000 {
            sim.step();
            sim.now += 10;
        }
        sim.load = CUT;
        assert!(!sim.run(60_000));
        assert_eq!(sim.u.failure(), Some(Failure::CutOff));
        assert_eq!(sim.marker, None);

        // After selecting it, a cutoff leaves nothing to undo, but the restart waits for it to
        // clear (no restart relies on the pad hold).
        let mut sim = Sim::new(good_image(3_000));
        sim.begin();
        sim.load = BUSY;
        assert!(!sim.run(10_000));
        assert!(sim.marker.is_some());
        sim.load = CUT;
        assert!(!sim.run(600_000));
        assert!(sim.u.in_progress());
        sim.load = IDLE;
        assert!(sim.run(700_000));
    }

    #[test]
    fn the_restart_waits_for_idle_and_the_pause() {
        let mut sim = Sim::new(good_image(3_000));
        sim.begin();
        sim.load = BUSY;
        // Never idle: it waits without giving up.
        assert!(!sim.run(600_000));
        assert!(sim.u.in_progress());
        assert!(sim.marker.is_some());
        sim.load = IDLE;
        assert!(sim.run(700_000));

        let mut u = Update::new(BOARD, SLOT);
        u.phase = Phase::Activating;
        u.activated(1_000);
        assert_eq!(u.poll(IDLE, 1_099), None);
        assert_eq!(u.poll(IDLE, 1_100), Some(Step::Restart));
    }

    #[test]
    fn a_flash_failure_ends_it() {
        let mut u = Update::new(BOARD, SLOT);
        u.begin(AMIDALA, &begin_req(0), IDLE);
        u.flash_failed(5);
        assert_eq!(u.failure(), Some(Failure::Flash));
        // Not while idle: nothing to fail.
        let mut idle = Update::new(BOARD, SLOT);
        idle.flash_failed(5);
        assert_eq!(idle.failure(), None);
    }

    #[test]
    fn warns_for_ten_seconds_then_can_try_again() {
        let mut u = Update::new(BOARD, SLOT);
        u.begin(AMIDALA, &begin_req(0), IDLE);
        u.flash_failed(1_000);
        assert!(u.warning(1_000));
        assert!(u.warning(10_999));
        assert!(!u.warning(11_000));
        assert_eq!(u.begin(AMIDALA, &begin_req(0), IDLE).error, R::ERROR_OK);
        assert!(!u.warning(1_000));
        assert_eq!(u.failure(), None);
    }
}
