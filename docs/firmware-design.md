# Firmware design

How the DroidPowerSense firmware estimates battery level, protects the load, and talks to a host
over DroneCAN and serial. This is the protocol both sides build against: DroidPowerSense (DPS)
implements it, and [Amidala](https://github.com/PunderWorks/Amidala) is the first host.

What the hardware needs from firmware (pins, INA237 setup, the safety items) is in
[firmware-requirements.md](firmware-requirements.md). This document builds on it and resolves its
open policy decisions.

Values marked *(bench)* are starting points to confirm on a real board and pack.

## Decisions

- **Batteries:** Li-ion tool packs, LiPo and LiFePO4 only (presets below). No lead-acid and no 12 V
  packs.
- **The user picks the battery preset in Amidala.** DPS doesn't guess the battery from its voltage:
  pack voltage ranges overlap (a 20 V reading is about 70 % on a 5S tool pack and nearly empty on a
  6S LiPo), and a wrong guess sets the wrong low-voltage cutoff.
- **An unconfigured board still stops a deep discharge.** It uses the lowest preset's load floor,
  14.5 V (5S Li-ion), for every pack. That's within every preset's limits, so it never cuts off a
  healthy pack, but on a 6S–8S pack it comes well past empty. It's a backstop, not a substitute
  for setting the preset.
- **With no capacity set, DPS learns one for the current boot.** Owners swap packs of different
  sizes on one circuit, so a fixed `BATT_CAPACITY_MAH` is often wrong. A learned value lasts until
  power-off: a pack swap power-cycles the board, so each pack starts fresh. A configured capacity
  always wins.
- **DPS owns the preset list.** Amidala reads the catalog from the board, so a new preset needs only
  a DPS firmware update.
- **CAN:** DroneCAN on CAN 2.0B at 1 Mbps, sampling at 80 % (the PunderWorks standard). Not CAN FD:
  Amidala's ESP32-S3 has classic CAN only.
- **Serial:** the same data and commands as ASCII lines. Amidala V1 has no CAN, so serial is its
  only link.
- **Both interfaces are always on.**
- **Overcurrent cutoff fires at once, regen or not.** It can't collide with regen: the INA237 SOVL
  alert fires only on positive (discharge) current.
- **Non-emergency cutoffs wait for regen to stop.** This covers low battery and commands
  (firmware-requirements item 2).
- **Critical low battery:** DPS sends an event, counts down, then cuts off the load. The countdown
  gives Amidala time to stop the droid safely.
- **No automatic retry after a fault.** A cutoff or a latched LM5060 fault clears only on a
  `RESTORE` command or a power cycle of the remote switch (firmware-requirements item 3).

## Battery presets

| id | Name (`model_name`) | Chemistry | Cells | Full (rest) | Empty, 0 % (rest) | Load floor |
|---|---|---|---|---|---|---|
| 0 | *unconfigured* | — | — | — | — | — |
| 1 | `18V/20V Max tool pack` | Li-ion | 5S | 20.5 V | 16.0 V | 14.5 V |
| 2 | `FLEX 24V tool pack` | Li-ion | 6S | 24.6 V | 19.2 V | 17.4 V |
| 3 | `6S LiPo` | LiPo | 6S | 24.6 V | 19.8 V | 18.6 V |
| 4 | `7S Li-ion 24V` | Li-ion | 7S | 28.7 V | 22.4 V | 20.3 V |
| 5 | `8S LiFePO4 24V` | LiFePO4 | 8S | 27.2 V | 23.2 V | 20.8 V |

These are per-cell values times the cell count, all *(bench)*:

| Chemistry | Full (rest) | Empty (rest) | Load floor |
|---|---|---|---|
| Li-ion | 4.10 V | 3.20 V | 2.90 V |
| LiPo | 4.10 V | 3.30 V | 3.10 V |
| LiFePO4 | 3.40 V | 2.90 V | 2.60 V |

**Columns:**
- **Full** and **Empty** are rest voltages. They map to 100 % and 0 % on the chemistry's discharge
  curve. A charged Li-ion or LiPo cell rests at up to 4.20 V; the curve reads 100 % from 4.10 V,
  as the Snips curve does, so a freshly charged pack shows full.
- **Load floor** is a hard limit on the raw measured voltage under load (see *Low battery*).

**Curves:** each chemistry has one per-cell curve, scaled by the cell count.
- **Li-ion and LiPo** start from the Snips Controllers curve
  ([battery.cpp](https://github.com/PunderWorks/SnipsControllers/blob/main/src/battery.cpp)), with
  its 50 mV load offset added back to make them rest voltages, from 5 % up. The 0 % point is the
  chemistry's empty voltage. Refine them from bench discharges.
- **LiFePO4** is flat from about 20 % to 80 %, so a percent from voltage alone is coarse there. Set a
  capacity for these packs (see *Battery level*).

**Pack notes:**
- **Tool packs:** 18 V and 20 V Max packs (DeWalt, Milwaukee M18, Makita, Ryobi) are all 5S. Tool
  packs have their own protection, and 0 % here is meant to sit just above it. That way the droid
  shuts down cleanly instead of browning out.
- **Board limits:** every preset is within the board's 32 V rating and well above the LM5060 UVLO
  (about 7.5 V).

## Battery level

This adapts the Snips Controllers filter
([battery_level_filter.cpp](https://github.com/PunderWorks/SnipsControllers/blob/main/src/battery_level_filter.cpp),
[low_battery.cpp](https://github.com/PunderWorks/SnipsControllers/blob/main/src/low_battery.cpp)).
Snips smooths a brief XBee transmit sag of about 100 mA. A droid's motors draw 10–30 A for seconds
at a time, longer than any average can hide. So DPS corrects for sag with the measured current
before filtering.

1. **Measure.**
   - While the load is on, use the INA237's VBUS (VOUT) and current. VOUT reads 3.125 mV per step,
     much cleaner than the ESP32 ADC.
   - While the load is off, VBUS reads 0 V. Use the IO6 ADC (VSW_CTRL) instead, and add back the
     D_SW drop.
2. **Correct for sag.** Rest voltage = V + I × R, where R is the pack resistance plus the board's
   FETs and shunt.
   - Each chemistry starts from a default R *(bench)*.
   - Firmware refines R from ΔV/ΔI across steps in load current larger than 3 A, clamped to a sane
     range and smoothed. The learned value resets at boot.
3. **Look up percent.** Piecewise-linear interpolation on the preset's curve, clamped to 0–100 %.
4. **Coulomb counting**, with `BATT_CAPACITY_MAH` > 0 or once a capacity has been learned (step 5).
   - Integrate current from the starting percent.
   - Correct slowly toward the voltage percent whenever the pack has been near rest (|I| < 1 A) for
     60 s.
   - The count is lost at power-off. The next boot restarts from the rest voltage, which is accurate
     there because the board's typical idle load is well under 1 A.
5. **Learn the capacity** (with `BATT_CAPACITY_MAH` = 0, Li-ion and LiPo presets only).
   - **Rest points:** the voltage percent (step 3) once the pack has rested (|I| < 1 A) for 60 s,
     taken from the last reading before the load comes back, with the net charge drawn by then.
     Points at exactly 0 % or 100 % are skipped: clamped there, they understate the drop.
   - **Reading:** charge drawn ÷ drop in percent between two rest points, once the drop is at least
     20 %. Until then the earlier point stays the anchor. A later point that reads higher becomes
     the new anchor. A reading outside 0.5–100 Ah is discarded.
   - **Smoothing:** readings are pooled as total charge over total drop, so a longer drop counts
     for more.
   - **Until the first reading** the percent is from voltage only. After it, coulomb counting
     starts from the voltage percent, and each new reading rescales the count, keeping the percent.
   - **Reported** as the capacity in `$DPS,B` and BatteryInfo, with the `CAPACITY_LEARNED` status
     flag set. Lost at power-off.
   - **Accuracy** is only as good as the curve over the drop: a curve 2 % off over a 20 % drop
     gives a capacity 10 % off. Refine the curves from bench discharges.
   - **Not LiFePO4:** its curve is too flat between about 20 % and 80 % to measure a drop.
   - **Protection:** the load floor is voltage-based and unaffected. The percent thresholds (warning,
     critical) follow the counted percent, as with a configured capacity.
6. **Smooth, as Snips does.**
   - A moving average of the percent with a 5 s time constant, given in milliseconds so it behaves
     the same at any loop rate.
   - The reported whole percent changes only once the smoothed value is 0.3 % past the rounding
     boundary.
   - The first reading primes the filter.

With preset 0 (unconfigured), the state of charge is reported as unknown (127 in DroneCAN, `-` on
serial). There's no warning or percent-based critical; only the unconfigured load floor applies
(see *Low battery*).

## Protection

### Overcurrent (emergency)

- **Alert setup:**
  - Program the INA237 SOVL to `OC_LIMIT_A`.
  - Use ALATCH = 1, so an alert can't be missed, and SLOWALERT = 0, so the limit is compared against
    each conversion.
- **Response:** on ALERT (IO4 falling), set PWR_CUTOFF (IO1) high at once, by two paths:
  - **Hardware:** an ETM channel links the IO4 falling-edge event to the IO1 set task. No CPU is
    involved, so it also works during a flash write, while interrupts wait. esp-hal 1.3 has no C5
    ETM driver, so the firmware writes the registers as ESP-IDF does
    ([`cutoff.rs`](../src/firmware/src/cutoff.rs)).
  - **Interrupt:** the IO4 interrupt sets IO1 high too, and flags the alert for the sampler.
  - Record the cutoff reason as overcurrent and send `OVERCURRENT_CUTOFF`.
  - Don't check for regen.
  - Until the sampler has recorded the cutoff, nothing may drive PWR_CUTOFF low again, so a sample
    taken just before the alert can't undo it. Nor while ALERT is low, which covers an alert during
    a critical section: ETM has already cut the load, but the interrupt waits for the section to
    end.
  - **Missed edge:** if ALERT is low when the sampler looks (for example, already low when the
    interrupt was armed), it trips the same way.
- **During a flash write:** `SAVE`, ExecuteOpcode SAVE and ERASE erase a flash sector, which
  suspends the cache for tens of milliseconds. The ETM path still cuts the load off at once; the
  interrupt, and so the `OVERCURRENT_CUTOFF` event, follow when the write ends.
- **Conversion times:** choose the INA237 conversion time and averaging so that one conversion plus
  the interrupt path stays well under 5 ms *(bench: PCB README step 6a)*. Telemetry averaging
  happens in firmware, not in the INA237.

### Low battery

Thresholds are on the smoothed percent, as in Snips. Each follows the Snips rule shown.

| State | Enters at | Action |
|---|---|---|
| Warning | ≤ 10 % (clears at ≥ 12 %) | Event `LOW_BATT_WARNING`. The switch LED blinks slowly. |
| Critical | ≤ 5 % for 5 s *(debounce)* | Event `LOW_BATT_CRITICAL` with the countdown length. The switch LED blinks fast. The countdown starts. |
| Recovered | ≥ 7 % during the countdown | Event `LOW_BATT_RECOVERED`. The countdown is cancelled. |
| Cutoff | Countdown ends | Event `LOW_BATT_CUTOFF`, then a non-emergency cutoff (waits for regen). |

**Load floor:** the raw measured voltage below the preset's load floor for 2 s also goes straight to
Critical. This guards against an R estimate that's too high making the corrected voltage look
healthier than it is.

**Unconfigured:** with no preset there's no percent, so only the load floor applies, at 14.5 V (the
lowest preset's floor). Below it for 2 s goes to Critical and the countdown, as above. The countdown
is cancelled once the raw voltage is back 1 V above the floor. The events carry percent 0.

**Settings:**
- `LOWBATT_ACTION` = 0 gives warnings and events only, with no cutoff.
- The countdown length is `LOWBATT_COUNTDOWN_S`, 30 s by default, as in Snips.

### Non-emergency cutoffs and regen

- **Regen** is current below −0.5 A *(bench)*.
- A low-battery or commanded cutoff that comes during regen sets `CUTOFF_PENDING_REGEN`. It fires
  once current has been above −0.5 A for 200 ms. There's no time limit: cutting the switch during
  regen dumps the regenerated energy into D_TVS_OUT, and regen always ends when the motors stop.

### LM5060 fault

- **Detection:** PWR_PGOOD (IO0) stays high while PWR_CUTOFF is low, beyond the soft-start window
  (500 ms *(bench)*). That means the LM5060 has latched off on a V_DS fault.
- **Response:** set flag `HW_FAULT` and the cutoff reason, and send event `HW_FAULT`.

### Restore

- **Clearing:** `RESTORE` pulses PWR_CUTOFF high for 20 ms, then low. That clears both a firmware
  cutoff and an LM5060 latch.
- **Low battery after a restore:** the low-battery logic starts again from its debounce. So a pack
  that's still critical counts down again.

### Resets

A firmware cutoff stands through a reset of the board: only `RESTORE` or a power cycle of the
remote switch brings the load back, as *No automatic retry* requires.

- **Which resets:** everything but a power-on reset. That covers the watchdog, a panic, a brownout,
  `REBOOT`, RestartNode, and the USB reset when flashing. A power cycle of the remote switch powers
  the board off, so it clears the cutoff.
- **PWR_CUTOFF:** while the load is off, the firmware holds the IO1 pad high. A held pad keeps its
  level through a reset and the boot, instead of falling to the pull-down's level and turning the
  load on for the length of the boot.
- **The cutoff state:** kept in RTC memory, with a checksum: the cutoff and its reason, and a
  cutoff held for regen. At boot the board carries on from it, sending only `BOOT`; the status
  flags show the cutoff and its reason. A held cutoff starts waiting for regen to end again.
- **Overcurrent while resetting:** the ETM path isn't armed until early in the firmware's init,
  so through the reset and the boot only the LM5060 and the fuse protect the load. The INA237
  keeps its settings through the reset and latches ALERT, so an overcurrent in that window leaves
  ALERT low. The firmware arms the cutoff path before the flash load, then trips on an ALERT
  that's already low, before the INA237 init releases the latch.
- **Low battery:** the monitor starts again after a reset. A pack still low counts down again, but
  only if the load wasn't already off.

### Watchdog

The MWDT on TIMG1 resets the board 5 s after it was last fed. The firmware feeds it only while
each periodic task (the sampler every 20 ms; the serial and CAN publishers at least once a
second) has checked in within 3 s, so one stuck task resets the board, not just a stuck
scheduler. The overcurrent cutoff doesn't depend on any task: it is in hardware (ETM).

### Lit switch LED (IO12)

| Pattern | Meaning |
|---|---|
| Solid on | Normal (also unconfigured, so the switch never nags) |
| Slow blink, 1 Hz | Low battery warning |
| Fast blink, 4 Hz | Critical, countdown running |
| Double blink every 2 s | Load cut off (any reason) or LM5060 fault |

## Identity

- **Circuit ID:** read IO7 once at boot. High (no jumper) means circuit 1, low (jumper on) means
  circuit 2. Every message carries it:
  - `battery_id` in BatteryInfo;
  - `circuit_id` in CircuitStatus and the vendor messages;
  - the circuit field of every serial line.
- **DroneCAN node ID:** static, chosen so the two circuits never collide on a shared bus.
  - With `CAN_NODE_ID` = 0 (the default), it's 60 + circuit ID, so 61 or 62.
  - A droid with more than two boards sets `CAN_NODE_ID` explicitly (1–125).
  - Dynamic node ID allocation could come later, with Amidala as the allocator.
- **GetNodeInfo:**
  - name `com.punderworks.droidpowersense`;
  - hardware version 1.1;
  - software version and `vcs_commit` from the build's PunderWorks app descriptor (image offset
    0x120), the same one an updater matches the image by;
  - `unique_id` from the ESP32-C5 eFuse MAC.

## Status flags

A 16-bit field, the same on CAN and serial. It's the durable state: events are notifications, and a
host that misses one catches up from these flags.

| Bit | Flag | Meaning |
|---|---|---|
| 0 | `LOAD_ON` | PWR_PGOOD low and PWR_CUTOFF low |
| 1 | `CUTOFF` | PWR_CUTOFF asserted |
| 2 | `HW_FAULT` | LM5060 latched off |
| 3 | `REGEN` | Current below the regen threshold |
| 4 | `CUTOFF_PENDING_REGEN` | A non-emergency cutoff is waiting for regen to end |
| 5 | `LOW_BATT_WARNING` | |
| 6 | `LOW_BATT_CRITICAL` | Countdown running |
| 7 | `UNCONFIGURED` | `BATT_PRESET` = 0 |
| 8 | `SENSOR_FAULT` | INA237 not responding |
| 9 | `CAPACITY_LEARNED` | The reported capacity was learned this boot, not set in `BATT_CAPACITY_MAH` |
| 10–11 | — | Reserved, 0 |
| 12–15 | Cutoff reason | 0 none, 1 overcurrent, 2 low battery, 3 command, 4 LM5060 fault |

## Events

| Code | Name | Argument |
|---|---|---|
| 1 | `BOOT` | Reset reason |
| 2 | `OVERCURRENT_CUTOFF` | Peak current, A |
| 3 | `LOW_BATT_WARNING` | Percent |
| 4 | `LOW_BATT_CRITICAL` | Countdown, s |
| 5 | `LOW_BATT_RECOVERED` | Percent |
| 6 | `LOW_BATT_CUTOFF` | Percent |
| 7 | `COMMAND_CUTOFF` | 0 |
| 8 | `CUTOFF_HELD_REGEN` | Cause (cutoff reason code) |
| 9 | `HW_FAULT` | 0 |
| 10 | `RESTORED` | Previous cutoff reason |
| 11 | `PRESET_CHANGED` | New preset id |

## Parameters

Parameters are readable and writable over both DroneCAN `param.GetSet` and serial, under the same
names.

**Saving changes:** a change takes effect at once but is kept only after a save, following the
DroneCAN convention:
- DroneCAN: `param.ExecuteOpcode` SAVE;
- serial: `SAVE`;
- ERASE / `DEFAULTS` restores the defaults.

**Over DroneCAN:** `param.GetSet` finds a parameter by name, or by index when the name is empty
(the index is the table order below). An unknown one gets an empty response. A value of the wrong
type or out of range is ignored, and the response carries the unchanged value, so the client can
see that it didn't take.

**Taking effect:** at once, except `CAN_NODE_ID`, which applies at the next boot, and
`SERIAL_BAUD`, which applies after the reply to the `SET` that changed it has gone out.

**In flash:** a record, versioned and protected by a CRC-32, holding a save sequence number and
each parameter keyed by its index. A record from older firmware still loads: parameters it lacks
keep their defaults, and unknown indexes or out-of-range values are skipped.

- **Two slots:** the first two 4 KiB sectors of the `nvs` data partition (0x9000 and 0xA000 in
  espflash's default partition table). Each save goes to the slot not holding the newest record,
  and the board loads the newest valid one. Losing power mid-save leaves the previous record, so a
  board never falls back to the defaults because of a save cut short.
- **No valid record** (new board, erased flash, or both slots corrupt): the board starts on the
  defaults. It is then unconfigured, so it reports `UNCONFIGURED`.
- **ERASE** erases both slots.

| Name | Type | Default | Range | Meaning |
|---|---|---|---|---|
| `BATT_PRESET` | int | 0 | 0–5 | Battery preset id; 0 = unconfigured |
| `BATT_CAPACITY_MAH` | int | 0 | 0–100000 | Pack capacity; 0 = learn it each boot (voltage only until learned; LiFePO4: voltage only) |
| `OC_LIMIT_A` | real | 40 | 5–60 | Overcurrent cutoff *(bench)* |
| `LOWBATT_ACTION` | int | 1 | 0–1 | 0 = warn only, 1 = countdown then cutoff |
| `LOWBATT_COUNTDOWN_S` | int | 30 | 5–120 | Countdown before a low-battery cutoff |
| `CAN_NODE_ID` | int | 0 | 0–125 | 0 = 60 + circuit ID |
| `CAN_FAST_RATE_HZ` | int | 20 | 0–50 | CircuitStatus rate; 0 = off |
| `SERIAL_BAUD` | int | 115200 | 9600–1000000 | UART1 baud (115.2 kbps is good to 5 m; 1 Mbps to 1.5 m) |
| `SERIAL_RATE_HZ` | int | 5 | 0–50 | Serial `S` line rate; 0 = off |

## DroneCAN

1 Mbps, CAN 2.0B, 29-bit IDs. Terminate the bus with J7 on the two end boards only.

**Bit timing:** the PunderWorks standard, 1 Mbit/s sampling at 80 % (PunderCAN docs/design.md),
SJW 3. On the C5 that's the 80 MHz PLL ÷ 4 = 20 MHz quanta, 20 tq per bit (1 + 10 + 5 + 4). The
values live in `dps_core::dronecan::bit_timing`, host-tested for 1 Mbit/s and 80 %, and the firmware
checks them against esp-hal's limits at compile time. 80 % is the one sample point every
PunderWorks node can share: the ESP32-S3 and C3 TWAI reach it with 20 tq, and 87.5 % isn't usable
on them.

### Messages

| ID | Type | Rate | Content |
|---|---|---|---|
| 341 | `uavcan.protocol.NodeStatus` | 1 Hz | `health`: OK, WARNING on low battery, unconfigured or for 10 s after a failed firmware update, ERROR on cutoff, fault or sensor fault. `mode`: SOFTWARE_UPDATE during a firmware update, else OPERATIONAL. `vendor_specific_status_code` = status flags. |
| 1092 | `uavcan.equipment.power.BatteryInfo` | 1 Hz | See below |
| 1091 | `uavcan.equipment.power.CircuitStatus` | `CAN_FAST_RATE_HZ` | `circuit_id`, `voltage` = VOUT, `current`, `error_flags`: OVERCURRENT on an overcurrent cutoff, UNDERVOLTAGE while low battery is critical |
| 20600 | `punderworks.power.Event` | On event | See vendor types |
| 20601 | `punderworks.power.BoardStatus` | 1 Hz | See vendor types |

**Priorities:** Event high (8); BatteryInfo and CircuitStatus medium (16); NodeStatus and
BoardStatus low (24). Responses take their request's priority.

**Rates:** a change to `CAN_FAST_RATE_HZ` or `SERIAL_RATE_HZ` applies within a second. The board
samples every 20 ms, so rates above 50 Hz would only repeat readings.

**With no other node on the bus,** each frame is given up after 3 retransmissions, and the board
carries on; it doesn't wait for the bus.

**BatteryInfo fields:**
- `voltage` and `current`: measured.
- `temperature`: NaN. The board has no pack sensor; its own temperature is in BoardStatus.
- `average_power_10sec`: measured.
- `full_charge_capacity_wh`: the capacity times the preset's mid-curve pack voltage (halfway
  between full and empty, about the nominal voltage), or NaN with no capacity or preset. The
  capacity is the configured or learned one; `CAPACITY_LEARNED` says which.
- `remaining_capacity_wh`: that times the reported percent, else NaN.
- `hours_to_full_charge`: 0.
- `status_flags`: IN_USE while the load is on; OVERLOAD after an overcurrent cutoff.
- `state_of_health_pct`: 127 (unknown).
- `state_of_charge_pct`: the reported percent, or 127 when unconfigured.
- `state_of_charge_pct_stdev`: 5, a rough figure for the rest-voltage estimate.
- `battery_id`: circuit ID.
- `model_instance_id`: 0.
- `model_name`: the preset name.

### Services served

| ID | Type | Use |
|---|---|---|
| 1 | `uavcan.protocol.GetNodeInfo` | Identity (see *Identity*) |
| 10 | `uavcan.protocol.param.ExecuteOpcode` | SAVE, ERASE |
| 11 | `uavcan.protocol.param.GetSet` | Parameters by name or index, with default, min and max |
| 5 | `uavcan.protocol.RestartNode` | Reboot |
| 220 | `punderworks.power.Command` | Cutoff and restore |
| 221 | `punderworks.power.GetBatteryPreset` | Preset catalog |
| 40 | `uavcan.protocol.file.BeginFirmwareUpdate` | Firmware update over CAN ([firmware-update-over-can.md](firmware-update-over-can.md)) |

### Used as a client, and listened to

- During a firmware update, DPS calls `uavcan.protocol.file.GetInfo` (45) and `file.Read` (48) on
  the node that sent `BeginFirmwareUpdate` (or its `source_node_id`), at priority 24.
- DPS listens to other nodes' NodeStatus. After an update it confirms the new image only once it
  has heard the node that sent it (see the update doc).

### Vendor types

The source of truth for the `punderworks.*` types is
[PunderCAN](https://github.com/PunderWorks/PunderCAN)'s `dsdl/punderworks/`, and its
[`docs/ids.md`](https://github.com/PunderWorks/PunderCAN/blob/main/docs/ids.md) register assigns
every PunderWorks ID. The power family's block is messages 20600–20619 and services 218–223; take a
new ID from there, through a PunderCAN change. The four types below are frozen.

[`dsdl/punderworks/`](../dsdl/punderworks/) here is an exact copy, pinned to the PunderCAN commit in
[`dsdl/PUNDERCAN_COMMIT`](../dsdl/PUNDERCAN_COMMIT); CI fails if it differs. A type changes in
PunderCAN first; DPS then bumps the pin and copies the folder in one PR. Amidala generates its code
from PunderCAN, not from this copy.

The multi-frame transfer CRC is seeded with each type's data type signature, which is computed
from its DSDL text, so a receiver with a different definition drops every multi-frame transfer of
that type. `src/core/tests/dsdl_signatures.rs` recomputes the signatures from the `.uavcan` files
on every test run, so the firmware's constants can't drift from them.

| ID | Type | Signature | Frames |
|---|---|---|---|
| 20600 | `punderworks.power.Event` | `0x50A52C45A5503BD1` | 1 |
| 20601 | `punderworks.power.BoardStatus` | `0x1B0A60DB071677B7` | 1 |
| 220 | `punderworks.power.Command` | `0x53372AA63BFFA665` | 1 each way |
| 221 | `punderworks.power.GetBatteryPreset` | `0xEED447E0DF4DCAB3` | Request 1, response up to 6 |

In summary (the files have the comments):

```
# 20600.Event.uavcan
uint8 circuit_id
uint8 event            # Events table
uint16 argument

# 20601.BoardStatus.uavcan
uint8 circuit_id
uint16 status_flags    # Status flags table
uint8 preset_id
int8 board_temp_c      # INA237 die temperature
float16 vbat_adc       # IO6 battery voltage, valid with the load off

# 220.Command.uavcan
uint8 CUTOFF = 1
uint8 RESTORE = 2
uint8 command
---
uint8 RESULT_OK = 0
uint8 RESULT_PENDING_REGEN = 1   # Accepted; fires when regen ends
uint8 RESULT_REJECTED = 2        # Unknown command
uint8 result
uint16 status_flags

# 221.GetBatteryPreset.uavcan
uint8 index            # 0 .. count-1
---
uint8 index
uint8 count            # Number of presets, excluding 0 (unconfigured)
uint8 preset_id
uint8 CHEM_LIION = 1
uint8 CHEM_LIPO = 2
uint8 CHEM_LIFEPO4 = 3
uint8 chemistry
uint8 cells
float16 full_v
float16 empty_v
uint8[<=31] name       # Empty when index >= count
```

## Serial

UART1, 8N1, `SERIAL_BAUD` (115200 by default), through the J8 header. One line per message. The
board ends its lines with `\n`. A received line ends at `\r` or `\n`; the `\n` of a `\r\n` pair
is skipped. A received line longer than the buffer is dropped whole, through whichever line end
comes first.

- **Board to host:** `$DPS,<type>,<fields...>*HH`. HH is an NMEA-style checksum: the XOR of every
  byte between `$` and `*`, as two uppercase hex digits.
- **Host to board:** commands as plain words. A trailing `*HH` is optional. If one is present it must
  match, or the command is rejected with `ERR,<cmd>,CHECKSUM`.
- **Behind a WCB:** Amidala can reach a board through a WCB serial port (the WCB forwards its lines
  to Amidala, and Amidala sends commands as `;S<port>,<cmd>`). The WCB ends what it forwards with
  `\r` alone, which is why `\r` ends a line. Board N behind a WCB must be circuit N (IO7 jumper),
  and `SERIAL_BAUD` must match the WCB port's baud: Amidala can't change it.
- **Formats:** fields are comma-separated, and names never contain commas. Voltages are in mV,
  currents in mA, and flags in 4-digit hex.

### Board to host

| Line | When | Fields |
|---|---|---|
| `$DPS,S,<circuit>,<uptime_ms>,<vbat_mV>,<vout_mV>,<mA>,<soc\|->,<flags>` | `SERIAL_RATE_HZ` | Fast status |
| `$DPS,B,<circuit>,<preset_id>,<preset_name>,<soc\|->,<rest_mV>,<capacity_mAh>,<used_mAh>,<r_mOhm>,<board_C>` | 1 Hz | Battery detail |
| `$DPS,E,<circuit>,<uptime_ms>,<EVENT_NAME>,<argument>` | On event | Events table |
| `$DPS,P,<index>,<count>,<id>,<chemistry>,<cells>,<full_mV>,<empty_mV>,<name>` | `PRESETS` reply | One line per preset |
| `$DPS,PARAM,<name>,<value>,<default>,<min>,<max>` | `GET` / `PARAMS` reply | One line per parameter |
| `$DPS,INFO,<circuit>,<node_id>,<fw_version>,<hw_version>,<unique_id>` | `INFO` reply | `unique_id`: the GetNodeInfo unique ID, 32 hex digits |
| `$DPS,OK,<cmd>[,<detail>]` | After a command | `CUTOFF` may reply `OK,CUTOFF,PENDING_REGEN` |
| `$DPS,ERR,<cmd>,<reason>` | After a command | `UNKNOWN`, `BAD_VALUE`, `CHECKSUM`, `RANGE`, `FLASH` |

`chemistry` is `LIION`, `LIPO` or `LIFEPO4`.

- **Unconfigured:** the `B` line sends preset id `0` and name `-`.
- **`capacity_mAh`** is the capacity in use: `BATT_CAPACITY_MAH`, else the one learned this boot
  (with `CAPACITY_LEARNED` set), else 0.
- **`ERR` reasons:**
  - `UNKNOWN`: an unknown command or parameter name.
  - `BAD_VALUE`: missing or extra arguments, or a value that isn't a number of the parameter's
    type (a decimal for an integer parameter).
  - `RANGE`: outside the parameter's range.
  - `FLASH`: the flash write failed.
  - `CHECKSUM`: the trailing `*HH` doesn't match.

### Host to board

| Command | Effect |
|---|---|
| `INFO` | Identity |
| `PRESETS` | Lists the preset catalog: one `P` line each, then `OK,PRESETS` |
| `PARAMS` | Lists every parameter: one `PARAM` line each, then `OK,PARAMS` |
| `GET <name>` | One parameter |
| `SET <name> <value>` | Sets a parameter (effective now; `SAVE` to keep). Replies with its `PARAM` line. |
| `SAVE` | Saves parameters to flash |
| `DEFAULTS` | Restores default parameters and replies `OK,DEFAULTS` (then `SAVE` to keep them) |
| `CUTOFF` | Non-emergency cutoff |
| `RESTORE` | Clears a cutoff or LM5060 fault |
| `REBOOT` | Restarts the board |

Command words and parameter names are case-insensitive. A command with no reply listed answers
`OK,<cmd>` or `ERR,<cmd>,<reason>`.

## Configuration flow with Amidala

The same flow works over CAN and serial.

1. **Discover the boards.**
   - CAN: listen for NodeStatus, then call GetNodeInfo and keep nodes named
     `com.punderworks.droidpowersense`.
   - Serial: send `INFO`.
2. **Read the catalog.**
   - CAN: call GetBatteryPreset with index 0, 1, … up to `count`.
   - Serial: send `PRESETS`.
3. **Show the user** each board, by circuit ID, with its current `BATT_PRESET` and capacity, and the
   catalog to choose from.
4. **Write the choice:** set `BATT_PRESET` (and `BATT_CAPACITY_MAH` if given), then save. DPS sends
   `PRESET_CHANGED`.
5. **Confirm** from the preset in BatteryInfo `model_name` and BoardStatus `preset_id`, or the serial
   `B` line. Amidala shows it from then on and warns if a board reports `UNCONFIGURED`.

## What Amidala needs

- **CAN path (V2 and V2 Lite):** a TWAI driver on GPIO48 (TX) / GPIO38 (RX), plus a DroneCAN node
  with its own static node ID. The node needs to:
  - send NodeStatus;
  - receive BatteryInfo, CircuitStatus and the vendor messages;
  - be a client of GetNodeInfo, GetSet, ExecuteOpcode, Command and GetBatteryPreset.
- **Serial path (V1, or V2 without CAN):** a parser for the lines above on one of its UARTs, at the
  board's `SERIAL_BAUD`.
- **Web UI:** a power page showing each circuit's voltage, current, percent, flags and events. It
  also needs preset selection, capacity entry and a restore button. Show a capacity with
  `CAPACITY_LEARNED` set as learned ("about 9.6 Ah (learned)").
- **Response to events:**
  - `LOW_BATT_CRITICAL`: stop the drive and park the dome before the countdown ends.
  - `OVERCURRENT_CUTOFF` and `HW_FAULT`: surface them to the user.
