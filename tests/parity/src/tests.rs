//! Harness unit tests: input unescaping, fixture parsing, both dump modes,
//! and the bless splice.

use crate::diff::render_diff;
use crate::dump::{DumpMode, run_fixture, run_fixture_with_mode};
use crate::fixture::{DivergenceKind, Fixture, bless, unescape};
use crate::ghostty::parse_case;
use crate::oracle::{Snapshot, compare, parse_xterm_print, split_replies};

#[test]
fn unescape_decodes_known_escapes() {
    assert_eq!(
        unescape(r"\e[31m\r\n\t\\A\x07").unwrap(),
        b"\x1b[31m\r\n\t\\A\x07"
    );
    assert_eq!(unescape("漢x").unwrap(), "漢x".as_bytes());
}

#[test]
fn unescape_rejects_unknown_escape() {
    assert!(unescape(r"\q").is_err());
    assert!(unescape(r"\x1").is_err());
    assert!(unescape("dangling\\").is_err());
}

#[test]
fn text_dump_trims_trailing_blanks_and_reports_cursor() {
    assert_eq!(run_fixture(b"hi", 5, 2), "hi\n\n# cursor: 0,2");
}

#[test]
fn text_dump_marks_deferred_wrap() {
    assert_eq!(
        run_fixture(b"abcde", 5, 1),
        "abcde\n# cursor: 0,4 (pending-wrap)"
    );
}

#[test]
fn text_dump_prints_wide_cells_once() {
    assert_eq!(run_fixture("漢x".as_bytes(), 6, 1), "漢x\n# cursor: 0,3");
}

#[test]
fn attrs_dump_groups_style_runs() {
    let dump = run_fixture_with_mode(b"\x1b[1;31mAB\x1b[0mC", 8, 1, DumpMode::Attrs);
    assert_eq!(
        dump,
        "0: [0-1] \"AB\" fg=1 attrs=bold\n0: [2-2] \"C\"\n# cursor: 0,3"
    );
}

#[test]
fn attrs_dump_folds_wide_lead_and_spacer() {
    let dump = run_fixture_with_mode("\x1b[44m漢".as_bytes(), 6, 1, DumpMode::Attrs);
    assert_eq!(dump, "0: [0-1] \"漢\" bg=4\n# cursor: 0,2");
}

const SAMPLE: &str = "\
## cols: 5
## rows: 2
## mode: text
## input:
hi
## expect:
stale
## why:
sample fixture for the parser tests.
";

#[test]
fn parse_reads_all_sections() {
    let fixture = Fixture::parse(SAMPLE).unwrap();
    assert_eq!((fixture.cols, fixture.rows), (5, 2));
    assert_eq!(fixture.mode, DumpMode::Text);
    assert_eq!(fixture.input, b"hi");
    assert_eq!(fixture.expect, "stale");
    assert!(fixture.why.contains("sample fixture"));
}

#[test]
fn parse_rejects_missing_sections() {
    assert!(Fixture::parse("## cols: 5\n## rows: 2\n## mode: text\n").is_err());
    assert!(Fixture::parse(&SAMPLE.replace("## why:\n", "## why:\n\n")).is_ok());
    assert!(
        Fixture::parse(
            "## cols: 5\n## rows: 2\n## mode: bogus\n## input:\n## expect:\n## why:\nx\n"
        )
        .is_err()
    );
}

#[test]
fn bless_replaces_only_the_expect_section() {
    let actual = run_fixture(b"hi", 5, 2);
    let blessed = bless(SAMPLE, &actual).unwrap();
    assert_eq!(blessed, SAMPLE.replace("stale", "hi\n\n# cursor: 0,2"));
    let fixture = Fixture::parse(&blessed).unwrap();
    assert_eq!(fixture.expect, actual);
}

#[test]
fn diff_pairs_lines_and_marks_divergence() {
    assert_eq!(
        render_diff("same\nold", "same\nnew\nextra"),
        "--- expected\n+++ actual\n  same\n- old\n+ new\n+ extra"
    );
}

#[test]
fn parse_reads_divergence_kind() {
    let with = format!("{SAMPLE}## divergence:\ngap: not implemented yet.\n");
    let fixture = Fixture::parse(&with).unwrap();
    assert_eq!(
        fixture.divergence.as_deref(),
        Some("gap: not implemented yet.")
    );
    assert_eq!(
        DivergenceKind::of(fixture.divergence.as_deref().unwrap()),
        Ok(DivergenceKind::Gap)
    );
    assert!(Fixture::parse(SAMPLE).unwrap().divergence.is_none());
    // The note must say which kind of divergence it is, and say something.
    assert!(Fixture::parse(&format!("{SAMPLE}## divergence:\nxterm differs.\n")).is_err());
    assert!(Fixture::parse(&format!("{SAMPLE}## divergence:\n\n")).is_err());
}

#[test]
fn xterm_print_parses_rendition_and_wide_cells() {
    // Shape of a real XTerm(390) print: `ESC # 5` line prefix, SGR that
    // restates everything from 0, colon sub-parameters for 256/direct color,
    // and an empty SGR where a wide character's spacer would be.
    let print =
        b"\x1b#5\x1b[0ma\x1b[0;1;31mB\x1b[0;38:5:196;44mC\x1b[0;38:2::10:20:30mD\x1b[0m\r\n\
                  \x1b#5\x1b[0m\x1b[0;4m\xe6\xbc\xa2\x1b[0;4m\x1b[0mx\r\n";
    let rows = parse_xterm_print(print).unwrap();
    let render = Snapshot {
        rows,
        cursor_report: b"\x1b[2;4R".to_vec(),
        replies: Vec::new(),
    }
    .render();
    assert_eq!(
        render,
        "0: \"a\" \"B\"{fg=1 attrs=bold} \"C\"{fg=196 bg=4} \"D\"{fg=#0a141e}\n\
         1: \"漢\"{attrs=underline} \"x\"\n\
         # cursor-report: \\e[2;4R\n\
         # replies: "
    );
    assert!(
        parse_xterm_print(b"\x1b[0;77mX\r\n").is_err(),
        "unknown SGR is an error"
    );
}

#[test]
fn xterm_print_trims_trailing_plain_blanks_only() {
    let rows = parse_xterm_print(b"ab  \r\n\x1b[0;7m  \x1b[0m\r\n").unwrap();
    assert_eq!(rows[0].len(), 2);
    assert_eq!(rows[1].len(), 2, "inverse blanks are visible content");
}

#[test]
fn noa_snapshot_matches_xterm_print_of_same_screen() {
    let noa = Snapshot::from_noa(
        "a\x1b[1;31mB\x1b[0m漢\x1b[2;1H\x1b[7m \x1b[6n".as_bytes(),
        6,
        2,
    )
    .unwrap();
    assert_eq!(noa.replies, b"\x1b[2;2R");
    assert_eq!(noa.cursor_report, b"\x1b[2;2R");
    let print = "\x1b#5\x1b[0ma\x1b[0;1;31mB\x1b[0m漢\r\n\x1b#5\x1b[0m\x1b[0;7m \x1b[0m\r\n";
    let reference = Snapshot {
        rows: parse_xterm_print(print.as_bytes()).unwrap(),
        cursor_report: b"\x1b[2;2R".to_vec(),
        replies: b"\x1b[2;2R".to_vec(),
    };
    assert_eq!(compare(&noa.as_xterm_prints(), &reference), None);
}

#[test]
fn xterm_print_view_models_the_missing_reset() {
    // xterm's print never emits the change from a flags-only style back to
    // plain, so `Z` reads as bold there; the encoded noa view must agree…
    let noa = Snapshot::from_noa(b"X\x1b[1mY\x1b[0mZ\x1b[31mR\x1b[0mP", 8, 1).unwrap();
    let reference = Snapshot {
        rows: parse_xterm_print(b"\x1b#5\x1b[0mX\x1b[0;1mYZ\x1b[0;31mR\x1b[0mP\r\n").unwrap(),
        cursor_report: noa.cursor_report.clone(),
        replies: Vec::new(),
    };
    assert_eq!(compare(&noa.as_xterm_prints(), &reference), None);
    // …while a real difference elsewhere in the row still shows.
    let other = Snapshot::from_noa(b"X\x1b[1mY\x1b[0mZ\x1b[32mR\x1b[0mP", 8, 1).unwrap();
    let diff = compare(&other.as_xterm_prints(), &reference).expect("colour differs");
    assert!(diff.contains("fg=2"), "{diff}");
}

#[test]
fn split_replies_separates_probe_from_case_replies() {
    let (replies, cpr) = split_replies(b"\x1b[?6;2$y\x1b[3;4R\x1b[0n").unwrap();
    assert_eq!(replies, b"\x1b[?6;2$y");
    assert_eq!(cpr, b"\x1b[3;4R");
    assert!(
        split_replies(b"\x1b[3;4R").is_err(),
        "probe status reply missing"
    );
    assert!(split_replies(b"\x1b[0n").is_err(), "probe CPR missing");
}

#[test]
fn parse_reads_ghostty_divergence_kinds() {
    let with = format!("{SAMPLE}## ghostty-divergence:\nharness: the wasm build ignores it.\n");
    let fixture = Fixture::parse(&with).unwrap();
    assert_eq!(
        DivergenceKind::of_ghostty(fixture.ghostty_divergence.as_deref().unwrap()),
        Ok(DivergenceKind::Harness)
    );
    assert!(fixture.divergence.is_none(), "sections are independent");
    // `reference:` names xterm-vs-Ghostty and has no meaning against Ghostty;
    // `harness:` has no meaning against xterm.
    assert!(Fixture::parse(&format!("{SAMPLE}## ghostty-divergence:\nreference: x\n")).is_err());
    assert!(Fixture::parse(&format!("{SAMPLE}## divergence:\nharness: x\n")).is_err());
    assert!(Fixture::parse(&format!("{SAMPLE}## ghostty-divergence:\n\n")).is_err());
}

/// Driver output for one case, as `ghostty/driver.mjs` prints it.
fn driver_lines(rows: &[&str], replies: &str) -> Vec<String> {
    rows.iter()
        .map(|row| format!("R {row}"))
        .chain([format!("P {replies}")])
        .collect()
}

const D: &str = "0c0d0e/0e0d0c"; // default fg/bg sentinels

#[test]
fn ghostty_cells_decode_colours_flags_and_wide_cells() {
    // a (default), b bold palette 1, c 256-colour 200 (ff00d7), d truecolor
    // bg, 漢 (width 2 + spacer), e+U+0301 grapheme, then never-written cells.
    let row = [
        format!("61/{D}/0/1"),
        "62/0a0b02/0e0d0c/1/1".to_string(),
        "63/ff00d7/0e0d0c/0/1".to_string(),
        "64/0c0d0e/010203/0/1".to_string(),
        format!("6f22/{D}/0/2"),
        format!("0/{D}/0/0"),
        format!("65+301/{D}/0/1"),
        format!("0/{D}/0/1"),
    ]
    .join(" ");
    // CPR 1;8 then DSR 5, hex.
    let replies: String = b"\x1b[1;8R\x1b[0n"
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let snap = parse_case(&driver_lines(&[&row], &replies), 8, 1).unwrap();
    assert_eq!(
        snap.render(),
        "0: \"a\" \"b\"{fg=1 attrs=bold} \"c\"{fg=200} \"d\"{bg=#010203} \"漢\\x00e\u{301} \"\n\
         # cursor-report: \\e[1;8R\n# replies: "
    );
    // The same screen from noa compares equal under the projection.
    let noa = Snapshot::from_noa(
        "a\x1b[1;31mb\x1b[0;38;5;200mc\x1b[0;48;2;1;2;3md\x1b[0m漢e\u{301}".as_bytes(),
        8,
        1,
    )
    .unwrap();
    assert_eq!(
        compare(&noa.as_ghostty_reports(), &snap.as_ghostty_reports()),
        None
    );
}

#[test]
fn ghostty_driver_errors_are_reported() {
    let bad_width = driver_lines(&[&format!("61/{D}/0/1")], "1b5b313b3252 1b5b306e");
    assert!(
        parse_case(&bad_width, 2, 1).is_err(),
        "row shorter than cols"
    );
    let no_probe = driver_lines(&[&format!("61/{D}/0/1")], "");
    assert!(
        parse_case(&no_probe, 1, 1).is_err(),
        "probe replies missing"
    );
    let rows_missing = driver_lines(&[], "1b5b313b3252 1b5b306e");
    assert!(parse_case(&rows_missing, 1, 1).is_err());
}

#[test]
fn ghostty_projection_keeps_only_reportable_facets() {
    // Underline styles collapse to `underline`, overline and the underline
    // colour vanish, an RGB that is a 256-colour table entry names it, and
    // only CPR / DSR 5 replies survive.
    let noa = Snapshot::from_noa(
        b"\x1b[4:3;53;58;5;1mA\x1b[0;38;2;255;0;215mB\x1b[0m\x1b[c\x1b[6n",
        4,
        1,
    )
    .unwrap();
    let projected = noa.as_ghostty_reports();
    assert_eq!(
        projected.render(),
        "0: \"A\"{attrs=underline} \"B\"{fg=200}\n# cursor-report: \\e[1;3R\n# replies: \\e[1;3R"
    );
    assert!(
        !noa.replies.starts_with(b"\x1b[1;3R"),
        "DA1 reply is dropped"
    );
}

#[test]
fn ghostty_projection_compares_erased_backgrounds() {
    // xterm cannot see BCE; the Ghostty API can, so a trailing erased cell
    // with a background stays in the row and a missing BCE is a divergence.
    let with_bce = Snapshot::from_noa(b"a\x1b[44m\x1b[K\x1b[0m", 3, 1).unwrap();
    let without = Snapshot::from_noa(b"a", 3, 1).unwrap();
    let diff = compare(
        &with_bce.as_ghostty_reports(),
        &without.as_ghostty_reports(),
    )
    .expect("BCE must be visible to the Ghostty projection");
    assert!(diff.contains("bg=4"), "{diff}");
    assert_eq!(
        compare(&with_bce.as_xterm_prints(), &without.as_xterm_prints()),
        None,
        "xterm's projection cannot see it"
    );
}

#[test]
fn ghostty_spacer_head_is_a_blank_cell() {
    // 3 columns: "a" then a wide character that wraps, leaving a spacer
    // head (width 0, not after a wide lead) in the pen's background.
    let rows = [
        format!("61/{D}/0/1 0/0c0d0e/0e0d0c/0/1 0/0c0d0e/0a0b03/0/0"),
        format!("6f22/0c0d0e/0a0b03/0/2 0/0c0d0e/0a0b03/0/0 0/{D}/0/1"),
    ];
    let replies: String = b"\x1b[2;3R\x1b[0n"
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let snap = parse_case(&driver_lines(&[&rows[0], &rows[1]], &replies), 3, 2).unwrap();
    assert_eq!(snap.rows[0].len(), 3, "spacer head kept");
    assert_eq!(snap.rows[1].len(), 3, "spacer tail kept as a width marker");
    assert_eq!(snap.rows[1][1].text, crate::oracle::SPACER);
    assert_eq!(snap.rows[0][2].style.bg, crate::oracle::OColor::Palette(2));
}

#[test]
fn ghostty_comparison_sees_cell_widths() {
    // noa prints 漢 two columns wide; a reference that made it one column
    // wide must diverge even though the row text is the same and CR leaves
    // both cursors in column 1 (CPR identical).
    let noa = Snapshot::from_noa("漢X\r".as_bytes(), 4, 1).unwrap();
    let narrow = [
        format!("6f22/{D}/0/1"),
        format!("58/{D}/0/1"),
        format!("0/{D}/0/1"),
        format!("0/{D}/0/1"),
    ]
    .join(" ");
    let wide = [
        format!("6f22/{D}/0/2"),
        format!("0/{D}/0/0"),
        format!("58/{D}/0/1"),
        format!("0/{D}/0/1"),
    ]
    .join(" ");
    let replies: String = b"\x1b[1;1R\x1b[0n"
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let narrow = parse_case(&driver_lines(&[&narrow], &replies), 4, 1).unwrap();
    let wide = parse_case(&driver_lines(&[&wide], &replies), 4, 1).unwrap();
    assert!(compare(&noa.as_ghostty_reports(), &narrow.as_ghostty_reports()).is_some());
    assert_eq!(
        compare(&noa.as_ghostty_reports(), &wide.as_ghostty_reports()),
        None
    );
}
