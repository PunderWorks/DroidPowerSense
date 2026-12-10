# DroneCAN vendor types

The PunderWorks data types DroidPowerSense uses on DroneCAN, alongside the standard ones from the
[DroneCAN DSDL repository](https://github.com/dronecan/DSDL). The protocol around them is in
[docs/firmware-design.md](../docs/firmware-design.md#dronecan).

| ID | Type | Use |
|---|---|---|
| 20600 | `punderworks.power.Event` | Something happened (low battery, cutoff, fault…) |
| 20601 | `punderworks.power.BoardStatus` | Status flags, preset, board temperature, ADC battery voltage, 1 Hz |
| 220 | `punderworks.power.Command` | Cut off or restore the load |
| 221 | `punderworks.power.GetBatteryPreset` | Read the battery preset catalog |

## Using them from C or C++

Generate code with [dronecan_dsdlc](https://github.com/dronecan/dronecan_dsdlc), passing this
directory's `punderworks` namespace with the standard `uavcan` one, for example:

```
python dronecan_dsdlc.py -O generated path/to/DSDL/uavcan path/to/DroidPowerSense/dsdl/punderworks
```

## Changing a definition

Any change to a field (not to comments or constants) changes the type's data type signature,
which seeds the multi-frame transfer CRC. Both sides must regenerate, or the receiver drops every
multi-frame transfer of that type. `cargo test` checks the firmware's signature constants against
these files and prints the new value when one changes.
