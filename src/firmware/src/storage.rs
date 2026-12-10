//! The parameter record in flash: the first sector of the `nvs` data partition. The record format
//! is `dps_core::params::storage`; this only moves bytes.
//!
//! Erasing or writing flash suspends the cache, so interrupts whose code is in flash, the ALERT
//! handler among them, wait until it finishes (a sector erase takes tens of milliseconds). The
//! overcurrent cutoff itself doesn't wait: its ETM path is hardware (`cutoff.rs`).

use dps_core::params::{Params, storage};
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
}

impl Storage {
    pub fn new(mut flash: FlashStorage<'static>) -> Result<Self, Error> {
        let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
        let partition = partitions::read_partition_table(&mut flash, &mut table)?
            .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))?
            .ok_or(Error::NoPartition)?;
        Ok(Self { flash, partition })
    }

    /// The stored parameters, or the defaults with the reason there were none.
    pub fn load(&mut self) -> (Params, Result<(), storage::LoadError>) {
        let mut buf = [0u8; PADDED];
        match self.read(&mut buf) {
            Ok(()) => storage::load_or_default(&buf[..storage::SIZE]),
            Err(_) => (Params::default(), Err(storage::LoadError::NoRecord)),
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.read(0, buf)?;
        Ok(())
    }

    pub fn save(&mut self, params: &Params) -> Result<(), Error> {
        let mut buf = [0xFFu8; PADDED];
        storage::encode(params, &mut buf).ok_or(Error::Encode)?;
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.erase(0, SECTOR)?;
        region.write(0, &buf)?;
        Ok(())
    }

    /// Removes the record, so the next boot starts on the defaults.
    pub fn erase(&mut self) -> Result<(), Error> {
        let mut region = self.partition.as_flash_region(&mut self.flash)?;
        region.erase(0, SECTOR)?;
        Ok(())
    }
}
