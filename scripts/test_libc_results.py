"""Exercise the QEMU libc-test checks without a toolchain or a guest."""

import tempfile
import unittest
from pathlib import Path

from linux_arm64_libc_test import compare_results, read_results


class LibcResults(unittest.TestCase):
    def read(self, *lines, expected=("a",)):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp, "console")
            log.write_text("\r\n".join(lines))
            return read_results(log, expected)

    def test_complete_run(self):
        self.assertEqual(self.read(
            "RUN /tests/a", "RESULT 0 /tests/a",
            "RUN /tests/b", "diagnostic", "RESULT 1 /tests/b",
            "[    1.28] reboot: Power down", expected=("a", "b"),
        ), {"b": ("1", ["diagnostic"])})

    def test_incomplete_or_ambiguous_run(self):
        start = "RUN /tests/a"
        end = "RESULT 0 /tests/a"
        shutdown = "reboot: Power down"
        for lines in [
            (start, end), (start, shutdown), (shutdown, start, end),
            (start, start, end, shutdown), (start, end, end, shutdown),
            (start, end, start, end, shutdown), (end, shutdown),
            (start, "RESULT 0 /tests/b", shutdown),
            ("RUN /tests/b", end, shutdown),
        ]:
            with self.subTest(lines=lines), self.assertRaises(SystemExit):
                self.read(*lines)

    def test_only_matching_musl_strptime_diagnostics_are_expected(self):
        for name in ("functional-strptime", "functional-strptime-static"):
            messages = [
                '/tmp/src/functional/strptime.c:23: "%F": failed to parse "1856-07-10"',
                '/tmp/src/functional/strptime.c:23: "%s": failed to parse "683078400"',
                '/tmp/src/functional/strptime.c:47: "%z": failed to parse "+0200"',
                '/tmp/src/functional/strptime.c:47: "%z": failed to parse "-0530"',
                '/tmp/src/functional/strptime.c:47: "%z": failed to parse "-06"',
                f"FAIL /tests/{name} [status 1]",
            ]
            known = {name: ("1", messages)}
            compare_results(known, known)
            for a, b in [(known, {}), ({}, known)]:
                with self.assertRaises(SystemExit):
                    compare_results(a, b)
            for failure in [
                {"other": ("1", messages)}, {name: ("139", messages)},
                {name: ("1", ["timeout"])}, {name: ("1", messages[1:])},
                {name: ("1", ["extra", *messages])},
                {name: ("1", [messages[0] + " changed", *messages[1:]])},
            ]:
                with self.subTest(failure=failure), self.assertRaises(SystemExit):
                    compare_results(failure, failure)


if __name__ == "__main__":
    unittest.main()
