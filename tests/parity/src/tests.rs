//! Harness unit tests: input unescaping, fixture parsing, both dump modes,
//! and the bless splice.

use crate::diff::render_diff;
use crate::dump::{DumpMode, run_fixture, run_fixture_with_mode};
use crate::fixture::{DivergenceKind, Fixture, bless, unescape};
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
