# Height-only resize: fixed acceptance contract

Recorded before production changes, against
`99fe59ceff82b660033278c53b0cacee70f35bf3` (v0.9.33; 955 reachable commits).
The initial worktree was clean. The baseline remains in a detached worktree.

## Goal and scope

The user supplied a methodology and asked us to choose a valuable concrete
challenge from the current code. The chosen challenge is **100× lower elapsed
time for a height-only terminal growth with a large retained history**, while
preserving the operation's existing documented semantics. This is not a claim
about all terminal operations or GUI frame latency. Halving the whole codebase
and converting every historical bug are not selected goals.

| Item | Fixed definition |
| --- | --- |
| Primary workload | `Terminal::resize`, 120 columns, 40 → 41 rows, cursor on the last row, exactly 100,000 retained history rows |
| Input | Deterministic numbered ASCII log lines with eight foreground colors; same generator before/after |
| Retention | 64 MiB byte limit, unlimited line count; no limit/configuration changes in the timed interval |
| Initialization | Fresh terminal per sample; feed in 64 KiB chunks; settle deferred packing with `trim_memory` before timing |
| Timing | Monotonic `Instant`, completed synchronous resize only; setup, fingerprints and destruction excluded |
| Samples | 3 unreported warm-ups, then 31 samples, all raw samples retained |
| Resources | Same Linux host, Rust 1.92.0, release profile, one caller, no concurrent build/test/benchmark jobs |
| Acceptance | Baseline median / final median ≥ 100, **and** baseline minimum / final maximum ≥ 100 |
| Controls | 0, 1, 1,000 and 100,000 history rows; growth by 1 and 40; a retained immutable search snapshot; deferred and compressed history in correctness tests |
| Correctness | Exact surviving cells (text, color, attributes, combining tails, links), wrap flags, order, cursor and saved cursor, selection/search coordinates, viewport and limits; snapshot contents stay immutable |
| Detection | Independent vector model, generated operation sequences, fixed regression inputs, historical pre-fix or explicitly labeled mutation checks |
| Generated coverage | Reproducible 20,000 seeds × 400 operations; bounded finite-state checks where appropriate; no claim of unrestricted formal verification |
| Completion | Performance threshold plus required correctness checks pass on the same final source state; existing applicable tests and lint/format pass; limitations and commands recorded |

## Primary uncertainty and experiment

Observation: `Screen::resize` calls `resize_with_reflow(..., false)` when only
height grows and the cursor is at the bottom. This materializes and repacks all
history even though no column or stored coordinate needs to change.

Hypothesis: moving only the required history suffix into the live grid, without
rebuilding the immutable prefix, removes work proportional to total history.
The hypothesis fails if the fixed measurement cannot meet the threshold or if
the suffix move violates any maintained contract.

Before implementation, run the unchanged production code with the new benchmark
and the existing grid tests. Preserve raw output and source/toolchain hashes.

## Specification and evidence boundaries

- Height growth at the bottom pulls `min(growth, history_length)` newest history
  rows before the old live rows, and adds default blanks only when history is
  exhausted. Growth above the bottom appends blanks without pulling history.
- Same-width growth preserves retained storage coordinates, including wide-wrap
  filler cells. If the baseline violates this documented contract, record a
  separate counterexample rather than copying the defect into the oracle.
- Byte accounting is the scrollback's documented deterministic estimate, not
  actual resident memory; page-granular line limits may retain a partial page
  beyond the configured line count. No contract is weakened to obtain speed.
- The historical population is the resize/history changes traced in this
  investigation, not all bugs in the 955-commit repository.
- New dependencies, Cargo.lock, vendor, release and verification gate files
  remain subject to AGENTS.md; this work requires no changes to them.
- Headless tests do not establish macOS/Wayland GUI behavior or GPU rendering.
  Any unavailable required checks are reported as unresolved, never passed.
