"""Tests for installer_manifest.py: python3 -m unittest discover -s scripts -p 'test_installer_manifest.py'"""

import json
import os
import tempfile
import unittest

import installer_manifest as im

# bootloader/partitions.csv.
TABLE = [
    ("nvs", im.TYPE_DATA, im.SUBTYPE_NVS, 0x9000, 0x4000),
    ("otadata", im.TYPE_DATA, im.SUBTYPE_OTADATA, 0xD000, 0x2000),
    ("phy_init", im.TYPE_DATA, 0x01, 0xF000, 0x1000),
    ("ota_0", im.TYPE_APP, im.SUBTYPE_OTA_0, 0x10000, 0x1F0000),
    ("ota_1", im.TYPE_APP, 0x11, 0x200000, 0x1F0000),
]


def table_bytes(rows):
    data = b"".join(
        im.PARTITION_ENTRY.pack(im.PARTITION_MAGIC, t, s, off, size,
                                name.encode().ljust(16, b"\x00"), 0)
        for name, t, s, off, size in rows)
    data += im.PARTITION_MD5_MAGIC + b"\xff" * 14 + b"\x5a" * 16
    return data.ljust(im.PARTITION_TABLE_SIZE, b"\xff")


BOOTLOADER = bytes([0xE9, 0x03, 0x02, 0x20]) + b"\x11" * 60
APP = bytes([0xE9, 0x05, 0x02, 0x20]) + b"\x22" * 124


def merged_image(rows=TABLE, bootloader=BOOTLOADER, app=APP, app_offset=0x10000):
    """A flash image laid out as espflash merges it."""
    image = bytearray(b"\xff" * (app_offset + len(app)))
    image[im.BOOTLOADER_OFFSET:im.BOOTLOADER_OFFSET + len(bootloader)] = bootloader
    table = table_bytes(rows)
    image[im.PARTITION_TABLE_OFFSET:im.PARTITION_TABLE_OFFSET + len(table)] = table
    image[app_offset:app_offset + len(app)] = app
    return bytes(image)


class VersionTest(unittest.TestCase):
    def test_reads_the_package_version(self):
        text = ('[package]\nname = "dps-firmware"\nversion = "1.2.3"\n\n'
                '[dependencies]\nlog = { version = "0.4" }\n')
        self.assertEqual("1.2.3", im.version_from_cargo_toml(text))

    def test_ignores_dependency_versions(self):
        text = '[package]\nname = "x"\n\n[dependencies.log]\nversion = "0.4"\n'
        with self.assertRaises(im.ManifestError):
            im.version_from_cargo_toml(text)

    def test_reads_the_real_file(self):
        path = os.path.join(os.path.dirname(__file__), "..", "src", "firmware", "Cargo.toml")
        with open(path, encoding="utf-8") as f:
            self.assertRegex(im.version_from_cargo_toml(f.read()), r"^\d+\.\d+\.\d+")


class TagTest(unittest.TestCase):
    def test_accepts_with_or_without_v(self):
        im.check_tag("v0.1.0", "0.1.0")
        im.check_tag("0.1.0", "0.1.0")

    def test_rejects_a_mismatch(self):
        with self.assertRaisesRegex(im.ManifestError, "doesn't match"):
            im.check_tag("v0.2.0", "0.1.0")


class FlashSizeTest(unittest.TestCase):
    def test_decodes_the_header(self):
        self.assertEqual(4, im.flash_size_mb(bytes([0xE9, 3, 2, 0x20])))
        self.assertEqual(4, im.flash_size_mb(bytes([0xE9, 3, 2, 0x2F])))
        self.assertEqual(8, im.flash_size_mb(bytes([0xE9, 3, 2, 0x30])))

    def test_rejects_a_non_image(self):
        with self.assertRaises(im.ManifestError):
            im.flash_size_mb(bytes([0x00, 3, 2, 0x20]))
        with self.assertRaises(im.ManifestError):
            im.flash_size_mb(b"\xe9")

    def test_rejects_an_unknown_size(self):
        with self.assertRaises(im.ManifestError):
            im.flash_size_mb(bytes([0xE9, 3, 2, 0xF0]))

    def test_the_committed_bootloader_is_4mb(self):
        path = os.path.join(os.path.dirname(__file__), "..", "bootloader", "bootloader.bin")
        with open(path, "rb") as f:
            self.assertEqual(4, im.flash_size_mb(f.read(4)))


class PartitionTableTest(unittest.TestCase):
    def test_parses_up_to_the_md5_entry(self):
        table = im.parse_partition_table(table_bytes(TABLE))
        self.assertEqual([row[0] for row in TABLE], [p["name"] for p in table])
        self.assertEqual({"name": "ota_0", "type": 0, "subtype": 0x10,
                          "offset": 0x10000, "size": 0x1F0000}, table[3])

    def test_rejects_garbage(self):
        with self.assertRaises(im.ManifestError):
            im.parse_partition_table(b"\x12\x34" + b"\x00" * 30)

    def test_rejects_an_empty_table(self):
        with self.assertRaises(im.ManifestError):
            im.parse_partition_table(b"\xff" * 64)


class FlashPartsTest(unittest.TestCase):
    def test_writes_what_cargo_flash_writes(self):
        parts = im.flash_parts(merged_image(), APP, len(BOOTLOADER))
        self.assertEqual(
            [("bootloader", 0x2000), ("partitions", 0x8000), ("otadata", 0xD000),
             ("firmware", 0x10000)],
            [(name, offset) for name, offset, _ in parts])
        self.assertEqual(BOOTLOADER, parts[0][2])
        self.assertEqual(im.PARTITION_TABLE_SIZE, len(parts[1][2]))
        self.assertEqual(b"\xff" * 0x2000, parts[2][2])
        self.assertEqual(APP, parts[3][2])

    def test_takes_the_bootloader_as_espflash_wrote_it(self):
        # espflash rewrites the header's flash frequency (and the digest).
        patched = bytes([0xE9, 0x03, 0x02, 0x2F]) + BOOTLOADER[4:]
        parts = im.flash_parts(merged_image(bootloader=patched), APP, len(patched))
        self.assertEqual(patched, parts[0][2])

    def test_nvs_is_left_alone(self):
        for name, offset, data in im.flash_parts(merged_image(), APP, len(BOOTLOADER)):
            self.assertFalse(offset < 0xD000 and 0x9000 < offset + len(data), name)

    def test_refuses_to_overwrite_nvs(self):
        rows = [("nvs", im.TYPE_DATA, im.SUBTYPE_NVS, 0xC000, 0x2000)] + TABLE[1:]
        with self.assertRaisesRegex(im.ManifestError, "overwrite nvs"):
            im.flash_parts(merged_image(rows), APP, len(BOOTLOADER))

    def test_follows_ota_0(self):
        rows = TABLE[:3] + [("ota_0", im.TYPE_APP, im.SUBTYPE_OTA_0, 0x20000, 0x1E0000)]
        parts = im.flash_parts(merged_image(rows, app_offset=0x20000), APP, len(BOOTLOADER))
        self.assertEqual(("firmware", 0x20000), parts[-1][:2])

    def test_rejects_an_app_elsewhere(self):
        with self.assertRaisesRegex(im.ManifestError, "isn't at ota_0"):
            im.flash_parts(merged_image(app_offset=0x11000), APP, len(BOOTLOADER))

    def test_rejects_a_bootloader_at_0(self):
        image = bytearray(merged_image())
        image[0] = 0xE9
        with self.assertRaisesRegex(im.ManifestError, "before the bootloader"):
            im.flash_parts(bytes(image), APP, len(BOOTLOADER))

    def test_rejects_a_missing_bootloader(self):
        image = merged_image(bootloader=b"\x00" * 64)
        with self.assertRaisesRegex(im.ManifestError, "No bootloader"):
            im.flash_parts(image, APP, 64)

    def test_needs_otadata(self):
        rows = [r for r in TABLE if r[0] != "otadata"]
        with self.assertRaisesRegex(im.ManifestError, "otadata"):
            im.flash_parts(merged_image(rows), APP, len(BOOTLOADER))


class ManifestTest(unittest.TestCase):
    def test_lists_versioned_files_and_the_erase(self):
        parts = im.flash_parts(merged_image(), APP, len(BOOTLOADER))
        manifest = im.build_manifest("0.1.0", "v0.1.0", "abcd1234", "https://r", 4, parts)
        self.assertTrue(manifest["available"])
        self.assertEqual("ESP32-C5", manifest["chip"])
        self.assertEqual(4, manifest["flashSizeMB"])
        self.assertEqual({"name": "otadata", "offset": 0xD000, "size": 0x2000, "erase": True},
                         manifest["parts"][2])
        self.assertEqual({"name": "firmware", "offset": 0x10000, "size": len(APP),
                          "file": "0.1.0/firmware.bin"},
                         manifest["parts"][3])

    def test_none_writes_an_empty_manifest(self):
        with tempfile.TemporaryDirectory() as out:
            self.assertEqual(0, im.main(["--none", "--out", out]))
            with open(os.path.join(out, "manifest.json")) as f:
                self.assertEqual({"available": False}, json.load(f))


if __name__ == "__main__":
    unittest.main()
