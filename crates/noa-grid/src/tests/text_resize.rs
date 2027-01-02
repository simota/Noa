#[test]
fn utf8_scalar_stored_in_cell() {
    let t = run("étä".as_bytes());
    assert_eq!(cell(&t, 0, 0).ch, 'é');
    assert_eq!(cell(&t, 1, 0).ch, 't');
    assert_eq!(cell(&t, 2, 0).ch, 'ä');
}

#[test]
fn wide_char_marks_lead_and_spacer() {
    let t = run_size(6, 2, "A界B".as_bytes());

    assert_eq!(row_text(&t, 0, 5), "A界 B ");
    assert!(cell(&t, 1, 0).attrs.contains(CellAttrs::WIDE));
    assert!(cell(&t, 2, 0).attrs.contains(CellAttrs::WIDE_SPACER));
    assert!(!cell(&t, 3, 0)
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));
    assert_eq!(t.primary.cursor.x, 4);
}

#[test]
fn wide_char_wraps_before_last_column() {
    let t = run_size(4, 2, "abc界Z".as_bytes());

    assert_eq!(row_text(&t, 0, 4), "abc ");
    assert!(t.primary.grid[0].wrapped);
    assert_eq!(cell(&t, 0, 1).ch, '界');
    assert!(cell(&t, 0, 1).attrs.contains(CellAttrs::WIDE));
    assert!(cell(&t, 1, 1).attrs.contains(CellAttrs::WIDE_SPACER));
    assert_eq!(cell(&t, 2, 1).ch, 'Z');
    assert_eq!(t.primary.cursor.x, 3);
    assert_eq!(t.primary.cursor.y, 1);
}

#[test]
fn wide_char_ending_at_row_end_defers_wrap_until_next_spacing_char() {
    let t = run_size(4, 2, "ab界Z".as_bytes());

    assert_eq!(row_text(&t, 0, 4), "ab界 ");
    assert!(cell(&t, 2, 0).attrs.contains(CellAttrs::WIDE));
    assert!(cell(&t, 3, 0).attrs.contains(CellAttrs::WIDE_SPACER));
    assert!(t.primary.grid[0].wrapped);
    assert_eq!(cell(&t, 0, 1).ch, 'Z');
    assert_eq!(t.primary.cursor.x, 1);
    assert_eq!(t.primary.cursor.y, 1);
}

#[test]
fn narrow_overwrite_on_wide_spacer_clears_whole_wide_cell() {
    let t = run_size(4, 1, "界\x1b[1;2HX".as_bytes());

    assert_eq!(row_text(&t, 0, 4), " X  ");
    assert!(!cell(&t, 0, 0)
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));
    assert!(!cell(&t, 1, 0)
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));
}

#[test]
fn narrow_overwrite_on_wide_lead_clears_whole_wide_cell() {
    let t = run_size(4, 1, "界\x1b[1;1HX".as_bytes());

    assert_eq!(row_text(&t, 0, 4), "X   ");
    assert!(!cell(&t, 0, 0)
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));
    assert!(!cell(&t, 1, 0)
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));
}

#[test]
fn combining_mark_does_not_advance_cell_cursor() {
    let t = run_size(5, 1, "e\u{301}X".as_bytes());

    assert_eq!(cell(&t, 0, 0).text(), "e\u{301}");
    assert_eq!(row_text(&t, 0, 4), "eX  ");
    assert_eq!(t.primary.cursor.x, 2);
}

#[test]
fn combining_attach_keeps_mark_in_cell_text() {
    let t = run_size(5, 1, "a\u{301}".as_bytes());

    assert_eq!(cell(&t, 0, 0).text(), "a\u{301}");
    assert_eq!(t.primary.visible_rows()[0].cells[0].text(), "a\u{301}");
    assert_eq!(t.primary.cursor.x, 1);
}

#[test]
fn combining_mark_after_pending_wrap_does_not_trigger_wrap() {
    let t = run_size(2, 2, "ab\u{301}C".as_bytes());

    assert_eq!(cell(&t, 1, 0).text(), "b\u{301}");
    assert_eq!(row_text(&t, 0, 2), "ab");
    assert!(t.primary.grid[0].wrapped);
    assert_eq!(cell(&t, 0, 1).ch, 'C');
    assert_eq!(t.primary.cursor.x, 1);
    assert_eq!(t.primary.cursor.y, 1);
}

#[test]
fn combining_attach_after_wide_cell_uses_lead_cell() {
    let t = run_size(5, 1, "界\u{301}X".as_bytes());

    assert_eq!(cell(&t, 0, 0).text(), "界\u{301}");
    assert!(cell(&t, 1, 0).attrs.contains(CellAttrs::WIDE_SPACER));
    assert_eq!(cell(&t, 2, 0).ch, 'X');
}

#[test]
fn erase_chars_sanitizes_split_wide_cell() {
    let t = run_size(5, 1, "A界B\x1b[1;3H\x1b[X".as_bytes());

    assert_eq!(row_text(&t, 0, 5), "A  B ");
    assert!(!cell(&t, 1, 0)
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));
    assert!(!cell(&t, 2, 0)
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));
}

#[test]
fn resize_grow_preserves_content() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    let mut s = Stream::new();
    s.feed(b"hello", &mut t);
    t.resize(GridSize::new(100, 30));
    assert_eq!(t.primary.cols, 100);
    assert_eq!(t.primary.rows, 30);
    assert_eq!(t.primary.grid.len(), 30);
    assert_eq!(t.primary.grid[0].cells.len(), 100);
    assert_eq!(cell(&t, 0, 0).ch, 'h');
    assert_eq!(cell(&t, 4, 0).ch, 'o');
    assert_eq!(t.size, GridSize::new(100, 30));
}

#[test]
fn resize_shrink_cols_truncates_row_width() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.resize(GridSize::new(40, 24));
    assert_eq!(t.primary.cols, 40);
    assert_eq!(t.primary.grid[0].cells.len(), 40);
    assert!(t.primary.cursor.x < 40);
}

#[test]
fn resize_reflows_soft_wrapped_rows_when_shrinking_cols() {
    let mut t = run_size(4, 4, b"abcdef");

    t.resize(GridSize::new(3, 4));

    assert_eq!(row_text(&t, 0, 3), "abc");
    assert!(t.primary.grid[0].wrapped);
    assert_eq!(row_text(&t, 1, 3), "def");
    assert!(!t.primary.grid[1].wrapped);
    assert_eq!(t.primary.cursor.x, 2);
    assert_eq!(t.primary.cursor.y, 1);
}

#[test]
fn resize_reflows_soft_wrapped_rows_when_growing_cols() {
    let mut t = run_size(3, 4, b"abcdef");

    t.resize(GridSize::new(6, 4));

    assert_eq!(row_text(&t, 0, 6), "abcdef");
    assert!(!t.primary.grid[0].wrapped);
    assert_eq!(row_text(&t, 1, 6), "      ");
    assert_eq!(t.primary.cursor.x, 5);
    assert_eq!(t.primary.cursor.y, 0);
}

#[test]
fn resize_reflow_preserves_hard_newline_boundaries() {
    let mut t = run_size(4, 4, b"ab\r\ncd");

    t.resize(GridSize::new(6, 4));

    assert_eq!(row_text(&t, 0, 6), "ab    ");
    assert!(!t.primary.grid[0].wrapped);
    assert_eq!(row_text(&t, 1, 6), "cd    ");
    assert!(!t.primary.grid[1].wrapped);
}

#[test]
fn resize_reflow_keeps_wide_cell_intact_when_shrinking_cols() {
    let mut t = run_size(4, 1, "A界".as_bytes());

    t.resize(GridSize::new(2, 1));

    assert_eq!(t.scrollback_len(), 1);
    t.scroll_viewport_up(1);
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 0, 2), "A ");
    assert!(!rows[0].cells[1]
        .attrs
        .intersects(CellAttrs::WIDE | CellAttrs::WIDE_SPACER));

    t.scroll_viewport_to_bottom();
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 0, 2), "界 ");
    assert!(
        rows[0].cells[0].attrs.contains(CellAttrs::WIDE)
            && rows[0].cells[1].attrs.contains(CellAttrs::WIDE_SPACER)
    );
}

#[test]
fn resize_reflow_clears_selection_and_search_coordinates() {
    let mut t = run_size(4, 4, b"abcdef");
    t.set_viewport_selection(Point { x: 0, y: 0 }, Point { x: 1, y: 1 });
    t.set_search_query("cd");

    t.resize(GridSize::new(3, 4));

    assert!(t.active().selection.is_none());
    assert!(t.active().search.query().is_empty());
}

fn select(t: &mut Terminal, anchor: (u16, usize), focus: (u16, usize)) -> Option<String> {
    let point = |(x, y)| crate::SelectionPoint::new(x, y);
    t.set_selection(point(anchor), point(focus));
    t.selected_text()
}

fn top_line(t: &Terminal) -> String {
    let row = t.active().visible_row(0).unwrap();
    let text: String = row.cells.iter().map(|cell| cell.ch).collect();
    text.trim_end().to_owned()
}

#[test]
fn a_kept_view_selects_the_same_text_at_every_width() {
    let text = "one two three four\r\n\r\n日本語の行 end\r\nlast".as_bytes();
    for (anchor, focus) in [
        ((0, 0), (2, 0)),
        ((4, 0), (17, 0)),
        ((8, 0), (6, 2)),
        ((6, 2), (8, 0)),
        ((0, 2), (13, 2)),
        ((2, 2), (3, 3)),
        ((0, 0), (23, 3)),
    ] {
        let mut t = run_size(24, 6, text);
        t.set_keeps_view_on_resize(true);
        let selected = select(&mut t, anchor, focus);
        assert!(selected.is_some());
        for (cols, rows) in [(12, 6), (5, 3), (7, 4), (3, 8), (24, 6), (40, 2)] {
            t.resize(GridSize::new(cols, rows));
            assert_eq!(t.selected_text(), selected, "{anchor:?} at {cols}x{rows}");
        }
        let kept = t.active().selection.unwrap();
        let (first, _) = kept.normalized();
        assert_eq!(kept.anchor == first, anchor.1 <= focus.1);
    }
}

#[test]
fn a_kept_selection_that_starts_behind_a_line_does_not_grow_into_it() {
    let mut t = run_size(10, 4, b"abc\r\ndef");
    t.set_keeps_view_on_resize(true);
    assert_eq!(select(&mut t, (6, 0), (2, 1)).as_deref(), Some("\ndef"));
    t.resize(GridSize::new(3, 4));
    assert_eq!(t.selected_text().as_deref(), Some("def"));
}

#[test]
fn a_kept_selection_ends_with_the_rows_it_was_on() {
    let mut t = run_size(8, 2, b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
    t.set_keeps_view_on_resize(true);
    assert_eq!(select(&mut t, (0, 0), (0, 1)).as_deref(), Some("1\n2"));
    t.primary.set_scrollback_limit_lines(1);
    t.resize(GridSize::new(6, 2));
    assert!(t.scrollback_len() < 4);
    assert_eq!(t.selected_text(), None);
}

#[test]
fn everything_stays_selected_when_the_blank_rows_below_the_text_go() {
    let text = "x".repeat(60);
    for sizes in [
        [(45, 20, 18), (90, 20, 18)],
        [(90, 8, 7), (45, 20, 7)],
        [(45, 3, 1), (90, 20, 1)],
        [(20, 2, 0), (90, 4, 0)],
    ] {
        let mut t = run_size(90, 20, text.as_bytes());
        t.set_keeps_view_on_resize(true);
        t.select_all();
        assert_eq!(t.selected_text(), Some(text.clone() + &"\n".repeat(19)));
        for (cols, rows, blank_rows_left) in sizes {
            t.resize(GridSize::new(cols, rows));
            let kept = text.clone() + &"\n".repeat(blank_rows_left);
            assert_eq!(t.selected_text(), Some(kept), "{cols}x{rows}");
        }
    }
}

fn long_line(letters: std::ops::RangeInclusive<char>) -> String {
    letters.flat_map(|ch| std::iter::repeat_n(ch, 90)).collect()
}

fn long_line_with_history(limit_lines: usize, letters: std::ops::RangeInclusive<char>) -> Terminal {
    let mut t = Terminal::new(GridSize::new(90, 20));
    t.primary.set_scrollback_limit_lines(limit_lines);
    t.set_keeps_view_on_resize(true);
    Stream::new().feed(long_line(letters).as_bytes(), &mut t);
    t
}

#[test]
fn a_kept_selection_outlives_the_start_of_its_line() {
    for limit_lines in [5, 100] {
        let mut t = long_line_with_history(limit_lines, 'A'..='T');
        assert_eq!(select(&mut t, (0, 14), (2, 14)).as_deref(), Some("OOO"));
        for (cols, rows) in [(45, 20), (60, 18), (90, 20)] {
            t.resize(GridSize::new(cols, rows));
            assert_eq!(t.selected_text().as_deref(), Some("OOO"), "{cols}x{rows}");
        }
    }
}

#[test]
fn a_kept_selection_loses_only_the_text_that_is_gone() {
    for (cols, rows) in [(45, 20), (90, 10)] {
        let mut t = long_line_with_history(5, 'A'..='T');
        t.select_all();
        t.resize(GridSize::new(cols, rows));
        let kept = t.scrollback_text().unwrap();
        assert!(kept.len() < 1800 && kept.ends_with(&"T".repeat(90)));
        assert_eq!(t.selected_text(), Some(kept), "{cols}x{rows}");
    }
}

#[test]
fn a_kept_selection_of_a_full_screen_program_stays_on_its_text() {
    for size in [GridSize::new(8, 2), GridSize::new(6, 2)] {
        let mut t = run_size(8, 4, b"\x1b[?1049h1\r\n2\r\n3\r\n4");
        t.set_keeps_view_on_resize(true);
        assert_eq!(select(&mut t, (0, 2), (0, 3)).as_deref(), Some("3\n4"));
        t.resize(size);
        assert_eq!(t.selected_text().as_deref(), Some("3\n4"));
        assert_eq!(select(&mut t, (0, 0), (0, 0)).as_deref(), Some("3"));
        t.resize(GridSize::new(size.cols, 1));
        assert_eq!(t.selected_text(), None);
    }
}

#[test]
fn a_kept_view_outlives_the_start_of_its_line() {
    let mut t = long_line_with_history(5, 'A'..='Y');
    t.scroll_viewport_up(1);
    assert_eq!(top_line(&t), "E".repeat(90));
    t.resize(GridSize::new(45, 40));
    assert!(t.scrollback_len() < 10);
    assert_eq!(top_line(&t), "E".repeat(45));
}

#[test]
fn a_kept_selection_never_moves_to_other_text_when_wide_characters_do_not_fit() {
    for limit_lines in [0, 5, 100] {
        for narrow in [1, 2] {
            let mut t = Terminal::new(GridSize::new(30, 10));
            t.set_scrollback_limit_lines(limit_lines);
            t.set_keeps_view_on_resize(true);
            Stream::new().feed("東京駅abcdefghijklmnopqrstu".as_bytes(), &mut t);
            assert_eq!(select(&mut t, (16, 0), (18, 0)).as_deref(), Some("klm"));
            for cols in [narrow, 30] {
                t.resize(GridSize::new(cols, 10));
                let selected = t.selected_text();
                let may_be_dropped = narrow == 1;
                assert!(
                    selected.as_deref() == Some("klm") || may_be_dropped && selected.is_none(),
                    "{selected:?} at {cols} columns after {narrow}, history {limit_lines}"
                );
            }
        }
    }
}

#[test]
fn a_kept_view_stays_at_the_start_of_a_line_whose_wide_characters_do_not_fit() {
    let mut t = run_size(8, 2, "東京駅abcdefghijklmnopqrstu\r\n1\r\n2".as_bytes());
    t.set_keeps_view_on_resize(true);
    t.scroll_viewport_up(2);
    assert_eq!(top_line(&t), "klmnopqr");
    t.resize(GridSize::new(1, 2));
    assert_eq!(t.viewport_offset(), t.scrollback_len());
}

struct FixedRandom(u64);

impl FixedRandom {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }

    fn text_without_repeats(&mut self) -> String {
        let narrow = 'ᐁ' as u32;
        let wide = '一' as u32;
        (0..self.below(60) as u32 + 1)
            .map(|i| match self.below(12) {
                0 => "\r\n".to_owned(),
                1 => " ".to_owned(),
                2..=5 => char::from_u32(wide + i).unwrap().to_string(),
                _ => char::from_u32(narrow + i).unwrap().to_string(),
            })
            .collect()
    }
}

#[test]
fn a_kept_selection_is_dropped_when_its_text_would_read_differently() {
    for (cols, text, focus, selected, new_cols) in [
        (
            20,
            "\x1b[?1049hhttps://example.com/東京",
            (3, 1),
            "https://example.com/東京",
            30,
        ),
        (
            20,
            "https://example.com/東京\x1b[?7l",
            (3, 1),
            "https://example.com/東京",
            30,
        ),
        (10, "東a\t", (9, 0), "東a", 4),
        (5, "東京   \r\nAB", (1, 2), "東京 \nAB", 12),
    ] {
        let mut t = run_size(cols, 4, text.as_bytes());
        t.set_keeps_view_on_resize(true);
        assert_eq!(select(&mut t, (0, 0), focus).as_deref(), Some(selected));
        t.resize(GridSize::new(new_cols, 4));
        assert_eq!(t.selected_text(), None, "{text:?}");
    }
}

fn assert_a_kept_selection_is_a_part_of_the_first(
    cases: usize,
    before_text: &str,
    after_text: &str,
) {
    let mut random = FixedRandom(0x9E37_79B9_7F4A_7C15);
    let mut kept = 0;
    for case in 0..cases {
        let text = before_text.to_owned() + &random.text_without_repeats() + after_text;
        let (cols, rows) = (random.below(30) + 1, random.below(8) + 1);
        let limit_lines = [0, 5, 100][random.below(3)];
        let mut t = Terminal::new(GridSize::new(cols as u16, rows as u16));
        t.set_scrollback_limit_lines(limit_lines);
        t.set_keeps_view_on_resize(true);
        Stream::new().feed(text.as_bytes(), &mut t);
        let total_rows = t.scrollback_len() + rows;
        let anchor = (random.below(cols) as u16, random.below(total_rows));
        let focus = (random.below(cols) as u16, random.below(total_rows));
        let selected = select(&mut t, anchor, focus).unwrap_or_default();
        let mut sizes = vec![(cols, rows)];
        for _ in 0..4 {
            let (cols, rows) = (random.below(30) + 1, random.below(8) + 1);
            sizes.push((cols, rows));
            t.resize(GridSize::new(cols as u16, rows as u16));
            let now = t.selected_text().unwrap_or_default();
            assert!(
                selected.contains(&now),
                "case {case}: {now:?} is not in {selected:?}; {text:?} {anchor:?} {focus:?} {sizes:?} history {limit_lines}"
            );
            kept += usize::from(!now.trim().is_empty());
        }
    }
    assert!(kept > 4000, "{kept}");
}

#[test]
fn a_kept_selection_is_never_more_than_was_selected() {
    assert_a_kept_selection_is_a_part_of_the_first(4000, "", "");
}

#[test]
fn a_kept_selection_is_never_more_than_was_selected_without_a_reflow() {
    assert_a_kept_selection_is_a_part_of_the_first(8000, "\x1b[?1049h", "");
    assert_a_kept_selection_is_a_part_of_the_first(8000, "", "\x1b[?7l");
}

#[test]
fn a_kept_view_starts_with_the_same_line_at_every_size() {
    let text: String = (0..40)
        .map(|line| format!("line {line} is wider than a narrow pane\r\n"))
        .collect();
    let mut t = run_size(40, 10, text.as_bytes());
    t.set_keeps_view_on_resize(true);
    t.scroll_viewport_up(12);
    let top = top_line(&t);
    for (cols, rows) in [(40, 4), (40, 14), (12, 14), (60, 6), (40, 10)] {
        t.resize(GridSize::new(cols, rows));
        assert!(top.starts_with(&top_line(&t)) || top_line(&t).starts_with(&top));
        assert!(top_line(&t).starts_with(&top[..7]), "{cols}x{rows}");
    }
    assert_eq!(top_line(&t), top);
    t.scroll_viewport_to_bottom();
    t.resize(GridSize::new(12, 4));
    assert_eq!(t.viewport_offset(), 0);
}

#[test]
fn resize_shrink_rows_keeps_cursor_in_bounds() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    let mut s = Stream::new();
    s.feed(b"\x1b[24;1H", &mut t); // cursor to the last row
    assert_eq!(t.primary.cursor.y, 23);
    t.resize(GridSize::new(80, 10));
    assert_eq!(t.primary.rows, 10);
    assert_eq!(t.primary.grid.len(), 10);
    assert!(t.primary.cursor.y < 10);
}

#[test]
fn take_visible_rows_with_damage_isolates_a_single_row_and_clears_on_consume() {
    // AC-WP4-01: a single cell mutation in one row sets ONLY that row's
    // dirty flag; all other rows stay clean. `take_visible_rows_with_damage`
    // then clears the flag it just reported.
    let mut t = run_size(4, 3, b""); // fresh terminal: every row starts dirty.
    let screen = &mut t.primary;

    // Drain the initial all-dirty state so the next assertion is meaningful.
    let (_, initial_dirty) = screen.take_visible_rows_with_damage();
    assert_eq!(initial_dirty, vec![true, true, true]);
    let (_, drained_dirty) = screen.take_visible_rows_with_damage();
    assert_eq!(drained_dirty, vec![false, false, false]);

    // Mutate row 1 only (a real cell-mutating path, not a direct field poke).
    // `cursor_position` is 1-based: (row=2, col=1) -> (y=1, x=0).
    screen.cursor_position(2, 1);
    screen.print('x', true, false);

    let (rows, dirty) = screen.take_visible_rows_with_damage();
    assert_eq!(dirty, vec![false, true, false]);
    assert_eq!(rows[1].cells[0].ch, 'x');

    // Consuming clears the flag; an unchanged next frame reports all clean.
    let (_, dirty_after) = screen.take_visible_rows_with_damage();
    assert_eq!(dirty_after, vec![false, false, false]);
}

#[test]
fn visible_rows_into_reuses_live_row_storage() {
    let mut t = run_size(4, 2, b"AB");
    let mut rows = t.primary.visible_rows();
    let row0_cells = rows[0].cells.as_ptr();

    t.primary.cursor_position(1, 1);
    t.primary.print('Z', true, false);
    t.primary.visible_rows_into(&mut rows);

    assert_eq!(rows[0].cells.as_ptr(), row0_cells);
    assert_eq!(rows[0].cells[0].ch, 'Z');
    assert_eq!(rows.len(), 2);
}

#[test]
fn live_rows_ignores_viewport_scrollback() {
    let mut t = run_size(10, 3, b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
    t.scroll_viewport_up(2);
    assert_eq!(t.viewport_offset(), 2);

    let visible: Vec<String> = t
        .active()
        .visible_rows()
        .iter()
        .map(|row| {
            row.cells
                .iter()
                .map(|c| c.ch)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    let live: Vec<String> = t
        .active()
        .live_rows()
        .map(|row| {
            row.cells
                .iter()
                .map(|c| c.ch)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();

    assert_eq!(visible, vec!["one", "two", "three"]);
    assert_eq!(live, vec!["three", "four", "five"]);
}

#[test]
fn resize_shrink_rows_keeps_cursor_on_its_content() {
    // Cursor mid-screen (row 11 → y=10) with a marker on its line; shrinking
    // to 10 rows must keep the cursor on that same content, not drop it.
    let mut t = Terminal::new(GridSize::new(80, 24));
    let mut s = Stream::new();
    s.feed(b"\x1b[11;1HZ", &mut t);
    assert_eq!(cell(&t, 0, 10).ch, 'Z');
    t.resize(GridSize::new(80, 10));
    let cy = t.primary.cursor.y as usize;
    assert!(cy < 10);
    assert_eq!(cell(&t, 0, cy).ch, 'Z');
}

#[test]
fn resize_shrink_rows_preserves_nonempty_rows_below_cursor() {
    let mut t = run_size(
        5,
        5,
        b"\x1b[1;1HA\x1b[2;1HB\x1b[3;1HC\x1b[4;1HD\x1b[5;1HE\x1b[3;1H",
    );

    t.resize(GridSize::new(5, 3));

    assert_eq!(t.scrollback_len(), 2);
    assert_eq!(row_text(&t, 0, 1), "C");
    assert_eq!(row_text(&t, 1, 1), "D");
    assert_eq!(row_text(&t, 2, 1), "E");
    assert_eq!(t.primary.cursor.y, 0);
}

#[test]
fn resize_reflow_preserves_nonempty_rows_below_cursor() {
    for cols in [9, 11] {
        let mut t = run_size(10, 4, b"AAAA\r\nBBBB\r\nCCCC\r\nDDDD\x1b[H");

        t.resize(GridSize::new(cols, 3));

        assert_eq!(t.scrollback_len(), 1);
        assert_eq!(t.primary.absolute_row(0).unwrap().cells[0].ch, 'A');
        assert_eq!(row_text(&t, 0, 4), "BBBB");
        assert_eq!(row_text(&t, 1, 4), "CCCC");
        assert_eq!(row_text(&t, 2, 4), "DDDD");
        assert_eq!(t.primary.cursor.y, 0);
    }
}

#[test]
fn resize_reflow_preserves_wrapped_content_below_cursor() {
    let mut t = run_size(8, 3, b"AAAA\r\nBBBBBBBB\r\nCCCCCCCC\x1b[H");

    t.resize(GridSize::new(4, 3));

    assert_eq!(t.scrollback_len(), 2);
    assert_eq!(t.primary.absolute_row(0).unwrap().cells[0].ch, 'A');
    let wrapped = t.primary.absolute_row(1).unwrap();
    assert_eq!(wrapped.cells[0].ch, 'B');
    assert!(wrapped.wrapped);
    assert_eq!(row_text(&t, 0, 4), "BBBB");
    assert_eq!(row_text(&t, 1, 4), "CCCC");
    assert!(t.primary.grid[1].wrapped);
    assert_eq!(row_text(&t, 2, 4), "CCCC");
}

#[test]
fn resize_reflow_drops_erased_trailing_rows_before_scrolling() {
    let mut t = run_size(
        10,
        5,
        b"AAAA\r\nBBBB\r\nCCCC\r\nDDDD\r\nEEEE\x1b[4;1H\x1b[J\x1b[3;1H\x1b7",
    );

    t.resize(GridSize::new(11, 3));

    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(row_text(&t, 0, 4), "AAAA");
    assert_eq!(row_text(&t, 1, 4), "BBBB");
    assert_eq!(row_text(&t, 2, 4), "CCCC");
    assert_eq!(t.primary.cursor.y, 2);
    assert_eq!(t.primary.saved_cursor.unwrap().y, 2);
}

#[test]
fn resize_shrink_rows_treats_erased_rows_below_cursor_as_disposable() {
    // Rows 4-5 held text and were then cleared with EL 2; they are visually
    // blank and must be dropped before anything moves into scrollback.
    let mut t = run_size(
        5,
        5,
        b"\x1b[1;1HA\x1b[2;1HB\x1b[3;1HC\x1b[4;1HD\x1b[5;1HE\x1b[4;1H\x1b[2K\x1b[5;1H\x1b[2K\x1b[3;1H",
    );

    t.resize(GridSize::new(5, 3));

    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(row_text(&t, 0, 1), "A");
    assert_eq!(row_text(&t, 1, 1), "B");
    assert_eq!(row_text(&t, 2, 1), "C");
    assert_eq!(t.primary.cursor.y, 2);
}

#[test]
fn wide_char_wrap_flags_the_row_end_filler() {
    let t = run_size(4, 2, "abc界Z".as_bytes());

    assert!(cell(&t, 3, 0).attrs.contains(CellAttrs::WIDE_PAD));
    assert!(!cell(&t, 2, 0).attrs.contains(CellAttrs::WIDE_PAD));
}

#[test]
fn wide_char_wrap_blanks_stale_content_under_the_filler() {
    let t = run_size(4, 2, "wxyz\x1b[1;4H界Z".as_bytes());

    assert_eq!(cell(&t, 3, 0).ch, ' ');
    assert!(cell(&t, 3, 0).attrs.contains(CellAttrs::WIDE_PAD));
}

#[test]
fn growing_reflow_drops_the_wide_wrap_filler() {
    let mut t = run_size(4, 3, "abc界Z".as_bytes());

    t.resize(GridSize::new(8, 3));

    assert_eq!(row_text(&t, 0, 6), "abc界 Z");
    assert!(!t.primary.grid[0].wrapped);
}

#[test]
fn shrinking_reflow_flags_the_wide_wrap_filler() {
    let mut t = run_size(8, 3, "abc界Z".as_bytes());

    t.resize(GridSize::new(4, 3));

    assert!(cell(&t, 3, 0).attrs.contains(CellAttrs::WIDE_PAD));
    assert_eq!(cell(&t, 0, 1).ch, '界');
}

#[test]
fn reflow_keeps_a_real_space_at_the_row_end() {
    let mut t = run_size(4, 3, "abc 界".as_bytes());
    assert!(!cell(&t, 3, 0).attrs.contains(CellAttrs::WIDE_PAD));

    t.resize(GridSize::new(8, 3));

    assert_eq!(row_text(&t, 0, 6), "abc 界 ");
}

#[test]
fn selected_text_and_search_skip_the_wide_wrap_filler() {
    let mut t = run_size(4, 3, "abc界Z".as_bytes());

    t.select_all();
    assert_eq!(
        t.selected_text().as_deref().map(|text| text.trim_end()),
        Some("abc界Z")
    );

    t.set_search_query("c界Z");
    assert_eq!(t.primary.search.matches().len(), 1);
}

#[test]
fn delete_chars_drops_the_shifted_wide_wrap_filler() {
    let mut t = run_size(4, 3, "abc界Z\x1b[1;1H\x1b[P".as_bytes());

    assert!(!cell(&t, 2, 0).attrs.contains(CellAttrs::WIDE_PAD));
    // DCH also ends the row's soft wrap (Ghostty v1.3.1), so the copy
    // breaks the line there.
    assert!(!t.primary.grid[0].wrapped);
    t.select_all();
    assert_eq!(
        t.selected_text().as_deref().map(|text| text.trim_end()),
        Some("bc\n界Z")
    );
}

#[test]
fn reflow_after_an_old_right_margin_wrap_is_path_independent() {
    // The wide glyph wraps at the right margin (column 4 of 8), which is a
    // hard line end (Ghostty records a soft wrap only from the screen's last
    // column), so no width brings it back to the first row.
    let bytes = "\x1b[?69h\x1b[1;4sabc界Z\x1b[?69l".as_bytes();
    let wide_x = |t: &Terminal| {
        assert!((0..12).all(|x| cell(t, x, 0).ch != '界'));
        (0..12)
            .find(|&x| cell(t, x, 1).ch == '界')
            .expect("the wide glyph stays on the second row")
    };

    let mut direct = run_size(8, 3, bytes);
    direct.resize(GridSize::new(12, 3));
    let mut via_narrow = run_size(8, 3, bytes);
    via_narrow.resize(GridSize::new(4, 3));
    via_narrow.resize(GridSize::new(12, 3));

    assert_eq!(wide_x(&direct), wide_x(&via_narrow));
    assert!((0..12).all(|x| !cell(&direct, x, 0).attrs.contains(CellAttrs::WIDE_PAD)));
}

#[test]
fn rectangle_scroll_drops_the_moved_wide_wrap_filler() {
    let mut t = run_size(
        8,
        3,
        "\x1b[?69h\x1b[1;4s\x1b[2;1Habc界\x1b[S\x1b[?69l\x1b[1;5HQ".as_bytes(),
    );

    t.select_all();
    let text = t.selected_text().expect("text on screen");
    assert!(text.starts_with("abc Q"), "{text:?}");
    t.set_search_query("c Q");
    assert_eq!(t.primary.search.matches().len(), 1);
}

#[test]
fn a_wrap_at_a_narrow_right_margin_leaves_a_plain_blank() {
    let t = run_size(8, 3, "\x1b[?69h\x1b[1;4sabc界Z\x1b[?69l\x1b[1;8H界Q".as_bytes());

    assert!(!cell(&t, 3, 0).attrs.contains(CellAttrs::WIDE_PAD));
    assert!(cell(&t, 7, 0).attrs.contains(CellAttrs::WIDE_PAD));
}

#[test]
fn seed_mark_wide_pad_keeps_the_occupancy_watermark() {
    let mut t = run_size(4, 3, b"");
    t.set_seed_input(true);
    Stream::new().feed(b"\x1b[1;4H\x1b[>$w", &mut t);
    t.set_seed_input(false);

    assert!(t.primary.grid[0].occupied() >= 4);
    Stream::new().feed(b"\x1b[2J", &mut t);
    assert!(t.primary.grid[0].is_blank());
}

#[test]
fn resize_reflow_grow_keeps_top_when_cursor_is_above_bottom() {
    // Ghostty parity: growing with the cursor above the last row adds rows at
    // the bottom instead of pulling history back above (e.g. after Ctrl+L).
    let mut t = run_size(
        10,
        5,
        b"L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6\r\nL7\r\nL8\x1b[H\x1b[JP",
    );
    assert_eq!(t.scrollback_len(), 3);

    t.resize(GridSize::new(12, 9));

    assert_eq!(t.scrollback_len(), 3);
    assert_eq!(row_text(&t, 0, 2), "P ");
    assert_eq!(t.primary.cursor.y, 0);
}

#[test]
fn resize_reflow_grow_pulls_history_when_cursor_is_on_last_row() {
    let mut t = run_size(10, 5, b"L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6\r\nL7\r\nL8");
    assert_eq!(t.scrollback_len(), 3);

    t.resize(GridSize::new(12, 9));

    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(row_text(&t, 0, 2), "L1");
    assert_eq!(row_text(&t, 7, 2), "L8");
    assert_eq!(t.primary.cursor.y, 7);
}

#[test]
fn reflow_routes_rows_around_a_cursor_line_longer_than_the_window() {
    let mut term = Terminal::new(GridSize::new(10, 3));
    let mut stream = Stream::new();
    let text: String = (0..95).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    stream.feed(format!("first\r\n{text}").as_bytes(), &mut term);

    term.resize(GridSize::new(5, 3));

    // 1 row for "first" and 19 for the wrapped line: the cursor line keeps its
    // last rows in the window and everything above reaches scrollback in order.
    assert_eq!(term.scrollback_len(), 17);
    assert_eq!(term.active().cursor.y, 2);
    term.scroll_viewport_to_top();
    let top = term.active().visible_rows();
    assert_eq!(top[0].cells[0].ch, 'f');
    assert_eq!(top[1].cells[0].ch, 'a');
    assert_eq!(top[2].cells[0].ch, 'f');
    term.scroll_viewport_to_bottom();
    let bottom = term.active().visible_rows();
    let last: String = bottom[2].cells.iter().map(|cell| cell.ch).collect();
    assert_eq!(last, text[90..].to_string());
}

/// The latch survives a resize and the cursor stays on its character, so the
/// next print starts a new line instead of overwriting it (Ghostty v1.3.1,
/// checked against its VT core with a resize step).
#[test]
fn resize_keeps_the_deferred_wrap_latch_on_its_character() {
    // Narrower: `h` ends up at the end of the second row, latch still set.
    let mut t = run_size(8, 3, b"abcdefgh");
    t.resize(GridSize::new(4, 3));
    Stream::new().feed(b"Z", &mut t);
    assert_eq!(row_text(&t, 0, 4), "abcd");
    assert_eq!(row_text(&t, 1, 4), "efgh");
    assert_eq!(row_text(&t, 2, 4), "Z   ");

    // Wider: the cursor stays on `l` rather than moving past it.
    let mut t = run_size(4, 3, b"abcdefghijkl");
    t.resize(GridSize::new(8, 3));
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (3, 1));
    assert!(t.primary.cursor.pending_wrap);
    Stream::new().feed(b"Z", &mut t);
    assert_eq!(row_text(&t, 1, 8), "ijkl    ");
    assert_eq!(row_text(&t, 2, 8), "Z       ");

    // Rows only.
    let mut t = run_size(4, 3, b"abcd");
    t.resize(GridSize::new(4, 5));
    Stream::new().feed(b"Z", &mut t);
    assert_eq!(row_text(&t, 0, 4), "abcd");
    assert_eq!(row_text(&t, 1, 4), "Z   ");
}

/// A saved latch settles onto the next cell once the screen is wider, so a
/// later DECRC continues the line (Ghostty v1.3.1).
#[test]
fn resize_wider_settles_a_saved_deferred_wrap() {
    let mut t = run_size(4, 4, b"abcd\x1b7\x1b[3;1H");
    t.resize(GridSize::new(8, 4));
    Stream::new().feed(b"\x1b8Z", &mut t);
    assert_eq!(row_text(&t, 0, 8), "abcdZ   ");
}

/// Growing the rows with the cursor on the last row brings history back,
/// with or without a column change (Ghostty v1.3.1).
#[test]
fn resize_rows_only_grow_pulls_history_when_cursor_is_on_last_row() {
    let mut t = run_size(10, 5, b"L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6\r\nL7\r\nL8");
    assert_eq!(t.scrollback_len(), 3);
    t.resize(GridSize::new(10, 9));
    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(row_text(&t, 0, 2), "L1");
    assert_eq!(row_text(&t, 7, 2), "L8");
    assert_eq!(t.primary.cursor.y, 7);

    // Above the last row, the top stays and rows are added below.
    let mut t = run_size(10, 3, b"L1\r\nL2\r\nL3\r\nL4\r\nL5\x1b[1;1H");
    t.resize(GridSize::new(10, 5));
    assert_eq!(t.scrollback_len(), 2);
    assert_eq!(row_text(&t, 0, 2), "L3");
    assert_eq!(t.primary.cursor.y, 0);
}

/// The alternate screen never reflows, and the primary does not with DECAWM
/// off: rows are cut or padded, each keeping its own line (Ghostty v1.3.1).
#[test]
fn resize_does_not_reflow_the_alternate_screen_or_without_autowrap() {
    let mut t = run_size(4, 3, b"\x1b[?1049habcdefgh");
    t.resize(GridSize::new(8, 3));
    assert_eq!(active_row_text(&t, 0, 8), "abcd    ");
    assert_eq!(active_row_text(&t, 1, 8), "efgh    ");

    let mut t = run_size(8, 3, b"\x1b[?1049habcdefgh\r\nxy");
    t.resize(GridSize::new(4, 3));
    assert_eq!(active_row_text(&t, 0, 4), "abcd");
    assert_eq!(active_row_text(&t, 1, 4), "xy  ");

    let mut t = run_size(4, 3, b"abcdefgh\x1b[?7l");
    t.resize(GridSize::new(8, 3));
    assert_eq!(row_text(&t, 0, 8), "abcd    ");
    assert_eq!(row_text(&t, 1, 8), "efgh    ");

    // Cut rows keep their soft wrap; a later reflow still joins them.
    let mut t = run_size(4, 3, b"abcdefgh\x1b[?7l");
    t.resize(GridSize::new(2, 3));
    Stream::new().feed(b"\x1b[?7h", &mut t);
    t.resize(GridSize::new(8, 3));
    assert_eq!(row_text(&t, 0, 8), "abef    ");
}

/// Cells a resize creates are default blanks, not the pen's background:
/// padding with the pen painted history, and the painted tails then wrapped
/// into extra rows on every later resize, growing the scrollback without
/// bound.
#[test]
fn resize_pads_with_default_blanks_not_the_pen() {
    let mut t = run_size(6, 3, b"ab\r\nxy\x1b[41m");
    t.resize(GridSize::new(3, 3));
    t.resize(GridSize::new(8, 3));
    for y in 0..3 {
        for x in 2..8 {
            assert_eq!(cell(&t, x, y).bg, noa_core::Color::Default, "{x},{y}");
        }
    }

    let mut t = run_size(20, 3, b"");
    let mut s = Stream::new();
    for i in 0..40 {
        s.feed(format!("line {i}\r\n").as_bytes(), &mut t);
    }
    s.feed(b"\x1b[41m", &mut t);
    let before = t.scrollback_len();
    for _ in 0..10 {
        t.resize(GridSize::new(7, 3));
        t.resize(GridSize::new(20, 3));
    }
    assert_eq!(t.scrollback_len(), before);
}

/// Pulling history back on a rows-only grow keeps every row's coordinates,
/// so a selection made before it still selects the same text.
#[test]
fn resize_rows_only_grow_pull_keeps_the_selection() {
    let mut t = run_size(10, 3, b"L1\r\nL2\r\nL3\r\nL4\r\nL5");
    let top = t.scrollback_len();
    t.set_selection(
        crate::SelectionPoint::new(0, top),
        crate::SelectionPoint::new(1, top + 1),
    );
    let before = t.selected_text();
    assert_eq!(before.as_deref(), Some("L3\nL4"));
    t.resize(GridSize::new(10, 5));
    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(t.selected_text(), before);
}

/// A rows-only grow that pulls history back keeps every soft wrap, so a
/// later width change still joins the wrapped line (Ghostty v1.3.1).
#[test]
fn resize_rows_only_grow_pull_keeps_soft_wraps() {
    let mut t = run_size(4, 3, b"abcdefgh\r\n1\r\n2\r\n3");
    t.resize(GridSize::new(4, 5));
    assert!(t.primary.grid[0].wrapped);
    t.resize(GridSize::new(8, 5));
    assert_eq!(row_text(&t, 0, 8), "abcdefgh");
}

#[test]
fn height_growth_keeps_image_anchors_and_copy_mode_on_the_same_content() {
    let mut t = run_size(8, 3, b"line0\r\nline1\r\nline2\r\nline3\r\nline4");
    t.set_pixel_metrics(8, 16, 64, 48);
    feed(
        &mut t,
        &kitty_apc("a=T,f=32,s=1,v=1,i=1,C=1", &[1, 2, 3, 255]),
    );
    let placements = t.primary.kitty_placements.clone();
    assert_eq!(placements.len(), 1);
    let mut copy = crate::CopyModeState::enter(&mut t).unwrap();
    copy.move_cursor(&mut t, crate::CopyDirection::Left, true);
    let point = copy.cursor();
    let anchor = copy.anchor();
    let text = t.selected_text();
    let generation = t.grid_coordinate_generation();
    let image = t.kitty_images.get(1).unwrap().rgba.clone();

    t.resize(GridSize::new(8, 5));
    copy.repair_eviction(&mut t);

    assert_eq!(t.primary.kitty_placements, placements);
    assert_eq!(t.kitty_images.get(1).unwrap().rgba, image);
    assert_eq!(copy.cursor(), point);
    assert_eq!(copy.anchor(), anchor);
    assert_eq!(t.selected_text(), text);
    assert_eq!(t.grid_coordinate_generation(), generation);
}

#[test]
fn height_growth_keeps_pinned_search_but_rejects_its_old_layout() {
    let mut t = run_size(8, 2, b"needle\r\nmore\r\nneedle\r\ntail");
    t.primary.trim_memory();
    t.set_search_query("needle");
    let matches = t.primary.search.matches().to_vec();
    let snapshot = t.primary.search_snapshot();
    let before = snapshot.find_matches("needle", || false).unwrap();
    t.resize(GridSize::new(8, 4));
    assert_eq!(t.primary.search.matches(), matches);
    assert_eq!(snapshot.find_matches("needle", || false).unwrap(), before);
    assert!(!t.apply_search_snapshot(&snapshot, "needle".into(), before.into()));
    assert_eq!(t.primary.search.matches(), matches);
}
