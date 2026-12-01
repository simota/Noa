# VT core parity with Ghostty v1.3.1 (2026-12-01)

## Wall

Parity with Ghostty could not be measured or claimed. The only Ghostty
reference was an unpinned `ghostty-web` build that reported text, colours
and eight flags but not the cursor, soft-wrap flags, underline styles or
colours. Against it, 391 of the shrunk divergences from 2,000 random control
sequences (seed 11) were distinct, and 7 fixtures were declared `unverified`
or `harness` because the reference could not decide.

## Goal and completion criteria

- The oracle compares noa with a pinned, released Ghostty (v1.3.1,
  `@wterm/ghostty` 0.6.1, sha512-pinned): cells, widths, colours, flags,
  underline style and colour, cursor and soft-wrap flags.
- No fixture is `unverified` against Ghostty; each remaining difference is a
  `gap`, `harness`, `extension` or `defect` with evidence.
- Differential fuzzing finds no divergence over at least 200,000 random
  cases, with the vocabulary widened to DECSLRM, origin/insert/autowrap
  modes, mode 2027, RIS and underline styles. Only controls behind a
  declared divergence are left out.
- Existing tests pass; changed expectations cite the Ghostty behavior.

## Result

- 150 fixtures: 147 match Ghostty v1.3.1, 3 declared (below).
- Fuzz: 80 runs (60 seeds x 3,000 cases of 12 tokens, 20 seeds x 2,000
  cases of 30 tokens), 220,000 cases, 0 divergences, 0 errors.
- xterm: 125 match, 25 declared `reference:` (xterm differs from Ghostty),
  1 `gap`.

## Remaining differences from Ghostty v1.3.1

- `gap`: DECSCA/SPA/EPA protected cells (`decsca_selective_erase`). Needs a
  per-cell protected bit; `CellAttrs` (u16) is full and `Cell` is pinned at
  24 bytes, with snapshot persistence and scrollback packing reading
  `attrs` as u16. Options: re-encode the mutually exclusive width or
  underline-style flags into fewer bits, or widen `CellAttrs` with a
  snapshot format version.
- `extension`: DECSTR. Ghostty v1.3.1's stream logs it as unimplemented.
- `defect`: TBC 0 toggles the stop in Ghostty v1.3.1. noa clears it.

## Not verified

- Rendering of the changed state, such as a styled wide-wrap filler cell, a
  margin-split wide half keeping its style, or a blank row marked as
  wrapped. There is no automated GUI check.
- Replies and overline against Ghostty. The export layer writes its own
  replies; these are compared against xterm only.

## Next

1. Close the DECSCA gap (cell format decision above), then add `CSI " q`,
   `ESC V/W` and `CSI ? J/K` to the fuzz vocabulary.
2. When a newer Ghostty release is packaged, bump the pinned package and
   integrity in `scripts/parity-oracle.sh` and rerun the fixtures and fuzz.
