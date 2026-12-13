#!/usr/bin/env python3
"""Packages a firmware build for the web installer (installer/).

Writes the build's flash images and a manifest.json describing them into an
output folder, which the installer workflow (.github/workflows/installer.yml)
deploys next to the installer page.

The installer writes what `cargo flash` writes, and nothing else:
- the bootloader at 0x2000 (the ESP32-C5's offset), as espflash writes it: it
  sets the header's flash frequency and the trailing SHA-256, so the bytes come
  from espflash's merged image, not from bootloader/bootloader.bin;
- the partition table at 0x8000;
- otadata erased (all 0xFF), so the bootloader starts ota_0 even after an
  update over CAN selected ota_1 (the runner's --erase-parts otadata);
- the app in ota_0.

The images are written one by one, not as the merged image from 0x0: NVS at
0x9000 holds the parameter record (battery preset, limits), and a merged image
would wipe it. Every offset is checked against the merged image, so a change to
espflash's layout or the partition table fails here and not on a board.

Usage (from the repo root, where espflash.toml names the bootloader and table):
  installer_manifest.py --elf PATH --tag v0.1.0 --release-url URL --out DIR
  installer_manifest.py --none --out DIR   # no release published yet
"""

import argparse
import json
import os
import re
import struct
import subprocess
import sys
import tempfile

CHIP = "esp32c5"
BOOTLOADER_OFFSET = 0x2000
PARTITION_TABLE_OFFSET = 0x8000
PARTITION_TABLE_SIZE = 0xC00

ESP_IMAGE_MAGIC = 0xE9
# ESP image header byte 3, high nibble: the flash size the bootloader was
# built for (esptool's image format).
FLASH_SIZE_CODES_MB = {0: 1, 1: 2, 2: 4, 3: 8, 4: 16, 5: 32, 6: 64, 7: 128}

# ESP-IDF partition table entries: 32 bytes each.
PARTITION_MAGIC = b"\xaa\x50"
PARTITION_MD5_MAGIC = b"\xeb\xeb"
PARTITION_ENTRY = struct.Struct("<2sBBII16sI")
TYPE_APP, TYPE_DATA = 0x00, 0x01
SUBTYPE_OTA_0 = 0x10
SUBTYPE_OTADATA, SUBTYPE_NVS = 0x00, 0x02


class ManifestError(Exception):
    pass


def version_from_cargo_toml(text):
    """The [package] version from src/firmware/Cargo.toml."""
    package = re.search(r"^\[package\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    match = package and re.search(r'^version\s*=\s*"([^"]+)"', package.group(1), re.M)
    if not match:
        raise ManifestError("No [package] version in src/firmware/Cargo.toml")
    return match.group(1)


def check_tag(tag, version):
    """The release tag must name the version the firmware reports."""
    if tag not in (version, "v" + version):
        raise ManifestError(
            f"Release tag {tag} doesn't match dps-firmware {version}: "
            f"bump src/firmware/Cargo.toml or retag as v{version}"
        )


def flash_size_mb(bootloader):
    """The flash size in MB that a bootloader image's header declares."""
    if len(bootloader) < 4 or bootloader[0] != ESP_IMAGE_MAGIC:
        raise ManifestError("The bootloader is not an ESP image")
    code = bootloader[3] >> 4
    if code not in FLASH_SIZE_CODES_MB:
        raise ManifestError(f"Unknown flash size code {code} in the bootloader")
    return FLASH_SIZE_CODES_MB[code]


def parse_partition_table(data):
    """The entries of a binary ESP-IDF partition table, in table order."""
    entries = []
    for pos in range(0, len(data) - PARTITION_ENTRY.size + 1, PARTITION_ENTRY.size):
        chunk = data[pos:pos + PARTITION_ENTRY.size]
        if chunk[:2] in (b"\xff\xff", PARTITION_MD5_MAGIC):
            break
        magic, ptype, subtype, offset, size, label, _ = PARTITION_ENTRY.unpack(chunk)
        if magic != PARTITION_MAGIC:
            raise ManifestError(f"Bad partition table entry at byte {pos}")
        entries.append({
            "name": label.rstrip(b"\x00").decode("ascii"),
            "type": ptype,
            "subtype": subtype,
            "offset": offset,
            "size": size,
        })
    if not entries:
        raise ManifestError("The partition table is empty")
    return entries


def find_partition(table, ptype, subtype, what):
    found = [p for p in table if p["type"] == ptype and p["subtype"] == subtype]
    if len(found) != 1:
        raise ManifestError(f"Expected one {what} partition, found {len(found)}")
    return found[0]


def flash_parts(merged, app, bootloader_len):
    """(name, offset, bytes) for everything the installer writes, by offset.

    `merged` is espflash's merged image of the build (flash from 0x0), `app`
    its app image alone and `bootloader_len` the size of bootloader.bin.
    """
    if any(b != 0xFF for b in merged[:BOOTLOADER_OFFSET]):
        raise ManifestError("The merged image has data before the bootloader")
    bootloader = merged[BOOTLOADER_OFFSET:BOOTLOADER_OFFSET + bootloader_len]
    if not bootloader or bootloader[0] != ESP_IMAGE_MAGIC:
        raise ManifestError(f"No bootloader at {BOOTLOADER_OFFSET:#x} in the merged image")

    table_bytes = merged[PARTITION_TABLE_OFFSET:PARTITION_TABLE_OFFSET + PARTITION_TABLE_SIZE]
    table = parse_partition_table(table_bytes)
    otadata = find_partition(table, TYPE_DATA, SUBTYPE_OTADATA, "otadata")
    ota_0 = find_partition(table, TYPE_APP, SUBTYPE_OTA_0, "ota_0")
    nvs = find_partition(table, TYPE_DATA, SUBTYPE_NVS, "nvs")

    if merged[ota_0["offset"]:ota_0["offset"] + len(app)] != app:
        raise ManifestError("The app isn't at ota_0 in the merged image")
    if len(app) > ota_0["size"]:
        raise ManifestError("The app doesn't fit in ota_0")

    parts = [
        ("bootloader", BOOTLOADER_OFFSET, bytes(bootloader)),
        ("partitions", PARTITION_TABLE_OFFSET, bytes(table_bytes)),
        ("otadata", otadata["offset"], b"\xff" * otadata["size"]),
        ("firmware", ota_0["offset"], bytes(app)),
    ]
    parts.sort(key=lambda part: part[1])
    for (name, offset, data), (next_name, next_offset, _) in zip(parts, parts[1:]):
        if offset + len(data) > next_offset:
            raise ManifestError(f"{name} overlaps {next_name}")
    nvs_end = nvs["offset"] + nvs["size"]
    for name, offset, data in parts:
        if offset < nvs_end and nvs["offset"] < offset + len(data):
            raise ManifestError(f"{name} would overwrite nvs, and the saved parameters")
    return parts


def build_manifest(version, tag, commit, release_url, flash_mb, parts):
    """The manifest the installer page reads. Files are under `version`/.

    otadata has no file: the page writes `size` bytes of 0xFF (`erase`).
    """
    entries = []
    for name, offset, data in parts:
        entry = {"name": name, "offset": offset, "size": len(data)}
        if name == "otadata":
            entry["erase"] = True
        else:
            entry["file"] = f"{version}/{name}.bin"
        entries.append(entry)
    return {
        "available": True,
        "version": version,
        "tag": tag,
        "commit": commit,
        "releaseUrl": release_url,
        "chip": "ESP32-C5",
        "flashSizeMB": flash_mb,
        "parts": entries,
    }


def write_json(path, data):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2)
        f.write("\n")


def save_images(elf, workdir):
    """espflash's merged image and app image of `elf`, as bytes."""
    merged_path = os.path.join(workdir, "merged.bin")
    app_path = os.path.join(workdir, "app.bin")
    base = ["espflash", "save-image", "--chip", CHIP]
    subprocess.run(base + ["--merge", elf, merged_path], check=True)
    subprocess.run(base + [elf, app_path], check=True)
    with open(merged_path, "rb") as f:
        merged = f.read()
    with open(app_path, "rb") as f:
        app = f.read()
    return merged, app


def git_commit(root):
    result = subprocess.run(["git", "-C", root, "rev-parse", "--short=8", "HEAD"],
                            check=True, stdout=subprocess.PIPE)
    return result.stdout.decode().strip()


def package(args):
    root = args.root
    with open(os.path.join(root, "src", "firmware", "Cargo.toml"), encoding="utf-8") as f:
        version = version_from_cargo_toml(f.read())
    check_tag(args.tag, version)

    bootloader_len = os.path.getsize(os.path.join(root, "bootloader", "bootloader.bin"))
    with tempfile.TemporaryDirectory() as workdir:
        # espflash reads espflash.toml (the bootloader and table) from the cwd.
        cwd = os.getcwd()
        elf = os.path.abspath(args.elf)
        os.chdir(root)
        try:
            merged, app = save_images(elf, workdir)
        finally:
            os.chdir(cwd)
    parts = flash_parts(merged, app, bootloader_len)
    flash_mb = flash_size_mb(parts[0][2])

    out_dir = os.path.join(args.out, version)
    os.makedirs(out_dir, exist_ok=True)
    manifest = build_manifest(version, args.tag, git_commit(root), args.release_url,
                              flash_mb, parts)
    for (name, _, data), entry in zip(parts, manifest["parts"]):
        if "file" in entry:
            with open(os.path.join(args.out, entry["file"]), "wb") as f:
                f.write(data)
    write_json(os.path.join(args.out, "manifest.json"), manifest)
    for entry in manifest["parts"]:
        what = entry.get("file", "erase")
        print(f"{entry['offset']:#08x} {entry['name']}: {what} ({entry['size']} bytes)")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--out", required=True)
    parser.add_argument("--none", action="store_true",
                        help="no release yet: write an empty manifest")
    parser.add_argument("--root", default=".", help="the checkout the ELF was built from")
    parser.add_argument("--elf")
    parser.add_argument("--tag")
    parser.add_argument("--release-url", default="")
    args = parser.parse_args(argv)

    os.makedirs(args.out, exist_ok=True)
    if args.none:
        write_json(os.path.join(args.out, "manifest.json"), {"available": False})
        return 0
    if not args.elf or not args.tag:
        parser.error("--elf and --tag are required unless --none")
    try:
        package(args)
    except ManifestError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
