#!/usr/bin/env python3
"""Tests for changelog.py: python3 -m unittest discover -s scripts -p 'test_changelog.py'"""

import os
import sys
import unittest

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import changelog  # noqa: E402

GOOD = """# Changelog

Intro text.

## [2.0.0](https://github.com/PunderWorks/DroidPowerSense/releases/tag/v2.0.0) - 2026-12-19

### Added
- Sequences.

```
## not a heading, it's in a code block
```

## 1.4.1 - 2026-09-19

### Fixed
- A thing.
"""


class ParseTest(unittest.TestCase):
    def test_reads_entries_in_order(self):
        entries = changelog.parse(GOOD)
        self.assertEqual([e.version for e in entries], ["2.0.0", "1.4.1"])
        self.assertEqual(entries[0].date, "2026-12-19")
        self.assertEqual(entries[1].date, "2026-09-19")

    def test_heading_in_code_fence_stays_in_the_body(self):
        body = changelog.notes(GOOD, "2.0.0")
        self.assertIn("## not a heading", body)
        self.assertTrue(body.startswith("### Added"))
        self.assertTrue(body.endswith("```"))

    def test_notes_accepts_a_tag(self):
        self.assertEqual(changelog.notes(GOOD, "v1.4.1"), "### Fixed\n- A thing.")

    def test_notes_for_a_missing_version_is_none(self):
        self.assertIsNone(changelog.notes(GOOD, "9.9.9"))

    def test_crlf(self):
        self.assertEqual(changelog.notes(GOOD.replace("\n", "\r\n"), "1.4.1"),
                         "### Fixed\n- A thing.")

    def test_a_stray_level_two_heading_is_an_error(self):
        with self.assertRaises(ValueError):
            changelog.parse("## [1.0.0] - 2026-01-01\n\nx\n\n## Notes\n")


class ProblemsTest(unittest.TestCase):
    def test_good_changelog_passes(self):
        self.assertEqual(changelog.problems(GOOD, "2.0.0"), [])

    def test_missing_entry_for_the_version(self):
        found = changelog.problems(GOOD, "2.0.1")
        self.assertEqual(len(found), 1)
        self.assertIn("no entry for 2.0.1", found[0])

    def test_entry_needs_a_date(self):
        text = "## [1.1.0](link)\n\n- x\n\n## 1.0.0 - 2026-01-01\n\n- y\n"
        found = changelog.problems(text, "1.1.0")
        self.assertEqual(len(found), 1)
        self.assertIn("needs a date", found[0])

    def test_bad_date(self):
        text = "## 1.1.0 - December 19\n\n- x\n"
        self.assertIn("needs a date", changelog.problems(text, "1.1.0")[0])

    def test_empty_entry(self):
        text = "## 1.1.0 - 2026-12-19\n\n## 1.0.0 - 2026-01-01\n\n- y\n"
        self.assertIn("has no notes", changelog.problems(text, "1.1.0")[0])

    def test_entries_newest_first(self):
        text = "## 1.0.0 - 2026-01-01\n\n- y\n\n## 1.1.0 - 2026-12-19\n\n- x\n"
        self.assertIn("newest first", changelog.problems(text, "1.1.0")[0])

    def test_duplicate_version(self):
        text = "## 1.1.0 - 2026-12-19\n\n- x\n\n## 1.1.0 - 2026-12-18\n\n- y\n"
        found = changelog.problems(text, "1.1.0")
        self.assertTrue(any("appears twice" in p for p in found))

    def test_unreleased_section_is_refused(self):
        for heading in ("## Unreleased", "## [Unreleased]", "## unreleased - 2026-12-19"):
            text = heading + "\n\n- x\n\n## 1.1.0 - 2026-12-19\n\n- y\n"
            found = changelog.problems(text, "1.1.0")
            self.assertEqual(len(found), 1, heading)
            self.assertIn("no 'Unreleased' section", found[0])

    def test_empty_unreleased_is_refused_too(self):
        found = changelog.problems("## Unreleased\n\n## 1.1.0 - 2026-12-19\n\n- x\n", "1.1.0")
        self.assertIn("no 'Unreleased' section", found[0])

    def test_unreleased_inside_a_code_fence_is_just_text(self):
        text = "## 1.1.0 - 2026-12-19\n\n```\n## Unreleased\n```\n"
        self.assertEqual(changelog.problems(text, "1.1.0"), [])

    def test_a_wrapped_list_item_is_refused(self):
        # v0.1.0's notes went out wrapped at 100 columns, and the release page broke each
        # bullet mid-sentence.
        text = "## 1.1.0 - 2026-12-19\n\n### Added\n- A long item that goes\n  on to a second line.\n"
        found = changelog.problems(text, "1.1.0")
        self.assertEqual(len(found), 1)
        self.assertIn("line 5: continues the line above", found[0])

    def test_a_wrapped_paragraph_is_refused(self):
        text = "## 1.1.0 - 2026-12-19\n\nThe first\nrelease.\n"
        self.assertEqual(changelog.wrapped_lines(text), [4])

    def test_lists_headings_tables_and_fences_are_not_wrapping(self):
        text = ("## 1.1.0 - 2026-12-19\n"
                "Intro under the heading.\n"
                "### Added\n- one\n- two\n  - nested\n1. first\n2) second\n"
                "| a | b |\n|---|---|\n> quote\n"
                "```\nline one\nline two\n```\n")
        self.assertEqual(changelog.wrapped_lines(text), [])

    def test_the_intro_above_the_entries_may_wrap(self):
        text = "# Changelog\n\nAn intro\nwrapped by hand.\n\n## 1.1.0 - 2026-12-19\n\n- x\n"
        self.assertEqual(changelog.problems(text, "1.1.0"), [])

    def test_malformed_heading_is_reported_not_raised(self):
        found = changelog.problems("## Notes\n", "1.0.0")
        self.assertEqual(len(found), 1)
        self.assertIn("isn't a release heading", found[0])


class RepoChangelogTest(unittest.TestCase):
    """The real CHANGELOG.md passes the check CI runs."""

    def test_repo_changelog_has_an_entry_for_the_firmware_version(self):
        version = changelog.firmware_version()
        self.assertEqual(changelog.problems(changelog.read(), version), [])


class MainTest(unittest.TestCase):
    def test_release_flag_appends_the_installing_section(self):
        import io
        from contextlib import redirect_stdout
        out = io.StringIO()
        with redirect_stdout(out):
            code = changelog.main(["notes", "--release"])
        self.assertEqual(code, 0)
        version = changelog.firmware_version()
        self.assertTrue(out.getvalue().rstrip().endswith(changelog.release_footer(version)))

    def test_release_footer_names_that_versions_image(self):
        footer = changelog.release_footer("1.2.3")
        self.assertTrue(footer.startswith("### Installing"))
        self.assertIn("`dps-1.2.3-firmware.bin`", footer)

    def test_notes_takes_a_tag_on_the_command_line(self):
        import io
        from contextlib import redirect_stdout
        out = io.StringIO()
        with redirect_stdout(out):
            code = changelog.main(["notes", "v0.1.0", "--release"])
        self.assertEqual(code, 0)
        self.assertIn("`dps-0.1.0-firmware.bin`", out.getvalue())

    def test_notes_for_a_missing_version_fails(self):
        import io
        from contextlib import redirect_stderr
        with redirect_stderr(io.StringIO()):
            self.assertEqual(changelog.main(["notes", "9.9.9"]), 1)


class FirmwareVersionTest(unittest.TestCase):
    def test_reads_src_firmware_cargo_toml(self):
        import tempfile
        with tempfile.TemporaryDirectory() as root:
            os.makedirs(os.path.join(root, "src", "firmware"))
            with open(os.path.join(root, "src", "firmware", "Cargo.toml"), "w") as f:
                f.write('[package]\nname = "dps-firmware"\nversion = "1.2.3"\n\n'
                        '[dependencies]\nfoo = { version = "9.9.9" }\n')
            self.assertEqual(changelog.firmware_version(root), "1.2.3")

    def test_unknown_command(self):
        import io
        from contextlib import redirect_stderr
        with redirect_stderr(io.StringIO()):
            self.assertEqual(changelog.main(["frobnicate"]), 2)


if __name__ == "__main__":
    unittest.main()
