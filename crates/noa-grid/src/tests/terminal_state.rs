#[test]
fn deferred_wrap_latch() {
    // 80 chars into an 80-col row: cursor parks at the last column, latched, no wrap.
    let t = run(&[b'x'; 80]);
    assert_eq!(t.primary.cursor.x, 79);
    assert_eq!(t.primary.cursor.y, 0);
    assert!(t.primary.cursor.pending_wrap);
    assert!(!t.primary.grid[0].wrapped);

    // The 81st char triggers the wrap: row 0 marked wrapped, char lands at (0,1).
    let t = run(&[b'x'; 81]);
    assert!(t.primary.grid[0].wrapped);
    assert_eq!(cell(&t, 0, 1).ch, 'x');
    assert_eq!(t.primary.cursor.y, 1);
    assert_eq!(t.primary.cursor.x, 1);
}

#[test]
fn cjk_utf8_split_across_feeds_decodes_without_replacement() {
    let mut t = Terminal::new(GridSize::new(10, 2));
    let mut s = Stream::new();

    for byte in "無効化".as_bytes() {
        s.feed(&[*byte], &mut t);
    }

    assert_eq!(cell(&t, 0, 0).ch, '無');
    assert_eq!(cell(&t, 2, 0).ch, '効');
    assert_eq!(cell(&t, 4, 0).ch, '化');
    assert!(cell(&t, 0, 0).attrs.contains(CellAttrs::WIDE));
    assert!(cell(&t, 1, 0).attrs.contains(CellAttrs::WIDE_SPACER));
    assert!(cell(&t, 2, 0).attrs.contains(CellAttrs::WIDE));
    assert!(cell(&t, 3, 0).attrs.contains(CellAttrs::WIDE_SPACER));
    assert!(cell(&t, 4, 0).attrs.contains(CellAttrs::WIDE));
    assert!(cell(&t, 5, 0).attrs.contains(CellAttrs::WIDE_SPACER));
}

#[test]
fn absolute_move_clears_latch_no_wrap() {
    // 80 x's (latched) then CHA to column 1 must NOT wrap.
    let mut bytes = vec![b'x'; 80];
    bytes.extend_from_slice(b"\x1b[G");
    let t = run(&bytes);
    assert!(!t.primary.cursor.pending_wrap);
    assert_eq!(t.primary.cursor.x, 0);
    assert_eq!(t.primary.cursor.y, 0);
}

#[test]
fn cursor_position_clamped() {
    // CUP well past the screen clamps to (row 23, col 79) on 80×24.
    let t = run(b"\x1b[99;99H");
    assert_eq!(t.primary.cursor.y, 23);
    assert_eq!(t.primary.cursor.x, 79);
}

#[test]
fn decscusr_updates_cursor_style() {
    let t = run(b"\x1b[4 q");
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyUnderline);

    let t = run(b"\x1b[6 q");
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyBar);

    let t = run(b"\x1b[0 q");
    assert_eq!(t.primary.cursor.style, CursorStyle::BlinkingBlock);
}

#[test]
fn set_default_cursor_style_applies_and_decscusr_zero_resets_to_it() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.set_default_cursor_style(CursorStyle::SteadyBar);
    // Applied immediately as the active cursor style.
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyBar);

    let mut s = Stream::new();
    // A concrete DECSCUSR changes the style away from the default.
    s.feed(b"\x1b[2 q", &mut t);
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyBlock);
    // DECSCUSR 0 resets to the configured default, not a hardcoded block.
    s.feed(b"\x1b[0 q", &mut t);
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyBar);
    // An omitted parameter is 0 (ECMA-48, Ghostty v1.3.1), not a block.
    s.feed(b"\x1b[2 q\x1b[ q", &mut t);
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyBar);
    // A style past 6 is ignored.
    s.feed(b"\x1b[4 q\x1b[7 q", &mut t);
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyUnderline);
}

#[test]
fn cup_is_one_based() {
    let t = run(b"\x1b[3;5H");
    assert_eq!(t.primary.cursor.y, 2);
    assert_eq!(t.primary.cursor.x, 4);
}

#[test]
fn decom_makes_cup_and_cpr_relative_to_the_scroll_region() {
    let t = run_size(
        10,
        8,
        b"\x1b[?69h\x1b[3;8s\x1b[3;6r\x1b[?6h\x1b[2;2H\x1b[6n",
    );

    assert_eq!(t.primary.cursor.y, 3);
    assert_eq!(t.primary.cursor.x, 3);
    assert_eq!(t.pending_writes, b"\x1b[2;2R");
}

#[test]
fn decom_set_and_reset_home_to_the_active_origin() {
    let t = run_size(10, 8, b"\x1b[3;6r\x1b[?6h");
    assert_eq!(t.primary.cursor.y, 2);

    let t = run_size(10, 8, b"\x1b[3;6r\x1b[?6h\x1b[?6l");
    assert_eq!(t.primary.cursor.y, 0);
    assert_eq!(t.primary.cursor.x, 0);
}

#[test]
fn decsc_decrc_restore_origin_mode_for_cursor_addressing() {
    let t = run_size(
        10,
        8,
        b"\x1b[3;6r\x1b[?6h\x1b7\x1b[?6l\x1b8\x1b[2;2H",
    );

    assert!(t.modes.origin_mode());
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (1, 3));
}

#[test]
fn decsc_decrc_restore_absolute_mode_for_cursor_addressing() {
    let t = run_size(
        10,
        8,
        b"\x1b[3;6r\x1b7\x1b[?6h\x1b8\x1b[2;2H",
    );

    assert!(!t.modes.origin_mode());
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (1, 1));
}

#[test]
fn alternate_screen_1048_restores_origin_mode_with_the_cursor() {
    let t = run_size(
        10,
        8,
        b"\x1b[3;6r\x1b[?6h\x1b[?1048h\x1b[?6l\x1b[?1048l\x1b[2;2H",
    );

    assert!(t.modes.origin_mode());
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (1, 3));
}

#[test]
fn alternate_screen_1049_restores_origin_mode_with_the_primary_cursor() {
    let t = run_size(
        10,
        8,
        b"\x1b[3;6r\x1b[?6h\x1b[?1049h\x1b[?6l\x1b[?1049l\x1b[2;2H",
    );

    assert!(t.modes.origin_mode());
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (1, 3));
}

#[test]
fn decslrm_requires_left_right_margin_mode() {
    let t = run_size(10, 5, b"\x1b[3;7s");

    assert_eq!(t.primary.horizontal_margins, None);
    assert_eq!(t.primary.cursor.x, 0);
    assert_eq!(t.primary.cursor.y, 0);
}

#[test]
fn decslrm_sets_horizontal_margins_and_homes_the_cursor() {
    // xterm/Ghostty: DECSLRM homes to the *screen's* top-left; only DECOM
    // makes home margin-relative (N07).
    let t = run_size(10, 5, b"\x1b[?69h\x1b[3;7s");

    assert_eq!(
        t.primary.horizontal_margins,
        Some(HorizontalMargins { left: 2, right: 6 })
    );
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (0, 0));

    let t = run_size(10, 5, b"\x1b[?69h\x1b[?6h\x1b[3;7s");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (2, 0));
}

#[test]
fn horizontal_margins_clamp_cursor_motion_and_carriage_return() {
    let t = run_size(10, 5, b"\x1b[?69h\x1b[3;7s\x1b[99C");
    assert_eq!(t.primary.cursor.x, 6);

    // CUB is not stopped by the left margin (Ghostty v1.3.1; xterm stops
    // at it); CR is.
    let t = run_size(10, 5, b"\x1b[?69h\x1b[3;7s\x1b[99C\x1b[99D");
    assert_eq!(t.primary.cursor.x, 0);

    let t = run_size(10, 5, b"\x1b[?69h\x1b[3;7s\x1b[99C\r");
    assert_eq!(t.primary.cursor.x, 2);
}

#[test]
fn horizontal_margins_wrap_printing_to_left_margin() {
    let t = run_size(10, 5, b"\x1b[?69h\x1b[3;7s\x1b[3GabcdeZ");

    assert_eq!(row_text(&t, 0, 8), "  abcde ");
    assert_eq!(cell(&t, 2, 1).ch, 'Z');
    assert_eq!(t.primary.cursor.x, 3);
    assert_eq!(t.primary.cursor.y, 1);
}

#[test]
fn left_right_margin_reset_restores_full_width_motion() {
    let t = run_size(10, 5, b"\x1b[?69h\x1b[3;7s\x1b[?69l\x1b[1G");

    assert_eq!(t.primary.horizontal_margins, None);
    assert_eq!(t.primary.cursor.x, 0);
}

#[test]
fn insert_mode_shifts_existing_text_instead_of_overwriting_it() {
    let t = run_size(8, 1, b"abcdef\x1b[1;3H\x1b[4hXY");

    assert_eq!(row_text(&t, 0, 8), "abXYcdef");
}

#[test]
fn horizontal_margins_bound_ich_and_dch() {
    let inserted = run_size(
        10,
        1,
        b"0123456789\x1b[?69h\x1b[3;8s\x1b[5G\x1b[2@",
    );
    assert_eq!(row_text(&inserted, 0, 10), "0123  4589");

    let deleted = run_size(
        10,
        1,
        b"0123456789\x1b[?69h\x1b[3;8s\x1b[5G\x1b[2P",
    );
    assert_eq!(row_text(&deleted, 0, 10), "012367  89");
}

#[test]
fn horizontal_margins_bound_il_and_dl() {
    let prefix = b"\x1b[1;1HAAAAAAAA\x1b[2;1HBBBBBBBB\x1b[3;1HCCCCCCCC\x1b[4;1HDDDDDDDD\x1b[5;1HEEEEEEEE\x1b[6;1HFFFFFFFF\x1b[?69h\x1b[3;6s\x1b[2;5r\x1b[3;3H";

    let inserted = run_size(8, 6, &[prefix.as_slice(), b"\x1b[L"].concat());
    assert_eq!(row_text(&inserted, 2, 8), "CC    CC");
    assert_eq!(row_text(&inserted, 3, 8), "DDCCCCDD");
    assert_eq!(row_text(&inserted, 4, 8), "EEDDDDEE");

    let deleted = run_size(8, 6, &[prefix.as_slice(), b"\x1b[M"].concat());
    assert_eq!(row_text(&deleted, 2, 8), "CCDDDDCC");
    assert_eq!(row_text(&deleted, 3, 8), "DDEEEEDD");
    assert_eq!(row_text(&deleted, 4, 8), "EE    EE");
}

#[test]
fn horizontal_margins_bound_su_and_sd() {
    let prefix = b"\x1b[1;1HAAAAAAAA\x1b[2;1HBBBBBBBB\x1b[3;1HCCCCCCCC\x1b[4;1HDDDDDDDD\x1b[5;1HEEEEEEEE\x1b[6;1HFFFFFFFF\x1b[?69h\x1b[3;6s\x1b[2;5r";

    let up = run_size(8, 6, &[prefix.as_slice(), b"\x1b[S"].concat());
    assert_eq!(row_text(&up, 1, 8), "BBCCCCBB");
    assert_eq!(row_text(&up, 2, 8), "CCDDDDCC");
    assert_eq!(row_text(&up, 3, 8), "DDEEEEDD");
    assert_eq!(row_text(&up, 4, 8), "EE    EE");

    let down = run_size(8, 6, &[prefix.as_slice(), b"\x1b[T"].concat());
    assert_eq!(row_text(&down, 1, 8), "BB    BB");
    assert_eq!(row_text(&down, 2, 8), "CCBBBBCC");
    assert_eq!(row_text(&down, 3, 8), "DDCCCCDD");
    assert_eq!(row_text(&down, 4, 8), "EEDDDDEE");
}

#[test]
fn horizontal_margins_bound_forward_and_backward_tabs() {
    let t = run_size(10, 2, b"\x1b[?69h\x1b[3;6s\t");
    assert_eq!(t.primary.cursor.x, 5);

    // CBT stops at the left margin only in origin mode (Ghostty v1.3.1).
    let t = run_size(10, 2, b"\x1b[?69h\x1b[3;6s\t\x1b[Z");
    assert_eq!(t.primary.cursor.x, 0);

    let t = run_size(10, 2, b"\x1b[?69h\x1b[?6h\x1b[3;6s\t\x1b[Z");
    assert_eq!(t.primary.cursor.x, 2);
}

#[test]
fn keypad_mode_tracks_esc_and_dec_private_mode() {
    let t = run(b"\x1b=");
    assert!(t.modes.app_keypad());

    let t = run(b"\x1b=\x1b>");
    assert!(!t.modes.app_keypad());

    let t = run(b"\x1b[?66h");
    assert!(t.modes.app_keypad());
}

#[test]
fn cursor_down_and_forward_no_overflow_on_large_csi_params() {
    let t = run_size(10, 5, b"\x1b[2;3H\x1b[65535B");
    assert_eq!(t.primary.cursor.y, 4);
    assert_eq!(t.primary.cursor.x, 2);

    let t = run_size(10, 5, b"\x1b[2;3H\x1b[65535C");
    assert_eq!(t.primary.cursor.y, 1);
    assert_eq!(t.primary.cursor.x, 9);
}

#[test]
fn cursor_up_down_only_clamp_to_scroll_region_when_inside_it() {
    let t = run_size(10, 8, b"\x1b[3;6r\x1b[2;1H\x1b[A");
    assert_eq!(t.primary.cursor.y, 0);
    assert_eq!(t.primary.cursor.x, 0);

    let t = run_size(10, 8, b"\x1b[3;6r\x1b[7;1H\x1b[B");
    assert_eq!(t.primary.cursor.y, 7);
    assert_eq!(t.primary.cursor.x, 0);

    let t = run_size(10, 8, b"\x1b[3;6r\x1b[3;1H\x1b[A");
    assert_eq!(t.primary.cursor.y, 2);

    let t = run_size(10, 8, b"\x1b[3;6r\x1b[6;1H\x1b[B");
    assert_eq!(t.primary.cursor.y, 5);
}

#[test]
fn invalid_scroll_region_does_not_home_or_change_existing_region() {
    let t = run_size(10, 8, b"\x1b[2;5r\x1b[4;4H\x1b[6;3r");

    assert_eq!(t.primary.region.top, 1);
    assert_eq!(t.primary.region.bottom, 4);
    assert_eq!(t.primary.cursor.y, 3);
    assert_eq!(t.primary.cursor.x, 3);
}

#[test]
fn dsr_cursor_position_reply() {
    // Move to row 3, col 5, then request DSR-6.
    let t = run(b"\x1b[3;5H\x1b[6n");
    assert_eq!(t.pending_writes, b"\x1b[3;5R");
}

#[test]
fn decxcpr_reports_cursor_position_with_page_one() {
    let t = run(b"\x1b[3;5H\x1b[?6n");
    assert_eq!(t.pending_writes, b"\x1b[?3;5;1R");
}

#[test]
fn decxcpr_is_relative_to_the_scroll_region_under_decom() {
    let t = run_size(
        10,
        8,
        b"\x1b[?69h\x1b[3;8s\x1b[3;6r\x1b[?6h\x1b[2;2H\x1b[?6n",
    );
    assert_eq!(t.pending_writes, b"\x1b[?2;2;1R");
}

#[test]
fn private_operating_status_request_gets_no_reply() {
    let t = run(b"\x1b[?5n");
    assert!(t.pending_writes.is_empty());
}

#[test]
fn take_pending_writes_drains_queue() {
    let mut t = run(b"\x1b[3;5H\x1b[6n");

    assert_eq!(t.take_pending_writes(), b"\x1b[3;5R");
    assert!(t.pending_writes.is_empty());
    assert!(t.take_pending_writes().is_empty());
}

#[test]
fn reply_writes_can_be_suppressed_for_remote_replicas() {
    let mut t = run(b"\x1b[3;5H\x1b[6n");

    t.set_reply_writes_enabled(false);
    assert!(t.pending_writes.is_empty(), "queued reply was not cleared");

    let mut stream = Stream::new();
    // RIS must not turn reply forwarding back on for a remote replica.
    stream.feed(b"\x1b[c\x1b[6n\x1bc\x1b[c", &mut t);
    assert!(t.take_pending_writes().is_empty());
    assert!(t.pending_writes.is_empty());

    t.set_reply_writes_enabled(true);
    assert!(t.take_pending_writes().is_empty(), "suppressed reply leaked late");
    stream.feed(b"\x1b[3;5H\x1b[6n", &mut t);
    assert_eq!(t.take_pending_writes(), b"\x1b[3;5R");
}

#[test]
fn da1_reply() {
    let t = run(b"\x1b[c");
    assert_eq!(t.pending_writes, b"\x1b[?62;4;22c");
}

#[test]
fn decrqss_reports_sgr_cursor_and_margins() {
    let t = run_size(
        10,
        5,
        b"\x1b[31;4:3m\
          \x1b[6 q\
          \x1b[2;4r\
          \x1b[?69h\x1b[3;7s\
          \x1bP$qm\x1b\\\
          \x1bP$q q\x1b\\\
          \x1bP$qr\x1b\\\
          \x1bP$qs\x1b\\\
          \x1bP$qBAD\x1b\\",
    );

    assert_eq!(
        t.pending_writes,
        b"\x1bP1$r0;4:3;31m\x1b\\\
          \x1bP1$r6 q\x1b\\\
          \x1bP1$r2;4r\x1b\\\
          \x1bP1$r3;7s\x1b\\\
          \x1bP0$r\x1b\\"
    );
}

#[test]
fn decrqss_and_xtgettcap_never_echo_invalid_requests_into_pty_input() {
    let t = run(b"\x1bP$qecho pwned\x1b\\\x1bP+qnot hex;7878\x1b\\");

    // Ghostty 1.4.0 leaves a name it does not know unanswered.
    assert_eq!(t.pending_writes, b"\x1bP0$r\x1b\\");
}

#[test]
fn xtgettcap_reports_selected_capabilities() {
    // TN, RGB, an unknown `xx`, Co.
    let t = run(b"\x1bP+q544e;524742;7878;436f\x1b\\");

    assert_eq!(
        t.pending_writes,
        concat!(
            "\x1bP1+r544E=6E6F61\x1b\\",
            "\x1bP1+r524742=38\x1b\\",
            "\x1bP1+r436F=323536\x1b\\",
        )
        .as_bytes()
    );
}

/// Ghostty 1.4.0's replies to these queries: a boolean has no value, `\E`
/// and `^?` come back decoded, and a value with `%` parameters comes back as
/// written.
#[test]
fn xtgettcap_encodes_capabilities_like_ghostty() {
    // am, kbs, kf1, Smulx.
    let t = run(b"\x1bP+q616d;6b6273;6b6631;536d756c78\x1b\\");

    assert_eq!(
        t.pending_writes,
        concat!(
            "\x1bP1+r616D\x1b\\",
            "\x1bP1+r6B6273=7F\x1b\\",
            "\x1bP1+r6B6631=1B4F50\x1b\\",
            "\x1bP1+r536D756C78=5C455B343A25703125646D\x1b\\",
        )
        .as_bytes()
    );
}

#[test]
fn xtgettcap_reports_overline_and_cursor_style_reset_like_ghostty() {
    // Smol, Rmol, Se.
    let t = run(b"\x1bP+q536d6f6c;526d6f6c;5365\x1b\\");

    assert_eq!(
        t.pending_writes,
        concat!(
            "\x1bP1+r536D6F6C=1B5B35336D\x1b\\",
            "\x1bP1+r526D6F6C=1B5B35356D\x1b\\",
            "\x1bP1+r5365=1B5B302071\x1b\\",
        )
        .as_bytes()
    );
}

#[test]
fn glyph_protocol_answers_like_ghostty() {
    // Support, then register Ghostty's test triangle and query it.
    let t = run(concat!(
        "\x1b_25a1;s\x1b\\",
        "\x1b_25a1;r;cp=E0A0;AAEAZABkA4QDhAACAAABAQEB9P5wAyADhPzgAAA=\x1b\\",
        "\x1b_25a1;q;cp=e0a0\x1b\\",
        // Unknown verbs and a missing `;` after the identifier get no reply.
        "\x1b_25a1;x\x1b\\\x1b_25a1s\x1b\\",
    )
    .as_bytes());

    assert_eq!(
        t.pending_writes,
        concat!(
            "\x1b_25a1;s;fmt=glyf\x1b\\",
            "\x1b_25a1;r;cp=e0a0;status=0\x1b\\",
            "\x1b_25a1;q;cp=e0a0;status=glossary\x1b\\",
        )
        .as_bytes()
    );
}

#[test]
fn full_reset_forgets_glyph_registrations() {
    let t = run(concat!(
        "\x1b_25a1;r;cp=e0a0;reply=0;AAEAZABkA4QDhAACAAABAQEB9P5wAyADhPzgAAA=\x1b\\",
        "\x1bc",
        "\x1b_25a1;q;cp=e0a0\x1b\\",
    )
    .as_bytes());

    assert_eq!(t.pending_writes, b"\x1b_25a1;q;cp=e0a0;status=\x1b\\");
}

#[test]
fn xtversion_query_reports_name_and_version() {
    // `CSI > 0 q` and the bare `CSI > q` are both valid XTVERSION queries.
    let t = run(b"\x1b[>0q\x1b[>q");

    let expected = format!(
        "\x1bP>|noa {v}\x1b\\\x1bP>|noa {v}\x1b\\",
        v = env!("CARGO_PKG_VERSION")
    );
    assert_eq!(t.pending_writes, expected.as_bytes());
}

#[test]
fn decrqm_reports_known_mode_state() {
    let t = run(b"\x1b[?25$p\x1b[?25l\x1b[?25$p\x1b[20$p\x1b[?9999$p");

    assert_eq!(
        t.pending_writes,
        b"\x1b[?25;1$y\x1b[?25;2$y\x1b[20;2$y\x1b[?9999;0$y"
    );
}

#[test]
fn decrqm_reports_kam_and_srm_like_ghostty() {
    // KAM defaults reset, SRM set; both follow SM/RM.
    let t = run(b"\x1b[2$p\x1b[12$p\x1b[2h\x1b[12l\x1b[2$p\x1b[12$p");
    assert_eq!(
        t.pending_writes,
        b"\x1b[2;2$y\x1b[12;1$y\x1b[2;1$y\x1b[12;2$y"
    );
}

#[test]
fn soft_and_full_reset_restore_kam_and_srm() {
    let t = run(b"\x1b[2h\x1b[!p\x1b[2$p");
    assert_eq!(t.pending_writes, b"\x1b[2;2$y");
    let t = run(b"\x1b[2h\x1b[12l\x1bc\x1b[2$p\x1b[12$p");
    assert_eq!(t.pending_writes, b"\x1b[2;2$y\x1b[12;1$y");
}

#[test]
fn decrqm_reports_unsupported_ansi_modes_and_dececm_as_permanently_reset() {
    for value in [1, 5, 7, 10, 11, 13, 14, 15, 16, 17, 18, 19] {
        let t = run(format!("\x1b[{value}$p").as_bytes());
        assert_eq!(
            t.pending_writes,
            format!("\x1b[{value};4$y").as_bytes(),
            "ANSI mode {value}"
        );
    }
    let t = run(b"\x1b[?117$p\x1b[9$p");
    // An unlisted ANSI mode is still not recognized.
    assert_eq!(t.pending_writes, b"\x1b[?117;4$y\x1b[9;0$y");
}

#[test]
fn decrqm_reports_alternate_scroll_mode_1007_state() {
    // 1007 defaults on (matches Ghostty), so an un-set query reports 1
    // (set); after `CSI ?1007l` it reports 2 (reset).
    let t = run(b"\x1b[?1007$p\x1b[?1007l\x1b[?1007$p");
    assert_eq!(t.pending_writes, b"\x1b[?1007;1$y\x1b[?1007;2$y");
}

#[test]
fn erase_display_and_home() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    let mut s = Stream::new();
    s.feed(b"hello", &mut t);
    s.feed(b"\x1b[2J\x1b[H", &mut t); // clear all + home
    assert_eq!(t.primary.cursor.x, 0);
    assert_eq!(t.primary.cursor.y, 0);
    assert_eq!(cell(&t, 0, 0).ch, ' ');
}

#[test]
fn sgr_palette_fg_written_to_cell() {
    let t = run(b"\x1b[31mR\x1b[0m");
    let c = cell(&t, 0, 0);
    assert_eq!(c.ch, 'R');
    assert_eq!(c.fg, Color::Palette(1));
}

#[test]
fn sgr_truecolor_written_to_cell() {
    let t = run(b"\x1b[38;2;10;20;30mX");
    let c = cell(&t, 0, 0);
    assert_eq!(c.ch, 'X');
    assert_eq!(c.fg, Color::Rgb(Rgb::new(10, 20, 30)));
}

#[test]
fn bold_attribute_set_then_reset() {
    let t = run(b"\x1b[1mB\x1b[22mn");
    assert!(cell(&t, 0, 0).attrs.contains(CellAttrs::BOLD));
    assert!(!cell(&t, 1, 0).attrs.contains(CellAttrs::BOLD));
}

#[test]
fn sgr_underline_styles_and_color_written_to_cells() {
    let t = run(b"\x1b[4:2;58;5;123mD\x1b[4:5;59mE\x1b[24mF");

    let double = cell(&t, 0, 0);
    assert!(double.attrs.contains(CellAttrs::DOUBLE_UNDERLINE));
    assert_eq!(double.underline_color, Some(Color::Palette(123)));

    let dashed = cell(&t, 1, 0);
    assert!(dashed.attrs.contains(CellAttrs::DASHED_UNDERLINE));
    assert!(!dashed.attrs.contains(CellAttrs::DOUBLE_UNDERLINE));
    assert_eq!(dashed.underline_color, None);

    let reset = cell(&t, 2, 0);
    assert!(!reset.attrs.intersects(CellAttrs::underline_styles()));
}

#[test]
fn sgr_reset_clears_underline_color() {
    let t = run(b"\x1b[4:3;58;2;1;2;3mA\x1b[0mB");

    let styled = cell(&t, 0, 0);
    assert!(styled.attrs.contains(CellAttrs::CURLY_UNDERLINE));
    assert_eq!(styled.underline_color, Some(Color::Rgb(Rgb::new(1, 2, 3))));

    let reset = cell(&t, 1, 0);
    assert_eq!(reset.underline_color, None);
    assert!(!reset.attrs.intersects(CellAttrs::underline_styles()));
}

// XTMODKEYS `CSI > 4 ; 2 m` is not SGR — misreading it as `4;2m` sticks
// underline+faint on every cell printed afterwards (seen with Claude Code
// enabling modifyOtherKeys when it detects a capable terminal).
#[test]
fn xtmodkeys_is_not_sgr_and_tracks_modify_other_keys() {
    let mut t = run(b"\x1b[>4;2mA");

    let printed = cell(&t, 0, 0);
    assert!(printed.attrs.is_empty(), "attrs: {:?}", printed.attrs);
    assert!(t.modify_other_keys_2);

    let mut s = Stream::new();
    s.feed(b"\x1b[>4m", &mut t);
    assert!(!t.modify_other_keys_2);

    s.feed(b"\x1b[>4;1m\x1b[>4;2m\x1b[>m", &mut t);
    assert!(!t.modify_other_keys_2, "bare CSI > m resets");
}

#[test]
fn newline_and_carriage_return() {
    // "ab\r\ncd" → row0 "ab", row1 "cd"
    let t = run(b"ab\r\ncd");
    assert_eq!(cell(&t, 0, 0).ch, 'a');
    assert_eq!(cell(&t, 1, 0).ch, 'b');
    assert_eq!(cell(&t, 0, 1).ch, 'c');
    assert_eq!(cell(&t, 1, 1).ch, 'd');
}

#[test]
fn scroll_at_bottom_when_indexing_off_screen() {
    // Put the cursor on the last row, print, then LF: content scrolls up.
    let mut bytes = b"\x1b[24;1H".to_vec(); // row 24 (last)
    bytes.extend_from_slice(b"bottom\r\n"); // print + LF (should scroll)
    let t = run(&bytes);
    // After the scroll, the cursor stays on the last row.
    assert_eq!(t.primary.cursor.y, 23);
    // "bottom" scrolled up to row 22.
    assert_eq!(cell(&t, 0, 22).ch, 'b');
}

#[test]
fn tab_advances_to_next_stop() {
    let t = run(b"\tX");
    // First tab stop is column 8; 'X' lands there.
    assert_eq!(cell(&t, 8, 0).ch, 'X');
}

#[test]
fn csi_tab_forward_and_backward() {
    let t = run(b"\x1b[2IZ\x1b[20G\x1b[2ZX");
    assert_eq!(cell(&t, 16, 0).ch, 'Z');
    assert_eq!(cell(&t, 8, 0).ch, 'X');
}

#[test]
fn tab_clear_current_stop() {
    let t = run(b"\x1b[5G\x1bH\x1b[g\x1b[G\tY");
    assert_eq!(cell(&t, 4, 0).ch, ' ');
    assert_eq!(cell(&t, 8, 0).ch, 'Y');
}

#[test]
fn tab_clear_all_stops() {
    let t = run(b"\x1b[3g\tZ");
    assert_eq!(cell(&t, 79, 0).ch, 'Z');
}

#[test]
fn insert_blank_chars_shifts_right() {
    let t = run(b"abcdef\x1b[3G\x1b[2@");
    assert_eq!(row_text(&t, 0, 8), "ab  cdef");
    assert_eq!(t.primary.cursor.x, 2);
}

#[test]
fn delete_chars_shifts_left() {
    let t = run(b"abcdef\x1b[3G\x1b[2P");
    assert_eq!(row_text(&t, 0, 6), "abef  ");
    assert_eq!(t.primary.cursor.x, 2);
}

#[test]
fn erase_chars_keeps_cursor_position() {
    let t = run(b"abcdef\x1b[3G\x1b[2X");
    assert_eq!(row_text(&t, 0, 6), "ab  ef");
    assert_eq!(t.primary.cursor.x, 2);
}

#[test]
fn insert_lines_within_scroll_region() {
    let t = run(b"\x1b[1;1HA\x1b[2;1HB\x1b[3;1HC\x1b[4;1HD\x1b[5;1HE\x1b[2;4r\x1b[3;1H\x1b[L");
    assert_eq!(cell(&t, 0, 0).ch, 'A');
    assert_eq!(cell(&t, 0, 1).ch, 'B');
    assert_eq!(cell(&t, 0, 2).ch, ' ');
    assert_eq!(cell(&t, 0, 3).ch, 'C');
    assert_eq!(cell(&t, 0, 4).ch, 'E');
}

#[test]
fn delete_lines_within_scroll_region() {
    let t = run(b"\x1b[1;1HA\x1b[2;1HB\x1b[3;1HC\x1b[4;1HD\x1b[5;1HE\x1b[2;4r\x1b[3;1H\x1b[M");
    assert_eq!(cell(&t, 0, 0).ch, 'A');
    assert_eq!(cell(&t, 0, 1).ch, 'B');
    assert_eq!(cell(&t, 0, 2).ch, 'D');
    assert_eq!(cell(&t, 0, 3).ch, ' ');
    assert_eq!(cell(&t, 0, 4).ch, 'E');
}

#[test]
fn scroll_up_within_scroll_region() {
    let t = run(b"\x1b[1;1HA\x1b[2;1HB\x1b[3;1HC\x1b[4;1HD\x1b[5;1HE\x1b[2;4r\x1b[S");
    assert_eq!(cell(&t, 0, 0).ch, 'A');
    assert_eq!(cell(&t, 0, 1).ch, 'C');
    assert_eq!(cell(&t, 0, 2).ch, 'D');
    assert_eq!(cell(&t, 0, 3).ch, ' ');
    assert_eq!(cell(&t, 0, 4).ch, 'E');
}

#[test]
fn scroll_down_within_scroll_region() {
    let t = run(b"\x1b[1;1HA\x1b[2;1HB\x1b[3;1HC\x1b[4;1HD\x1b[5;1HE\x1b[2;4r\x1b[T");
    assert_eq!(cell(&t, 0, 0).ch, 'A');
    assert_eq!(cell(&t, 0, 1).ch, ' ');
    assert_eq!(cell(&t, 0, 2).ch, 'B');
    assert_eq!(cell(&t, 0, 3).ch, 'C');
    assert_eq!(cell(&t, 0, 4).ch, 'E');
}

#[test]
fn repeat_preceding_char() {
    let t = run(b"ab\x1b[3b");
    assert_eq!(row_text(&t, 0, 5), "abbbb");
}

#[test]
fn alternate_screen_1049_isolated_and_restores_primary_cursor() {
    let t = run(b"main\x1b[?1049hALT\x1b[?1049lZ");

    assert!(!t.active_is_alt);
    assert_eq!(row_text(&t, 0, 5), "mainZ");
    let alt = t.alt.as_ref().expect("alternate screen should exist");
    assert_eq!(alt.grid[0].cells[0].ch, ' ');
    assert_eq!(alt.grid[0].cells[1].ch, ' ');
}

#[test]
fn active_screen_returns_alternate_while_enabled() {
    let t = run(b"P\x1b[?1049hA");

    assert!(t.active_is_alt);
    assert_eq!(t.primary.grid[0].cells[0].ch, 'P');
    // The cursor is shared across screens (xterm, Ghostty): entering 1049
    // does not home it, so `A` follows where `P` left off.
    assert_eq!(t.active().grid[0].cells[0].ch, ' ');
    assert_eq!(t.active().grid[0].cells[1].ch, 'A');
}

#[test]
fn alternate_screen_1048_saves_and_restores_cursor_without_switching() {
    let t = run(b"\x1b[10;5H\x1b[?1048h\x1b[1;1H\x1b[?1048lX");

    assert!(!t.active_is_alt);
    assert_eq!(cell(&t, 4, 9).ch, 'X');
}

#[test]
fn alternate_screen_47_preserves_without_clear() {
    let t = run(b"\x1b[?47hOLD\x1b[?47l\x1b[?47h");

    assert!(t.active_is_alt);
    assert_eq!(t.active().grid[0].cells[0].ch, 'O');
    assert_eq!(t.active().grid[0].cells[1].ch, 'L');
    assert_eq!(t.active().grid[0].cells[2].ch, 'D');
}

#[test]
fn alternate_screen_1047_clears_on_reset() {
    let t = run(b"\x1b[?47hOLD\x1b[?47l\x1b[?1047h\x1b[?1047l\x1b[?47hN");

    assert!(t.active_is_alt);
    // OLD was cleared when 1047 was left; the shared cursor is still at the
    // column OLD ended on, so N lands there.
    for x in 0..3 {
        assert_eq!(t.active().grid[0].cells[x].ch, ' ', "column {x}");
    }
    assert_eq!(t.active().grid[0].cells[3].ch, 'N');
}

#[test]
fn dsr_cursor_position_uses_active_screen() {
    let t = run(b"\x1b[?1049h\x1b[3;5H\x1b[6n");

    assert_eq!(t.pending_writes, b"\x1b[3;5R");
}

#[test]
fn resize_updates_primary_and_alternate_screens() {
    let mut t = run(b"\x1b[?1049h");
    t.resize(GridSize::new(100, 30));

    assert_eq!(t.primary.cols, 100);
    assert_eq!(t.primary.rows, 30);
    let alt = t.alt.as_ref().expect("alternate screen should exist");
    assert_eq!(alt.cols, 100);
    assert_eq!(alt.rows, 30);
    assert_eq!(t.active().cols, 100);
    assert_eq!(t.active().rows, 30);
}

#[test]
fn full_reset_leaves_alternate_screen_and_clears_state() {
    let t = run(b"main\x1b[?1049hALT\x1bcZ");

    assert!(!t.active_is_alt);
    assert!(t.alt.is_none());
    assert_eq!(cell(&t, 0, 0).ch, 'Z');
    assert_eq!(cell(&t, 1, 0).ch, ' ');
}

#[test]
fn bracketed_paste_mode_toggles_with_dec_private_2004() {
    let t = run(b"\x1b[?2004h");
    assert!(t.modes.bracketed_paste());

    let t = run(b"\x1b[?2004h\x1b[?2004l");
    assert!(!t.modes.bracketed_paste());
}

#[test]
fn full_reset_clears_bracketed_paste_mode() {
    let t = run(b"\x1b[?2004h\x1bc");

    assert!(!t.modes.bracketed_paste());
}

#[test]
fn sgr_mouse_modes_toggle_and_reset() {
    let t = run(b"\x1b[?1000h\x1b[?1006h");
    assert_eq!(t.modes.mouse_tracking(), crate::modes::MouseTracking::Press);
    assert_eq!(t.modes.mouse_format(), crate::modes::MouseFormat::Sgr);
    assert!(t.modes.mouse_reporting());

    let t = run(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h");
    assert_eq!(
        t.modes.mouse_tracking(),
        crate::modes::MouseTracking::ButtonMotion
    );

    let t = run(b"\x1b[?1000h\x1b[?1003h\x1b[?1006h");
    assert_eq!(
        t.modes.mouse_tracking(),
        crate::modes::MouseTracking::AnyMotion
    );

    let t = run(b"\x1b[?1000h\x1b[?1006h\x1bc");
    assert!(!t.modes.mouse_reporting());
    assert_eq!(t.modes.mouse_format(), crate::modes::MouseFormat::Legacy);
}

#[test]
fn x10_mouse_tracking_mode_toggles_and_yields_to_vt200_modes() {
    let t = run(b"\x1b[?9h");
    assert_eq!(t.modes.mouse_tracking(), crate::modes::MouseTracking::X10);
    assert!(t.modes.mouse_reporting());
    assert_eq!(t.modes.mouse_format(), crate::modes::MouseFormat::Legacy);

    // Any VT200-style tracking mode outranks X10 while both are set.
    let t = run(b"\x1b[?9h\x1b[?1000h");
    assert_eq!(t.modes.mouse_tracking(), crate::modes::MouseTracking::Press);
    let t = run(b"\x1b[?9h\x1b[?1000h\x1b[?1000l");
    assert_eq!(t.modes.mouse_tracking(), crate::modes::MouseTracking::X10);

    let t = run(b"\x1b[?9h\x1b[?9l");
    assert_eq!(t.modes.mouse_tracking(), crate::modes::MouseTracking::Off);
    assert!(!t.modes.mouse_reporting());
}

#[test]
fn mouse_format_modes_are_exclusive_and_last_set_wins() {
    use crate::modes::MouseFormat;

    assert_eq!(run(b"").modes.mouse_format(), MouseFormat::Legacy);
    assert_eq!(run(b"\x1b[?1005h").modes.mouse_format(), MouseFormat::Utf8);
    assert_eq!(run(b"\x1b[?1015h").modes.mouse_format(), MouseFormat::Urxvt);

    // The last format set displaces the previous one…
    let t = run(b"\x1b[?1005h\x1b[?1015h\x1b[?1006h");
    assert_eq!(t.modes.mouse_format(), MouseFormat::Sgr);
    let t = run(b"\x1b[?1006h\x1b[?1005h");
    assert_eq!(t.modes.mouse_format(), MouseFormat::Utf8);

    // …so resetting a displaced format leaves the active one untouched,
    // while resetting the active format falls back to Legacy.
    let t = run(b"\x1b[?1005h\x1b[?1006h\x1b[?1005l");
    assert_eq!(t.modes.mouse_format(), MouseFormat::Sgr);
    let t = run(b"\x1b[?1005h\x1b[?1006h\x1b[?1006l");
    assert_eq!(t.modes.mouse_format(), MouseFormat::Legacy);
    // DEC 1016 (SGR-pixels) shares the same slot.
    let mut t = run(b"\x1b[?1006h\x1b[?1016h");
    assert_eq!(t.modes.mouse_format(), MouseFormat::SgrPixels);
    t.take_pending_writes();
    Stream::new().feed(b"\x1b[?1016$p\x1b[?1006$p", &mut t);
    assert_eq!(t.take_pending_writes(), b"\x1b[?1016;1$y\x1b[?1006;2$y");
}

#[test]
fn alternate_scroll_mode_defaults_on_and_toggles_and_resets() {
    // DECSET 1007 defaults on (matching Ghostty) so alt-screen TUIs scroll
    // via wheel→arrow conversion without opting in.
    let t = run(b"");
    assert!(t.modes.alternate_scroll());

    let t = run(b"\x1b[?1007l");
    assert!(!t.modes.alternate_scroll());
    let t = run(b"\x1b[?1007l\x1b[?1007h");
    assert!(t.modes.alternate_scroll());

    // RIS restores the power-on default (on), unlike plain-default modes.
    let t = run(b"\x1b[?1007l\x1bc");
    assert!(t.modes.alternate_scroll());
}

#[test]
fn decrqm_reports_mouse_tracking_and_format_modes() {
    let t = run(b"\x1b[?9h\x1b[?9$p\x1b[?1005$p\x1b[?1015$p");
    assert_eq!(t.pending_writes, b"\x1b[?9;1$y\x1b[?1005;2$y\x1b[?1015;2$y");

    // Only the active (last-set) format mode reports as set.
    let t = run(b"\x1b[?1005h\x1b[?1015h\x1b[?1005$p\x1b[?1015$p\x1b[?1006$p");
    assert_eq!(
        t.pending_writes,
        b"\x1b[?1005;2$y\x1b[?1015;1$y\x1b[?1006;2$y"
    );
}

#[test]
fn ansi_and_dec_private_mode_20_are_independent() {
    // ANSI mode 20 (`CSI 20 h`, no `?`) is LNM. DEC private mode 20
    // (`CSI ? 20 h`) is a distinct `ModeState` key even though the numeric
    // value matches — the `ansi` flag must be honored, not just the value.
    let t = run(b"\x1b[?20h");
    assert!(!t.modes.linefeed_newline());

    let t = run(b"\x1b[20h");
    assert!(t.modes.linefeed_newline());

    // Setting the private-mode-20 variant must not also flip the ANSI one.
    let t = run(b"\x1b[?20h\x1b[20$p");
    assert!(!t.modes.linefeed_newline());
    assert_eq!(t.pending_writes, b"\x1b[20;2$y");
}

#[test]
fn double_set_is_idempotent_and_single_reset_clears_it() {
    // Setting the same DEC private mode twice must not require two resets
    // to clear it — `ModeState` de-duplicates on insert, so a single `l`
    // fully resets it regardless of how many times `h` was seen.
    let t = run(b"\x1b[?2027h\x1b[?2027h");
    assert!(t.modes.grapheme_clustering());

    let t = run(b"\x1b[?2027h\x1b[?2027h\x1b[?2027l");
    assert!(!t.modes.grapheme_clustering());
}

#[test]
fn many_distinct_modes_coexist_without_cross_contamination() {
    // Realistic session cardinality (~15 modes touched at once, matching
    // the linear-scan cardinality assumption documented on `ModeState`):
    // every named accessor must report independently once they're all set
    // together, and modes never touched must stay at their own default.
    let t = run(
        b"\x1b[?1h\x1b[?9h\x1b[?66h\x1b[?69h\x1b[?1004h\x1b[?2004h\x1b[?2026h\x1b[?2027h\x1b[20h",
    );
    assert!(t.modes.app_cursor_keys());
    assert_eq!(t.modes.mouse_tracking(), crate::modes::MouseTracking::X10);
    assert!(t.modes.app_keypad());
    assert!(t.modes.left_right_margin());
    assert!(t.modes.focus_reporting());
    assert!(t.modes.bracketed_paste());
    assert!(t.modes.synchronized_output());
    assert!(t.modes.grapheme_clustering());
    assert!(t.modes.linefeed_newline());

    // Never touched: stays at its power-on default, undisturbed by the crowd.
    assert_eq!(t.modes.mouse_format(), crate::modes::MouseFormat::Legacy);
    assert!(t.modes.cursor_visible());
}

#[test]
fn focus_reporting_and_synchronized_output_modes_toggle_and_reset() {
    let t = run(b"\x1b[?1004h\x1b[?2026h\x1b[?1004$p\x1b[?2026$p");

    assert!(t.modes.focus_reporting());
    assert!(t.modes.synchronized_output());
    assert_eq!(t.pending_writes, b"\x1b[?1004;1$y\x1b[?2026;1$y");

    let t = run(b"\x1b[?1004h\x1b[?2026h\x1b[?1004l\x1b[?2026l");

    assert!(!t.modes.focus_reporting());
    assert!(!t.modes.synchronized_output());

    let t = run(b"\x1b[?1004h\x1b[?2026h\x1bc");

    assert!(!t.modes.focus_reporting());
    assert!(!t.modes.synchronized_output());
}

#[test]
fn scrollback_records_full_screen_scrolls() {
    let t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");

    assert_eq!(t.scrollback_len(), 1);
    assert_eq!(row_text(&t, 0, 1), "B");
    assert_eq!(row_text(&t, 1, 1), "C");
    assert_eq!(row_text(&t, 2, 1), "D");
}

#[test]
fn bulk_flood_keeps_scrollback_content_across_seal_tiers() {
    // A flood large enough to cross several deferred-seal publish/collect
    // boundaries (batches of 256) and leave stragglers in the in-flight and
    // pending tiers: every retained row must materialize with the exact line
    // that scrolled off, in order, regardless of which tier serves it.
    let n = 1500usize;
    let mut input = Vec::new();
    for i in 0..n {
        input.extend_from_slice(format!("line-{i:04}\r\n").as_bytes());
    }
    let t = run_size(20, 4, &input);

    // n lines printed on 4 rows: n + 1 - 4 rows scrolled into history
    // (the trailing \r\n leaves an empty last row).
    assert_eq!(t.scrollback_len(), n + 1 - 4);
    for y in (0..t.scrollback_len()).step_by(97) {
        let row = t.primary.absolute_row(y).expect("retained row");
        let text: String = row.cells.iter().map(|c| c.ch).collect();
        assert_eq!(text.trim_end(), format!("line-{y:04}"), "row {y}");
    }
    // The live grid holds the newest lines.
    assert_eq!(row_text(&t, 0, 9), format!("line-{:04}", n - 3));
    assert_eq!(row_text(&t, 2, 9), format!("line-{:04}", n - 1));
}

#[test]
fn top_anchored_scroll_region_records_scrollback() {
    let mut t = run_size(
        5,
        5,
        b"AA\x1b[2;1HBB\x1b[3;1HCC\x1b[4;1HDD\x1b[5;1HEE\x1b[1;3r\x1b[3;1H\r\n",
    );

    assert_eq!(t.scrollback_len(), 1);
    assert_eq!(t.primary.take_scroll_shift(), 0);
    assert_eq!(row_text(&t, 0, 2), "BB");
    assert_eq!(row_text(&t, 1, 2), "CC");
    assert_eq!(row_text(&t, 2, 2), "  ");
    assert_eq!(row_text(&t, 3, 2), "DD");
    assert_eq!(row_text(&t, 4, 2), "EE");

    t.scroll_viewport_up(1);
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 0, 2), "AA");
    assert_eq!(rows_text(&rows, 1, 2), "BB");
    assert_eq!(rows_text(&rows, 2, 2), "CC");
}

#[test]
fn non_top_scroll_region_does_not_record_scrollback() {
    let t = run_size(5, 4, b"\x1b[2;4r\x1b[4;1HA\r\n");

    assert_eq!(t.scrollback_len(), 0);
}

#[test]
fn viewport_can_show_scrollback_and_return_to_live() {
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");

    t.scroll_viewport_up(1);
    assert_eq!(t.viewport_offset(), 1);
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 0, 1), "A");
    assert_eq!(rows_text(&rows, 1, 1), "B");
    assert_eq!(rows_text(&rows, 2, 1), "C");

    t.scroll_viewport_down(1);
    assert_eq!(t.viewport_offset(), 0);
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 0, 1), "B");
    assert_eq!(rows_text(&rows, 1, 1), "C");
    assert_eq!(rows_text(&rows, 2, 1), "D");
}

#[test]
fn viewport_can_jump_to_scrollback_top() {
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD\r\nE\r\nF");

    t.scroll_viewport_to_top();
    assert_eq!(t.viewport_offset(), t.scrollback_len());
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 0, 1), "A");
    assert_eq!(rows_text(&rows, 1, 1), "B");
    assert_eq!(rows_text(&rows, 2, 1), "C");
}

#[test]
fn output_keeps_scrolled_viewport_pinned_to_content() {
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");
    t.scroll_viewport_up(1);

    let mut s = Stream::new();
    // In-place output must not move a scrolled-back viewport.
    s.feed(b"E", &mut t);
    assert_eq!(t.viewport_offset(), 1);

    // Output that scrolls rows into scrollback grows the offset so the
    // same content stays on screen (a repainting TUI must not yank the
    // viewport back to the live bottom).
    s.feed(b"\r\nF", &mut t);
    assert_eq!(t.viewport_offset(), 2);
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 0, 1), "A");
    assert_eq!(rows_text(&rows, 1, 1), "B");
    assert_eq!(rows_text(&rows, 2, 1), "C");
}

#[test]
fn output_at_live_bottom_keeps_following() {
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");

    let mut s = Stream::new();
    s.feed(b"\r\nE\r\nF", &mut t);

    assert_eq!(t.viewport_offset(), 0);
    let rows = t.active().visible_rows();
    assert_eq!(rows_text(&rows, 2, 1), "F");
}

#[test]
fn pinned_viewport_clamps_when_scrollback_evicts() {
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");
    t.scroll_viewport_to_top();
    let pinned = t.viewport_offset();
    assert!(pinned > 0);

    // Shrinking the limit below the retained history evicts rows; the
    // pinned offset must clamp to the remaining scrollback.
    t.set_scrollback_limit_bytes(0);
    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(t.viewport_offset(), 0);
}

#[test]
fn column_resize_reflow_keeps_the_scrollback_line_limit() {
    let mut t = Terminal::new(GridSize::new(10, 3));
    t.set_scrollback_limit_lines(0);
    t.resize(GridSize::new(12, 3));

    let mut s = Stream::new();
    s.feed(b"A\r\nB\r\nC\r\nD\r\nE", &mut t);
    assert_eq!(t.scrollback_len(), 0);
}

#[test]
fn erase_display_scrollback_clears_history_only() {
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");
    t.scroll_viewport_up(1);

    let mut s = Stream::new();
    s.feed(b"\x1b[3J", &mut t);

    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(t.viewport_offset(), 0);
    assert_eq!(row_text(&t, 0, 1), "B");
    assert_eq!(row_text(&t, 1, 1), "C");
    assert_eq!(row_text(&t, 2, 1), "D");
}

#[test]
fn clear_screen_and_scrollback_without_shell_marks_preserves_cursor_row() {
    // No OSC 133 marks recorded at all, so `cursor_is_at_prompt` is false:
    // rows above the cursor are erased and its row (holding "D") lands at
    // row 0, rather than blanking the whole display.
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");
    t.scroll_viewport_up(1);
    t.set_viewport_selection(Point { x: 0, y: 0 }, Point { x: 0, y: 1 });
    t.set_search_query("A");
    t.pending_writes.extend_from_slice(b"reply");
    t.pending_clipboard_writes.push("clip".to_string());

    let form_feed = t.clear_screen_and_scrollback();

    assert!(!form_feed, "no shell prompt means no FF for the shell");
    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(t.viewport_offset(), 0);
    assert_eq!(row_text(&t, 0, 5), "D    ");
    assert_eq!(row_text(&t, 1, 5), "     ");
    assert_eq!(row_text(&t, 2, 5), "     ");
    assert_eq!(t.primary.cursor.y, 0);
    assert!(t.active().selection.is_none());
    assert!(t.active().search.query().is_empty());
    assert_eq!(t.pending_writes, b"reply");
    assert_eq!(t.pending_clipboard_writes, vec!["clip"]);
}

#[test]
fn clear_screen_and_scrollback_at_prompt_blanks_display_and_signals_form_feed() {
    let mut t = run_size(20, 3, b"\x1b]133;A\x07$ \x1b]133;B\x07");
    assert!(t.cursor_is_at_prompt());

    let form_feed = t.clear_screen_and_scrollback();

    assert!(form_feed, "at a prompt, the caller must FF the shell");
    assert_eq!(t.scrollback_len(), 0);
    for y in 0..3 {
        assert_eq!(row_text(&t, y, 20), " ".repeat(20));
    }

    // Marks are dropped with the erased rows, so an immediate repeat finds
    // no prompt and returns false (no double FF).
    let second = t.clear_screen_and_scrollback();
    assert!(!second, "repeated Cmd+K before the shell repaints must not FF twice");
}

#[test]
fn clear_screen_and_scrollback_mid_command_drops_marks_above_cursor() {
    // A CommandStart mark (C) recorded at row 0, then two lines of command
    // output move the cursor down to row 2 without scrolling anything into
    // scrollback. The C mark's row is now strictly above the cursor, so
    // `erase_rows_above_cursor` erases it along with its row — Ghostty's row
    // tags die with the row they were recorded on, so `has_running_program`
    // correctly flips to false rather than surviving the clear.
    let mut t = run_size(
        20,
        4,
        b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\r\noutput1\r\noutput2",
    );
    assert!(!t.cursor_is_at_prompt());
    assert!(t.has_running_program());
    assert_eq!(t.primary.cursor.y, 2);

    let form_feed = t.clear_screen_and_scrollback();

    assert!(!form_feed);
    assert_eq!(row_text(&t, 0, 20), format!("{:<20}", "output2"));
    assert_eq!(t.primary.cursor.y, 0);
    assert!(t.shell_marks.is_empty());
    assert!(!t.has_running_program());
}

#[test]
fn clear_screen_and_scrollback_collapses_shell_marks_with_the_scrollback_erase() {
    // Regression: `erase_display(EraseDisplay::Scrollback)` collapses the
    // session-absolute coordinate space by the old scrollback length and
    // re-anchors surviving Kitty placements accordingly (the `Scrollback` arm
    // in `screen/edit.rs`), but `shell_marks` live on `Terminal`, so that call
    // can't reach them. With non-empty scrollback at clear time, a
    // `CommandStart` mark recorded on the cursor's own row must land at
    // `rows_evicted + cursor.y` after the clear — not at a coordinate that's
    // still `old_sb_len` rows too high because the collapse never happened.
    let mut t = run_size(
        10,
        3,
        b"L1\r\nL2\r\nL3\r\nL4\r\n\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07",
    );
    assert_eq!(t.scrollback_len(), 2, "two rows scrolled into history");
    assert_eq!(t.primary.cursor.y, 2);
    assert!(!t.cursor_is_at_prompt());
    assert!(t.has_running_program());

    let form_feed = t.clear_screen_and_scrollback();

    assert!(!form_feed);
    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(t.primary.cursor.y, 0);
    assert!(
        t.has_running_program(),
        "the CommandStart mark sat on the cursor's own row and must survive the clear"
    );
    assert_eq!(
        t.shell_marks.back().unwrap().point.y,
        t.primary.rows_evicted() + usize::from(t.primary.cursor.y),
        "the surviving mark must land exactly on the cursor's new row, not `old_sb_len` too high"
    );
}

#[test]
fn clear_screen_and_scrollback_drops_a_mark_above_the_cursor_despite_scrollback() {
    // Same coordinate-collapse regression as above, but for a mark that
    // should be *dropped*: with non-empty scrollback, comparing an
    // uncollapsed (old-space) mark coordinate against a collapsed (new-space)
    // threshold can make the retain test wrongly pass, keeping a mark whose
    // row was actually erased.
    let mut t = run_size(
        10,
        4,
        b"L1\r\nL2\r\nL3\r\n\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\r\noutput1",
    );
    assert_eq!(t.scrollback_len(), 1, "one row scrolled into history");
    assert!(!t.cursor_is_at_prompt());
    assert!(
        t.has_running_program(),
        "C was recorded before the trailing output line"
    );

    let form_feed = t.clear_screen_and_scrollback();

    assert!(!form_feed);
    assert!(
        t.shell_marks.is_empty(),
        "the C mark's row ended up above the cursor and was erased with it"
    );
    assert!(!t.has_running_program());
}

#[test]
fn clear_screen_and_scrollback_drops_a_prompt_mark_left_in_scrollback() {
    // An older PromptStart mark (`A`) scrolls deep into history while a fresh
    // command cycle (`C`) keeps the clear non-prompt. Without the upfront
    // mark collapse, the non-prompt branch's retain (`mark.point.y <
    // old_cursor_abs`) compares an *old-space* mark coordinate against a
    // *new-space* threshold and can wrongly keep `A` with a ghost coordinate
    // that still looks like a reachable prompt to `scroll_to_prompt`.
    //
    // `PromptJump::Prev` is checked because that's the direction a user
    // scrolling back through history after a clear would use; it returns
    // `false` in both the buggy and fixed code immediately after the clear
    // (the viewport sits at the absolute top, so nothing can be "further
    // back" yet) — included for completeness. `PromptJump::Next` is the
    // check that actually catches the regression: on the buggy code the
    // surviving ghost mark sits just below the viewport top and `Next`
    // reports finding a prompt there (jumping to now-erased content); on the
    // fixed code `A` was dropped outright, so no prompt mark exists at all.
    let mut t = run_size(
        10,
        3,
        b"r0\r\nr1\r\nr2\r\n\x1b]133;A\x07$ \r\nout1\r\nout2\r\nout3\x1b]133;C\x07",
    );
    assert_eq!(t.scrollback_len(), 4, "the prompt row scrolled into history");
    assert!(!t.cursor_is_at_prompt());

    let form_feed = t.clear_screen_and_scrollback();

    assert!(!form_feed);
    assert!(
        !t.shell_marks
            .iter()
            .any(|mark| mark.kind == ShellIntegrationMarkKind::PromptStart),
        "the prompt mark's row was in the cleared scrollback and must not survive"
    );
    assert!(!t.scroll_to_prompt(PromptJump::Prev));
    assert!(!t.scroll_to_prompt(PromptJump::Next));
}

#[test]
fn clear_scrollback_preserves_primary_live_display() {
    let mut t = run_size(5, 3, b"A\r\nB\r\nC\r\nD");
    t.scroll_viewport_up(1);
    t.set_viewport_selection(Point { x: 0, y: 0 }, Point { x: 0, y: 1 });
    t.set_search_query("A");

    t.clear_scrollback();

    assert_eq!(t.scrollback_len(), 0);
    assert_eq!(t.viewport_offset(), 0);
    assert_eq!(row_text(&t, 0, 1), "B");
    assert_eq!(row_text(&t, 1, 1), "C");
    assert_eq!(row_text(&t, 2, 1), "D");
    assert!(t.active().selection.is_none());
    assert!(t.active().search.query().is_empty());
}

#[test]
fn alternate_screen_clear_is_a_complete_noop() {
    // Ghostty parity: an emulator-level clear on the alternate screen would
    // corrupt a running full-screen program's own idea of the display, so
    // `clear_screen_and_scrollback` must not touch anything at all here —
    // not even the alt screen's own content, selection, or search.
    let mut t = run_size(
        5,
        3,
        b"A\r\nB\r\nC\r\nD\x1b[?2004h\x1b]0;alt title\x07\x1b[?1049h\x1b[HALT",
    );
    t.colors.set_default_fg(Rgb::new(1, 2, 3));
    t.pending_writes.extend_from_slice(b"reply");
    t.pending_clipboard_writes.push("clip".to_string());
    t.set_viewport_selection(Point { x: 0, y: 0 }, Point { x: 2, y: 0 });
    t.set_search_query("ALT");
    let primary_scrollback_len = t.primary.scrollback_len();

    let form_feed = t.clear_screen_and_scrollback();

    assert!(!form_feed, "a no-op alt-screen clear must not FF the pty");
    assert!(t.active_is_alt);
    assert_eq!(t.primary.scrollback_len(), primary_scrollback_len);
    assert_eq!(row_text(&t, 0, 1), "B");
    assert_eq!(row_text(&t, 1, 1), "C");
    assert_eq!(row_text(&t, 2, 1), "D");
    assert_eq!(active_row_text(&t, 0, 5), "ALT  ");
    assert!(t.active().selection.is_some());
    assert!(!t.active().search.query().is_empty());
    assert!(t.modes.bracketed_paste());
    assert_eq!(t.title, "alt title");
    assert_eq!(t.colors.default_fg(), Some(Rgb::new(1, 2, 3)));
    assert_eq!(t.pending_writes, b"reply");
    assert_eq!(t.pending_clipboard_writes, vec!["clip"]);
}

#[test]
fn cursor_is_at_prompt_follows_the_nearest_row_tagging_mark() {
    assert!(!run(b"hello").cursor_is_at_prompt(), "no marks at all");
    assert!(run(b"\x1b]133;A\x07").cursor_is_at_prompt(), "A: prompt");
    assert!(
        run(b"\x1b]133;A\x07$ \x1b]133;B\x07").cursor_is_at_prompt(),
        "A,B: input line"
    );
    assert!(
        !run(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07").cursor_is_at_prompt(),
        "A,B,C: command running"
    );
    assert!(
        !run(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\x1b]133;D;0\x07").cursor_is_at_prompt(),
        "A,B,C,D: D tags no row, nearest tagging mark is still C"
    );
    assert!(
        run(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07")
            .cursor_is_at_prompt(),
        "A,B,C,D,A: a fresh prompt mark is now nearest"
    );
    assert!(
        !run(b"\x1b]133;A\x07\x1b[?1049h").cursor_is_at_prompt(),
        "alternate screen is always false regardless of marks"
    );
}

#[test]
fn decstr_clears_insert_mode() {
    let mut t = Terminal::new(GridSize::new(20, 4));
    let mut s = Stream::new();
    s.feed(b"ABCDE\x1b[4h", &mut t);
    assert!(t.modes.insert_mode());
    s.feed(b"\x1b[!p", &mut t);
    assert!(!t.modes.insert_mode(), "DECSTR returns to replace mode");
    s.feed(b"\rZ", &mut t);
    assert_eq!(row_text(&t, 0, 6).trim_end(), "ZBCDE");
}

#[test]
fn ris_keeps_the_configured_default_cursor_style() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.set_default_cursor_style(CursorStyle::SteadyBar);
    let mut s = Stream::new();
    s.feed(b"\x1b[2 q", &mut t);
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyBlock);
    s.feed(b"\x1bc", &mut t);
    assert_eq!(t.primary.cursor.style, CursorStyle::SteadyBar);
}

// N07: with DECOM off, absolute cursor placement (CUP/CHA/HPA and the home
// DECSLRM performs) is bounded by the screen, not the left/right margins —
// Ghostty's `setCursorPos` only offsets/clamps to the margins in origin mode.
#[test]
fn absolute_cursor_placement_ignores_horizontal_margins_without_origin_mode() {
    // DECLRMM on, margins at columns 10..20 (0-based 9..19).
    let t = run(b"\x1b[?69h\x1b[10;20s\x1b[1;1H");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (0, 0));
    let t = run(b"\x1b[?69h\x1b[10;20s\x1b[3;5H");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (4, 2));
    let t = run(b"\x1b[?69h\x1b[10;20s\x1b[30G");
    assert_eq!(t.primary.cursor.x, 29);
    let t = run(b"\x1b[?69h\x1b[10;20s\x1b[30`");
    assert_eq!(t.primary.cursor.x, 29);
    // DECSLRM itself homes to the screen's top-left when origin mode is off.
    let t = run(b"\x1b[?69h\x1b[5;5H\x1b[10;20s");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (0, 0));
}

#[test]
fn absolute_cursor_placement_is_margin_relative_in_origin_mode() {
    let t = run(b"\x1b[?69h\x1b[10;20s\x1b[?6h\x1b[1;1H");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (9, 0));
    let t = run(b"\x1b[?69h\x1b[10;20s\x1b[?6h\x1b[1;30H");
    assert_eq!(t.primary.cursor.x, 19, "clamped to the right margin");
    let t = run(b"\x1b[?69h\x1b[10;20s\x1b[?6h\x1b[5G");
    assert_eq!(t.primary.cursor.x, 13);
    let t = run(b"\x1b[?69h\x1b[?6h\x1b[5;5H\x1b[10;20s");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (9, 0));
}
#[test]
fn edit_commands_ignore_cursor_outside_horizontal_margins() {
    for command in [b'@', b'P', b'L', b'M'] {
        for col in [1, 2, 8, 10] {
            let mut t = Terminal::new(GridSize::new(10, 3));
            let mut stream = Stream::new();
            stream.feed(b"ABCDEFGHIJ\r\nKLMNOPQRST\r\nUVWXYZ1234", &mut t);
            stream.feed(b"\x1b[?69h\x1b[3;7s", &mut t);
            stream.feed(format!("\x1b[1;{col}H").as_bytes(), &mut t);
            let before = t.active().grid.iter().map(|row| row.cells.clone()).collect::<Vec<_>>();
            stream.feed(&[0x1b, b'[', command], &mut t);
            let after = t.active().grid.iter().map(|row| row.cells.clone()).collect::<Vec<_>>();
            assert_eq!(after, before, "command {} at column {col}", command as char);
        }
    }
}

#[test]
fn print_outside_horizontal_margins_uses_screen_edge() {
    use noa_vt::Handler as _;
    for bulk in [false, true] {
        for text in ["ABC", "日本"] {
            let mut t = Terminal::new(GridSize::new(10, 3));
            let mut stream = Stream::new();
            stream.feed(b"\x1b[?69h\x1b[3;7s\x1b[1;9H", &mut t);
            if bulk {
                stream.feed(text.as_bytes(), &mut t);
            } else {
                for c in text.chars() { t.print(c); }
            }
            assert_eq!(cell(&t, 8, 0).ch, text.chars().next().unwrap());
            // The wrap at the screen edge lands on the left margin
            // (Ghostty v1.3.1; xterm goes to column 1).
            if text == "ABC" {
                assert_eq!(cell(&t, 9, 0).ch, 'B');
                assert_eq!(cell(&t, 2, 1).ch, 'C');
            } else {
                assert!(cell(&t, 9, 0).attrs.contains(CellAttrs::WIDE_SPACER));
                assert_eq!(cell(&t, 2, 1).ch, '本');
            }
            assert!(t.active().grid[0].wrapped);
        }
    }
}

#[test]
fn print_outside_horizontal_margins_without_wrap_stays_at_screen_edge() {
    let t = run_size(10, 3, b"\x1b[?69h\x1b[3;7s\x1b[?7l\x1b[1;9HABC");
    assert_eq!(row_text(&t, 0, 10), "        AC");
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (9, 0));
    assert!(!t.primary.grid[0].wrapped);
}

#[test]
fn wrap_outside_horizontal_margins_preserves_scroll_rectangle() {
    // At the bottom row right of the margins the wrap's index neither
    // scrolls nor moves, so the wrapped text lands on the left margin of the
    // same row (Ghostty v1.3.1).
    for (text, wrapped) in [("ABC", 'C'), ("日本", '本'), ("A日", '日')] {
        let t = run_size(
            10,
            3,
            format!(
                "ABCDEFGHIJ\r\nKLMNOPQRST\r\nUVWXYZ1234\x1b[?69h\x1b[3;7s\x1b[3;9H{text}"
            )
            .as_bytes(),
        );
        assert_eq!(row_text(&t, 0, 10), "ABCDEFGHIJ", "{text}");
        assert_eq!(row_text(&t, 1, 10), "KLMNOPQRST", "{text}");
        assert_eq!(cell(&t, 2, 2).ch, wrapped, "{text}");
        assert_eq!(cell(&t, 0, 2).ch, 'U', "{text}");
        assert_eq!(t.primary.cursor.y, 2);
        assert_eq!(t.primary.scrollback_len(), 0);
    }
}

#[test]
fn vertical_motion_outside_horizontal_margins_does_not_scroll() {
    for col in [1, 2, 8, 10] {
        for (region, row, command, expected_y) in [
            ("1;3", 3, "\n", 2),
            ("1;3", 3, "\x1bD", 2),
            ("1;3", 1, "\x1bM", 0),
            // At its margin with the cursor outside the DECSLRM margins
            // IND/RI neither scroll nor move (Ghostty v1.3.1).
            ("2;3", 2, "\x1bM", 1),
            ("1;2", 2, "\n", 1),
        ] {
            let t = run_size(
                10,
                3,
                format!(
                    "ABCDEFGHIJ\r\nKLMNOPQRST\r\nUVWXYZ1234\x1b[?69h\x1b[3;7s\x1b[{region}r\x1b[{row};{col}H{command}"
                )
                .as_bytes(),
            );
            assert_eq!(row_text(&t, 0, 10), "ABCDEFGHIJ", "{col}, {command:?}");
            assert_eq!(row_text(&t, 1, 10), "KLMNOPQRST", "{col}, {command:?}");
            assert_eq!(row_text(&t, 2, 10), "UVWXYZ1234", "{col}, {command:?}");
            assert_eq!(
                (t.primary.cursor.x, t.primary.cursor.y),
                (col - 1, expected_y)
            );
        }
    }
}

#[test]
fn vertical_motion_inside_horizontal_margins_scrolls_the_rectangle() {
    for col in [3, 7] {
        for (row, command, expected) in [
            (3, "\n", ["ABMNOPQHIJ", "KLWXYZ1RST", "UV     234"]),
            (1, "\x1bM", ["AB     HIJ", "KLCDEFGRST", "UVMNOPQ234"]),
        ] {
            let t = run_size(
                10,
                3,
                format!(
                    "ABCDEFGHIJ\r\nKLMNOPQRST\r\nUVWXYZ1234\x1b[?69h\x1b[3;7s\x1b[{row};{col}H{command}"
                )
                .as_bytes(),
            );
            for (y, expected_row) in expected.iter().enumerate() {
                assert_eq!(row_text(&t, y, 10), *expected_row, "{col}, {command:?}");
            }
            assert_eq!(
                (t.primary.cursor.x, t.primary.cursor.y),
                (col - 1, row - 1)
            );
        }
    }
}

#[test]
fn horizontal_motion_outside_margins_respects_direction_and_screen_edges() {
    for (col, command, expected_x) in [
        (1, "\x08", 0),
        (2, "\x08", 0),
        (1, "\x1b[D", 0),
        (2, "\x1b[65535D", 0),
        (1, "\x1b[Z", 0),
        (2, "\x1b[2Z", 0),
        (2, "\r", 0),
        (9, "\x1b[C", 9),
        (10, "\x1b[C", 9),
        (9, "\x1b[65535C", 9),
        // A tab right of the margins does not move (Ghostty v1.3.1).
        (9, "\t", 8),
        (10, "\x1b[2I", 9),
        // Moving right toward the margin interval still stops at its far
        // edge; CUB is stopped only by the screen edge (Ghostty v1.3.1).
        (1, "\x1b[65535C", 6),
        (10, "\x1b[65535D", 0),
        (2, "\x1b[2C", 3),
        (8, "\x1b[2D", 5),
        (4, "\x1b[65535D", 0),
        (6, "\x1b[65535C", 6),
    ] {
        let t = run_size(
            10,
            3,
            format!("\x1b[?69h\x1b[3;7s\x1b[2;{col}H{command}").as_bytes(),
        );
        assert_eq!(t.primary.cursor.x, expected_x, "column {col}, {command:?}");
        assert_eq!(t.primary.cursor.y, 1);
        assert!(!t.primary.cursor.pending_wrap);
    }
}

#[test]
fn grapheme_outside_horizontal_margins_can_expand_to_screen_edge() {
    let t = run_size(10, 3, "\x1b[?69h\x1b[3;7s\x1b[?2027h\x1b[1;9H❤\u{fe0f}".as_bytes());
    assert!(cell(&t, 8, 0).attrs.contains(CellAttrs::WIDE));
    assert!(cell(&t, 9, 0).attrs.contains(CellAttrs::WIDE_SPACER));
    assert_eq!((t.primary.cursor.x, t.primary.cursor.y), (9, 0));
    assert!(t.primary.cursor.pending_wrap);
}

#[test]
fn mode_1035_keeps_the_keypad_numeric_under_deckpam_by_default() {
    // Ghostty 1.4.0: mode 1035 is on by default, so DECKPAM alone doesn't
    // make the keypad send application sequences.
    let t = run(b"\x1b=\x1b[?1035$p");
    assert!(t.modes.app_keypad());
    assert!(!t.modes.keypad_application_keys());
    assert_eq!(t.pending_writes, b"\x1b[?1035;1$y");

    let t = run(b"\x1b=\x1b[?1035l\x1b[?1035$p");
    assert!(t.modes.keypad_application_keys());
    assert_eq!(t.pending_writes, b"\x1b[?1035;2$y");

    // RIS restores the default.
    let t = run(b"\x1b=\x1b[?1035l\x1bc\x1b=");
    assert!(!t.modes.keypad_application_keys());
}

/// Soft-wrap flags after IL, DL, SU, SD, IND, erases and wraps at margins,
/// one digit per row, as Ghostty v1.3.1 sets them (each case was read from
/// its VT core through the parity oracle's Ghostty reference).
#[test]
fn soft_wrap_flags_follow_ghostty() {
    let wraps = |t: &Terminal| -> String {
        t.active()
            .grid
            .iter()
            .map(|row| if row.wrapped { '1' } else { '0' })
            .collect()
    };
    for (cols, rows, input, expected) in [
        // A wrap is soft only from the screen's last column.
        (10, 3, "\x1b[?69h\x1b[1;6s\x1b[1;3Habcdefg", "000"),
        (10, 3, "\x1b[?69h\x1b[3;10s\x1b[1;8Habcdefg", "100"),
        (20, 2, "\x1b[2Ia\x1b[Ib\x1b[2Zc", "00"),
        // IL/DL/SD clear the flag of every row they swap; a row they only
        // erase keeps it.
        (4, 4, "AAAABBBB\r\nCCCCDDD\x1b[1;3r\x1b[1;1H\x1b[M", "0000"),
        (4, 4, "AAAABBBB\r\nCCCCDDD\x1b[1;3r\x1b[1;1H\x1b[3M", "1010"),
        (4, 4, "AAAABBBB\r\nCCCCDDD\x1b[1;3r\x1b[1;1H\x1b[3L", "1010"),
        (4, 4, "GKFOKLMNOP\x1b[T", "0000"),
        // SU below the top row deletes lines; IND there rotates the rows,
        // the recycled one keeping its flag, unless the blank is styled.
        (4, 4, "GKFOKLMNOP\x1b[2;4r\x1b[S", "1000"),
        (4, 4, "GKFOKLMNOP\x1b[2;4r\x1b[4;1H\n", "1001"),
        (4, 4, "GKFOKLMNOP\x1b[2;4r\x1b[4;1H\n\n", "1010"),
        (4, 4, "GKFOKLMNOP\x1b[45m\x1b[2;4r\x1b[4;1H\n", "1000"),
        // From the top row: scrollback on the primary screen, fresh rows;
        // the alternate screen recycles the whole screen's top row.
        (4, 4, "GKFOKLMNOP\x1b[S", "1000"),
        (4, 4, "\x1b[?1049hGKFOKLMNOP\x1b[S", "1001"),
        (4, 4, "\x1b[?1049hGKFOKLMNOP\x1b[1;3r\x1b[3;1H\n", "1000"),
        // EL 0, ECH, DCH and ED 0 end the cursor row's wrap; EL 1/2 and ICH
        // keep it.
        (4, 3, "ABCDEF\x1b[1;3H\x1b[K", "000"),
        (4, 3, "ABCDEF\x1b[1;3H\x1b[2K", "100"),
        (4, 3, "ABCDEF\x1b[1;3H\x1b[1K", "100"),
        (4, 3, "ABCDEF\x1b[1;1H\x1b[X", "000"),
        (4, 3, "ABCDEF\x1b[1;1H\x1b[P", "000"),
        (4, 3, "ABCDEF\x1b[1;1H\x1b[@", "100"),
        (4, 3, "ABCDEFGHIJK\x1b[2;2H\x1b[J", "100"),
        (4, 3, "ABCDEFGHIJK\x1b[3;2H\x1b[1J", "000"),
    ] {
        let t = run_size(cols, rows, input.as_bytes());
        assert_eq!(wraps(&t), expected, "{input:?}");
    }
}
