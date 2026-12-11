# Parts to buy for a DroidPowerSense board

The board arrives with its small surface-mount parts fitted. You buy and solder the connectors,
headers and sockets yourself, and plug in the ESP32 module. All of them are through-hole except the
module, which plugs into its sockets.

## Parts list

| Qty | Part | Fits | Where to buy |
|---|---|---|---|
| 1 + 1 | Amass XT60PW PCB-mount connectors, right-angle: one male (XT60PW-M), one female (XT60PW-F) | J1 BAT IN (male), J2 LOAD OUT (female) | [Amazon](https://www.amazon.com/dp/B09XTN9N9S), or DigiKey 4786-XT60PW-M-ND and 4786-XT60PW-F-ND |
| 3 | JST XH 3-pin through-hole header, vertical (B3B-XH-A) | J5 CAN IN, J6 CAN OUT, J8 UART | Mouser 306-B3BXHALFSNP |
| 1 | JST XH 4-pin through-hole header, vertical (B4B-XH-A) | J3 REMOTE SW | Mouser 306-B4BXHALFSN |
| 2 | 1x9 female header socket, 2.54 mm (Sullins PPPC091LFBN-RC) | The ESP32 module's two sockets | DigiKey S7042-ND |
| 1 | Waveshare ESP32-C5-Zero, with or without pin headers (see below) | Plugs into the two sockets | [Waveshare](https://www.waveshare.com/esp32-c5-zero.htm) |
| 2 | 2-pin header, 2.54 mm ("Dupont") | J4 CIRCUIT ID, J7 TERM | Mouser 710-61300211121 |
| 1 | 3-pin header, 2.54 mm ("Dupont") | J9 UART V | Mouser 710-61300311121 |
| 0–3 | 2.54 mm jumper shunt | J4, J7, J9, as set out below | Mouser 710-60900213421 |

Any equivalent JST XH, 2.54 mm header or jumper shunt works. The XT60s must be the PCB-mount
right-angle type (XT60PW), not the cable type.

**The module:** the ESP32-C5-Zero comes with or without pin headers. The one with headers
(ESP32-C5-Zero-M) plugs straight in. If you get it without, hand-solder two 1x9 2.54 mm male
headers to it, pins down, before plugging it in.

**The sockets:** buy the Sullins part, or one of the same height: the board's layout allows for the
module's height on it.

## Which jumpers you need

| Jumper | Fit a shunt when |
|---|---|
| J4 CIRCUIT ID | This board is on circuit 2. Leave it off for circuit 1. |
| J7 TERM | This board is at one of the two ends of the CAN bus. Leave it off on boards in the middle, and if you don't use CAN. |
| J9 UART V | You use the serial port: `3V3`-`UART` for a 3.3 V device, `UART`-`5V` for a 5 V device. Not needed without serial. |

## Also needed to install it

- **A fused battery lead (required):** an XT60 lead with an in-line blade fuse, 30 A (40 A at
  most), between the battery and BAT IN.
- **Cables:** a JST XH lead for the remote switch (22 AWG or heavier), plus JST XH leads for CAN
  or serial if you use them.
- **Mounting:** four M3 screws and standoffs. A printable 10 mm standoff is in [`standoff/`](../standoff/).
- **Heatsink (only for continuous loads above about 15 A):** a small stick-on heatsink with an
  electrically insulating thermal pad, on the marked area on the back.

See [Before you power it up](../README.md#before-you-power-it-up) and
[Wiring the remote switch](../README.md#wiring-the-remote-switch-j3) in the README.
