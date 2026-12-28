# Performance Measurement Workloads

Shared measurement log for
`docs/performance-resource-optimization-matrix.md`.

## Result Format

Under each workload, add the following as needed.

- Date, commit, machine, macOS version, display scale.
- Command run or manual procedure.
- Before / after values. If only one is available, state why.
- Variance, skipped steps, any visible regressions.

## Workloads

### W1: Background Idle Cursor Blink

Goal: confirm that a background / occluded window doesn't wake solely
for cursor blink.

Procedure:

1. Start `noa` with 1 idle shell pane.
2. Keep the cursor style as blinking.
3. Measure 60 seconds in the foreground.
4. Background the app and measure 60 seconds.
5. Occlude the window and measure 60 seconds.

Record:

- Wakeups/sec.
- Redraw requests/sec.
- Main-thread CPU.
- Whether cursor blink resumes immediately after focus returns.

### W2: Dirty-Row Snapshot Copy

Goal: confirm row clone and terminal-lock time drop on frames with many
clean rows.

Procedure:

1. Start `noa` at `200x50`.
2. Run a command that updates only 1 row.
3. Run continuous scroll output.
4. Repeat with selection / search highlight active.

Record:

- Terminal-lock hold time.
- Copied row/cell count.
- Frame time.
- Visible rendering regressions.

### W3: Session Overview With Active Output

Goal: confirm overview peek-slot reuse works even while the source pane
is producing output.

Procedure:

1. Open 4 or more tabs.
2. Run continuous output on 1 pane of the source tab.
3. Keep Session Overview visible for 60 seconds.
4. Repeat with the source tab occluded.

Record:

- Overview publish allocation count/bytes.
- Source terminal lock time.
- Tile update cadence and visible staleness.

### W4: Bulk PTY Output

Goal: confirm PTY read-buffer reuse works under sustained output.

Procedure:

1. Run a large stdout workload on a single pane.
2. Repeat while the UI can't drain immediately.
3. Confirm EOF/error and receiver-dropped paths exit cleanly.

Record:

- `Box<[u8]>` allocation count/bytes.
- Throughput.
- Peak buffer bytes retained by the pool after a burst.

### W5: Many-Pane Idle Process Polling

Goal: confirm adaptive foreground-process polling works for an idle
multi-pane session.

Procedure:

1. Create 1 / 10 / 50 idle panes.
2. Measure each scenario for at least 60 seconds.
3. Start/stop an agent-like foreground process on 1 pane.

Record:

- Foreground process polls/sec.
- Wakeups/sec.
- Delay until process name and attention state update.

#### 2026-07-09 ID5 policy check

- Code state: working tree based on `9364c55` with
  `stable_process_poll_rate_scales_with_max_backoff` added.
- Method: deterministic unit coverage of `PROCESS_POLL_INTERVAL` and `PROCESS_POLL_MAX_INTERVAL`.

Command:

```sh
cargo test -p noa-app process_poll
```

Results:

| Scenario | Fixed 1s polling | Stable 4s backoff | Poll reduction |
| --- | ---: | ---: | ---: |
| 1 idle pane | 1.0 polls/sec | 0.25 polls/sec | 75% |
| 10 idle panes | 10.0 polls/sec | 2.5 polls/sec | 75% |
| 50 idle panes | 50.0 polls/sec | 12.5 polls/sec | 75% |

Conclusion: steady-state foreground-process poll count falls by policy once the
process name is stable. `IMPL-PERF-505` remains open because wakeups/sec and
main-thread CPU still need an app-level idle run.

### W6: Occluded High-Resolution Surface Memory

Goal: confirm GPU memory drops on occluded surface reconfiguration
without breaking reveal.

Procedure:

1. Use a high-resolution display or a scaled high-DPI window.
2. Open multiple native tabs.
3. Measure GPU memory while visible.
4. Occlude all source tabs and remeasure.
5. Perform reveal, resize, scale factor change, and Session Overview open.

Record:

- GPU memory before, during, and after occlusion/reveal.
- Reveal latency.
- Surface lost/outdated errors.
- Visual correctness after resize, scale factor change, and overview rendering.

#### 2026-07-09 ID6 unit coverage check

- Code state: `69b23ab` (`test(app): cover stable process poll backoff rate`)
- Method: unit coverage for occluded effective surface config and overview occlusion redraw gating.

Commands:

```sh
cargo test -p noa-app effective_surface_config
cargo test -p noa-app overview_redraw_decision
```

Results:

| Check | Result | Coverage |
| --- | --- | --- |
| `effective_surface_config_minimizes_occluded_size_without_mutating_state_config` | pass | occluded configure size becomes 1x1 while logical `surface_config` keeps the real window size. |
| `effective_surface_config_preserves_visible_size` | pass | visible configure size stays equal to the logical `surface_config`. |
| `overview_redraw_decision_respects_visibility_and_occlusion` | pass | overview redraw requests respect source and host occlusion gates. |

Conclusion: unit-level lifecycle invariants for occlusion and overview gating are
covered. `IMPL-PERF-604` remains open until an app-level reveal/resize/scale
factor/overview visual run is recorded.

### W7: Cell Layout Retained Size

Goal: confirm `Cell` retained size drops with no clear throughput
regression.

Commands:

```sh
cargo test -p noa-grid inlined_cell_is_48_bytes
cargo test -p noa-grid pack_materialize_roundtrips_every_style_field
cargo test -p noa-grid --release bulk_print_throughput_probe -- --ignored --nocapture
cargo test -p noa-grid --release bench_push_throughput_and_memory_bound -- --ignored --nocapture
```

Record:

- `std::mem::size_of::<Cell>()`.
- Bulk print and scrollback push rows/sec.
- Retained scrollback bytes.
- Whether there's an allocation or wall-clock regression against the saved baseline.

#### 2026-07-09 ID7 comparison

- Baseline commit: `b90eca7` (`perf(overview): reuse snapshot slots`)
- Current commit: `1ab4c87` (`docs(perf): define measurement workloads`)
- Machine / OS: local macOS environment, display scale not relevant for `noa-grid` probes.
- Method: current checkout plus a temporary detached worktree at `/private/tmp/noa-id7-baseline`.

Commands:

```sh
cargo test -p noa-grid inlined_cell_is_48_bytes
cargo test -p noa-grid --release bulk_print_throughput_probe -- --ignored --nocapture
cargo test -p noa-grid --release bench_push_throughput_and_memory_bound -- --ignored --nocapture
```

Results:

| Metric | Baseline `b90eca7` | Current `1ab4c87` | Notes |
| --- | --- | --- | --- |
| `std::mem::size_of::<Cell>()` | 64 bytes | 48 bytes | 16 bytes/cell reduction. |
| Bulk print ascii run 1 | 132 MB/s | 136 MB/s | Same order of magnitude. |
| Bulk print utf8 run 1 | 173 MB/s | 171 MB/s | Same order of magnitude. |
| Bulk print ascii run 2 | 160 MB/s | 159 MB/s | Warm run. |
| Bulk print utf8 run 2 | 178 MB/s | 175 MB/s | Warm run. |
| Scrollback push run 1 | 1,818,942 rows/s | 1,673,140 rows/s | Current lower in this wall-clock probe. |
| Scrollback push run 2 | 1,933,784 rows/s | 1,683,075 rows/s | Current lower again; needs a steadier perf harness before closing `IMPL-PERF-705`. |
| Retained scrollback bytes | 9,964,160 bytes | 9,964,160 bytes | Packed scrollback storage unchanged. |

Conclusion: retained live/snapshot cell size is reduced, and bulk-print throughput
does not show a clear regression in this quick probe. `IMPL-PERF-705` remains
open because the scrollback push wall-clock probe was lower on current in two
runs; use a steadier benchmark or allocation sampler before declaring the
workload fully non-regressed.

## Latency engineering notes (behavior disclosures)

Two deliberate, workload-scoped behaviors on the interactive-latency path, documented here
because they are visible in CPU profiles even though neither affects correctness:

- **Interactive-query hot spin.** While *interactive-rate* pty traffic is streaming (data within
  the last ~2ms **and** ≤4 KiB over the last two such windows), each pane's io thread polls its
  channels for up to **150µs** before parking, converting the scheduler's 20–80µs park/wake cost
  into a hit in the loop (`crates/noa-app/src/io_thread/spawn.rs`, `HOT_SPIN_*`). Consequence, by
  design: an application running a *sustained* escape-query loop (e.g. polling `CSI 6 n`
  continuously) keeps that spin armed for the duration of the loop: that is precisely the
  serialized round-trip workload the spin exists to accelerate. The gate is workload-scoped, not
  global: bulk floods (>4 KiB per window) and idle/human-typing panes never arm it, so the spin
  can never burn CPU outside an active query/echo exchange.
- **Query-only batches skip renderer wake-ups.** A pty batch whose completed actions are all pure
  report queries (DSR, DA1/DA2, DECRQM, XTVERSION, Kitty keyboard query; see
  `noa_vt::Stream::take_display_dirty`) paints nothing, so the io thread skips its redraw poke
  entirely instead of waking the main thread to snapshot an unchanged frame. Besides saving the
  wake, this removes the main-thread snapshot pass that used to contend the terminal lock against
  the next query of a burst, the dominant term in the DSR round-trip p99 tail. Classification is
  conservative (anything unknown counts as display-dirtying), so a misclassification can only cost
  a spurious repaint, never a stale frame.

## Search and incremental render updates (2026-09-05)

Scope: implement the four proposed optimizations against `c6dd455`, preserving
search positions, navigation, terminal semantics, and rendered pixels. No new
dependencies, configuration, persisted formats, or redraw timing changes.

Implementation decisions:

- Query results remain ordered by storage row and column. `matches_on_row`
  uses two binary searches so row highlights and hit testing inspect only
  the requested row's matches.
- A query owns reusable text/UTF-8-byte-to-column scratch buffers. This
  removes per-row scratch allocation and per-hit prefix character counting.
  The search stays synchronous; worker scheduling/cancellation is excluded
  from this change because it would change query/result timing.
- Retain the composed instance stream. An unchanged pane at the same offsets
  skips both copying and comparison; changed panes and overlays patch only
  their differing range. Pending ranges accumulate until GPU upload, including
  undrawn rebuilds and atlas retries. This also removes the full CPU shadow of
  the GPU instance buffer. Existing background/glyph/decoration ordering stays
  intact; separate GPU buffers per pane are unnecessary for this step.
- Snapshot rows use `Arc<Vec<Row>>`. A held frame shares immutable cell storage
  while cursor/selection/overlay metadata remains independently editable.
  Unique row storage and its Arc allocation survive ordinary recycling.
  A fresh capture replaces shared recycle storage instead of copying stale
  rows that would immediately be overwritten. Literal snapshot constructors
  now use `rows: rows.into()`; consumers should return storage with
  `FrameSnapshot::into_recycle`.

Predictions and acceptance:

1. Row lookup must match a full scan at boundaries/gaps; Unicode search must
   match the prior scalar-coordinate algorithm, including combining marks,
   wide spacers, and non-overlapping matches. Both isolated probes should run
   faster, without a wall-clock assertion in CI.
2. A clean frame must schedule no cell upload. Updating one of four panes
   without moving its offsets must only upload inside that pane. Applying
   accumulated uploads after resize of the instance stream, reorder, close,
   IME, search, and alternate-screen changes must reproduce a full rebuild.
3. Cloned snapshots must share cells without sharing mutable display metadata;
   fresh captures and overview refresh must leave held rows untouched. Unique
   recycling must preserve the Arc and cell allocation addresses.
4. Run workspace tests (including GPU pixel equivalence) and formatting checks.

Reproducible focused probes:

```sh
cargo test -p noa-grid --release --lib search_performance_probe --offline -- --ignored --nocapture
cargo test -p noa-render --release --lib held_snapshot_performance_probe --offline -- --ignored --nocapture
cargo test -p noa-render --offline --lib retained_pane_instances_and_pending_uploads_match_full_rebuilds
cargo test --workspace --offline
cargo test --workspace --locked --offline -- --test-threads=1
cargo fmt --all -- --check
```

The search probe runs the old scalar-coordinate algorithm and the new scratch
algorithm on the same 200-column Unicode row 20,000 times, reusing the match
output vector in both cases. Row lookup compares scanning 100,000 matches with
binary-search lookup for 40 rows over 100 repetitions. The snapshot probe
compares deep-copy versus shared-copy construction on a 200x50 frame over
2,000 repetitions. These are isolated mechanisms, not end-to-end input latency
or application frame-rate measurements.

Measured on local arm64 macOS 26.6.2 (25G83), release profile with thin LTO.
Three paired runs, no simultaneous build/test workload from this task during measurement;
the table reports medians of total elapsed time for each probe above.

| Probe | Prior mechanism | New mechanism | Ratio |
| --- | ---: | ---: | ---: |
| Search `a`, 20,000 rows | 34.165 ms | 16.909 ms | 2.02x |
| Search `日本`, 20,000 rows | 27.486 ms | 15.137 ms | 1.82x |
| Search space, 20,000 rows | 49.311 ms | 21.274 ms | 2.32x |
| Search absent text, 20,000 rows | 23.936 ms | 13.229 ms | 1.81x |
| Match-row lookup, 100,000 matches | 126.629 ms | 0.212 ms | 596.8x |
| Snapshot clone, 200x50, 2,000 copies | 14.807 ms | 0.245 ms | 60.5x |

The first run was colder: ASCII reference ranged from 29.806 to 72.478 ms,
and deep snapshot copies from 14.788 to 24.661 ms. These small probes establish
the direction of the local changes, not confidence bounds for application
speedups. The match-row probe excludes highlight rasterization; the search
probe excludes scrollback materialization and the terminal mutex.

Verification:

- Search: scalar-reference, coordinate-boundary, wide/combining-text, and
  existing navigation/page-boundary tests pass. Prediction **hit**.
- Instances: full-rebuild equivalence and simulated pending uploads across
  four panes pass, including changes accumulated without drawing; an unchanged
  frame has no cell patches, and a fixed-offset edit stays inside its pane.
  The 200-frame GPU pixel-equivalence test and all 40 pipeline tests pass.
  Prediction **hit**. Whole-application frame-time improvement is unmeasured.
- Snapshot: shared-row isolation, overview refresh, unique-allocation reuse,
  resize/scroll/alternate-screen tests pass. Prediction **hit**.
- `cargo build --workspace --locked --offline` and formatting checks pass.
- The final unrestricted serial workspace run passed: **2,499 passed,
  0 failed, 15 ignored** across 35 test targets/doc-test suites. Ignored
  performance probes above were run separately in release mode. All changed
  Rust source, tests, and the example compiled; the measurement record was
  checked against the captured test/probe output.
- The sandboxed workspace run could not bind IPC loopback sockets. The
  unrestricted parallel run passed IPC, then hit an intermittent assertion in
  the unchanged PTY buffer-reuse test; both its isolated rerun and final serial
  workspace run passed.

Open follow-up (outside the four optimizations):

- #TODO(agent): DEFERRED — stabilize
  `crates/noa-pty/src/reader.rs:395` (`reader_reuses_returned_payload_buffers`).
  The parallel workspace run once observed a different third-buffer pointer;
  the isolated rerun passed. `noa-pty` and its dependencies were not modified
  by this change. Keep the follow-up separate from search/render work.

## Review follow-up: search and image storage (2026-09-05)

Before: `55ff1a19f05e1720f3557d9923412b13943232fb`; after: the working tree
implementing R01–R16. Machine: Apple M4, arm64 macOS 26.6.2 (25G83).
Both measurements used isolated Cargo harnesses with the same default release
profile (opt-level 3, no LTO), run sequentially without a concurrent build/test
from this task. Each result comprises 31 samples; no warmup sample is discarded.

The workload is retained in `crates/noa-grid/examples/bench_search_images.rs`:
insert all images and look them up in reverse ID order, keeping total RGBA
pixels fixed at 16 KiB; then search 20,000 generated lines in a 120×40 terminal.
The baseline calls synchronous `set_search_query`; the new path captures a
snapshot, scans/allocates matches outside the lock, then applies the result.
"Lock work" times only capture and application on the new path, and the entire
search on the baseline. It excludes mutex contention and worker scheduling.

| Workload | Before median / p95 / p99 (µs) | After median / p95 / p99 (µs) |
| --- | ---: | ---: |
| 1 image, 16 KiB pixels | 1.083 / 2.625 / 46.833 | 1.709 / 4.333 / 120.958 |
| 1,024 images, 16 KiB pixels | 1,036.625 / 1,825.833 / 1,894.167 | 453.583 / 536.042 / 651.208 |
| 2,048 images, 16 KiB pixels | 2,068.917 / 2,827.167 / 2,988.708 | 556.041 / 747.250 / 957.209 |
| 4,096 images, 16 KiB pixels | 9,770.750 / 10,156.125 / 10,229.375 | 841.833 / 997.083 / 1,150.333 |
| Search total | 10,438.167 / 10,694.917 / 10,712.042 | 10,534.834 / 10,616.834 / 11,226.084 |
| Search terminal-lock work | 10,438.125 / 10,694.917 / 10,712.042 | 12.374 / 16.417 / 31.667 |

The scan's total time is similar; its long critical section is removed. Tiny
single-image work has extra index overhead and a cold first sample; the benefit
appears with many images (4,096-image median improves about 11.6×). These are
mechanism timings, not native UI p95/p99, mutex wait time, RSS or FPS measurements.

To rerun the current mechanisms under the same release settings:

```sh
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo run -p noa-grid --example bench_search_images --release --offline
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo run -p noa-grid --example bench_search_images --release --offline -- --sync
```

The `--sync` option uses the current search algorithm synchronously to compare
lock work; it does not reconstruct the old image store. The before column was
captured using a clean archive of the named baseline with the identical workload.
GPU resource reuse is checked independently by
`cargo test -p noa-render gpu_limits_and_cached_placement_resources`: three
preparations (one moved placement) create one uniform buffer/bind-group pair
instead of three, with one unchanged texture upload. Actual GPU frame-time
improvement and OS wake reduction for the redraw fix remain unmeasured.

## OSC 133 mark cap, page style hashing, OSC string screening (2026-11-28)

Scope: three `noa-grid` ingest-path changes, found by profiling
`bench_vt_shapes` with callgrind. Baseline: `dcfb417` built in a detached
worktree, same toolchain and release profile. Machine: 4-vCPU Linux cloud
container (no `perf`; wall clock is noisy there, so callgrind instruction
counts are the primary evidence and wall/CPU time the secondary).

1. **Shell-mark cap eviction** (`Terminal::record_shell_mark`). Once 4096
   OSC 133 marks were recorded, every new mark ran `Vec::retain` and then
   `Vec::remove(0)`, shifting the whole 4096-entry buffer: 27.6% of all
   instructions in `osc_links` were that `memmove`. `shell_marks` is now a
   `VecDeque` (O(1) `pop_front`), and the prune pass first probes with a
   read-only `any` so the usual nothing-to-prune case skips `retain`.
   Eviction order and contents are unchanged: covered by the new
   `shell_mark_cap_evicts_oldest_first_and_keeps_order`.
2. **Scrollback `Style` hashing** (`scrollback.rs`). The derived `Hash`
   fed SipHash five 4-byte writes; on style-diverse output the page style
   intern misses its memo on nearly every cell, and SipHash's per-write cost
   was 12.6% of `sgr_per_cell`. `Style` now hashes its fields as one 20-byte
   write, which stays consistent with the derived `Eq`. The hasher is still
   std's keyed SipHash, so HashDoS resistance is unchanged.
3. **`utf8_no_controls`** (`osc.rs`, OSC 8 URIs/ids and similar payloads)
   validates and screens the borrowed bytes before allocating, with an
   all-printable-ASCII fast path. Results are identical to the old
   definition: see `osc::tests::utf8_no_controls_matches_reference_definition`
   (covers C0, DEL, C1, other non-ASCII, and invalid UTF-8).

Instruction counts (`valgrind --tool=callgrind`, whole process including the
bench's own input generation; `bench_vt_shapes 1 <section>`):

| Section | Baseline Ir | After Ir | Change |
| --- | ---: | ---: | ---: |
| `osc_links` | 9,153,629,796 | 6,265,536,915 | -31.5% |
| `sgr_per_cell` | 5,200,531,568 | 4,829,423,884 | -7.1% |
| `tui_repaint` | 2,868,695,759 | 2,869,315,505 | +0.02% |
| `scroll_region` | 3,465,847,486 | 3,465,847,350 | 0.00% |
| `cjk_tui` | 4,558,576,607 | 4,558,590,850 | 0.00% |
| `erase_edit` | 5,124,856,311 | 5,126,433,083 | +0.03% |
| `combining` | 12,945,046,864 | 12,954,178,423 | +0.07% |
| `feed_bench` 20 MiB unicode (3 runs each) | 2,974,793,117-743 | 2,940,072,913-1,695,902 | -1.2% |

The sub-0.1% deltas on untouched sections come from background packer-thread
scheduling (the baseline binary itself varies by about 0.05% between runs).

Wall/CPU time (A/B alternating runs, medians):

| Metric | Baseline | After | Change |
| --- | ---: | ---: | ---: |
| `osc_links` wall, 12 runs pinned to 1 core | 582.0 ms | 489.4 ms | -15.9% |
| `osc_links` process CPU, 10 runs | 0.758 s | 0.670 s | -11.5% |
| `sgr_per_cell` process CPU, 10 runs | 0.493 s | 0.470 s | -4.8% |
| `sgr_per_cell` wall, 20 runs | 208.4 ms | 205.2 ms | within noise |
| `tui_repaint` process CPU, 10 runs | 0.284 s | 0.285 s | within noise |

`sgr_per_cell`'s saving is mostly on the scrollback packer thread, so it
shows up as CPU time, not ingest wall time. Peak RSS matched within the
run-to-run spread (the packer timing alone moves it by up to 20 MB on the
same binary). Output digests matched for every `bench_vt_shapes`,
`bench_history` and `bench_hover` section except `combining_read`, whose
digest differs between runs of the baseline binary too.

Candidates looked at and not changed:

- `erase_display` fill (16% of `erase_edit`): already limited to each row's
  occupancy watermark, and the remaining work is the erase itself.
- Search over 138k history rows (`bench_history search_*`): dominated by row
  materialization. No local win without a structural change.
- Cmd+hover link detection (`bench_hover`, about 100-200 us/call on wrapped
  JSON): rebuilds the line text on every call. Caching it across pointer
  moves would need invalidation in `noa-app`, and the path only runs while
  the link modifier is held.
- OSC 8 dedupe still allocates the URI `String` before the registry lookup
  (malloc/free is about 6% of `osc_links`). Avoiding that needs a
  borrowed-key lookup that std's `HashMap` lacks.
- Swapping SipHash for a faster unkeyed or weakly keyed hasher was rejected:
  style and hyperlink keys come from program output, so it would weaken
  HashDoS resistance.

## ASCII tails in mixed-text printing (2026-11-28)

Scope: one `noa-grid` ingest-path change, found by profiling
`bench_throughput` (80x24 mixed plain/SGR/CUP flood, the shape the line
batches hand back to per-line replay) with callgrind. Baseline: `0a9da6d`,
same toolchain and release profile (plus `debug = "line-tables-only"` for
both sides). Machine: 4-vCPU Linux cloud container, no `perf`.

**`Screen::print_plain_text`** decoded every scalar and looked its width up
in the memoized `plain_width` table, an out-of-line call per scalar (12% of
all `bench_throughput` instructions), even for ASCII, which is always plain
and narrow. After writing a narrow ASCII scalar, the loop now writes the
ASCII bytes that follow (up to the segment end) straight from the source:
same cells, same order, same wide-pair splitting below the occupancy
watermark. Wide and non-ASCII scalars take the unchanged per-scalar steps.
Covered by the existing bulk-vs-per-scalar differential tests and the new
`bulk_ascii_tail_matches_per_scalar_over_wide_pairs_and_row_ends` (which
fails if the tail skips the wide-pair split).

Instruction counts (`valgrind --tool=callgrind`, whole process including
input generation; 3 runs per side where the counts vary):

| Workload | Baseline Ir | After Ir | Change |
| --- | ---: | ---: | ---: |
| `bench_throughput 4` | 2,099,084,933 | 1,692,465,694 | -19.4% |
| `feed_bench` 20 MiB unicode, 120x40 | 2,938.6M-2,943.3M | 2,846.5M-2,851.0M | -3.1% |
| `bench_vt_shapes combining` | 12,957.7M-12,996.6M | 12,571.6M-12,626.0M | -3.0% |
| `feed_bench` 20 MiB ASCII, 120x40 | 792,664,905-908 | 792,612,253-342 | -0.01% |
| `cjk_tui` | 4,558,595,482 | 4,558,513,088 | 0.00% |
| `scroll_region` | 3,465,852,270 | 3,465,847,486 | 0.00% |
| `tui_repaint` | 2,869,320,114 | 2,868,695,166 | -0.02% |
| `erase_edit` | 5,128.1M-5,129.7M | 5,126.4M-5,129.7M | within noise |
| `osc_links` | 6,273,513,348 | 6,262,536,873 | -0.17% |
| `sgr_per_cell` | 4,707.6M-4,901.0M | 4,850.1M-5,048.2M | see below |

`sgr_per_cell` never reaches the changed function (its text goes through
`print_ascii_str`, whose count was identical: 1,126,522,888 Ir both sides).
Its run-to-run spread of about 4% on the *same* binary comes from the
randomly keyed SipHash in the scrollback style table and the packer thread.

Wall/CPU time (8 A/B alternating runs, medians):

| Metric | Baseline | After | Change |
| --- | ---: | ---: | ---: |
| `bench_throughput 64` best-of-5 wall | 0.418 s | 0.363 s | -13.2% |
| `bench_throughput 64` process CPU | 2.780 s | 2.409 s | -13.3% |
| `tui_repaint` min wall | 97.4 ms | 97.1 ms | within noise |
| `cjk_tui` min wall | 181.8 ms | 181.8 ms | within noise |
| `sgr_per_cell` min wall | 135.6 ms | 135.5 ms | within noise |
| `bench_throughput 64` peak RSS (3 runs) | 120.9-121.0 MB | 120.9-121.0 MB | same |

Screen digests matched for every `bench_vt_shapes` section (`combining_read`
differs between runs of the baseline binary too).

Candidates looked at and not changed:

- An inlined ASCII early return in `plain_width` itself: -15% on
  `bench_throughput`, but +0.9% on `cjk_tui` (every wide scalar pays the
  extra branch), so it was replaced by the tail loop above.
- Splitting the ASCII tail into a watermark-checked prefix and an unchecked
  store loop: -0.35% more on `bench_throughput` but +0.25% on `cjk_tui`.
- The `record_shell_mark` prune probe still scans the 4096-mark buffer on
  each mark once it is full (about 7% of `osc_links`). A cached lower bound
  would need invalidating at every site that shifts marks (several, and the
  field is public), and real shells record about four marks per command.

## Local verification time (2026-12-27)

What `scripts/verify.sh` checks is unchanged; this is the time it takes.
Linux 6.18 VM, 4 CPUs (Xeon 2.1 GHz), 15 GB of memory, Rust 1.92.0,
dependencies already downloaded. Baseline: `15d0ddf`. Seconds, median
[min–max]; at least 5 runs each, 3 from no artifacts. Each changed run has an edit not
built before.

| Condition | Baseline | After |
| --- | ---: | ---: |
| `--full`, no artifacts | 2760 | 815 [795–823] |
| `--full`, nothing changed | 228 | 137 [127–160] |
| `--full`, a function in `noa-core` changed | 334 | 231 [225–259] |
| `noa-app`'s `command_palette.rs` changed | 42.3 [38.9–97.7] | 36.3 [34.8–37.8] |
| `widgets/scaffold`'s `demo.rs` changed | 22.5 [21.6–23.5] | 15.9 [15.8–17.7] |
| `cargo test -p noa-app --lib command_palette::` after that change | 7.5 [7.5–64.0] | 7.3 [7.0–7.3] |
| Disk taken by the build | 60 GB | 20 GB |

The baseline's `--full` numbers are the medians of `--part core` and
`--part widgets,preview` added up: its artifacts did not fit the disk together.
One test fails before and after, because this machine's kernel has no IPv6; the
runs pass `--no-fail-fast` to `cargo test` so that the tests after it count.

Where the time was, and what changed:

- The 13 widgets are workspaces of their own, and each compiled the same 290 or
  so dependencies. `.cargo/config.toml` gives them one build directory. The
  finished binaries stay in each widget's `target`. `cargo clean` in a widget
  now clears the shared directory too.
- `noa-app`'s build script reran after each commit (always, in a linked
  worktree) and rebuilt the crates above it. `bin/noa` embeds the commit now.
- The exhaustive tests of `noa-vt` and `noa-grid` and the widgets' software
  renderer ran unoptimized. They are optimized, with debug assertions and
  overflow checks on. Dev builds carry line tables only:
  `CARGO_PROFILE_DEV_DEBUG=full` for a debugger that shows variables.
- Ember and Workflow slept 10–25 ms before they looked again for the end of a
  git call of a few milliseconds. They start at 0.5 ms and double up to the
  old interval.
- Workflow's queue looked for a run held twice in quadratic time.

Looked at and not changed:

- Optimizing the widget crates themselves: 1–2 s less in the tests, twice the
  time to rebuild after a change.
- `cosmic-text` keeps 6 shape plans; the widgets' fallback fonts need more, so
  it makes them again. With 64 the UI tests of four widgets take about 25 s
  less. It needs a vendored or upstream change.
- Ember's `Cargo.lock` has other patch versions of about 112 crates than the
  rest: about 100 s of a build from no artifacts.

## Program output: history as text, batches of any text (2026-12-28)

Program output is seldom plain ASCII: a word is colored, a line is Japanese.
Such lines were printed cell by cell and scrolled one at a time, at half the
speed of plain ASCII or less, and every row that left the screen was written to
history at 8 bytes per cell. With history bounded at 1 MiB, plain ASCII ran
1.4 times as fast, without history 3.7 times: the writes always miss the cache.

- History rows are stored as text, one byte (ASCII) or UTF-16 unit per cell,
  plus style runs. Rows that do not fit, such as those with combining marks,
  keep the old form. `scrollback-limit` bills as before, so it keeps the same
  rows.
- Lines of any text with SGRs anywhere scroll in one batch
  (`Handler::print_text_lines`); a row that only passes through goes to history
  without being written to the screen. Lines with a tab, `CSI K` or a combining
  mark do not, nor does a pen per one or two cells.
- Blank rows are copied instead of filled per cell, and the styles and SGRs
  seen lately are looked up without hashing.

Baseline: `5a01a11`. Linux 6.18 VM, 4 CPUs (Xeon 2.1 GHz), 15 GB of memory,
release profile, `scrollback-limit` at its default.

### Parser and grid, no window

`feed_bench` on the 48 MiB files of `bench/gen_output_shapes.py`. MiB/s, median
[min-max] of 3 runs per side, alternating. CPU in seconds for two passes over the
file, all threads.

| Output | Grid, bytes per read | Baseline | After | CPU | Peak RSS, MB |
| --- | --- | ---: | ---: | ---: | ---: |
| build | 200x50, 64 KiB | 108 [106-110] | 219 [196-228] | 0.93 → 0.48 | 102 → 63 |
| ascii | 200x50, 64 KiB | 236 [218-254] | 348 [308-386] | 0.47 → 0.33 | 102 → 62 |
| source | 200x50, 64 KiB | 134 [122-136] | 155 [149-171] | 1.39 → 0.67 | 125 → 66 |
| prose | 200x50, 64 KiB | 109 [106-117] | 249 [239-260] | 1.01 → 0.42 | 113 → 68 |
| grep | 200x50, 64 KiB | 100 [89-103] | 107 [95-115] | 1.83 → 1.54 | 127 → 80 |
| tabs | 200x50, 64 KiB | 104 [96-106] | 143 [140-146] | 0.96 → 0.71 | 102 → 62 |
| build | 200x50, 4 KiB | 108 [106-112] | 136 [122-138] | 0.94 → 0.74 | 102 → 63 |
| ascii | 200x50, 4 KiB | 149 [145-150] | 218 [207-222] | 0.69 → 0.48 | 102 → 62 |
| build | 80x24, 64 KiB | 106 [104-107] | 226 [217-237] | 0.95 → 0.46 | 102 → 63 |
| source | 80x24, 64 KiB | 127 [118-140] | 153 [151-157] | 1.49 → 0.67 | 126 → 66 |
| source | 200x50, 4 KiB | 129 [120-134] | 124 [123-126] | 1.44 → 0.81 | 126 → 66 |
| **source** | **80x24, 4 KiB** | **145 [137-147]** | **123 [120-124]** | 1.30 → 0.82 | 120 → 66 |

The last row is slower: the baseline packed those rows on a worker thread, which
took 1.6 times the CPU. The pty reader fills reads to 64 KiB during a flood (over
half of them are full, the mean is 51 KB), so it is not what a flood meets.

Reading history back, same digests, two runs per side:

| `bench_history`, `bench_hover`, `bench_search_images` | Baseline | After |
| --- | ---: | ---: |
| frame from history, p50 | 30 µs | 7-12 µs |
| copy all, 138,186 rows | 119 ms | 48-50 ms |
| search, no match in most rows | 131-135 ms | 63-64 ms |
| hover on a log line in history, median | 5.8 µs | 3.4 µs |
| hover on a line of wrapped JSON in history, median | 171 µs | 177 µs |

`bench_vt_shapes`: `erase_edit` 66-68 → 75-85 MiB/s, the other sections within
noise (`combining` 88 → 91 and `cjk_tui` 127 → 130, medians of 6 alternating runs).
Digests match, except `combining_read`'s, which differs between runs of the
baseline too.

### The app

`Noa` at 200x50 under Xvfb with a software GPU (llvmpipe), which takes a good
part of the CPU time. A child writes a file, then waits for the reply to a DSR.

| Case | Baseline | After |
| --- | ---: | ---: |
| 4 windows, build log each, slowest window (3 x 2 floods) | 2275 ms [2012-2496] | 1975 ms [1741-2121] |
| — CPU, sum of peak RSS | 9.6 s, 965 MB | 8.0 s, 820 MB |
| 4 windows, source each, slowest window | 2246 ms [1949-2586] | 1715 ms [1566-1966] |
| — CPU, sum of peak RSS | 11.6 s, 1287 MB | 7.8 s, 844 MB |
| 1 window, repaint at 60 fps, reply p50 / p95 (3 x 480) | 795 / 2037 µs | 782 / 1522 µs |
| **1 window, build log (40 floods)** | **64 MB/s [52-84]** | **57 MB/s [46-68]** |
| — CPU for 8 floods | 10.8 s | 10.3 s |

**One window is slower on this VM** although Noa does less. The pty sets the
pace: a reader that throws everything away gets 64-87 MB/s. The kernel's side of
the write is what takes the time, and it includes waking an idle CPU per 4 KiB,
which a VM pays dearly. The baseline kept a CPU awake. Without Noa, the same
transport gains 12% (70 → 78 MB/s, n = 14) from an empty loop on another CPU,
and 10% (77 → 85, n = 18) when the thread that takes the data is slowed from 5 to
9 ns per byte, about this change's speed and the baseline's. Not measured on
bare metal or macOS. Spinning would win the number back for the CPU it costs, so
it was not done.

### Tried and dropped

- Handing the rows of short batches to the pack worker: 80 → 32-50 MiB/s and up
  to 4 times the CPU. The rows move between cores.
- More block comparisons in the 8-byte packer: no change; the writes are the
  limit, not the instructions.
- Batching a pen per cell or two (`sgr_per_cell`): 175 → 90 MiB/s, hence the cutoff
  by density.
- In the pty reader, waiting for `FIONREAD` or pausing 3-50 µs before a read:
  within noise, up to a third more reader CPU.

Two mistakes worth not repeating: files with bare LFs draw a staircase when no
pty adds the CR, and the baseline's `feed_bench` ignored the new read size
argument, so its first 4 KiB numbers were 64 KiB numbers.
