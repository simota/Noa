# noa-parity: screen-dump parity harness

Fixture-based regression tests for the fidelity core (`noa-vt` + `noa-grid`).
Each fixture feeds a raw byte stream through the real parse→state pipeline
(`noa_vt::Stream` → `noa_grid::Terminal`) and pins the resulting screen as a
plain-text dump. The same fixture inputs are also replayed in a real xterm
by the reference oracle (below), so an expectation is checked against an
independent terminal, not only against noa's own earlier output.

```bash
cargo test -p noa-parity                      # run all fixtures + unit tests
NOA_PARITY_BLESS=1 cargo test -p noa-parity   # rewrite diverging ## expect: sections
```

## Fixture format

One file per behavior under `fixtures/<name>.txt`:

```
## cols: 10
## rows: 3
## mode: text
## input:
0123456789A
## expect:
0123456789
A

# cursor: 1,1
## why:
Autowrap boundary: the 11th character resolves the pending wrap ...
```

- `## cols:` / `## rows:` set the grid size (required, > 0).
- `## mode:` is `text` or `attrs` (see dump formats below).
- `## input:` holds the bytes fed to the terminal. Each line is unescaped and
  concatenated; **line-end newlines are never part of the input** (write `\r`
  `\n` explicitly). Escapes: `\e` (ESC), `\r`, `\n`, `\t`, `\\`, `\xNN` (one
  raw byte from two hex digits). Everything else is literal UTF-8, so CJK and
  other multibyte text goes in directly.
- `## expect:` is the expected dump, verbatim. Trailing blank lines are
  ignored (both dump modes end with the `# cursor:` line). Dump lines must
  not start with `## `, which is reserved for section markers.
- `## why:` is required free text: which xterm/Ghostty behavior the fixture
  pins, and any known noa gap the expectation deliberately records.
- `## divergence:` is optional: why the outcome is known to differ from the
  reference oracle, starting with `reference:`, `gap:` or `unverified:` (see
  "Declaring a divergence").

## Dump formats

### `text` mode

One line per grid row of the **active** screen (primary or alt), top to
bottom:

- trailing blank cells are trimmed from each line;
- a wide (CJK) cell prints its scalar once (the trailing spacer cell is
  skipped);
- combining marks are emitted attached to their base cell.

The dump ends with a cursor line (0-based row/column):

```
# cursor: <row>,<col>
# cursor: <row>,<col> (pending-wrap)    ← deferred-wrap latch (xenl) set
```

### `attrs` mode

For SGR verification. One line per run of consecutive, identically-styled,
non-default cells (a fully default cell — blank, unstyled — breaks the run
and is never dumped):

```
<row>: [<x0>-<x1>] "<text>" fg=<color> bg=<color> ul=<color> attrs=<flag+flag>
```

- `<row>`, `<x0>-<x1>`: 0-based row and inclusive column range.
- `"<text>"`: the run's visible text (`\` and `"` are backslash-escaped).
  Wide cells fold lead + spacer into one run, so a range wider than the text
  is how the dump encodes wideness (e.g. a double-width CJK glyph such as `[0-1] "漢"`).
- `fg=` / `bg=`: omitted when default; palette colors as the bare index
  (`fg=196`), truecolor as `#rrggbb`.
- `ul=`: underline color, omitted when unset.
- `attrs=`: omitted when empty; `+`-joined flags: `bold faint italic
  underline blink inverse invisible strike overline double-underline
  curly-underline dotted-underline dashed-underline`.

Blank cells carrying only a background (BCE) are dumped: that is the point.
The same `# cursor:` line terminates the dump.

## Bless workflow

1. Add a fixture with headers, `## input:`, an **empty** `## expect:`
   section, and the `## why:` rationale.
2. `NOA_PARITY_BLESS=1 cargo test -p noa-parity` fills in the expect section
   (only that section is rewritten; every other byte is preserved).
3. **Review the blessed dump line by line against xterm/Ghostty semantics**
   before committing: bless records what noa *does*, not what is *correct*.
   If noa is known-divergent, keep the fixture and say so in `## why:` so the
   future fix shows up as a deliberate re-bless.

## Reference oracle: noa vs a real xterm

Blessed expectations only catch regressions: `bless` records what noa does,
so a behavior noa got wrong from the start passes forever. The oracle
replays every fixture's `## input:` in noa **and in a real xterm** and diffs
the two outcomes:

```bash
scripts/parity-oracle.sh                                   # every fixture (~5 s)
scripts/parity-oracle.sh -v tests/parity/fixtures/rep.txt  # some, with diffs
```

It needs `xterm` and an X display; without `DISPLAY` the script runs it
under `xvfb-run`. It is not part of `scripts/verify.sh` or CI. Exit status:
0 = every fixture matches or diverges as declared, 1 = an undeclared or
stale divergence or a case that could not run, 2 = xterm or a display is
unavailable (nothing was compared, which is never reported as a pass).

xterm stands in for Ghostty, which follows xterm as its VT reference; a
headless Ghostty is not available to the harness yet. Where the two are
known to differ, the fixture says so (below).

### What is compared

After the case bytes, both sides receive `CSI 6 n` (CPR) and `CSI 5 n`, so
each outcome is:

- every row of the active screen: the characters (combining marks attached,
  a wide character once) and each cell's rendition: bold, faint, italic,
  underline, double underline, blink, inverse, invisible, strike, and
  foreground/background as default, palette index or `#rrggbb`;
- the CPR reply (margin-relative under DECOM, as applications see it);
- every reply the case itself provoked (DSR, DECRQM, DECRQSS, DA, …).

xterm's side comes from its media-copy screen print (`CSI 0 i` with
`printAttributes: 2`, full-screen extent) plus the replies it sends to the
child program running the case. Resources are pinned (UTF-8, no
precomposition, no bold-as-bright colors).

### What it cannot see

- The deferred-wrap latch and the exact cell width: only their effects on
  later output and on the CPR show.
- Trailing blank cells: xterm's print omits erased cells even when they carry
  a background (BCE), and noa cannot tell an erased cell from a written
  space, so trailing spaces without attribute flags are dropped on both
  sides. A trailing *written* plain space after a flags-only style (bold,
  inverse, …) is printed by xterm and therefore shows as a divergence; write
  such fixtures differently.
- The end of a flags-only style: xterm's print never emits the change from a
  style with flags but default colors back to a plain cell (`X ESC[1m Y
  ESC[0m Z` prints `Z` as bold). The oracle applies the same encoding to
  noa's cells (`Snapshot::as_xterm_prints`), so this neither invents nor hides
  a divergence in any other facet.
- Anything xterm does not implement: overline, curly/dotted/dashed underline,
  underline color, Kitty protocols, grapheme clustering (mode 2027), OSC 8.

### Declaring a divergence

A fixture whose outcome is known to differ from xterm carries a
`## divergence:` section that starts with its kind:

- `reference:` xterm itself differs from Ghostty here, and noa follows
  Ghostty (say how that is known);
- `gap:` noa lacks a behavior Ghostty has: open parity work;
- `unverified:` xterm differs and Ghostty's behavior is not confirmed, so
  it is not known which side is right.

The oracle lists declared divergences by kind. A declared fixture that
starts matching is reported as `STALE` and fails, so notes cannot outlive
the divergence they describe.

## Future: Ghostty oracle, esctest2, vttest

- Ghostty oracle: a second backend next to `src/xterm.rs` that produces the
  same `Snapshot` from Ghostty's VT core would turn every `unverified:`
  note into a decided case.
- esctest2: its per-sequence assertions map onto small fixtures;
  a converter can emit this format directly.
- vttest: interactive menus don't convert directly, but captured
  byte transcripts of individual vttest screens can be checked in as
  fixtures once scraped.
