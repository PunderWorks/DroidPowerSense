# DroidPowerSense

## Design principles

This device is a PCB designed to sense battery power levels from droid build batteries. This could include 24v, 18v, 20v Max, 24v LiPo batteries with higher capacity, power tool batteries, and even lead acid. Additionally, this board provides safety features for users, like built in flyback diodes, high capacity polarized connectors for power passthrough, both serial and CAN support for communication of data, and a MOSFET to fully prevent power leakage while also allowing for low power switches to be used.

Requirements and the decisions behind them are recorded in [PCB/README.md](PCB/README.md). Read it
before changing the hardware, and add to it rather than re-deciding something already settled there.

## Repository layout

- `PCB/` — hardware. `PCB/stackup/` holds the Stackup design, `PCB/datasheets/` the manufacturer
  datasheets (fetched with the `pcb-design` skill's `datasheet.py`), and the KiCad project
  (`DroidPowerSense.*`) lives beside them. `PCB/libraries/` holds the custom footprints
  (ESP32-C5-Zero-M socketed module, socket outline, XT60PW-M/F).
- `ci/` — the Cargo-locked Stackup CLI (`ci/stackup/`) and the PCB sync check (`check_pcb_sync.py`).
- `scripts/spice/` — ngspice verification of the power switch; `scripts/layout_4layer.py` — converted
  the 70 × 50 mm 6-layer board to 76 × 58 mm on 4 layers (runs only on the 6-layer board, so it can't
  overwrite routing); `scripts/layout_compact.py` (70 × 50 mm) and `scripts/layout_pcb.py`
  (90 × 66 mm) are the earlier generators, kept for their helpers. `scripts/stitch_gnd.py` adds GND
  stitching and decoupling-cap ground vias (KiCad's Python; refill zones before and after; safe to
  rerun).
- `standoff/` — the printable 10 mm mounting standoff (Fusion `.f3d` source, with STEP/STL exported
  from it).
- `installer/` — the web firmware installer (Web Serial, esptool-js 0.7.1 vendored), deployed to
  GitHub Pages by `.github/workflows/installer.yml` with the latest release's images, packaged by
  `scripts/installer_manifest.py` (tested by `scripts/test_installer_manifest.py`).
- `CHANGELOG.md` — each firmware release's notes, checked by `scripts/changelog.py` (tested by
  `scripts/test_changelog.py`); see Releasing.
- `src/` — firmware (Rust, ESP32-C5), a Cargo workspace rooted at the repo's `Cargo.toml`:
  `src/core/` (`dps-core`, all logic, `no_std`, host-tested) and `src/firmware/` (`dps-firmware`,
  the ESP32-C5 binary: thin peripheral adapters). The DroneCAN protocol itself (wire encoding,
  transfers, the standard and `punderworks.*` types, the firmware-update logic) is the `pundercan`
  crate from [PunderCAN](https://github.com/PunderWorks/PunderCAN)'s `rust/`, a git dependency
  pinned by tag in the root `Cargo.toml`. Never copy it here: a change starts in PunderCAN (its
  `docs/ids.md` assigns IDs), then DPS bumps the tag. DPS keeps only its own parts: what it puts
  in each message (`dronecan/board.rs`), its parameter table, the transfers it accepts, and its
  update rules (`update/`: idle load, the marker at 0xB000). Amidala generates from PunderCAN.

## Git workflow

**All changes go through pull requests — never push directly to `main`.** History is linear: rebase,
never merge. Land PRs with `gh pr merge --rebase`. The remote is `thePunderWoman`.

Because PRs land by rebase, `git branch -d` and `--merged` won't recognize a landed branch. Confirm
via `git log --oneline` or `gh pr view <branch> --json state`, then `git branch -D <branch>`.

## Hardware design (Stackup)

The electrical design is Stackup KDL — `PCB/stackup/board.kdl` and `PCB/stackup/parts.kdl` — not
KiCad schematics (there are none). Hardware work follows the `pcb-design` skill.

- Check the design with `stackup check PCB/stackup/board.kdl --locked` (CLI 0.3.0; the Cargo-locked
  copy in `ci/stackup/` is the reference version). The parts library is pinned by commit in
  `manifest.kdl`.
- After any change to the KDL, sync `PCB/DroidPowerSense.kicad_pcb` from it with the Stackup KiCad
  plugin (never edit footprint nets by hand) and commit the PCB with the KDL. Footprints record their
  `board.kdl` line, so even reordering lines needs a resync.
- Mounting holes and logos are KiCad `board_only` footprints; the sync leaves them alone.
- Source parts from Mouser and DigiKey first (LCSC numbers are recorded but JLCPCB is not the
  planned assembler). Connectors, headers and the ESP32 module sockets are hand-soldered.
- CI (`.github/workflows/ci.yml`) runs the Stackup check, BOM check and PCB sync check on PCB
  changes only; firmware jobs (ESP32 build + unit tests) run only on firmware changes. The
  `changelog` job runs on every PR (see Releasing). The only required check on `main` should
  be `CI Result`; add any new job to its `needs` list.

## Firmware

Rust on the ESP32-C5. Each board reads its circuit ID (IO7 jumper) and tags all telemetry with it.

**Read [docs/firmware-requirements.md](docs/firmware-requirements.md) first.** It lists what the
hardware relies on firmware for (overcurrent cutoff via INA237 ALERT, no cutoff during regen, fault
latch reset), the pin map, INA237 setup (address 0x40, its own register map, SHUNT_CAL) and the antenna
select on GPIO26. Then read [docs/firmware-design.md](docs/firmware-design.md): the battery presets
and level estimation, the protection policies, and the DroneCAN and serial protocol shared with the
Amidala host.

**Stack:** `esp-hal` 1.3 (`no_std`) with Embassy on `esp-rtos`, logging over the module's USB-C
(USB-Serial-JTAG). The toolchain is pinned in `rust-toolchain.toml`, with the
`riscv32imac-unknown-none-elf` target.

**Commands** (aliases in `.cargo/config.toml`)
- `cargo test`: host tests for `dps-core` (the default workspace member, so a plain `cargo` command
  never builds the firmware for the host).
- `cargo fw`: build the ESP32-C5 firmware. `cargo fw-clippy`: lint it.
- `cargo flash`: build, flash over USB-C with `espflash` (`cargo install espflash --locked`), and
  monitor the log. Run it from the repo root: `espflash.toml` there supplies the rollback bootloader
  and two-slot partition table from `bootloader/`, and the runner erases `otadata` on every flash.
  Rebuilding the bootloader needs ESP-IDF (`bootloader/README.md`); never hand-edit
  `bootloader.bin` or its `sdkconfig`.

**Releasing:** every firmware release has an entry in `CHANGELOG.md`, and that entry is its release
notes. CI's `changelog` job runs on every PR and fails if `src/firmware/Cargo.toml` names a version
with no dated entry (`python3 scripts/changelog.py check`), so a version bump brings its entry in the
same PR. There's no `## Unreleased` section (the check refuses one): the changelog lists only what
shipped. Whoever bumps the version writes the entry from the PRs since the last release
(`git log --oneline vX.Y.Z..HEAD`). This follows Amidala's pattern.

1. Open a PR that bumps `version` in `src/firmware/Cargo.toml` (the descriptor and GetNodeInfo
   report it) and adds the entry, newest first, as
   `## [X.Y.Z](https://github.com/PunderWorks/DroidPowerSense/releases/tag/vX.Y.Z) - YYYY-MM-DD`.
   Use `###` headings inside it (Before you update, Added, Changed, Fixed, ...), and give PR
   numbers. Write each paragraph and list item on one line: the release page shows every line
   break, and the check refuses a wrapped line.
2. Once it lands, publish the release from that commit, with the notes taken from the changelog:
   ```
   gh release create vX.Y.Z --target main --title "Firmware X.Y.Z" --notes-file <(python3 scripts/changelog.py notes X.Y.Z --release)
   ```
   `--release` adds the "Installing" section. The installer workflow builds the tag, refuses a tag
   that doesn't match the version, attaches the images to the release
   (`dps-<version>-firmware.bin` is also the image Amidala sends over CAN) and redeploys the
   installer.
3. Fix a typo in a published release's notes in `CHANGELOG.md` too, so the two agree.

The installer writes what `cargo flash` writes: bootloader at 0x2000, table at 0x8000, otadata
erased, app in ota_0, and leaves NVS alone. Keep the two in step.

**Test coverage**
- All new logic gets unit tests that run on the host (`cargo test`) with no hardware.
- Keep hardware-touching code (TWAI/UART/I2C/ADC wrappers) thin; put framing, scaling and
  protection logic in plain, hardware-agnostic code that is covered on the host.
- Every bug fix gets a regression test that would have caught it.

**Build verification**
- Verify the real ESP32-C5 firmware build (`cargo fw`) locally before pushing. Fix a broken build before
  opening or merging a PR.
