# Height-growth oracle audit

## Baseline and commands

Production baseline: `99fe59ceff82b660033278c53b0cacee70f35bf3`.
Only the new `crates/noa-grid/tests/resize_height_properties.rs` test file was
copied into the detached baseline; its production sources were not modified.

```sh
NOA_HEIGHT_SEEDS=20000 NOA_HEIGHT_STEPS=400 \
  cargo test --manifest-path ../Noa-baseline/Cargo.toml -p noa-grid \
  --test resize_height_properties -- --nocapture --test-threads=1
```

The corrected oracle reports two failures and three passes on this baseline:
`growth_keeps_wide_wrap_filler` and `generated_height_growth` fail on
`row_cells`; `growth_keeps_cursor_on_wide_spacer`, the 3,456-case bounded
enumeration, and the regression for the corrected selection oracle pass.
Full output: `baseline-properties.log` in this directory. The compiler,
baseline commit and source blob hashes are in `baseline-seed-1-metadata.txt`.

To reproduce the fixed wide-pad failure from the repository root, create a
fresh sibling worktree and copy the exact same test file into it:

```sh
git worktree add --detach ../Noa-height-baseline 99fe59ceff82b660033278c53b0cacee70f35bf3
cp crates/noa-grid/tests/resize_height_properties.rs \
  ../Noa-height-baseline/crates/noa-grid/tests/resize_height_properties.rs
cargo test --manifest-path ../Noa-height-baseline/Cargo.toml -p noa-grid \
  --test resize_height_properties growth_keeps_wide_wrap_filler -- --exact --nocapture
```

The final command is expected to exit with status 101: its single test fails
on `row_cells`, showing a `WIDE_PAD` cell replaced by an ordinary blank.
The worktree's production code stays at the recorded baseline. The same test
passes on the optimized checkout.

## Confirmed implementation counterexample

At 4 columns and 2 rows, feed `abc界Z\r\n2`, then grow to 3 rows. The first
retained row initially ends in a `WIDE_PAD` cell. The old same-width path
materializes all rows through `collect_reflow_cells`, removes that filler,
then `reflow_cells` fills the last cell with an ordinary blank. It restores
`wrapped` but not `WIDE_PAD`. This violates the unchanged-width cell-preservation
contract and introduces a literal space into later copy/search/reflow.

The generated test independently found the same property failure using seed 1
(first found with 128 generated operations, then rechecked with the full
20,000-seed × 400-operation campaign settings) and shrank it to three operations:

```text
2 8
0 19087 60591
2 52756 46975
20 53851 2914
```

The first line is `(columns, initial rows)`; every following line is
`(operation kind, a, b)`. The operation decoder is in the test source.
Both original and minimal traces are preserved in this directory as
`baseline-seed-1-{original,minimal}.txt`. The shrinker deletes
chunks and then individual operations until no single deletion reproduces the
same failed property. It reruns the reduced input and checks that the failed
property is still `row_cells`. This is 1-minimal, not globally shortest.

Replay the saved reduced trace on the current checkout with:

```sh
NOA_HEIGHT_REPLAY=docs/reports/height-only-resize/counterexamples/baseline-seed-1-minimal.txt \
  cargo test -p noa-grid --test resize_height_properties generated_height_growth -- --nocapture
```

Relative trace/output paths resolve from the repository root even though Cargo
runs integration tests with the package directory as their working directory.
`final-replay.log` records this command passing on the optimized implementation.

## Rejected hypothesis

Inspection initially suggested that a cursor on a wide character's spacer
might move to its lead cell during the old row reconstruction. The concrete
test (`A\r\nB\r\n界x`, move to row 2 column 2, save, grow height 2 to 3)
passes on the baseline. `reflow_cells` records distinct positions for both
cells of a wide character. This is not a confirmed bug; the case remains as a
preservation regression test.

## Corrected test-oracle premise

The first draft asserted that selection text must be unchanged by *every*
height increase. Seed 3 found a counterexample to that test premise:

```text
15 2
4 24799 40253
10 36407 8417
4 43938 6840
4 62045 49020
```

The sequence grows an empty screen, selects rows, shrinks it so part of the
selection lies outside retained storage, then grows it again. The selected
coordinates survive the shrink. Added blank rows now fall within that
selection, so its copy result can change from `None` to newlines/spaces while
all previously retained cells are correctly preserved.

The generator and the input were not filtered. Instead, the oracle now builds
the complete expected `Vec<Row>` after growth and computes the expected copy
text from those rows using an independent full-cell traversal. It obeys
documented soft-wrap joining, skips wide spacers and the final wide-wrap
filler, and trims blank tails only for complete unwrapped row selections.
It does not use the production occupancy-watermark shortcut. Selection
coordinates themselves are still required to remain identical.

After correcting the premise, the same baseline test campaign was rerun from
seed 1 and found the genuine wide-pad defect described above. Final code must
be tested using this same corrected oracle. The initial `selected_text`
failure must not be counted as an implementation bug.

## Evidence scope

The vector model specifies only same-width height growth. Printing, shrinking,
limit changes, selection/search, alt-screen switches, and viewport operations
are generated to produce reachable states around growth. Their full semantics
are not independently reimplemented by this harness.

`after_feed` and `after_trim` counters describe public setup operations, not a
proof of the private scrollback representation. Tests of pending/sealing/open/
packed/compressed storage tiers belong to the scrollback unit tests.

## Final campaign

```sh
NOA_HEIGHT_SEEDS=20000 NOA_HEIGHT_STEPS=400 \
  cargo test --release -p noa-grid --test resize_height_properties \
  -- --nocapture --test-threads=1
```

The run in `final-properties.log` passes all five tests with no skips. The
generated campaign performs 8,000,000 operations and checks 317,353 growths:
58,250 pull history, 45,019 exhaust it, 183,925 have the cursor above the
bottom, 111,707 include soft wraps, and 15,705 include wide-wrap fillers.
Growth checks include saved cursors (301,885), selections (52,793), installed
searches (65,685), and retained snapshots (295,250). The counters overlap;
they are observations of reached states, not percentages of all possible
states. Every one of the 24 operation kinds executes.

Seeds and generated operation triples are fixed. Background packing-worker
completion timing can change the reached states around retention and therefore
some state counters between runs; the values above are the observations in the
final saved log. The test requires the named domains to be reached, not these
exact counter totals. Every growth is checked against the vector model built
from that execution's actual pre-state. This does not enumerate every possible
worker schedule.

The separate finite enumeration covers exactly 3,456 combinations: widths
1–4, old heights 1–4, retained history lengths 0–8, growth amounts 1–4,
three full-width row patterns (ASCII, styled wide characters with an ASCII
cell for odd widths, combining text), and two cursor setups. For height 1,
the setups share the same row but differ in the pending-wrap latch.
This family has no soft-wrapped rows; those are covered by the explicit
wide-pad regression and the generated campaign. It establishes a bounded
check over this family, not a formal proof for arbitrary terminals.
