"""Exercise the QEMU libc-test checks without a toolchain or a guest."""

import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from linux_arm64_libc_test import Build, compare_results, main, read_results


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

    def test_native_compiles_static_sources_through_the_normal_driver(self):
        args = SimpleNamespace(work=Path("work"), source=Path("libc-test"),
                               rnqcc="rnqcc", linkage="both")
        with patch.dict(os.environ, RNQCC_LINUX_CC="aarch64-linux"), \
                patch("linux_arm64_libc_test.run") as run:
            for opt in ("O0", "O2"):
                build = Build(args, Path("out"), native_opt=opt)
                self.assertEqual(build.linkage, "static")
                build.compile(build.common / "runtest.c")
                cmd, kwargs = run.call_args
                self.assertEqual(cmd[:6], ("rnqcc", "--native-elf", "--target",
                                           "aarch64-linux", "--internal-cpp", "-" + opt))
                self.assertNotIn("-fPIC", cmd)
                self.assertNotIn("RNQCC_LINUX_CC", kwargs["env"])
        self.assertEqual(args.linkage, "both")

    def test_native_reuses_clang_control_and_excludes_only_dynamic_cases(self):
        argv = ["libc-test", "work", "src", "--compare-native-elf",
                "--case", "functional/dlopen", "--case", "functional/tls_align",
                "--case", "math/isless"]
        with patch("sys.argv", argv), patch("builtins.print"), \
                patch("linux_arm64_libc_test.benchmark", return_value={}) as bench:
            main()
            normal, control, o0, o2 = bench.call_args_list
            self.assertEqual(normal.args[1], ["functional/dlopen", "functional/tls_align", "math/isless"])
            self.assertEqual(control.args[1], normal.args[1])
            self.assertEqual(control.kwargs, {"reference": True})
            for call, opt in [(o0, "O0"), (o2, "O2")]:
                self.assertEqual(call.args[1], ["functional/tls_align", "math/isless"])
                self.assertEqual(call.kwargs, {"native_opt": opt})

            bench.side_effect = [{}, {}, {}, {"math-isless-static": ("139", [])}]
            with self.assertRaisesRegex(SystemExit, "math-isless-static"):
                main()


if __name__ == "__main__":
    unittest.main()
