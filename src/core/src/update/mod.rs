//! Firmware updates over CAN (docs/firmware-update-over-can.md, PunderCAN docs/design.md
//! "Firmware update"): the checks DPS makes on a received image before switching to it.
//!
//! - [`descriptor`]: the PunderWorks app descriptor, and a scanner that finds it as the image
//!   streams in.
//! - [`image`]: the ESP image check (layout, chip, checksum, SHA-256) that ESP-IDF's
//!   `esp_ota_end` would make.
//! - [`marker`]: the record, written before switching slots, that tells the new image it came
//!   over CAN and from which node.
//! - [`idle`]: whether the load is idle enough to update.
//! - [`transfer`]: the update itself, from `BeginFirmwareUpdate` to the restart.
//! - [`confirm`]: after the restart, keep the new image or roll it back.

pub mod confirm;
pub mod descriptor;
pub mod idle;
pub mod image;
pub mod marker;
pub mod transfer;

#[cfg(test)]
mod testing;
