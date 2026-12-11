# DroneCAN vendor types

The PunderWorks data types DroidPowerSense uses on DroneCAN, alongside the standard ones from the
[DroneCAN DSDL repository](https://github.com/dronecan/DSDL). The protocol around them is in
[docs/firmware-design.md](../docs/firmware-design.md#dronecan).

**This folder is a copy. Never edit it here.** The source of truth is
[PunderCAN](https://github.com/PunderWorks/PunderCAN)'s `dsdl/punderworks/`. `punderworks/` here is
an exact copy of it at the commit in [`PUNDERCAN_COMMIT`](PUNDERCAN_COMMIT), and CI fails on any
difference. DroidPowerSense keeps a copy, not a submodule, so `cargo test` (which reads these files)
works from a plain clone.

| ID | Type | Use |
|---|---|---|
| 20600 | `punderworks.power.Event` | Something happened (low battery, cutoff, fault…) |
| 20601 | `punderworks.power.BoardStatus` | Status flags, preset, board temperature, ADC battery voltage, 1 Hz |
| 220 | `punderworks.power.Command` | Cut off or restore the load |
| 221 | `punderworks.power.GetBatteryPreset` | Read the battery preset catalog |

## Using them from C or C++

Generate code from PunderCAN's `dsdl/punderworks/`, not from this copy, with
[dronecan_dsdlc](https://github.com/dronecan/dronecan_dsdlc) and the standard `uavcan` namespace,
for example:

```
python dronecan_dsdlc.py -O generated path/to/DSDL/uavcan path/to/PunderCAN/dsdl/punderworks
```

## Changing a definition

1. Change it in PunderCAN, which assigns IDs in its `docs/ids.md` and checks every type's ID and
   signature in CI. The four types above are frozen.
2. Then, in one DroidPowerSense PR: set `PUNDERCAN_COMMIT` to the new PunderCAN commit, copy its
   `dsdl/punderworks/` over this one, and update the signature constants in
   `src/core/src/dronecan/types/`.

Any change to a field (not to comments or constants) changes the type's data type signature,
which seeds the multi-frame transfer CRC. Every node must update, or the receiver drops every
multi-frame transfer of that type. `cargo test` checks the firmware's signature constants against
these files and prints the new value when one changes.
