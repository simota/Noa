#!/usr/bin/env python3
"""Fail when a change silences a check without saying why.

Reads the Rust lines a change adds or removes (`git diff <base>`; the base is
$VERIFY_BASE, else the merge-base with main) and fails on:

- an added `#[allow(...)]` / `#![allow(...)]` / `#[expect(...)]` without
  `reason = "..."`;
- an added `#[ignore]` without `= "reason"`;
- a net loss of `#[test]` or path-qualified test attributes across the diff
  without a non-empty `Test-Removed: ...` commit trailer in `<base>..HEAD`.

A line the same change removes elsewhere counts as moved, not added.

Whether the reason is a good one stays with review; this check makes sure
there is one to review. `--diff FILE` reads a unified diff instead of git
and accepts `--test-removed-reason REASON` for an intentional test removal.
"""

import argparse
import os
import re
import subprocess
import sys

LINT_ATTR = re.compile(r"#!?\[\s*(allow|expect)\s*\(")
IGNORE_ATTR = re.compile(r"#\[\s*ignore\s*(\]|=)")
RUST_LINE_TOKEN = re.compile(
    r'//.*|/\*.*?(?:\*/|$)|r(?P<hashes>#*)".*?"(?P=hashes)'
    + r'|"(?:\\.|[^"\\])*"'
    + r"|(?P<test>#\s*\[\s*(?:::\s*)?(?:(?:r#)?[^\W\d]\w*\s*::\s*)*(?:r#)?test\s*[\]([{])"
)


def added_rust_lines(diff_text):
    path = None
    lineno = 0
    for line in diff_text.splitlines():
        if line.startswith("+++ "):
            target = line[4:].split("\t", 1)[0]
            path = target[2:] if target.startswith("b/") else None
            continue
        if line.startswith("@@"):
            m = re.search(r"\+(\d+)", line)
            lineno = int(m.group(1)) if m else 0
            continue
        if path is None or not path.endswith(".rs"):
            continue
        if line.startswith("+"):
            yield path, lineno, line[1:]
            lineno += 1
        elif not line.startswith("-"):
            lineno += 1


def removed_rust_lines(diff_text):
    path = None
    for line in diff_text.splitlines():
        if line.startswith("--- "):
            source = line[4:].split("\t", 1)[0]
            path = source[2:] if source.startswith("a/") else source
        elif path and path.endswith(".rs") and line.startswith("-"):
            yield path, line[1:]


def violations(diff_text):
    out = []
    # A line moved elsewhere (removed here, added there) is not new silencing.
    moved = {}
    for _, text in removed_rust_lines(diff_text):
        text = text.strip()
        moved[text] = moved.get(text, 0) + 1
    for path, lineno, text in added_rust_lines(diff_text):
        if moved.get(text.strip(), 0) > 0:
            moved[text.strip()] -= 1
            continue
        code = text.split("//", 1)[0]
        m = LINT_ATTR.search(code)
        if m and "reason" not in code:
            out.append(f"{path}:{lineno}: #[{m.group(1)}(...)] added without reason = \"...\"")
        m = IGNORE_ATTR.search(code)
        if m and m.group(1) == "]":
            out.append(f"{path}:{lineno}: #[ignore] added without = \"reason\"")
    return out


def count_tests(text):
    return sum(match.group("test") is not None for match in RUST_LINE_TOKEN.finditer(text))


def removed_tests(diff_text):
    removed = [
        path for path, text in removed_rust_lines(diff_text) for _ in range(count_tests(text))
    ]
    added = sum(count_tests(text) for _, _, text in added_rust_lines(diff_text))
    return len(removed) - added, sorted(set(removed))


def base_ref():
    base = os.environ.get("VERIFY_BASE")
    if base:
        return base
    mb = subprocess.run(["git", "merge-base", "HEAD", "main"], capture_output=True, text=True)
    if mb.returncode == 0:
        return mb.stdout.strip()
    return None


def main():
    parser = argparse.ArgumentParser(description="Check a diff for silently disabled checks.")
    parser.add_argument("--diff", metavar="FILE", help="read a unified diff instead of git")
    parser.add_argument("--test-removed-reason", metavar="REASON", help="explain test removal with --diff")
    args = parser.parse_args()
    if args.test_removed_reason is not None and args.diff is None:
        parser.error("--test-removed-reason requires --diff")

    if args.diff is not None:
        with open(args.diff, encoding="utf-8") as f:
            diff_text = f.read()
    else:
        base = base_ref()
        if base is None:
            print("check-diff-guards: no base to diff against: set VERIFY_BASE or fetch main")
            return 1
        r = subprocess.run(
            ["git", "-c", "core.quotePath=false", "diff", "--no-color", "-U0", base, "--", "*.rs"],
            capture_output=True, text=True,
        )
        if r.returncode != 0:
            print(r.stderr.strip())
            return 1
        diff_text = r.stdout
    bad = violations(diff_text)
    net_removed, paths = removed_tests(diff_text)
    if net_removed > 0:
        if args.diff is not None:
            reason = args.test_removed_reason or ""
        else:
            r = subprocess.run(
                ["git", "log", "--format=%(trailers:key=Test-Removed,valueonly,unfold)", f"{base}..HEAD", "--"],
                capture_output=True, text=True,
            )
            if r.returncode != 0:
                print(r.stderr.strip())
                return 1
            reason = r.stdout
        if not reason.strip():
            bad.append(
                f"check-diff-guards: net removed {net_removed} Rust test(s) from {', '.join(paths)}. "
                'Add a "Test-Removed: <reason>" commit trailer or pass --test-removed-reason REASON with --diff.'
            )
    for line in bad:
        print(line)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
