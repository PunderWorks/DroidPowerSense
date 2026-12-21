# Firmware updates over CAN

Status: implemented, not yet tried on hardware. Written 2026-12-10 as an investigation for the
Amidala v2.0 plan, in which Amidala pushes DPS firmware updates over the shared DroneCAN bus. The
updatee follows PunderCAN's design (docs/design.md, "Firmware update"). The logic is
the `pundercan` crate's `update` (shared with the other PunderWorks Rust boards), with DPS's own
rules (when the load allows an update, where the marker lives) in `dps_core::update`; the firmware side is `src/firmware/src/update.rs` and `storage.rs`.

## Summary

- **It fits.** The image is about 206 KB, and the module's ESP32-C5HF4 has 4 MB of flash, so two
  1.94 MB update slots leave plenty of room.
- **The parameter store doesn't move.** A new partition table keeps `nvs` at 0x9000, with the
  record's two sectors at 0x9000 and 0xA000 where they are now. The first update slot starts at
  0x10000, where the factory app is today.
- **Every board built so far needs one USB reflash** to get the new partition table and the
  rollback bootloader. Saved parameters survive that reflash.
- **Rollback: yes, with a bootloader we build ourselves.** esp-bootloader-esp-idf 0.7 can select
  slots and set image states. The bootloaders espflash ships are built without
  `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`, though, so a bad image would keep starting.
- **The load stays on through the update reboot.** IO1 has no internal pull at or after reset, so
  the 100 k pull-down holds PWR_CUTOFF low.
- **Overcurrent protection has a gap during the reboot.** From reset until the firmware arms the
  ETM path, only the LM5060 trip and the upstream fuse protect the load. Two changes shrink that
  risk, and a third closes a separate gap found along the way:
  - accept an update only while the droid is idle;
  - arm the ETM path earlier at boot;
  - fix a bug, found during this investigation, that affects every reset today (see
    [Safety during the update reboot](#safety-during-the-update-reboot)).
- **The PunderWorks app descriptor** fits right after `esp_app_desc` with no linker changes.
  The image size and CRC belong outside the image, though.

## The update flow

1. Amidala sends `uavcan.protocol.file.BeginFirmwareUpdate` (service 40).
2. DPS checks that it can update now (see *Safety*), replies, and sets NodeStatus mode to
   SOFTWARE_UPDATE.
3. DPS pulls the image with `uavcan.protocol.file.Read` (service 48), up to 256 bytes per request.
   For 206 KB that's about 800 requests.
   - Because DPS asks for each chunk, the transfer is flow-controlled: it never receives image data
     faster than it can write it.
   - DPS erases each 4 KiB sector of the inactive slot just before the chunks that fill it. A
     sector erase takes tens of milliseconds, and it stalls flash-resident code, not the ETM path.
4. DPS checks the image (see *Image check*), writes the update marker, activates the slot and
   restarts once the load is idle and not cut off.
5. Amidala checks GetNodeInfo's version and `vcs_commit` against the descriptor. The new image
   marks itself valid once it has worked on the bus with Amidala heard (see *Rollback*).

DPS also refuses `BeginFirmwareUpdate` while its own image is still unconfirmed: until then the
other slot holds the image a rollback would go back to.

## The partition table

Today DPS uses espflash's default table for the C5:

| Name | Type | Offset | Size |
|---|---|---|---|
| nvs | data/nvs | 0x9000 | 0x6000 (24 KiB) |
| phy_init | data/phy | 0xF000 | 0x1000 |
| factory | app/factory | 0x10000 | rest of flash (espflash scales it to the flash size) |

The parameter store uses only the first two sectors of `nvs`, 0x9000 and 0xA000. It finds `nvs` by
type, not by address, but the data survives only if `nvs` still starts at 0x9000.

**Proposed table** for 4 MB (0x400000):

| Name | Type | Offset | Size |
|---|---|---|---|
| nvs | data/nvs | 0x9000 | 0x4000 (16 KiB; the record uses 8 KiB) |
| otadata | data/ota | 0xD000 | 0x2000 |
| phy_init | data/phy | 0xF000 | 0x1000 |
| ota_0 | app/ota_0 | 0x10000 | 0x1F0000 |
| ota_1 | app/ota_1 | 0x200000 | 0x1F0000 |

- **This is ESP-IDF's two-slot layout.** App slots must be 64 KiB aligned. The last 64 KiB (0x3F0000
  to 0x400000) is spare.
- **Nothing moves under the parameter store.** `nvs` still starts at 0x9000, so the record stays
  where it is. Shrinking `nvs` only gives up sectors DPS never wrote.
- **ota_0 sits where `factory` is now.**

**The migration** is one USB reflash per board:

- Flash with the new table and erase `otadata`, for example
  `espflash flash --partition-table partitions.csv --erase-parts otadata`.
  - espflash writes the app to `ota_0`, the first app partition, when there's no `factory`.
  - An erased `otadata` makes the bootloader start `ota_0`.
  - espflash doesn't touch `nvs` unless asked to, so the parameters stay.
- Add the table to the repo, and the flags to the `cargo flash` runner, so every USB flash uses
  them.
- **Every later USB flash must also erase `otadata`.** Otherwise, after a CAN update has selected
  `ota_1`, a USB flash writes `ota_0` while the bootloader keeps starting the older `ota_1`.

## Library support: esp-bootloader-esp-idf 0.7 and esp-hal

The pieces exist:

- **`ota_updater::OtaUpdater`:**
  - `next_partition()` gives the inactive slot as a flash region to erase and write;
  - `activate_next_partition()` points `otadata` at it;
  - `set_current_ota_state()` and `current_ota_state()` read and write the image state (New,
    PendingVerify, Valid, Invalid, Aborted);
  - `reset_data()` clears the selection.
- **`ota::Ota`** offers the same at a lower level. Both run on the `FlashStorage` that DPS's
  parameter store already uses.
- **The image check** at boot is the bootloader's. espflash appends a SHA-256 to each image, and the
  ESP-IDF bootloader checks it before starting the image.

### Rollback

The crate documents that rollback needs a second-stage bootloader built from ESP-IDF source with
`CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`. ESP-IDF leaves that option off, and so do the bootloaders
espflash flashes. Without it, an image left in New stays selected and starts again after every
crash. A bad image would then need a USB reflash.

**Decided (Jessica, 2026-12-10): use rollback.** The boards sit inside droids, so a bad image that
can't reach the bus would otherwise mean opening the droid for a USB reflash. Every board needs one
USB reflash for the partition table anyway, so the bootloader goes on at the same time.

**To get rollback:**

- Build the C5 bootloader once with ESP-IDF and that option, and commit the binary and its
  `sdkconfig`.
- Flash it with `espflash --bootloader` in the same one-time USB reflash.
- Keep the bootloader's RTC clock on the internal oscillator. IO1 is the 32 kHz crystal pin, and a
  bootloader set up for an external 32 kHz crystal would drive it and turn the load off.
- Match its flash mode and minimum chip revision to the module. Bench-check it on one board
  (boot, an update, and a deliberate rollback, with IO1 on a scope) before it goes on any other.

**With rollback, the sequence is:**

1. Before restarting, DPS writes the update marker, then sets the new image's state to New and
   activates its slot. The marker sits in its own flash sector at 0xB000 (magic and CRC) and
   records the slot and the node that sent `BeginFirmwareUpdate`. Writing it first means a power
   cut between the two leaves the old image with a marker for the other slot, which it clears.
2. On the first start the bootloader changes the state to PendingVerify.
3. The new firmware follows PunderCAN's rule (docs/design.md, "Rollback"; `pundercan::update::confirm`):
   - **With a marker for the running slot** (it came over CAN), it marks itself Valid once it has
     worked on the bus for 10 s without a break: CAN started and NodeStatus going out, its own
     frames being sent, and NodeStatus heard from the marker's node within the last 3 s. Its own
     checks must pass too: INA237 found and set up, cutoff path armed. If that hasn't happened 60 s
     after boot, it marks itself Invalid and restarts into the old image.
   - **Without one** (flashed some other way), it marks itself Valid as soon as its own checks
     pass. It never waits for the bus.
   - The marker is cleared before either outcome, and at boot whenever it doesn't name a pending
     running image.
4. If the new image resets before that (a panic, the watchdog), the bootloader marks it Aborted and
   starts the previous image.

**Cost:** an image that is fine but never hears from the node that sent it rolls back after 60 s.
Amidala drives the update and stays on the bus for at least a minute afterwards, so it is there to
be heard.

## Safety during the update reboot

The update reboot is a software reset, like `REBOOT` or the watchdog. The load must neither drop
nor glitch.

**The load stays on.**
- PWR_CUTOFF is IO1, the chip's XTAL_32K_N pin. The C5 datasheet (table 2-1, pin 10) lists no
  input and no weak pull-up on it, both at reset and after reset, unlike most pins, which come up
  with a weak pull-up.
- With nothing driving it, the 100 k pull-down holds it low, so the load stays on through the
  reset, the bootloader and early init.
- Nothing in the boot path drives IO1, provided the bootloader doesn't enable the 32 kHz crystal
  (see *Rollback*).
- The firmware then drives IO1 low at the level it was already at.
- **Bench:** watch IO1 and VOUT on a scope through a `REBOOT` with the load on. This is the same
  reset an update ends with.

**A cutoff stays off.** If the load was cut off before the reset, the held IO1 pad and the RTC
latch carry it over. That's the existing reset handling, still unverified on hardware (PCB README
bench step 6b). **Decided (Jessica, 2026-12-10): no update while the load is cut off.** DPS refuses
BeginFirmwareUpdate then, so an update never relies on the pad hold. A cutoff during the download
ends the update with the old image still running. Once the new slot is selected there is nothing
left to undo, so the restart waits until the cutoff is cleared, the same way it waits for idle.

**Overcurrent is the gap.**
- From the reset until `cutoff::init_hardware_path` arms the ETM link, nothing ties ALERT to
  PWR_CUTOFF. During that time only the LM5060 V_DS trip and the upstream fuse protect the load.
- The LM5060 trips at about 45 A hot or 105 A cold, after 0.34 to 0.65 s. It never trips between
  30 A and that point, so **the LM5060 alone is not enough** for an overload during the window.
- The window covers the ROM, the bootloader loading a 206 KB image, and the firmware's init up to
  the ETM setup, which today comes after the parameter load from flash. It is likely a few hundred
  milliseconds. **Bench:** measure it.
- The same window already exists on every reset and power-up, so an update adds one more
  occurrence of an accepted risk, not a new one. Three changes reduce it:

1. **Accept an update only while the droid is idle.** DPS refuses BeginFirmwareUpdate unless all of
   these hold:
   - the current has stayed under 2 A for the last 5 s;
   - the load isn't cut off, and no cutoff is waiting for regen;
   - low battery isn't critical.

   **Decided (Jessica, 2026-12-10): 2 A held for 5 s.** A typical droid averages under 1 A, so 2 A
   leaves headroom for a parked droid's electronics while ruling out driving. The 5 s keeps a brief
   servo twitch from counting.

   The limit matters only at the reboot, not during the download. So DPS checks it when Amidala
   asks to start, and again just before restarting. If the droid isn't idle then, DPS holds the
   restart (the image stays written and verified) until it is, rather than aborting.

   Amidala should also update only a parked droid. Then the window has nothing to protect against
   short of a fault.
2. **Arm the ETM path first.** Call `init_hardware_path` and `cutoff::init` straight after IO1 is
   set up, before the parameter load. That shortens the window by the time the flash init takes.
   **Done in #42.**
3. **Fix a bug found during this investigation**, which affects every reset today, not just
   updates:
   - The INA237 keeps its settings through an ESP32 reset, and its ALERT is latched
     (`DIAG_ALRT_CONFIG`, "so an overcurrent can't be missed"). An overcurrent during the window
     therefore leaves ALERT low.
   - At boot, `Ina237::init` reads DIAG_ALRT to release that latch, without looking at it. The ETM
     path and the ALERT interrupt only see a falling edge, so the event is lost. `poll_alert` runs
     too late to catch it.
   - **Fixed in #42:** the firmware arms the cutoff path before the flash load, and trips on an
     ALERT that's already low before the INA237 init releases the latch. Bench step 6c covers it.

## Image check: the PunderWorks app descriptor

PunderCAN will define the descriptor that Amidala checks before sending an image: board name,
compatible hardware versions, firmware version, size and CRC.

**Where it goes:**
- `esp_app_desc!()` puts ESP-IDF's 256-byte descriptor (`EspAppDesc`) in section `.flash.appdesc`.
  The bootloader crate's linker script places that first in the image, at image offset 0x20, after
  the 24-byte image header and the first 8-byte segment header.
- The same script then keeps `*(.flash.appdesc.*)`. So a `#[used]` static in section
  `.flash.appdesc.punderworks` lands straight after it, at image offset 0x120, with no linker
  change.
- `EspAppDesc` already carries the firmware version (`CARGO_PKG_VERSION`), the project name and the
  ELF's SHA-256.
- **Verify:** check the offset in a built image, for example with a CI step that reads it back from
  `espflash save-image` output.

**What can go in the image:** whatever is known at compile time:
- a magic word and the descriptor's version;
- the board name;
- the compatible hardware versions;
- the firmware version, taken from `CARGO_PKG_VERSION` like `esp_app_desc`.

**Size and CRC can't go in the image.**
- They're computed from the finished image, so writing them in changes what they describe.
- espflash also appends a SHA-256 over the image, so patching a field after `save-image` breaks
  that hash, and the bootloader rejects the image.
- **Recommendation to PunderCAN:** keep size and CRC in a small header or manifest outside the
  image, which Amidala checks and strips. Producing it would be a PunderCAN packaging step that
  runs after `espflash save-image`.
- DPS should check the descriptor (board name and hardware version) and the CRC of the received
  image before activating its slot.

**Hardware version:** DPS reports a compile-time hardware version, (1, 1) in `board.rs`, so it
can't tell v1.0 and v1.1 boards apart. The descriptor's hardware range is 1.1 only; widen it in
`board::app_descriptor` if a build supports more revisions.

## Work, in order

1. **The INA237 latched-alert fix and arming the ETM path earlier:** done in #42.
2. **The rollback bootloader, the partition table and the `cargo flash` runner flags:** in
   `bootloader/` and `espflash.toml`, with the bootloader built with ESP-IDF v6.1.1. Each board
   still needs its one-time USB reflash (`cargo flash`), and the bench check in PCB README step 3c.
3. **The DroneCAN file-transfer types and the update state machine in `dps-core`**, host-tested:
   done in #45 to #48.
4. **The PunderWorks descriptor and identity:** done in #49.
5. **The flash writing, slot switching and confirm-or-roll-back in the firmware:** done. Next is the
   bench: an update from Amidala, a deliberate rollback (an image that never hears Amidala), and a
   refused update (load over 2 A), with IO1 and VOUT on a scope through the restart.

## Decisions

Made by Jessica on 2026-12-10:

- **Rollback:** yes, with an ESP-IDF bootloader built with `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`.
- **Idle limit:** under 2 A for 5 s, checked at the start and again before the restart.
- **Load cut off:** no update while the load is cut off.
