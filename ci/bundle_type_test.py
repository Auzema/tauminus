# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import tempfile
import unittest
from pathlib import Path

from bundle_type import main, mark

BINARY = b"MZ\x00head" + b"__TAURI_BUNDLE_TYPE_VAR_UNK" + b"\x00tail"


class MarkTest(unittest.TestCase):
    def test_each_installer_gets_the_marker_tauri_utils_matches(self):
        self.assertEqual(
            mark(BINARY, "msi"),
            b"MZ\x00head__TAURI_BUNDLE_TYPE_VAR_MSI\x00tail",
        )
        self.assertEqual(
            mark(BINARY, "nsis"),
            b"MZ\x00head__TAURI_BUNDLE_TYPE_VAR_NSS\x00tail",
        )

    def test_only_the_three_marker_bytes_change(self):
        marked = mark(BINARY, "msi")
        changed = [i for i, (a, b) in enumerate(zip(BINARY, marked)) if a != b]
        self.assertEqual(len(marked), len(BINARY))
        self.assertEqual(len(changed), 3)

    def test_refuses_a_binary_already_marked_or_without_a_marker(self):
        with self.assertRaisesRegex(ValueError, "found 0"):
            mark(mark(BINARY, "msi"), "nsis")
        with self.assertRaisesRegex(ValueError, "found 0"):
            mark(b"MZ no marker", "msi")

    def test_refuses_two_markers(self):
        with self.assertRaisesRegex(ValueError, "found 2"):
            mark(BINARY + BINARY, "msi")

    def test_refuses_an_unknown_installer(self):
        with self.assertRaisesRegex(ValueError, "unknown installer"):
            mark(BINARY, "appimage")

    def test_writes_the_marked_copy_and_leaves_the_source(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "app.exe"
            out = Path(directory) / "app-nsis.exe"
            source.write_bytes(BINARY)
            self.assertEqual(main(["bundle_type.py", str(source), "nsis", str(out)]), 0)
            self.assertEqual(out.read_bytes(), mark(BINARY, "nsis"))
            self.assertEqual(source.read_bytes(), BINARY)

    def test_fails_without_writing_on_a_bad_binary(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "app.exe"
            out = Path(directory) / "app-msi.exe"
            source.write_bytes(b"no marker")
            self.assertEqual(main(["bundle_type.py", str(source), "msi", str(out)]), 1)
            self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
