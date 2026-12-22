# Changelog

What's changed in each DroidPowerSense firmware release, newest first. Each entry is also that
release's notes: the GitHub release page shows it, followed by how to install. Put what a builder
must do before updating first, then new features, then fixes.

A version bump has to bring its entry: CI fails a PR when `src/firmware/Cargo.toml` names a version
with no dated entry here. Every entry is a release: there's no "Unreleased" section, and the PR that
bumps the version writes its entry. See "Releasing" in `AGENTS.md`.

Hardware revisions are recorded separately, in `PCB/README.md` and their `DroidPowerSense-rev*`
tags.

## [0.1.0](https://github.com/PunderWorks/DroidPowerSense/releases/tag/v0.1.0) - 2026-12-13

The first DroidPowerSense firmware release, for the ESP32-C5.

**Not yet tested on a board.** Everything here is build-verified and host-tested only; bench
bring-up is next.

### Added
- **Battery presets and level estimation**, learning the pack's capacity when none is set. (#25, #36)
- **Protection:** an overcurrent cutoff in hardware from the INA237 ALERT, under- and over-voltage
  cutoffs, a low-battery floor for an unconfigured board, and a fault latch with reset. A cutoff
  holds through a reset, with a task watchdog behind it. (#25, #31, #33, #35, #42)
- **Telemetry over DroneCAN** (PunderCAN v0.3.1 types, 1 Mbit/s) **and serial**, tagged with the
  board's circuit ID. Serial commands end at `\r` or `\n`. (#28, #30, #37, #39)
- **Parameters** over DroneCAN and serial, saved to two alternating flash slots. (#29, #34)
- **Firmware updates over CAN from Amidala**, with a rollback bootloader and a two-slot partition
  table. (#44, #45, #46, #47, #48, #49, #50)
- **A web firmware installer** (Chrome or Edge), published with each release. (#53)
