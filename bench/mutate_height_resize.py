#!/usr/bin/env python3
"""Check height-growth properties against explicit, isolated regression mutants.

Requires git and the repository's Rust toolchain; adds no dependency. The live
worktree is never edited. These are same-class mutants, not historical binaries.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


SOURCE = "crates/noa-grid/src/screen/reflow.rs"
SNAPSHOT = [
    SOURCE,
    "crates/noa-grid/src/scrollback.rs",
    "crates/noa-grid/tests/resize_height_properties.rs",
]
MUTANTS = [
    (
        "no_history_pull", "history_boundary",
        "self.scrollback.take_tail(usize::from(rows - self.rows))",
        "self.scrollback.take_tail(0)",
    ),
    (
        "reversed_tail", "row_cells",
        "let pulled = grid.len() as u16;",
        "grid.reverse();\n            let pulled = grid.len() as u16;",
    ),
    (
        "lost_soft_wrap", "soft_wrap",
        "let pulled = grid.len() as u16;",
        "for row in &mut grid { row.wrapped = false; }\n            let pulled = grid.len() as u16;",
    ),
    (
        "unmoved_saved_cursor", "saved_cursor",
        "saved.y = saved.y.saturating_add(pulled);",
        "saved.y = saved.y.saturating_add(0);",
    ),
    (
        "lost_pending_wrap", "cursor",
        "self.cursor.y += pulled;",
        "self.cursor.y += pulled;\n            self.cursor.pending_wrap = false;",
    ),
    (
        "pen_colored_padding", "row_cells",
        "grid.resize_with(usize::from(rows), || Row::new(cols));",
        "grid.resize_with(usize::from(rows), || Self::row_with_blank(cols, &Cell::blank(self.cursor.bg)));",
    ),
    (
        "pull_above_bottom", "history_boundary",
        "rows > self.rows && self.cursor.y + 1 == self.rows && self.scrollback.len() > 0",
        "rows > self.rows && self.scrollback.len() > 0",
    ),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", default="target/height-resize-mutations")
    args = parser.parse_args()
    repo = Path(subprocess.check_output(
        ["git", "rev-parse", "--show-toplevel"], text=True
    ).strip())
    output = Path(args.output).resolve()
    output.mkdir(parents=True, exist_ok=True)
    snapshot = {path: (repo / path).read_bytes() for path in SNAPSHOT}
    source = snapshot[SOURCE].decode()
    env = dict(os.environ)
    env.update({
        "CARGO_TARGET_DIR": str(repo / "target/height-resize-mutation-build"),
        "CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_PROFILE_TEST_DEBUG": "0",
        "NOA_HEIGHT_SEEDS": "128", "NOA_HEIGHT_STEPS": "128",
        "NOA_HEIGHT_SEED_START": "1",
    })
    env.pop("NOA_HEIGHT_REPLAY", None)
    command = [
        "cargo", "test", "--locked", "-p", "noa-grid", "--test",
        "resize_height_properties", "generated_height_growth", "--", "--nocapture",
    ]
    results = []
    parent = Path(tempfile.mkdtemp(prefix="noa-height-mutations-"))
    checkout = parent / "checkout"
    try:
        subprocess.run(
            ["git", "worktree", "add", "--detach", str(checkout), "HEAD"],
            cwd=repo, check=True, stdout=subprocess.DEVNULL,
        )
        # The implementation and oracle may still be under review. Capture
        # their actual bytes rather than silently testing only the last commit.
        for path, content in snapshot.items():
            (checkout / path).write_bytes(content)
        for name, prop, old, new in [("control", None, None, None), *MUTANTS]:
            if old is not None and source.count(old) != 1:
                raise ValueError(f"{name}: source anchor must occur exactly once")
            mutated = source if old is None else source.replace(old, new, 1)
            (checkout / SOURCE).write_text(mutated)
            env["NOA_HEIGHT_FAILURE_DIR"] = str(output / name)
            with (output / f"{name}.log").open("w") as log:
                result = subprocess.run(
                    command, cwd=checkout, env=env, stdout=log, stderr=subprocess.STDOUT,
                )
            log = (output / f"{name}.log").read_text()
            detected = result.returncode == 101 and f"property={prop}," in log
            passed = result.returncode == 0 if prop is None else detected
            results.append({
                "name": name, "expected_property": prop,
                "exit_code": result.returncode, "passed": passed,
                "source_sha256": hashlib.sha256(mutated.encode()).hexdigest(),
            })
            print(json.dumps(results[-1]), flush=True)
            if prop is None and not passed:
                raise RuntimeError("unmodified control failed; mutants cannot establish detection")
    finally:
        if checkout.exists():
            subprocess.run(
                ["git", "worktree", "remove", "--force", str(checkout)], cwd=repo, check=True,
            )
        shutil.rmtree(parent)
    report = {
        "head": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip(),
        "source_hashes": {
            path: hashlib.sha256(content).hexdigest() for path, content in snapshot.items()
        },
        "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "command": command, "seeds": 128, "steps": 128, "results": results,
        "passed": all(result["passed"] for result in results),
    }
    (output / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
