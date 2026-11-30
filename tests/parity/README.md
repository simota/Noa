# noa-parity: screen-dump parity harness

Fixture-based regression tests for the fidelity core (`noa-vt` + `noa-grid`).
Each fixture feeds a raw byte stream through the real parse→state pipeline
(`noa_vt::Stream` → `noa_grid::Terminal`) and pins the resulting screen as a
plain-text dump. The same fixture inputs are also replayed in a real xterm
and in Ghostty's own VT core by the reference oracle (below), so an
expectation is checked against independent terminals, not only against
noa's own earlier output.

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
  xterm reference, starting with `reference:`, `gap:` or `unverified:` (see
  "Declaring a divergence").
- `## ghostty-divergence:` is optional: the same for the Ghostty reference,
  starting with `gap:`, `harness:` or `unverified:` (see "Ghostty
  reference").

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
under `xvfb-run`. Neither reference is part of `scripts/verify.sh` or CI.
Exit status:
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

## Ghostty reference: noa vs Ghostty's own VT core

```bash
scripts/parity-oracle.sh --reference ghostty                       # every fixture (<1 s)
scripts/parity-oracle.sh --reference ghostty -v tests/parity/fixtures/rep.txt
scripts/parity-oracle.sh --reference ghostty --fuzz 1000 --seed 7  # random cases
```

xterm is a stand-in. This reference runs Ghostty's terminal core itself:
the `ghostty-web` npm package compiles Ghostty's `Terminal`/`Screen`/stream
source to WebAssembly behind a small C API. The script fetches the pinned
version with `npm pack` into `target/parity-ghostty/`, refuses it unless its
sha512 matches the pinned npm integrity, and `ghostty/driver.mjs` runs it
under Node, one fresh wasm instance per case (terminals created one after
another in one instance were seen to share cells). It needs `node` and
`npm`; without them, or when the fetch or the hash check fails, it exits 2
and compares nothing. Nothing of Ghostty is vendored or linked into noa.

### What is compared

The wasm API reports every cell of the active screen (codepoints, width,
resolved foreground/background RGB, eight style flags) and the replies the
core writes back, so `Snapshot::as_ghostty_reports` projects both sides to:

- every cell with its text and colours, including trailing erased cells
  with a background: background colour erase is compared here, unlike
  against xterm;
- colours as `default`, palette index or `#rrggbb`: the driver configures
  sentinel default colours and base palette entries outside the 256-colour
  table, and an RGB equal to a table entry (16-255) names that entry on both
  sides;
- the flags bold, faint, italic, underline (every style), blink, inverse,
  invisible and strike;
- the CPR probe and only CPR and `CSI 0 n` replies: the build answers no
  other query (DA, DECRQM, DECRQSS, XTVERSION, OSC queries).

It cannot see overline, the underline style or colour, any other reply, or
the deferred-wrap latch (only its effects).

### Declaring a Ghostty divergence

`## ghostty-divergence:` starts with:

- `gap:` noa lacks a behavior Ghostty has: open parity work;
- `harness:` the reference build or its API differs from the shipping
  Ghostty here (say how that is known), e.g. its stream ignores DECSTR and
  its RIS leaves stale alternate-screen cells;
- `unverified:` Ghostty's reference build differs from xterm here and noa
  follows xterm. The build's Ghostty version is not pinned (`ghostty-web`
  does not report it), so whether shipping Ghostty behaves the same is not
  confirmed. Pinning that version would decide these.

As with xterm, a declared fixture that starts matching is `STALE`.

### Differential fuzzing

`--fuzz N` generates `N` random cases (seeded, `--seed`, `--fuzz-len`
tokens each) from everyday controls: text with wide and combining
characters, C0 controls, cursor motion, erase/insert/delete, scroll regions,
tabs, modes, SGR, save/restore and the alternate screens. Each case is run
in noa and in Ghostty, and every divergence is shrunk to a minimal token
sequence and printed once. RIS and the sequences behind a declared Ghostty
divergence (DECSCA, DECSTR, DECSLRM) are not generated.

A Ghostty divergence alone does not prove noa wrong (see `unverified:`
above). Triage replays the shrunk cases in xterm too:

```bash
scripts/parity-oracle.sh --reference ghostty --fuzz 1000 --seed 1 --fuzz-out /tmp/fz
scripts/parity-oracle.sh /tmp/fz/*.txt      # which also differ from xterm
```

A case that differs from both references, with xterm and Ghostty showing the
same outcome, is a noa bug; fix it and keep the shrunk case as a fixture. A
case only Ghostty differs on belongs to one of the classes declared
`unverified:` above, or is a new one to declare.

## Future: esctest2, vttest

- esctest2: its per-sequence assertions map onto small fixtures;
  a converter can emit this format directly.
- vttest: interactive menus don't convert directly, but captured
  byte transcripts of individual vttest screens can be checked in as
  fixtures once scraped.
