//! The parameter record in flash: two slots, the first two sectors of the `nvs` data partition.
//! Each save goes to the slot not holding the newest record, so losing power mid-save leaves the
//! previous one. The record format and the choice of slot are `dps_core::params::storage`; this
//! only moves bytes.
//!
//! Erasing or writing flash suspends the cache, so interrupts whose code is in flash, the ALERT
//! handler among them, wait until it finishes (a sector erase takes tens of milliseconds). The
//! overcurrent cutoff itself doesn't wait: its ETM path is hardware (`cutoff.rs`).

use dps_core::params::Params;
use dps_core::params::storage::{self, LoadError, Slots};
use esp_bootloader_esp_idf::partitions::{
    self, DataPartitionSubType, FlashStorage, PARTITION_TABLE_MAX_LEN, PartitionEntry,
    PartitionType,
};

const SECTOR: u32 = 4096;
/// The record, padded to the 4-byte write granularity.
const PADDED: usize = storage::SIZE.next_multiple_of(4);

#[allow(dead_code)] // Read through `Debug`, in log messages.
#[derive(Debug)]
pub enum Error {
    Partition(partitions::Error),
    /// The partition table has no `nvs` data partition.
    NoPartition,
    Encode,
}

impl From<partitions::Error> for Error {
    fn from(e: partitions::Error) -> Self {
        Error::Partition(e)
    }
}

pub struct Storage {
    flash: FlashStorage<'static>,
    partition: PartitionEntry,
    /// Where the next save goes; set by [`Storage::load`].
    slots: Slots,
}

impl Storage {
    pub fn new(mut flash: FlashStorage<'static>) -> Result<Self, Error> {
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let partition = partitions::read_partition_table(&mut flash, &mut table)?
            .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))?
            .ok_or(Error::NoPartition)?;
        Ok(Self {
            flash,
            partition,
            slots: Slots::default(),
        })
    }

    /// The newest stored parameters, or the defaults with the reason there were none.
    pub fn load(&mut self) -> (Params, Result<(), LoadError>) {
        let mut a = [0u8; PADDED];
        let mut b = [0u8; PADDED];
        if self.read(0, &mut a).is_err() || self.read(1, &mut b).is_err() {
            return (Params::default(), Err(LoadError::NoRecord));
        }
        let loaded = storage::load([&a, &b]);
        self.slots = loaded.slots;
        (loaded.params, loaded.result)
    }

    fn read(&mut self, slot: usize, buf: &mut [u8]) -> Result<(), Error> {
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.read(offset(slot), buf)?;
        Ok(())
    }

    pub fn save(&mut self, params: &Params) -> Result<(), Error> {
        let mut buf = [0xFFu8; PADDED];
        storage::encode(params, self.slots.seq, &mut buf).ok_or(Error::Encode)?;
        let at = offset(self.slots.next);
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.erase(at, at + SECTOR)?;
        region.write(at, &buf)?;
        self.slots.saved();
        Ok(())
    }

    /// Removes both records, so the next boot starts on the defaults.
    pub fn erase(&mut self) -> Result<(), Error> {
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.erase(0, 2 * SECTOR)?;
        self.slots = Slots::default();
        Ok(())
    }
}

/// Slot 0 is the partition's first sector, slot 1 its second.
fn offset(slot: usize) -> u32 {
    slot as u32 * SECTOR
}
