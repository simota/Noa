#!/usr/bin/env python3
"""Generate the text of typical program output for the headless feed bench.

    python3 bench/gen_output_shapes.py <out-dir> [MiB]
    cargo run --release -p noa-grid --example feed_bench -- <out-dir>/build.crlf 200 50 3

Lines end in CR LF, as a pty delivers them (its ONLCR turns a program's LF
into both). With a bare LF every line would start where the last one ended, a
staircase no program's output looks like. The output is the same on every run.
"""

import pathlib
import random
import sys

RESET = "\x1b[m"


def build(r, i):
    """A build, its tests and a log: short lines, single words colored, some
    of them Japanese."""
    return r.choice([
        f"\x1b[1m\x1b[32m   Compiling\x1b[0m crate-{i} v0.{i % 50}.{i % 9} (/home/user/work/crates/crate-{i})",
        f"test module_{i % 40}::tests::case_{i} ... \x1b[32mok{RESET}",
        f"    at processTicksAndRejections (node:internal/process/task_queues:{i % 300}:{i % 80})",
        f"2026-12-28T01:{i % 60:02}:11.{i % 1000:03}Z  INFO request{{id={i}}}: handled path=/api/v1/items status=200 latency_ms={i % 97}",
        f"diff: \x1b[31m- removed line of source code here{RESET}",
        f"\x1b[32m+ added line of source code here, somewhat longer than before{RESET}",
        f"日本語のログ出力 {i} 件を処理しました ✅",
    ])


def ascii(r, i):
    """Unstyled English."""
    return r.choice([
        "The quick brown fox jumps over the lazy dog.",
        "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "We are pair programming with a USER to solve their coding task.",
    ])


def source(r, i):
    """Syntax-highlighted source (bat, delta): a truecolor pen per token."""
    pens = ["248;248;242", "249;38;114", "166;226;46", "230;219;116", "117;113;94"]
    words = ["let", "value", "=", "match", "self.rows[y]", "{", "Some(cell)", "=>", "cell.width(),", "}"]
    line = "".join(f"\x1b[38;2;{r.choice(pens)}m{r.choice(words)} " for _ in range(r.randint(2, 12)))
    return f"\x1b[38;5;238m{i % 5000:5}\x1b[0m   {line}\x1b[0m"


def prose(r, i):
    """Japanese paragraphs, most of them longer than the screen is wide."""
    parts = ["端末は出力を画面に描き、", "古い行を履歴へ送ります。", "幅の広い文字は", "二つのセルを使うため、", "行末で折り返すことがあります。", "ABC "]
    return "".join(r.choice(parts) for _ in range(r.randint(1, 24)))


def grep(r, i):
    """`grep --color`: an erase-to-end-of-line behind every color change."""
    k = "\x1b[K"
    return f"\x1b[35m{k}src/module_{i % 90}.rs{RESET}{k}\x1b[36m{k}:{RESET}{k}\x1b[32m{k}{i % 900}{RESET}{k}\x1b[36m{k}:{RESET}{k}    let \x1b[01;31m{k}value{RESET}{k} = compute({i});"


def tabs(r, i):
    """`git status`, `make`, `go test`: tabs between or before words."""
    return r.choice([
        f"\tmodified:   crates/noa-grid/src/file_{i}.rs",
        f"ok  \tgithub.com/example/project/pkg{i % 70}\t0.{i % 1000:03}s",
        f"make[1]: Entering directory '/home/user/work/{i % 40}'",
    ])


SHAPES = {"build": build, "ascii": ascii, "source": source, "prose": prose, "grep": grep, "tabs": tabs}


def main():
    out = pathlib.Path(sys.argv[1])
    size = int(sys.argv[2]) << 20 if len(sys.argv) > 2 else 48 << 20
    out.mkdir(parents=True, exist_ok=True)
    for name, shape in SHAPES.items():
        r = random.Random(7)
        data = bytearray()
        i = 0
        while len(data) < size:
            i += 1
            data += f"{shape(r, i)}\r\n".encode()
        (out / f"{name}.crlf").write_bytes(data)


if __name__ == "__main__":
    main()
