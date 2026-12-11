"""Tests for scripts/check-diff-guards.py.

Run: python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_diff_guards.py'
"""

import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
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


class TestRemovalGuard(unittest.TestCase):
    def check_diff(self, diff_text, *args):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "change.diff"
            path.write_text(diff_text, encoding="utf-8")
            return self.run_guard("--diff", str(path), *args)

    def run_guard(self, *args, cwd=None, env=None):
        return subprocess.run(
            [sys.executable, "-I", "-B", cg.__file__, *args],
            cwd=cwd, env=env, capture_output=True, text=True, check=False,
        )

    def test_deleted_tests_fail_with_net_count_and_paths(self):
        change = (
            diff("a.rs", removed=["#[test]", "#[test]"])
            + diff("b.rs", removed=["#[test]"])
            + diff("c.rs", "#[test]")
        ).replace("+++ b/b.rs", "+++ /dev/null")
        result = self.check_diff(change)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("net removed 2 Rust test(s) from a.rs, b.rs", result.stdout)
        self.assertIn("Test-Removed: <reason>", result.stdout)
        self.assertIn("--test-removed-reason REASON", result.stdout)

    def test_moved_test_passes(self):
        change = diff("a.rs", removed=["#[test]"]) + diff("b.rs", "    #[test]")
        result = self.check_diff(change)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_deleted_test_with_explicit_reason_passes(self):
        change = diff("a.rs", removed=["#[test]"])
        result = self.check_diff(change, "--test-removed-reason", "Redundant coverage")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        empty = self.check_diff(change, "--test-removed-reason", "  ")
        self.assertEqual(empty.returncode, 1, empty.stdout + empty.stderr)

    def test_explicit_reason_does_not_waive_existing_guards(self):
        change = diff("a.rs", "#[ignore]", removed=["#[test]"])
        result = self.check_diff(change, "--test-removed-reason", "Redundant coverage")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout, 'a.rs:10: #[ignore] added without = "reason"\n')

    def test_added_tests_only_passes(self):
        result = self.check_diff(diff("a.rs", "#[test]", "#[tokio::test]"))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_path_qualified_test_attributes_count(self):
        change = diff(
            "a.rs", "#[gpui::test]", removed=['#[custom::runtime::test(flavor = "current_thread")]', "#[test]"]
        )
        result = self.check_diff(change)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("net removed 1 Rust test(s) from a.rs", result.stdout)

    def test_commented_attributes_and_other_files_do_not_count(self):
        change = diff(
            "a.rs", removed=["// #[test]", "/* #[test] */", '#[doc = "#[test]"]', "#[test_case(42)]"]
        ) + diff("notes.md", removed=["#[test]"])
        result = self.check_diff(change)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_multiple_inline_test_attributes_count(self):
        change = diff("a.rs", removed=["mod tests { #[test] fn a() {} #[test] fn b() {} }"])
        result = self.check_diff(change)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("net removed 2 Rust test(s) from a.rs", result.stdout)

    def test_git_requires_a_nonempty_trailer_in_the_checked_range(self):
        with tempfile.TemporaryDirectory() as tmp:
            def git(*args):
                return subprocess.run(
                    ["git", "-c", "user.name=Guard Test", "-c", "user.email=guard@example.invalid", *args],
                    cwd=tmp, capture_output=True, text=True, check=True,
                ).stdout.strip()

            git("init", "-b", "main")
            path = Path(tmp) / "lib.rs"
            path.write_text("#[test]\nfn example() {}\n", encoding="utf-8")
            git("add", "lib.rs")
            git("commit", "-m", "Add test", "-m", "Test-Removed: Before the checked range")
            base = git("rev-parse", "HEAD")
            git("checkout", "-b", "change")
            env = os.environ.copy()
            env.pop("VERIFY_BASE", None)
            path.write_text("", encoding="utf-8")
            git("commit", "-am", "Remove test", "-m", "Test-Removed:   ")
            result = self.run_guard(cwd=tmp, env=env)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("net removed 1 Rust test(s) from lib.rs", result.stdout)

            git("commit", "--allow-empty", "-m", "Mention removal",
                "-m", "Test-Removed: This is in the commit body.\n\nThe explanation continues here.")
            result = self.run_guard(cwd=tmp, env=env)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)

            git("commit", "--allow-empty", "-m", "Explain removal", "-m", "Test-Removed: Covered by integration tests")
            git("commit", "--allow-empty", "-m", "Follow-up")
            result = self.run_guard(cwd=tmp, env={**env, "VERIFY_BASE": base})
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
