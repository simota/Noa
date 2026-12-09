#!/usr/bin/env python3
"""Compare the fixed height-resize benchmark; fail if evidence or goal fails."""

import argparse
import json
import statistics
from pathlib import Path


def load(path):
    records = [json.loads(line) for line in Path(path).read_text().splitlines()]
    configs = [r for r in records if r["kind"] == "config"]
    if len(configs) != 1:
        raise ValueError(f"{path}: expected exactly one configuration")
    config = configs[0]
    cases = {}
    for record in records:
        if record["kind"] != "sample":
            continue
        key = (record["history"], record["growth"], record["shared"])
        cases.setdefault(key, []).append(record)
    expected = {
        (100_000, 1, False), (0, 1, False), (1, 1, False),
        (1_000, 1, False), (100_000, 40, False), (100_000, 1, True),
    }
    if set(cases) != expected:
        raise ValueError(f"{path}: missing or additional workloads")
    for key, samples in cases.items():
        if [r["sample"] for r in samples] != list(range(config["samples"])):
            raise ValueError(f"{path}: incomplete/duplicate samples for {key}")
        if any(r["elapsed_ns"] <= 0 for r in samples):
            raise ValueError(f"{path}: non-positive time for {key}")
        if len({r["digest"] for r in samples}) != 1:
            raise ValueError(f"{path}: inconsistent text digest for {key}")
    return config, cases


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("final")
    parser.add_argument("--baseline-repeat")
    parser.add_argument("--final-repeat")
    args = parser.parse_args()
    before_config, before = load(args.baseline)
    after_config, after = load(args.final)
    required = {
        "kind": "config", "cols": 120, "rows": 40,
        "limit_bytes": 64 * 1024 * 1024, "warmups": 3,
        "samples": 31, "compression": False, "packing": "settled",
    }
    if before_config != required or after_config != required:
        raise ValueError("configuration does not match the fixed acceptance contract")
    if bool(args.baseline_repeat) != bool(args.final_repeat):
        raise ValueError("confirmation requires both repeated runs")
    if args.baseline_repeat:
        repeat_before_config, repeat_before = load(args.baseline_repeat)
        repeat_after_config, repeat_after = load(args.final_repeat)
        if repeat_before_config != required or repeat_after_config != required:
            raise ValueError("confirmation configuration changed")
        for key in before:
            before[key].extend(repeat_before[key])
            after[key].extend(repeat_after[key])
    report = []
    passed = False
    for key, baseline in before.items():
        final = after[key]
        if len({record["digest"] for record in baseline + final}) != 1:
            raise ValueError(f"before/after text digest mismatch for {key}")
        old = [r["elapsed_ns"] for r in baseline]
        new = [r["elapsed_ns"] for r in final]
        median_ratio = statistics.median(old) / statistics.median(new)
        conservative_ratio = min(old) / max(new)
        primary = key == (100_000, 1, False)
        if primary:
            passed = median_ratio >= 100 and conservative_ratio >= 100
        report.append({
            "history": key[0], "growth": key[1], "shared": key[2],
            "primary": primary, "samples": len(old),
            "before_median_ns": statistics.median(old),
            "after_median_ns": statistics.median(new),
            "before_min_ns": min(old), "before_max_ns": max(old),
            "after_min_ns": min(new), "after_max_ns": max(new),
            "median_speedup": median_ratio,
            "min_before_over_max_after": conservative_ratio,
            "text_digest": baseline[0]["digest"],
        })
    print(json.dumps({"passed": passed, "cases": report}, indent=2))
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
