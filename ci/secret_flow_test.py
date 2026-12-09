# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import unittest
import xml.etree.ElementTree as ET

from secret_flow import (
    DIAGNOSTICS, DIAGNOSTICS_FILE, EPIC, EPIC_FILE, NATIVE, missing_browser, missing_native,
)


class ReceiverResultsTest(unittest.TestCase):
    def setUp(self):
        self.native = [f"test {case} ... ok" for case in NATIVE]
        self.suite = ET.Element("testsuite")
        self.diagnostics = ET.SubElement(
            self.suite, "testcase", name=DIAGNOSTICS, classname=DIAGNOSTICS_FILE
        )

    def test_all_named_receivers_pass(self):
        self.assertEqual(missing_native(self.native), [])
        skipped = f"test {NATIVE[0]} ... ignored, needs a private display"
        self.assertEqual(missing_native([skipped, *self.native]), [])
        self.assertEqual(missing_browser(self.suite), [])

    def test_epic_requires_its_own_passing_playwright_case(self):
        self.assertEqual(missing_browser(self.suite, EPIC, EPIC_FILE), [EPIC])
        case = ET.SubElement(self.suite, "testcase", name=EPIC, classname=EPIC_FILE)
        self.assertEqual(missing_browser(self.suite, EPIC, EPIC_FILE), [])
        ET.SubElement(case, "skipped")
        self.assertEqual(missing_browser(self.suite, EPIC, EPIC_FILE), [EPIC])

    def test_missing_ignored_failed_or_similarly_named_native_case(self):
        first = f"test {NATIVE[0]} ... ok"
        for result in (
            [],
            [first, first],
            [f"test {NATIVE[0]} ... FAILED", first],
            [first, f"test {NATIVE[0]} ... FAILED"],
            [f"test {NATIVE[0]} ... ignored"],
            [f"test {NATIVE[0]} ... FAILED"],
            [f"test {NATIVE[0]}_other ... ok"],
        ):
            with self.subTest(result=result):
                self.assertEqual(missing_native(result + self.native[1:]), [NATIVE[0]])

    def test_expected_failure_annotation_invalidates_only_the_annotated_browser_case(self):
        case = ET.SubElement(self.suite, "testcase", name=EPIC, classname=EPIC_FILE)
        properties = ET.SubElement(case, "properties")
        ET.SubElement(properties, "property", name="tag", value="fail")
        annotation = ET.SubElement(properties, "property", name="fail")
        self.assertEqual(missing_browser(self.suite, EPIC, EPIC_FILE), [EPIC])
        self.assertEqual(missing_browser(self.suite), [])
        properties.remove(annotation)
        self.assertEqual(missing_browser(self.suite, EPIC, EPIC_FILE), [])

    def test_missing_duplicate_failed_errored_or_skipped_browser_case(self):
        for child in ("failure", "error", "skipped"):
            with self.subTest(child=child):
                node = ET.SubElement(self.diagnostics, child)
                self.assertEqual(missing_browser(self.suite), [DIAGNOSTICS])
                self.diagnostics.remove(node)
        self.suite.remove(self.diagnostics)
        self.assertEqual(missing_browser(self.suite), [DIAGNOSTICS])
        ET.SubElement(self.suite, "testcase", name=DIAGNOSTICS, classname="unrelated.test.ts")
        self.assertEqual(missing_browser(self.suite), [DIAGNOSTICS])
        for _ in range(2):
            ET.SubElement(self.suite, "testcase", name=DIAGNOSTICS, classname=DIAGNOSTICS_FILE)
        self.assertEqual(missing_browser(self.suite), [DIAGNOSTICS])


if __name__ == "__main__":
    unittest.main()
