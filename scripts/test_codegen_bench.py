"""Assembly metrics that can be checked independently of the host toolchain."""

import unittest

from codegen_bench import metrics


class CodegenMetrics(unittest.TestCase):
    def test_arm_frames_accept_gcc_and_clang_immediates(self):
        for prefix in ("", "#"):
            source = f"""
_pressure:
        stp x29, x30, [sp, {prefix}-96]!
        sub sp, sp, {prefix}16
        ldr x8, [sp, {prefix}8]
        ret
        .cfi_endproc
_branch:
        sub sp, sp, #32
"""
            with self.subTest(prefix=prefix):
                self.assertEqual(metrics(source, "pressure"), (4, 2, 112))

    def test_x86_subtraction_only_counts_stack_adjustments(self):
        source = """
kernel:
        pushq %rbp
        subq $64, %rsp
        subq $11, %rax
        popq %rbp
        ret
        .size kernel, .-kernel
"""
        self.assertEqual(metrics(source), (5, 2, 72))


if __name__ == "__main__":
    unittest.main()
