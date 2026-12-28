// ── ground-state line-batch (`Handler::print_ascii_lines`) equivalence ──
//
// `Stream::feed` hands whole complete-line spans to
// `Terminal::print_ascii_lines`, which applies them as one batched scroll
// (`Screen::apply_ascii_line_batch`). These differential tests pin the
// contract that the batched path leaves observable state identical to the
// per-action path: the reference terminal is fed one byte per
// `Stream::feed` call, which can never see two complete lines in one chunk
// and therefore never batches.

fn feed_per_byte(t: &mut Terminal, s: &mut Stream, bytes: &[u8]) {
    for b in bytes {
        s.feed(std::slice::from_ref(b), t);
    }
}

/// Compare every observable piece of screen state between the batched and
/// per-byte terminals.
fn assert_batch_state_matches(
    label: &str,
    batched: &mut Terminal,
    scalar: &Terminal,
    scalar_shift: usize,
) {
    batched.primary.trim_memory();
    let shift = batched.primary.take_scroll_shift();
    assert_eq!(shift, scalar_shift, "{label}: scroll_shift");
    let (b, s) = (batched.active(), scalar.active());
    assert_eq!(
        (b.cursor.x, b.cursor.y, b.cursor.pending_wrap),
        (s.cursor.x, s.cursor.y, s.cursor.pending_wrap),
        "{label}: cursor"
    );
    assert_eq!(b.scrollback_len(), s.scrollback_len(), "{label}: scrollback_len");
    assert_eq!(b.rows_evicted(), s.rows_evicted(), "{label}: rows_evicted");
    assert_eq!(b.viewport_offset(), s.viewport_offset(), "{label}: viewport_offset");
    assert_eq!(b.selection, s.selection, "{label}: selection");
    assert_eq!(b.last_printed(), s.last_printed(), "{label}: last_printed");
    assert_eq!(b.total_rows(), s.total_rows(), "{label}: total_rows");
    for y in 0..s.total_rows() {
        let br = b.absolute_row(y).expect("row in range");
        let sr = s.absolute_row(y).expect("row in range");
        assert_eq!(br.wrapped, sr.wrapped, "{label}: row {y} wrapped");
        if br.cells != sr.cells {
            for (x, (bc, sc)) in br.cells.iter().zip(&sr.cells).enumerate() {
                assert_eq!(bc, sc, "{label}: row {y} col {x}");
            }
        }
    }
    for (y, (br, sr)) in b.grid.iter().zip(&s.grid).enumerate() {
        assert_eq!(br.dirty, sr.dirty, "{label}: grid row {y} dirty");
        assert_eq!(br.occupied(), sr.occupied(), "{label}: grid row {y} occupancy");
    }
}

/// Feed `setup` then `body` into a per-byte reference terminal and into
/// batched terminals at several chunkings, asserting identical final state.
/// `prep` runs on each terminal between setup and body (limits, selection,
/// viewport, dirty-flag resets).
fn assert_line_batch_equivalence(
    label: &str,
    cols: u16,
    rows: u16,
    setup: &[u8],
    prep: impl Fn(&mut Terminal),
    body: &[u8],
) {
    let mut scalar = Terminal::new(GridSize::new(cols, rows));
    let mut ss = Stream::new();
    feed_per_byte(&mut scalar, &mut ss, setup);
    prep(&mut scalar);
    feed_per_byte(&mut scalar, &mut ss, body);
    scalar.primary.trim_memory();
    let scalar_shift = scalar.primary.take_scroll_shift();

    for &chunk in &[usize::MAX, 4096, 97, 33] {
        let mut batched = Terminal::new(GridSize::new(cols, rows));
        let mut bs = Stream::new();
        feed_per_byte(&mut batched, &mut bs, setup);
        prep(&mut batched);
        if chunk == usize::MAX {
            bs.feed(body, &mut batched);
        } else {
            for c in body.chunks(chunk) {
                bs.feed(c, &mut batched);
            }
        }
        assert_batch_state_matches(
            &format!("{label} chunk={chunk}"),
            &mut batched,
            &scalar,
            scalar_shift,
        );
    }
}

/// `lines` printable-ASCII lines of varied lengths (`0..cols + 20`-ish,
/// including widths that soft-wrap) each ending with `term`.
fn line_flood(lines: usize, term: &str, seed: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..lines {
        let len = (i * 7 + seed) % 100;
        for k in 0..len {
            out.push(b'a' + ((i + k) % 26) as u8);
        }
        out.extend_from_slice(term.as_bytes());
    }
    out
}

fn no_prep(_t: &mut Terminal) {}

fn clear_dirty(t: &mut Terminal) {
    for row in &mut t.primary.grid {
        row.dirty = false;
    }
}

#[test]
fn line_batch_matches_per_byte_for_crlf_floods() {
    assert_line_batch_equivalence(
        "crlf flood",
        80,
        24,
        b"",
        clear_dirty,
        &line_flood(120, "\r\n", 0),
    );
    // Widths hugging the wrap boundary: cols-1 / cols / cols+1.
    let mut body = Vec::new();
    for len in [79usize, 80, 81, 79, 80, 81, 0, 1] {
        body.extend(std::iter::repeat_n(b'w', len));
        body.extend_from_slice(b"\r\n");
    }
    assert_line_batch_equivalence("crlf wrap-boundary widths", 80, 24, b"", no_prep, &body);
}

#[test]
fn line_batch_matches_per_byte_for_bare_lf_floods() {
    // Bare LF without LNM: the cursor column carries across lines (staircase
    // output) and long lines soft-wrap mid-batch.
    assert_line_batch_equivalence(
        "bare-lf flood",
        80,
        24,
        b"",
        no_prep,
        &line_flood(120, "\n", 3),
    );
    // The drain benchmark shape: full-width-ish lines, bare LF.
    let mut body = Vec::new();
    for len in [79usize, 80, 81, 81] {
        for _ in 0..30 {
            body.extend(std::iter::repeat_n(b'd', len));
            body.push(b'\n');
        }
    }
    assert_line_batch_equivalence("bare-lf full-width flood", 80, 24, b"", no_prep, &body);
}

#[test]
fn line_batch_matches_per_byte_with_linefeed_newline_mode() {
    assert_line_batch_equivalence(
        "lnm flood",
        80,
        24,
        b"\x1b[20h",
        no_prep,
        &line_flood(80, "\n", 5),
    );
}

#[test]
fn line_batch_matches_per_byte_for_empty_and_boundary_line_counts() {
    assert_line_batch_equivalence(
        "empty lines",
        80,
        24,
        b"",
        no_prep,
        b"\n\n\n\r\n\r\nhi\n\n\r\nlast\r\n\n",
    );
    // Line counts around the region height on a small grid (L = 4): the
    // batch's seal/rotate/fill split shifts shape at K = L-1, L, L+1.
    for n in 1..=10usize {
        assert_line_batch_equivalence(
            &format!("small grid {n} lines"),
            10,
            4,
            b"",
            clear_dirty,
            &line_flood(n, "\r\n", 1),
        );
    }
}

#[test]
fn line_batch_matches_per_byte_with_sgr_pen_and_bce() {
    let mut body = Vec::new();
    for i in 0..60usize {
        if i % 4 == 0 {
            body.extend_from_slice(b"\x1b[31;44;1m");
        }
        if i % 4 == 2 {
            body.extend_from_slice(b"\x1b[0m");
        }
        body.extend(std::iter::repeat_n(b'c', (i * 5) % 90));
        body.extend_from_slice(b"\r\n");
    }
    assert_line_batch_equivalence("sgr+bce flood", 80, 24, b"", no_prep, &body);
}

#[test]
fn line_batch_matches_per_byte_for_scroll_regions() {
    // Partial region (top > 0): records no scrollback; pass-through rows
    // are dropped rather than sealed.
    assert_line_batch_equivalence(
        "partial region",
        80,
        24,
        b"\x1b[3;10r\x1b[10;1H",
        no_prep,
        &line_flood(60, "\n", 2),
    );
    // Top-anchored region shorter than the screen: records scrollback but
    // is not a pure viewport translation; tracked points shift per scroll.
    assert_line_batch_equivalence(
        "top-anchored region with selection",
        80,
        24,
        b"\x1b[1;10r\x1b[10;1H",
        |t| {
            t.primary.set_selection(
                crate::selection::SelectionPoint::new(2, 12),
                crate::selection::SelectionPoint::new(9, 14),
            );
        },
        &line_flood(60, "\r\n", 4),
    );
}

#[test]
fn line_batch_matches_per_byte_on_the_alt_screen() {
    assert_line_batch_equivalence(
        "alt screen",
        80,
        24,
        b"\x1b[?1049h\x1b[24;1H",
        no_prep,
        &line_flood(60, "\r\n", 6),
    );
}

#[test]
fn line_batch_matches_per_byte_with_scrollback_disabled() {
    assert_line_batch_equivalence(
        "scrollback limit 0",
        80,
        24,
        b"",
        |t| t.set_scrollback_limit_bytes(0),
        &line_flood(80, "\r\n", 7),
    );
}

#[test]
fn line_batch_matches_per_byte_over_wide_remnants() {
    // Wide pairs on the bottom row, cursor parked above: the replayed lines
    // march the cursor down and the batch prefix prints over the remnants
    // with the real wide-cell cleanup.
    assert_line_batch_equivalence(
        "wide remnants under the prefix",
        80,
        24,
        "\x1b[24;1H日本語漢字テスト\x1b[22;3H".as_bytes(),
        no_prep,
        &line_flood(40, "\n", 8),
    );
}

#[test]
fn line_batch_matches_per_byte_with_mixed_utf8_lines() {
    let mut body = Vec::new();
    for i in 0..40usize {
        if i % 3 == 0 {
            body.extend_from_slice("漢字ワイド行です\n".as_bytes());
        } else {
            body.extend(std::iter::repeat_n(b'm', (i * 11) % 85));
            body.extend_from_slice(b"\r\n");
        }
    }
    assert_line_batch_equivalence("mixed utf8 lines", 80, 24, b"", no_prep, &body);
}

#[test]
fn line_batch_matches_per_byte_from_a_mid_screen_cursor() {
    // Precondition fails until the replayed lines reach the region bottom,
    // then the batch takes over mid-span with a text-led prefix.
    assert_line_batch_equivalence(
        "mid-screen cursor",
        80,
        24,
        b"\x1b[5;7H",
        no_prep,
        &line_flood(50, "\r\n", 9),
    );
}

#[test]
fn line_batch_matches_per_byte_with_the_wrap_latch_set() {
    let mut setup = b"\x1b[24;1H".to_vec();
    setup.extend(std::iter::repeat_n(b'q', 80)); // exactly cols: latch engages
    assert_line_batch_equivalence(
        "pending-wrap entry",
        80,
        24,
        &setup,
        no_prep,
        &line_flood(30, "\r\n", 2),
    );
    assert_line_batch_equivalence(
        "pending-wrap entry, bare LF",
        80,
        24,
        &setup,
        no_prep,
        &line_flood(30, "\n", 2),
    );
}

#[test]
fn line_batch_matches_per_byte_inside_horizontal_margins() {
    // DECLRMM margins disqualify the batch: every line replays.
    assert_line_batch_equivalence(
        "horizontal margins",
        80,
        24,
        b"\x1b[?69h\x1b[3;60s\x1b[24;5H",
        no_prep,
        &line_flood(40, "\r\n", 3),
    );
}

#[test]
fn line_batch_matches_per_byte_with_autowrap_off() {
    assert_line_batch_equivalence(
        "autowrap off",
        80,
        24,
        b"\x1b[?7l",
        no_prep,
        &line_flood(60, "\n", 4),
    );
}

#[test]
fn line_batch_matches_per_byte_with_grapheme_clustering_on() {
    // Mode 2027 with a trailing ZWJ on the bottom row: the first replayed
    // scalar extends the cluster on both paths.
    assert_line_batch_equivalence(
        "mode 2027 cluster at entry",
        80,
        24,
        "\x1b[?2027h\x1b[24;1H👩\u{200D}".as_bytes(),
        no_prep,
        &line_flood(30, "\r\n", 5),
    );
}

#[test]
fn line_batch_matches_per_byte_with_a_pinned_viewport() {
    assert_line_batch_equivalence(
        "pinned viewport",
        80,
        24,
        &line_flood(100, "\r\n", 0),
        |t| t.primary.scroll_viewport_up(5),
        &line_flood(50, "\r\n", 1),
    );
}

#[test]
fn line_batch_matches_per_byte_with_rep_and_tabs() {
    let mut body = Vec::new();
    body.extend_from_slice(b"alpha\r\nbeta\r\n");
    body.extend_from_slice(b"\x1b[5b\r\n"); // REP repeats the batch's last scalar
    body.extend_from_slice(b"col1\tcol2\tcol3\n");
    body.extend_from_slice(&line_flood(20, "\r\n", 6));
    body.extend_from_slice(b"\x1b[3b\n");
    assert_line_batch_equivalence("rep and tabs", 80, 24, b"", no_prep, &body);
}

// ── styled (`Handler::print_sgr_ascii_lines`) batches ──────────────

/// The tbench ansi fixture shape: every line wrapped `ESC[32m … ESC[0m`.
fn tbench_ansi_flood(lines: usize, term: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..lines {
        out.extend_from_slice(b"\x1b[32m");
        let len = (i * 7) % 100;
        for k in 0..len {
            out.push(b'a' + ((i + k) % 26) as u8);
        }
        out.extend_from_slice(b"\x1b[0m");
        out.extend_from_slice(term.as_bytes());
    }
    out
}

/// The drain-staircase ansi workload shape: a rotating 6-entry palette of
/// multi-param lead SGRs (fg+bg+attr), text, `ESC[0m` reset, LF.
fn staircase_ansi_flood(lines: usize, width: usize) -> Vec<u8> {
    const PALETTE: [&[u8]; 6] = [
        b"\x1b[38;5;196;48;5;17;1m",
        b"\x1b[38;5;46;48;5;52;3m",
        b"\x1b[38;5;51;48;5;22;4m",
        b"\x1b[38;5;226;48;5;17;7m",
        b"\x1b[38;5;201;48;5;52;1m",
        b"\x1b[38;5;129;48;5;22;4m",
    ];
    let mut out = Vec::new();
    for i in 0..lines {
        out.extend_from_slice(PALETTE[i % PALETTE.len()]);
        out.extend(std::iter::repeat_n(b'#', width));
        out.extend_from_slice(b"\x1b[0m\n");
    }
    out
}

#[test]
fn sgr_line_batch_matches_per_byte_for_tbench_ansi_floods() {
    assert_line_batch_equivalence(
        "tbench ansi crlf",
        80,
        24,
        b"",
        clear_dirty,
        &tbench_ansi_flood(120, "\r\n"),
    );
    assert_line_batch_equivalence(
        "tbench ansi bare lf",
        80,
        24,
        b"",
        no_prep,
        &tbench_ansi_flood(120, "\n"),
    );
    // Wrap-boundary widths under a green pen.
    let mut body = Vec::new();
    for len in [79usize, 80, 81, 0, 1] {
        body.extend_from_slice(b"\x1b[32m");
        body.extend(std::iter::repeat_n(b'w', len));
        body.extend_from_slice(b"\x1b[0m\r\n");
    }
    assert_line_batch_equivalence("ansi wrap-boundary widths", 80, 24, b"", no_prep, &body);
}

#[test]
fn sgr_line_batch_matches_per_byte_for_staircase_palette_floods() {
    assert_line_batch_equivalence(
        "staircase palette",
        80,
        24,
        b"",
        clear_dirty,
        &staircase_ansi_flood(120, 60),
    );
    // Full-width styled lines (wrapping mid-line with the palette pen).
    assert_line_batch_equivalence(
        "staircase palette wide",
        80,
        24,
        b"",
        no_prep,
        &staircase_ansi_flood(60, 97),
    );
    // Small grid: seal/rotate/fill split around the region height.
    for n in 1..=8usize {
        assert_line_batch_equivalence(
            &format!("staircase small grid {n} lines"),
            10,
            4,
            b"",
            no_prep,
            &staircase_ansi_flood(n, 6),
        );
    }
}

#[test]
fn sgr_line_batch_matches_per_byte_when_bce_changes_mid_flood() {
    // Lines that leave the pen with a styled background at their LF (no
    // reset before the terminator) scroll a BCE blank: the batch must
    // reject them and the per-line replay must reproduce the styled
    // fresh rows exactly.
    let mut body = Vec::new();
    for i in 0..40usize {
        match i % 4 {
            0 => {
                // Sets bg, keeps it across the LF.
                body.extend_from_slice(b"\x1b[31;44mbce line");
            }
            1 => {
                // Still under bg 44 from the previous line.
                body.extend_from_slice(b"plain under bce");
            }
            2 => {
                // Resets at the tail: back to a default blank.
                body.extend_from_slice(b"\x1b[1mreset line\x1b[0m");
            }
            _ => {
                body.extend(std::iter::repeat_n(b'z', (i * 11) % 90));
            }
        }
        body.extend_from_slice(b"\r\n");
    }
    assert_line_batch_equivalence("bce churn", 80, 24, b"", no_prep, &body);
}

#[test]
fn sgr_line_batch_matches_per_byte_under_a_constant_bce_pen() {
    // The pen enters the flood with a styled background and every line
    // keeps it: all scroll blanks equal the batch entry blank, so the
    // styled batch may engage — and its sealed/filled rows must carry the
    // BCE background everywhere the scalar path puts it.
    let mut body = Vec::new();
    for i in 0..60usize {
        body.extend_from_slice(b"\x1b[1m");
        body.extend(std::iter::repeat_n(b'k', (i * 13) % 85));
        body.extend_from_slice(b"\x1b[22m\r\n");
    }
    assert_line_batch_equivalence("constant bce", 80, 24, b"\x1b[44m", no_prep, &body);
}

#[test]
fn sgr_line_batch_matches_per_byte_with_multi_unit_edges_and_lnm() {
    let mut body = Vec::new();
    for i in 0..50usize {
        if i % 2 == 0 {
            body.extend_from_slice(b"\x1b[1m\x1b[38;5;99m\x1b[4:3m");
        } else {
            body.extend_from_slice(b"\x1b[7m");
        }
        body.extend(std::iter::repeat_n(b's', (i * 9) % 70));
        if i % 3 == 0 {
            body.extend_from_slice(b"\x1b[0m\x1b[2m");
        } else {
            body.extend_from_slice(b"\x1b[m");
        }
        body.push(b'\n');
    }
    assert_line_batch_equivalence("multi-unit edges", 80, 24, b"", no_prep, &body);
    assert_line_batch_equivalence("multi-unit edges + lnm", 80, 24, b"\x1b[20h", no_prep, &body);
}

#[test]
fn sgr_line_batch_matches_per_byte_on_regions_and_alt_screen() {
    assert_line_batch_equivalence(
        "styled partial region",
        80,
        24,
        b"\x1b[3;10r\x1b[10;1H",
        no_prep,
        &staircase_ansi_flood(50, 30),
    );
    assert_line_batch_equivalence(
        "styled alt screen",
        80,
        24,
        b"\x1b[?1049h\x1b[24;1H",
        no_prep,
        &tbench_ansi_flood(50, "\r\n"),
    );
    assert_line_batch_equivalence(
        "styled scrollback off",
        80,
        24,
        b"",
        |t| t.set_scrollback_limit_bytes(0),
        &staircase_ansi_flood(60, 40),
    );
}

#[test]
fn apply_sgr_ascii_line_batch_engages_and_consumes_whole_spans() {
    // Direct engagement pin for the styled batch: per-line templates land
    // on the grid rows and the styled span is consumed wholesale (not a
    // permanent per-line fallback).
    let mut t = Terminal::new(GridSize::new(80, 24));
    let mut s = Stream::new();
    s.feed(b"\x1b[24;1H", &mut t);
    let data = b"\n\x1b[32mgreen\x1b[0m\r\n\x1b[1;44mbold\x1b[0m\n";
    let consumed = t.primary.apply_sgr_ascii_line_batch(data, true, false, false);
    assert_eq!(consumed, data.len());
    assert_eq!(t.primary.take_scroll_shift(), 3);
    assert_eq!(t.primary.scrollback_len(), 3);
    let row = |y: usize| &t.primary.grid[y];
    assert_eq!(row(21).cells[0].ch, 'g');
    assert_eq!(row(21).cells[0].fg, noa_core::Color::Palette(2));
    assert_eq!(row(22).cells[0].ch, 'b');
    assert_eq!(row(22).cells[0].bg, noa_core::Color::Palette(4));
    assert!(row(22).cells[0].attrs.contains(noa_core::CellAttrs::BOLD));
    // The tail reset landed on the pen: the final fresh row is default.
    assert_eq!(t.primary.cursor.fg, noa_core::Color::Default);
    assert_eq!(t.primary.cursor.bg, noa_core::Color::Default);
}

// ── seeded pseudo-random differential fuzz ─────────────────────────

fn lcg_next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state >> 33
}

fn fuzz_body(seed: u64, cols: u64, tokens: usize) -> Vec<u8> {
    let mut st = seed;
    let mut out = Vec::new();
    for _ in 0..tokens {
        match lcg_next(&mut st) % 26 {
            0 => out.extend_from_slice(b"\x1b[31;42m"),
            1 => out.extend_from_slice(b"\x1b[0m"),
            20 => {
                // A batchable styled line (lead palette SGR + reset tail).
                out.extend_from_slice(b"\x1b[38;5;196;48;5;17;1m");
                let len = (lcg_next(&mut st) % cols) as usize;
                for _ in 0..len {
                    out.push(b'0' + (lcg_next(&mut st) % 10) as u8);
                }
                out.extend_from_slice(b"\x1b[0m\n");
            }
            21 => out.extend_from_slice(b"\x1b[44m"), // sticky BCE background
            22 => {
                // A styled line whose *tail* moves the pen without touching
                // the background (blank-neutral): the following plain lines
                // must print with the tail pen, not this line's lead
                // template (the cycle-1 stale-template bug class).
                out.extend_from_slice(b"\x1b[31mtail-shift");
                out.extend_from_slice(b"\x1b[32;1m\n");
            }
            23 => {
                // Tail-only styled line (no lead): text under the current
                // pen, then a pen change for whatever follows.
                out.extend_from_slice(b"tail only");
                out.extend_from_slice(b"\x1b[35m\n");
            }
            2 => {
                let r = 1 + lcg_next(&mut st) % 24;
                let c = 1 + lcg_next(&mut st) % cols;
                out.extend_from_slice(format!("\x1b[{r};{c}H").as_bytes());
            }
            3 => {
                let t = 1 + lcg_next(&mut st) % 5;
                let b = 6 + lcg_next(&mut st) % 18;
                out.extend_from_slice(format!("\x1b[{t};{b}r").as_bytes());
            }
            4 => out.extend_from_slice(b"\x1b[r"),
            5 => out.push(b'\r'),
            6 => out.push(b'\t'),
            7 => out.extend_from_slice("広い文字\n".as_bytes()),
            8 => out.extend_from_slice(b"\x1b[2K"),
            9 => out.extend_from_slice(b"\x1b[3b"),
            10 => out.push(0x7f),
            _ => {
                let len = (lcg_next(&mut st) % (cols + 25)) as usize;
                for _ in 0..len {
                    out.push(b' ' + (lcg_next(&mut st) % 95) as u8);
                }
                if lcg_next(&mut st).is_multiple_of(3) {
                    out.push(b'\r');
                }
                out.push(b'\n');
            }
        }
    }
    out
}

#[test]
fn line_batch_matches_per_byte_under_random_token_mixes() {
    // 40+ seeds per grid: the cycle-1 stale-template bug (a plain line
    // after a tail-SGR pen change) only surfaced under a wide seed sweep —
    // narrow sweeps sample too few styled/plain interleavings.
    for seed in 1..=42u64 {
        assert_line_batch_equivalence(
            &format!("fuzz 80x24 seed {seed}"),
            80,
            24,
            b"",
            no_prep,
            &fuzz_body(seed, 80, 300),
        );
        assert_line_batch_equivalence(
            &format!("fuzz 10x5 seed {seed}"),
            10,
            5,
            b"",
            no_prep,
            &fuzz_body(seed.wrapping_add(100), 10, 250),
        );
    }
}

#[test]
fn apply_ascii_line_batch_engages_and_consumes_whole_spans() {
    // Direct engagement pin: with the cursor on the region bottom the batch
    // consumes the whole span, seals the pass-through rows, and leaves the
    // last lines on the grid — proving the differential tests above compare
    // the batched path and not a permanent per-line fallback.
    let mut t = Terminal::new(GridSize::new(80, 24));
    let mut s = Stream::new();
    s.feed(b"\x1b[24;1H", &mut t);
    let data = b"\nabc\r\nde\n";
    let consumed = t.primary.apply_ascii_line_batch(data, true, false, false);
    assert_eq!(consumed, data.len());
    // Prefix LF scroll + two batched emissions.
    assert_eq!(t.primary.take_scroll_shift(), 3);
    assert_eq!(t.primary.scrollback_len(), 3);
    let text_of = |row: &crate::cell::Row| -> String {
        row.cells.iter().map(|c| c.ch).collect::<String>().trim_end().to_owned()
    };
    assert_eq!(text_of(&t.primary.grid[21]), "abc");
    assert_eq!(text_of(&t.primary.grid[22]), "de");
    assert_eq!(text_of(&t.primary.grid[23]), "");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (2, 23));
    assert!(!t.primary.cursor.pending_wrap);
}

// ── lines of any text (`Handler::print_text_lines`) ────────────────

/// Lines mixing scripts, SGRs anywhere, and now and then something the batch
/// must leave to the per-scalar path.
fn text_fuzz_body(seed: u64, cols: u64, lines: usize) -> Vec<u8> {
    const WORDS: &[&str] = &[
        "fn main() ", "x", "   ", "日本語", "ログ", "é", "─│└", "😀", "✅", "Ж", "한국",
        "\u{10000}", "ｶﾅ", "~",
    ];
    // A combining mark, a ZWJ sequence, a flag, VS16, conjoining Hangul, a
    // skin tone, a narrow astral scalar, a tab.
    const HARD: &[&str] = &[
        "e\u{301}", "👩\u{200d}💻", "🇯🇵", "❤\u{fe0f}", "\u{1100}\u{1161}", "👍🏽", "𝒜", "\t", "\u{85}",
    ];
    const SGRS: &[&str] = &[
        "\x1b[31m", "\x1b[1m", "\x1b[m", "\x1b[m", "\x1b[0m", "\x1b[38;5;196m",
        "\x1b[38;2;1;2;3m", "\x1b[4:3;58;5;9m", "\x1b[7m",
        // More attributes, and more bytes, than an `SgrCache` slot holds.
        "\x1b[0;1;3;9;32m", "\x1b[38;2;200;100;250;1m", "\x1b[38;2;200;100;250;1;4;9;53m",
    ];
    let mut st = seed;
    let mut out = String::new();
    for _ in 0..lines {
        let mut pick = |n: usize| lcg_next(&mut st) as usize % n;
        let long = if pick(8) == 0 { cols as usize / 4 } else { 6 };
        for _ in 0..pick(long + 1) {
            match pick(40) {
                0 => out.push_str(HARD[pick(HARD.len())]),
                1 => out.push_str("\x1b[44m"),
                2 => out.push_str("\x1b[42mbg\x1b[49m"),
                // More different units than the cache has slots.
                3..=5 => out.push_str(&format!("\x1b[38;5;{}m", pick(256))),
                6..=16 => out.push_str(SGRS[pick(SGRS.len())]),
                _ => out.push_str(WORDS[pick(WORDS.len())]),
            }
        }
        if pick(3) > 0 {
            out.push_str("\x1b[m");
        }
        if pick(3) > 0 {
            out.push('\r');
        }
        out.push('\n');
    }
    out.into_bytes()
}

#[test]
fn text_line_batch_matches_per_byte_under_random_lines() {
    let clustering: &[u8] = b"\x1b[?2027h\x1b[24;1H";
    let setups: &[(&str, &[u8])] = &[
        ("plain", b"\x1b[24;1H"),
        ("clustering", clustering),
        ("lnm", b"\x1b[20h\x1b[24;1H"),
        ("no autowrap", b"\x1b[?7l\x1b[24;1H"),
        ("insert", b"\x1b[4h\x1b[24;1H"),
        ("region", b"\x1b[1;5r\x1b[5;1H"),
        ("inner region", b"\x1b[2;5r\x1b[5;1H"),
        ("alt screen", b"\x1b[?1049h\x1b[24;1H"),
        ("bce pen", b"\x1b[24;1H\x1b[45m"),
        ("hyperlink", b"\x1b[24;1H\x1b]8;;https://example.com\x1b\\"),
        ("wide remnants", "\x1b[24;1H漢字漢字漢字\x1b[24;1H".as_bytes()),
    ];
    for (name, setup) in setups {
        for seed in 1..=12u64 {
            for (cols, rows) in [(80, 24), (13, 6), (2, 3)] {
                assert_line_batch_equivalence(
                    &format!("text fuzz {name} {cols}x{rows} seed {seed}"),
                    cols,
                    rows,
                    setup,
                    no_prep,
                    &text_fuzz_body(seed * 31 + cols as u64, cols as u64, 120),
                );
            }
        }
    }
}

#[test]
fn text_line_batch_matches_per_byte_with_scrollback_limits_and_a_pinned_viewport() {
    for seed in 1..=8u64 {
        let body = text_fuzz_body(seed, 80, 400);
        assert_line_batch_equivalence(
            &format!("text without scrollback seed {seed}"),
            80,
            24,
            b"\x1b[24;1H",
            |t| t.set_scrollback_limit_bytes(0),
            &body,
        );
        // Whole pages evict, and where pages end depends on the path rows
        // take into them, so a small limit keeps the same newest rows but
        // not the same number.
        let fed = |feed: &dyn Fn(&mut Terminal, &mut Stream)| {
            let mut t = Terminal::new(GridSize::new(80, 24));
            t.set_scrollback_limit_bytes(20_000);
            feed(&mut t, &mut Stream::new());
            t
        };
        let batched = fed(&|t, s| s.feed(&body, t));
        let scalar = fed(&|t, s| feed_per_byte(t, s, &body));
        let (b, s) = (batched.active(), scalar.active());
        assert!(b.rows_evicted() > 0 && s.rows_evicted() > 0);
        assert_eq!(
            b.rows_evicted() + b.total_rows(),
            s.rows_evicted() + s.total_rows()
        );
        for back in 1..=b.total_rows().min(s.total_rows()) {
            let br = b.absolute_row(b.total_rows() - back).unwrap();
            let sr = s.absolute_row(s.total_rows() - back).unwrap();
            assert_eq!((&br.cells, br.wrapped), (&sr.cells, sr.wrapped), "{back}");
        }
        assert_line_batch_equivalence(
            &format!("text pinned seed {seed}"),
            80,
            24,
            &text_fuzz_body(seed + 90, 80, 60),
            |t| {
                clear_dirty(t);
                t.primary.scroll_viewport_up(7);
            },
            &body,
        );
    }
}

/// The batch takes the lines builds and logs print, rather than leaving them
/// to the per-line replay the equivalence tests would also accept.
#[test]
fn apply_text_line_batch_engages_and_stops_before_hard_lines() {
    let mut t = Terminal::new(GridSize::new(40, 4));
    Stream::new().feed(b"\x1b[4;1H\n", &mut t);
    let easy = "\x1b[1m\x1b[32m   Compiling\x1b[0m crate-5\r\n日本語 5 件 ✅\r\n──\r\n\r\nx\x1b[3my\r\n";
    let hard = "e\u{301}\r\nz\r\n";
    let consumed = t
        .primary
        .apply_text_line_batch(&format!("{easy}{hard}"), false);
    assert_eq!(consumed, easy.len());
    assert_eq!(t.primary.cursor.x, 0);
    assert!(t.primary.cursor.attrs.contains(noa_core::CellAttrs::ITALIC));
    let row = t.primary.absolute_row(t.primary.total_rows() - 5).unwrap();
    assert_eq!(row.cells[0].ch, '日');
    assert!(row.cells[0].attrs.contains(noa_core::CellAttrs::WIDE));
    assert!(row.cells[1].attrs.contains(noa_core::CellAttrs::WIDE_SPACER));
    // More style runs than a packed text row holds.
    let many = format!("{}\r\n", "\x1b[31ma\x1b[32mb".repeat(160));
    let mut wide = Terminal::new(GridSize::new(400, 4));
    Stream::new().feed(b"\x1b[4;1H\n", &mut wide);
    assert_eq!(wide.primary.apply_text_line_batch(&many, false), 0);
    assert_eq!(wide.primary.cursor.fg, noa_core::Color::Default);
}
