#!/usr/bin/env python3
"""Fail when a change silences a check without saying why.

Reads the Rust lines a change adds (`git diff <base>`; the base is
$VERIFY_BASE, else the merge-base with main) and fails on:

- an added `#[allow(...)]` / `#![allow(...)]` / `#[expect(...)]` without
  `reason = "..."`;
- an added `#[ignore]` without `= "reason"`.

A line the same change removes elsewhere counts as moved, not added.

Whether the reason is a good one stays with review; this check makes sure
there is one to review. `--diff FILE` reads a unified diff instead of git.
"""

import os
import re
import subprocess
import sys

LINT_ATTR = re.compile(r"#!?\[\s*(allow|expect)\s*\(")
IGNORE_ATTR = re.compile(r"#\[\s*ignore\s*(\]|=)")


def added_rust_lines(diff_text):
    path = None
    lineno = 0
    for line in diff_text.splitlines():
        if line.startswith("+++ "):
            target = line[4:]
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
    rust = False
    for line in diff_text.splitlines():
        if line.startswith("--- "):
            rust = line.endswith(".rs")
        elif rust and line.startswith("-"):
            yield line[1:].strip()


def violations(diff_text):
    out = []
    # A line moved elsewhere (removed here, added there) is not new silencing.
    moved = {}
    for text in removed_rust_lines(diff_text):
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


def base_ref():
    base = os.environ.get("VERIFY_BASE")
    if base:
        return base
    mb = subprocess.run(["git", "merge-base", "HEAD", "main"], capture_output=True, text=True)
    if mb.returncode == 0:
        return mb.stdout.strip()
    return None


def main():
    if "--diff" in sys.argv:
        with open(sys.argv[sys.argv.index("--diff") + 1], encoding="utf-8") as f:
            diff_text = f.read()
    else:
        base = base_ref()
        if base is None:
            print("check-diff-guards: no base to diff against: set VERIFY_BASE or fetch main")
            return 1
        r = subprocess.run(
            ["git", "diff", "--no-color", "-U0", base, "--", "*.rs"], capture_output=True, text=True
        )
        if r.returncode != 0:
            print(r.stderr.strip())
            return 1
        diff_text = r.stdout
    bad = violations(diff_text)
    for line in bad:
        print(line)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
