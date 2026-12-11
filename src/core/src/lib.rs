//! Hardware-free DroidPowerSense logic.
//!
//! Everything the firmware decides lives here, as plain `no_std` code with no dependency on the
//! ESP32-C5, so it is covered by host tests (`cargo test`). The firmware crate keeps only thin
//! adapters that move bytes between this code and the peripherals.
//!
//! Design: [docs/firmware-design.md](../../../docs/firmware-design.md). Hardware facts:
//! [docs/firmware-requirements.md](../../../docs/firmware-requirements.md).

#![cfg_attr(not(test), no_std)]

pub mod battery;
pub mod circuit;
pub mod controller;
pub mod crc;
pub mod dronecan;
pub mod ina237;
pub mod latch;
pub mod liveness;
pub mod low_battery;
pub mod params;
pub mod preset;
pub mod protection;
pub mod schedule;
pub mod serial;
pub mod status;
pub mod update;
pub mod vbat;
