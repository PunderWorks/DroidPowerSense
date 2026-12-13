// flasher.js: Web Serial flashing for the DroidPowerSense firmware installer.
//
// Writes what `cargo flash` writes, from manifest.json (made by
// scripts/installer_manifest.py), with esptool-js (vendored, see
// vendor/README.md): the bootloader, partition table and app at their own
// offsets, and otadata erased so the board starts the app just written. Not one
// merged image from 0x0: that would also overwrite NVS, and with it the board's
// saved parameters (battery preset, limits).
//
// Adapted from the Snips installer (SnipsControllers installer/flasher.js), for
// esptool-js 0.7, the first with production ESP32-C5 support.

'use strict';

// Resolved against this script's own URL, so it works under the Pages subpath.
const _VENDOR_BASE = (() => {
  try {
    const src = document.currentScript && document.currentScript.src;
    if (src) return new URL('vendor/', src).href;
  } catch (_) { /* fall through */ }
  return './vendor/';
})();
const ESPTOOL_SRC = _VENDOR_BASE + 'esptool-js/esptool-js-0.7.1.bundle.js';
const CRYPTOJS_SRC = _VENDOR_BASE + 'crypto-js/crypto-js-4.2.0.min.js';

function loadScript(src) {
  return new Promise((resolve, reject) => {
    if (document.querySelector(`script[src="${src}"]`)) { resolve(); return; }
    const s = document.createElement('script');
    s.src = src;
    s.onload = resolve;
    s.onerror = () => reject(new Error(`Failed to load ${src}`));
    document.head.appendChild(s);
  });
}

// The flash size in MB from the flash chip's JEDEC ID, or null.
async function detectFlashSizeMB(loader) {
  try {
    const size = await loader.detectFlashSize();  // e.g. "4MB"
    const m = /^(\d+)MB$/.exec(size || '');
    if (m) return Number(m[1]);
  } catch (_) { /* unknown */ }
  return null;
}

const BOOT_HELP =
  'If it still won\'t connect: unplug the USB cable, hold the BOOT button on ' +
  'the ESP32-C5 module while you plug it back in, then try again.';

// port:      a SerialPort from navigator.serial.requestPort(), not yet open.
// manifest:  manifest.json.
// images:    one Uint8Array per manifest.parts entry, in the same order.
// callbacks: { onProgress(written, total), onLog(msg), onStatus(msg) }
// Throws on failure.
async function flashFirmware(port, manifest, images, { onProgress, onLog, onStatus }) {
  onStatus('Loading the flash tool…');
  try {
    await loadScript(CRYPTOJS_SRC);
  } catch (e) {
    throw new Error(`Could not load CryptoJS. Try a hard refresh.\n${e.message}`);
  }
  let ESPLoader, Transport;
  try {
    ({ ESPLoader, Transport } = await import(ESPTOOL_SRC));
  } catch (e) {
    throw new Error(`Could not load esptool-js. Try a hard refresh.\n${e.message}`);
  }

  const terminal = {
    clean: () => {},
    writeLine: (msg) => { if (msg && msg.trim()) onLog(`[esptool] ${msg.trim()}`); },
    write: (msg) => { if (msg && msg.trim()) onLog(`[esptool] ${msg.trim()}`); },
  };
  const transport = new Transport(port, false);
  const loader = new ESPLoader({
    transport,
    baudrate: 460800,
    romBaudrate: 115200,
    terminal,
  });
  const disconnect = async () => { try { await transport.disconnect(); } catch (_) {} };

  // The C5's USB Serial/JTAG port lets esptool-js reset the chip into its
  // ROM bootloader itself.
  onStatus('Connecting to the board…');
  let chip;
  try {
    chip = await loader.main();
  } catch (e) {
    await disconnect();
    throw new Error(
      `Could not connect to the board: ${e.message}\n\n` +
      'Close anything else using it (a serial monitor, espflash, another ' +
      'installer tab).\n' + BOOT_HELP);
  }
  onLog(`Chip: ${chip}`);

  const chipName = (loader.chip && loader.chip.CHIP_NAME) || String(chip || '');
  if (!/ESP32[-_]?C5/i.test(chipName)) {
    await disconnect();
    throw new Error(`This is a "${chipName}", not a DroidPowerSense (ESP32-C5). Nothing was written.`);
  }

  const flashMB = await detectFlashSizeMB(loader);
  if (flashMB !== manifest.flashSizeMB) {
    await disconnect();
    throw new Error(
      flashMB
        ? `This board has ${flashMB} MB of flash, but DroidPowerSense firmware is built for ` +
          `${manifest.flashSizeMB} MB. Nothing was written.`
        : 'Could not read the flash size, so nothing was written. Try again.');
  }
  onLog(`Flash: ${flashMB} MB`);

  // Progress by uncompressed bytes. esptool-js reports each file's progress in
  // compressed bytes, so scale its fraction by the file's real size.
  const total = images.reduce((sum, img) => sum + img.length, 0);
  const before = [];
  images.reduce((sum, img) => { before.push(sum); return sum + img.length; }, 0);
  const fileArray = manifest.parts.map((part, i) => {
    const what = part.erase ? 'erase' : `${Math.round(images[i].length / 1024)} KB`;
    onLog(`${part.name}: ${what} at 0x${part.offset.toString(16)}`);
    return { data: images[i], address: part.offset };
  });

  onStatus('Installing…');
  onLog('Do not unplug the board until it finishes.');
  const write = () => loader.writeFlash({
    fileArray,
    flashMode: 'keep',
    flashFreq: 'keep',
    flashSize: 'keep',
    eraseAll: false,
    compress: true,
    reportProgress: (i, written, fileTotal) => onProgress(
      before[i] + (fileTotal > 0 ? images[i].length * (written / fileTotal) : 0), total),
    calculateMD5Hash: (img) => CryptoJS.MD5(CryptoJS.lib.WordArray.create(img)).toString(),
  });
  onProgress(0, total);
  try {
    await write();
  } catch (e1) {
    onLog(`Write failed (${e1.message || e1}), trying once more…`);
    onProgress(0, total);
    try {
      await write();
    } catch (e2) {
      await disconnect();
      throw new Error(`Install failed: ${e2.message}\n\n${BOOT_HELP}`);
    }
  }

  onStatus('Restarting…');
  onProgress(total, total);
  try { await loader.after('hard_reset'); } catch (_) {}
  await disconnect();
  onLog('Done. The board is restarting.');
}
