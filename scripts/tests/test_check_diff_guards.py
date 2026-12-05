"""Tests for scripts/check-diff-guards.py.

Run: python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_diff_guards.py'
"""

import importlib.util
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location(
    "check_diff_guards", os.path.join(os.path.dirname(HERE), "check-diff-guards.py")
)
cg = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cg)


def diff(path, *added, removed=()):
    body = [f"-{r}" for r in removed] + [f"+{a}" for a in added]
    return f"diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1,{len(removed)} +10,{len(added)} @@\n" + "\n".join(body) + "\n"


class DiffGuards(unittest.TestCase):
    def test_allow_without_reason_fails(self):
        out = cg.violations(diff("crates/x/src/lib.rs", "#[allow(dead_code)]"))
        self.assertEqual(out, ['crates/x/src/lib.rs:10: #[allow(...)] added without reason = "..."'])

    def test_inner_allow_and_expect_without_reason_fail(self):
        out = cg.violations(diff("a.rs", "#![allow(clippy::too_many_arguments)]", "    #[expect(unused)]"))
        self.assertEqual(len(out), 2, out)

    def test_allow_with_reason_passes(self):
        self.assertEqual(cg.violations(diff("a.rs", '#[allow(dead_code, reason = "linux-only caller")]')), [])

    def test_ignore_without_reason_fails_and_with_reason_passes(self):
        self.assertEqual(len(cg.violations(diff("a.rs", "#[ignore]"))), 1)
        self.assertEqual(cg.violations(diff("a.rs", '#[ignore = "needs a GPU"]')), [])

    def test_removed_lines_and_other_files_are_not_checked(self):
        self.assertEqual(cg.violations(diff("a.rs", "fn f() {}", removed=["#[allow(dead_code)]"])), [])
        self.assertEqual(cg.violations(diff("notes.md", "#[allow(dead_code)]")), [])

    def test_moved_attribute_is_not_new(self):
        moved = diff("a.rs", removed=["#[allow(dead_code)]"]) + diff("b.rs", "    #[allow(dead_code)]")
        self.assertEqual(cg.violations(moved), [])

    def test_commented_out_attribute_is_not_checked(self):
        self.assertEqual(cg.violations(diff("a.rs", "// #[allow(dead_code)]")), [])


if __name__ == "__main__":
    unittest.main()
