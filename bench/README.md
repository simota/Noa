# Terminal IO Throughput Benchmark

A benchmark environment for measuring I/O throughput and rendering performance across terminal emulators (Ghostty, Alacritty, Kitty, Warp, iTerm2, etc.).

This page covers the quick manual throughput check. The reproducible
multi-axis suite behind the numbers in `README.md` and `docs/positioning.md`
is `run_all.sh`; see [METHODOLOGY.md](METHODOLOGY.md).

## Quick start

### 1. Generate benchmark data
Use Python 3 to generate the two 150MB test text files.

```bash
python3 generate_data.py
```

- `150MB_ascii.txt`: ASCII characters only.
- `150MB_unicode.txt`: a mix of Japanese, English, Korean, Chinese, Russian, emoji, and ANSI color escape sequences (SGR).

### 2. Run the benchmark
To measure the terminal's rendering speed, the output is streamed directly to the terminal without redirection.

```bash
chmod +x run_benchmark.sh
./run_benchmark.sh
```

To measure each file by hand:
```bash
time cat 150MB_ascii.txt
time cat 150MB_unicode.txt
```

## Program output, without a window

`gen_output_shapes.py` writes what programs typically print (a build log, plain
text, highlighted source, Japanese prose, `grep` results, tab-separated
columns), and `feed_bench` feeds such a file to the VT parser and the grid.
Neither the pty nor the renderer takes part.

```bash
python3 gen_output_shapes.py shapes
cargo run --release -p noa-grid --example feed_bench -- shapes/build.crlf 200 50 5 65536
```

The arguments are the file, columns, rows, repetitions and the bytes per read.
The lines end in CR LF, as a pty delivers them. A file with bare LFs draws a
staircase, which is a different workload.
