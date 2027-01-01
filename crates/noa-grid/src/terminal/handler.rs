use crate::cursor::{Cursor, ScrollRegion};
use crate::kitty_keyboard::SetMode;
use crate::osc::{
    CwdOsc, HyperlinkOsc, ShellIntegrationOsc, ShellIntegrationOscKind, handle_clipboard_osc,
    handle_color_osc, parse_cwd_osc, parse_hyperlink_osc, parse_notification_osc,
    parse_progress_osc, parse_shell_integration_osc,
};
use noa_core::{CellAttrs, Color};
use noa_vt::{
    AsciiLines, Charset, CharsetSlot, CursorStyle as VtCursorStyle, DaKind, DsrKind, EraseDisplay,
    EraseLine, Handler, KittyAction, KittyGraphicsCommand, ModeRequest, PlainSgrUnits,
    SgrAsciiLines, SgrAttr, SixelGraphicsCommand, TextToken, TextTokens,
};

use super::{ShellIntegrationMarkKind, Terminal};

impl Handler for Terminal {
    fn print(&mut self, c: char) {
        self.rep_source = None;
        let autowrap = self.modes.autowrap();
        let grapheme_clustering = self.modes.grapheme_clustering();
        let insert_mode = self.modes.insert_mode();
        let c = self.translate_for_print(c);
        if insert_mode {
            self.active_mut()
                .print_with_insert(c, autowrap, grapheme_clustering);
        } else {
            self.active_mut().print(c, autowrap, grapheme_clustering);
        }
    }

    /// Bulk fast path for ground-state text runs (Ghostty analog:
    /// `printString`): mode and charset lookups are hoisted out of the
    /// per-scalar loop, and ASCII sub-runs go through
    /// [`Screen::print_ascii_run`]'s chunked cell writes. Semantically
    /// identical to per-scalar [`Handler::print`].
    fn print_str(&mut self, s: &str) {
        self.rep_source = None;
        let autowrap = self.modes.autowrap();
        let grapheme_clustering = self.modes.grapheme_clustering();
        let insert_mode = self.modes.insert_mode();
        if insert_mode {
            for c in s.chars() {
                let c = self.translate_for_print(c);
                self.active_mut()
                    .print_with_insert(c, autowrap, grapheme_clustering);
            }
            return;
        }
        if !self.charset.active_is_ascii() {
            // DEC Special Graphics (or any future set) rewrites scalars —
            // stay on the per-scalar path.
            for c in s.chars() {
                let c = self.translate_for_print(c);
                self.active_mut().print(c, autowrap, grapheme_clustering);
            }
            return;
        }
        let screen = self.active_mut();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if autowrap {
                i += screen.print_plain_text(&s[i..], grapheme_clustering);
                if i == bytes.len() {
                    break;
                }
            }
            if bytes[i].is_ascii() {
                let end = bytes[i..]
                    .iter()
                    .position(|&b| !b.is_ascii())
                    .map_or(bytes.len(), |off| i + off);
                screen.print_ascii_run(&bytes[i..end], autowrap, grapheme_clustering);
                i = end;
            } else {
                let c = s[i..].chars().next().expect("s is valid UTF-8");
                if crate::screen::Screen::is_plain_wide(c) {
                    // CJK/emoji runs take the bulk width-2 path. The
                    // `take_while` classification doubles as the decode:
                    // each scalar reaches the screen without a second
                    // boundary scan + re-decode of the same text.
                    let mut consumed = 0usize;
                    let run = s[i..]
                        .chars()
                        .take_while(|&c| crate::screen::Screen::is_plain_wide(c))
                        .inspect(|c| consumed += c.len_utf8());
                    screen.print_wide_scalars(run, autowrap, grapheme_clustering);
                    i += consumed;
                } else if crate::screen::Screen::is_plain_narrow(c) {
                    // Same shape for non-ASCII width-1 runs (Cyrillic, Greek…).
                    let mut consumed = 0usize;
                    let run = s[i..]
                        .chars()
                        .take_while(|&c| crate::screen::Screen::is_plain_narrow(c))
                        .inspect(|c| consumed += c.len_utf8());
                    screen.print_narrow_scalars(run, autowrap, grapheme_clustering);
                    i += consumed;
                } else {
                    // Combining/cluster scalars stay on the per-scalar path.
                    screen.print(c, autowrap, grapheme_clustering);
                    i += c.len_utf8();
                }
            }
        }
    }

    /// Bulk fast path for ground-state line floods (`text (CR)? LF`
    /// groups): the active screen applies as many whole lines as it can in
    /// one batched scroll ([`crate::screen::Screen::apply_ascii_line_batch`]),
    /// and any line it cannot take (cursor off the region bottom, margins,
    /// autowrap off, …) is replayed through the canonical per-line calls —
    /// so the batch is semantically identical to the default trait body.
    fn print_ascii_lines(&mut self, data: &[u8]) {
        self.rep_source = None;
        let autowrap = self.modes.autowrap();
        let lnm = self.modes.linefeed_newline();
        let grapheme_clustering = self.modes.grapheme_clustering();
        let insert_mode = self.modes.insert_mode();
        let ascii_charset = self.charset.active_is_ascii();
        let mut rest = data;
        while !rest.is_empty() {
            if ascii_charset && autowrap && !insert_mode {
                let consumed = self.active_mut().apply_ascii_line_batch(
                    rest,
                    autowrap,
                    lnm,
                    grapheme_clustering,
                );
                if consumed > 0 {
                    rest = &rest[consumed..];
                    continue;
                }
            }
            // Per-line replay (the default trait body's exact semantics)
            // until the batch preconditions hold again.
            let mut lines = AsciiLines::new(rest);
            let Some(line) = lines.next() else {
                // Unterminated tail: a contract violation, but print it like
                // the default trait body rather than dropping bytes.
                debug_assert!(false, "print_ascii_lines data holds only complete lines");
                let text =
                    core::str::from_utf8(rest).expect("print_ascii_lines text is printable ASCII");
                self.print_str(text);
                return;
            };
            if !line.text.is_empty() {
                let text = core::str::from_utf8(line.text)
                    .expect("print_ascii_lines text is printable ASCII");
                self.print_str(text);
            }
            if line.crlf {
                self.execute_c0(0x0d);
            }
            self.execute_c0(0x0a);
            rest = lines.remainder();
        }
    }

    /// Styled sibling of [`Handler::print_ascii_lines`]: the active screen
    /// batches `sgr* text sgr* (CR)? LF` groups with a per-line style
    /// template ([`crate::screen::Screen::apply_sgr_ascii_line_batch`]), and
    /// any line the batch cannot take replays through the canonical
    /// per-unit calls — semantically identical to the default trait body.
    fn print_sgr_ascii_lines(&mut self, data: &[u8]) {
        self.rep_source = None;
        let autowrap = self.modes.autowrap();
        let lnm = self.modes.linefeed_newline();
        let grapheme_clustering = self.modes.grapheme_clustering();
        let insert_mode = self.modes.insert_mode();
        let ascii_charset = self.charset.active_is_ascii();
        let mut attrs = Vec::new();
        let mut rest = data;
        while !rest.is_empty() {
            if ascii_charset && autowrap && !insert_mode {
                let consumed = self.active_mut().apply_sgr_ascii_line_batch(
                    rest,
                    autowrap,
                    lnm,
                    grapheme_clustering,
                );
                if consumed > 0 {
                    rest = &rest[consumed..];
                    continue;
                }
            }
            // Per-line replay (the default trait body's exact semantics)
            // until the batch preconditions hold again.
            let mut lines = SgrAsciiLines::new(rest);
            let Some(line) = lines.next() else {
                // Unterminated tail: a contract violation, but print it like
                // the default trait body rather than dropping bytes.
                debug_assert!(
                    false,
                    "print_sgr_ascii_lines data holds only complete lines"
                );
                let text = core::str::from_utf8(rest)
                    .expect("print_sgr_ascii_lines text is printable ASCII");
                self.print_str(text);
                return;
            };
            for unit in PlainSgrUnits::new(line.lead) {
                noa_vt::parse_plain_sgr_unit(unit, &mut attrs);
                self.set_attributes(&attrs);
            }
            if !line.text.is_empty() {
                let text = core::str::from_utf8(line.text)
                    .expect("print_sgr_ascii_lines text is printable ASCII");
                self.print_str(text);
            }
            for unit in PlainSgrUnits::new(line.tail) {
                noa_vt::parse_plain_sgr_unit(unit, &mut attrs);
                self.set_attributes(&attrs);
            }
            if line.crlf {
                self.execute_c0(0x0d);
            }
            self.execute_c0(0x0a);
            rest = lines.remainder();
        }
    }

    /// Sibling of [`Handler::print_ascii_lines`] for lines of any text and
    /// style: each line is replayed through the canonical calls until its
    /// line feed scrolls in a fresh row, from where the active screen batches
    /// as many as it can
    /// ([`crate::screen::Screen::apply_text_line_batch`]).
    fn print_text_lines(&mut self, data: &str) {
        self.rep_source = None;
        let batchable =
            self.modes.autowrap() && !self.modes.insert_mode() && self.charset.active_is_ascii();
        let lnm = self.modes.linefeed_newline();
        let mut attrs = Vec::new();
        // Lines the batch cannot take tend to come in stretches (a script
        // with combining marks), and finding out costs parsing the line: each
        // refusal in a row doubles the lines replayed before the next try.
        let (mut refusals, mut wait) = (0u32, 0u32);
        let mut tokens = TextTokens::new(data);
        while let Some(token) = tokens.next() {
            match token {
                TextToken::Sgr(unit) => {
                    noa_vt::parse_plain_sgr_unit(unit, &mut attrs);
                    self.set_attributes(&attrs);
                }
                TextToken::Text(text, true) => self.print_ascii_str(text),
                TextToken::Text(text, false) => self.print_str(text),
                TextToken::End { crlf } => {
                    if crlf {
                        self.execute_c0(0x0d);
                    }
                    let scrolls = batchable && self.active().can_batch_lines();
                    self.execute_c0(0x0a);
                    if wait > 0 {
                        wait -= 1;
                    } else if scrolls && !tokens.remainder().is_empty() {
                        let rest = tokens.remainder();
                        let consumed = self.active_mut().apply_text_line_batch(rest, lnm);
                        refusals = if consumed == 0 {
                            (refusals + 1).min(5)
                        } else {
                            0
                        };
                        wait = (1 << refusals) - 1;
                        tokens = TextTokens::new(&rest[consumed..]);
                    }
                }
            }
        }
    }

    /// `s` is caller-verified printable ASCII (see the trait doc): the
    /// per-byte ASCII/wide/combining dispatch `print_str` needs for mixed
    /// content collapses to a single [`Screen::print_ascii_run`] call —
    /// same DEC-Special-Graphics guard, since that remaps ASCII *bytes* to
    /// line-drawing glyphs regardless of their own ASCII-ness.
    fn print_ascii_str(&mut self, s: &str) {
        self.rep_source = None;
        let autowrap = self.modes.autowrap();
        let grapheme_clustering = self.modes.grapheme_clustering();
        let insert_mode = self.modes.insert_mode();
        if insert_mode {
            for c in s.chars() {
                let c = self.translate_for_print(c);
                self.active_mut()
                    .print_with_insert(c, autowrap, grapheme_clustering);
            }
            return;
        }
        if !self.charset.active_is_ascii() {
            for c in s.chars() {
                let c = self.translate_for_print(c);
                self.active_mut().print(c, autowrap, grapheme_clustering);
            }
            return;
        }
        self.active_mut()
            .print_ascii_run(s.as_bytes(), autowrap, grapheme_clustering);
    }

    fn execute_c0(&mut self, byte: u8) {
        match byte {
            0x0e => return self.locking_shift(CharsetSlot::G1), // SO
            0x0f => return self.locking_shift(CharsetSlot::G0), // SI
            0x07 => return self.bell(),                         // BEL — no grid-state side effect.
            _ => {}
        }
        // Close the title→cwd rebind window on an executed line-control byte
        // (LF/CR), the markless-shell fallback for the 133;A/133;C boundary:
        // between prompt N's title/cwd burst and prompt N+1's OSC 7, an
        // interactive shell always echoes the Enter (CR/LF) or emits command
        // output, whereas our integrations' precmd printf emits the OSC 2/7
        // burst contiguously with no CR/LF (zsh .zshrc:23, bash noa.bash:30).
        // Residual limitation (unreachable in interactive use): a pure
        // escape-only replay stream with no C0 between prompts still rebinds.
        if byte == 0x0a || byte == 0x0d {
            self.title_set_since_cwd_report = false;
        }
        let linefeed_newline = self.modes.linefeed_newline();
        let screen = self.active_mut();
        match byte {
            0x08 => screen.backspace(),
            0x09 => screen.tab(1),
            0x0a..=0x0c => {
                if linefeed_newline {
                    screen.carriage_return();
                }
                screen.index();
            }
            0x0d => screen.carriage_return(),
            _ => {}
        }
    }

    fn cursor_up(&mut self, n: u16) {
        self.active_mut().cursor_up(n);
    }
    fn cursor_down(&mut self, n: u16) {
        self.active_mut().cursor_down(n);
    }
    fn cursor_forward(&mut self, n: u16) {
        self.active_mut().cursor_forward(n);
    }
    fn cursor_backward(&mut self, n: u16) {
        self.active_mut().cursor_backward(n);
    }
    fn cursor_position(&mut self, row: u16, col: u16) {
        let origin = self.modes.origin_mode();
        self.active_mut()
            .cursor_position_with_origin(row, col, origin);
    }
    /// `CHA`/`HPA` and `VPA` are a `CUP` that keeps the other coordinate,
    /// passed as the cursor's screen-absolute position (Ghostty v1.3.1): in
    /// origin mode that coordinate gains the margin offset again, as for
    /// `HPR`/`VPR` below.
    fn cursor_col_abs(&mut self, col: u16) {
        let cursor = self.active().cursor;
        self.cursor_position(cursor.y.saturating_add(1), col);
    }
    fn cursor_row_abs(&mut self, row: u16) {
        let cursor = self.active().cursor;
        self.cursor_position(row, cursor.x.saturating_add(1));
    }

    fn erase_display(&mut self, mode: EraseDisplay) {
        if matches!(mode, EraseDisplay::Scrollback) && self.active().scrollback_len() > 0 {
            self.invalidate_grid_coordinate_space();
        }
        self.active_mut().erase_display(mode);
        if mode == EraseDisplay::Complete {
            // Ghostty 1.4.0: ED 2 also reclaims every image left without a
            // placement on either screen, scrollback ones keeping theirs.
            self.reclaim_unreferenced_images();
        }
    }
    fn erase_line(&mut self, mode: EraseLine) {
        self.active_mut().erase_line(mode);
    }

    /// DECALN also turns origin mode off (Ghostty v1.3.1).
    fn screen_alignment_test(&mut self) {
        self.modes.set(6, false, false);
        self.active_mut().screen_alignment_test();
    }

    /// `VPR` and `HPR` move like a `CUP` to the cursor's row/column plus
    /// `n`: Ghostty v1.3.1 passes the screen-absolute position through its
    /// CUP path, so in origin mode both coordinates gain the margin offset
    /// again (a cursor at the top margin row lands `top` rows lower) and
    /// the result is clamped to the margins. Outside origin mode that is a
    /// plain move stopped by the screen edge, ignoring all margins.
    fn vertical_position_relative(&mut self, n: u16) {
        let cursor = self.active().cursor;
        self.cursor_position(
            cursor.y.saturating_add(1).saturating_add(n),
            cursor.x.saturating_add(1),
        );
    }
    fn horizontal_position_relative(&mut self, n: u16) {
        let cursor = self.active().cursor;
        self.cursor_position(
            cursor.y.saturating_add(1),
            cursor.x.saturating_add(1).saturating_add(n),
        );
    }

    fn set_attributes(&mut self, attrs: &[SgrAttr]) {
        self.apply_sgr(attrs);
    }

    fn set_cursor_style(&mut self, style: VtCursorStyle) {
        let default_style = self.default_cursor_style;
        self.active_mut().cursor.style = match style {
            VtCursorStyle::Default => default_style,
            VtCursorStyle::BlinkingBlock => crate::cursor::CursorStyle::BlinkingBlock,
            VtCursorStyle::SteadyBlock => crate::cursor::CursorStyle::SteadyBlock,
            VtCursorStyle::BlinkingUnderline => crate::cursor::CursorStyle::BlinkingUnderline,
            VtCursorStyle::SteadyUnderline => crate::cursor::CursorStyle::SteadyUnderline,
            VtCursorStyle::BlinkingBar => crate::cursor::CursorStyle::BlinkingBar,
            VtCursorStyle::SteadyBar => crate::cursor::CursorStyle::SteadyBar,
        };
    }

    fn save_cursor_or_reset_margins(&mut self) {
        if self.modes.left_right_margin() {
            self.set_horizontal_margins(1, 0);
        } else {
            self.save_cursor();
        }
    }

    fn set_horizontal_margins(&mut self, left: u16, right: u16) {
        if self.modes.left_right_margin() {
            let origin = self.modes.origin_mode();
            self.active_mut()
                .set_horizontal_margins(left, right, origin);
        }
    }

    fn set_application_keypad(&mut self, on: bool) {
        self.modes.set(66, false, on);
    }

    fn request_mode(&mut self, request: ModeRequest) {
        let state = match (request.value, request.ansi) {
            (2, true)
            | (4, true)
            | (12, true)
            | (20, true)
            | (1, false)
            | (6, false)
            | (7, false)
            | (9, false)
            | (25, false)
            | (47, false)
            | (66, false)
            | (67, false)
            | (69, false)
            | (1004, false)
            | (1000, false)
            | (1002, false)
            | (1003, false)
            | (1005, false)
            | (1006, false)
            | (1007, false)
            | (1015, false)
            | (1016, false)
            | (1035, false)
            | (1047, false)
            | (1048, false)
            | (1049, false)
            | (2026, false)
            | (2027, false)
            | (2033, false)
            | (2004, false)
            | (5522, false) => {
                if self.modes.get(request.value, request.ansi) {
                    1
                } else {
                    2
                }
            }
            // Recognized but fixed reset (Ghostty parity): the unimplemented
            // ANSI modes xterm also reports this way (GATM, SRTM, VEM, HEM,
            // PUM, FEAM, FETM, MATM, TTM, SATM, TSM, EBM), and DECECM (117),
            // since erasing always uses the current background.
            (1 | 5 | 7 | 10 | 11 | 13..=19, true) | (117, false) => 4,
            _ => 0,
        };
        if request.ansi {
            self.pending_writes
                .extend_from_slice(format!("\x1b[{};{}$y", request.value, state).as_bytes());
        } else {
            self.pending_writes
                .extend_from_slice(format!("\x1b[?{};{}$y", request.value, state).as_bytes());
        }
    }

    fn bell(&mut self) {
        self.pending_bell = true;
    }

    fn designate_charset(&mut self, slot: CharsetSlot, set: Charset) {
        self.charset.designate(slot, set);
    }

    fn locking_shift(&mut self, slot: CharsetSlot) {
        self.charset.shift(slot);
    }

    fn set_mode(&mut self, value: u16, ansi: bool, on: bool) {
        self.modes.set(value, ansi, on);
        if !ansi {
            match value {
                6 => self.active_mut().home_cursor(on),
                25 => self.active_mut().cursor.visible = on, // DECTCEM
                // Enabling always sends the current state, even if already on.
                2033 if on => self
                    .pending_writes
                    .extend_from_slice(super::visibility_report(self.visible)),
                69 => {
                    if on {
                        self.active_mut().enable_horizontal_margins();
                    } else {
                        self.active_mut().disable_horizontal_margins();
                    }
                }
                47 => {
                    if on {
                        self.enter_alt_screen(false);
                    } else {
                        self.leave_alt_screen(false, false);
                    }
                }
                1047 => {
                    if on {
                        self.enter_alt_screen(false);
                    } else {
                        self.leave_alt_screen(false, true);
                    }
                }
                1048 => {
                    if on {
                        self.save_cursor();
                    } else {
                        self.restore_cursor();
                    }
                }
                1049 => {
                    if on {
                        // DECSC into the screen that is active now: the
                        // primary normally, the alternate one when ?1049 is
                        // set again from there (xterm, Ghostty).
                        self.save_cursor();
                        self.enter_alt_screen(true);
                    } else {
                        // ?1049 clears the alternate screen on entry only;
                        // leaving keeps it, so a later ?47h shows it again
                        // (xterm, Ghostty).
                        self.leave_alt_screen(true, false);
                    }
                }
                _ => {}
            }
        }
    }

    fn carriage_return(&mut self) {
        self.active_mut().carriage_return();
    }
    fn linefeed(&mut self) {
        self.active_mut().index();
    }
    fn tab(&mut self, n: u16) {
        self.active_mut().tab(n);
    }
    fn tab_back(&mut self, n: u16) {
        let origin = self.modes.origin_mode();
        self.active_mut().tab_back(n, origin);
    }
    fn reverse_index(&mut self) {
        self.active_mut().reverse_index();
    }
    fn save_cursor(&mut self) {
        let origin = self.modes.origin_mode();
        let charset = self.charset;
        self.active_mut().save_cursor(origin, charset);
    }
    fn restore_cursor(&mut self) {
        let (origin, charset) = self.active_mut().restore_cursor();
        self.modes.set(6, false, origin);
        self.charset = charset;
    }
    fn set_tab_stop(&mut self) {
        self.active_mut().set_tab_stop();
    }
    fn clear_tab_stop(&mut self) {
        self.active_mut().clear_tab_stop();
    }
    fn clear_all_tab_stops(&mut self) {
        self.active_mut().clear_all_tab_stops();
    }

    fn set_mouse_shift_capture(&mut self, capture: bool) {
        self.mouse_shift_capture = Some(capture);
    }

    fn full_reset(&mut self) {
        self.set_progress(None);
        self.rep_source = None;
        self.invalidate_grid_coordinate_space();
        let scrollback_limit = self.primary.scrollback_limit_bytes();
        let scrollback_limit_lines = self.primary.scrollback_limit_lines();
        self.primary = crate::screen::Screen::new(self.size.cols, self.size.rows);
        self.primary.set_scrollback_limit_bytes(scrollback_limit);
        self.primary
            .set_scrollback_limit_lines(scrollback_limit_lines);
        // The fresh screen starts from `Cursor::default()`; the user's
        // `cursor-style` (DECSCUSR 0's target) must survive RIS.
        self.primary.cursor.style = self.default_cursor_style;
        self.alt = None;
        self.active_is_alt = false;
        self.screen_generation = self.screen_generation.wrapping_add(1);
        self.modes = crate::modes::ModeState::defaults();
        self.charset = crate::charset::CharsetState::default();
        self.title.clear();
        self.title_cwd = None;
        self.title_set_since_cwd_report = false;
        self.cwd = None;
        self.hyperlinks.clear();
        self.hyperlink_index.clear();
        self.shell_marks.clear();
        self.colors.reset_dynamic_overrides();
        self.pending_clipboard_writes.clear();
        self.pending_clipboard_reads.clear();
        // Ghostty's RIS forgets the session grants but leaves an open OSC
        // 5522 write running.
        self.kitty_clipboard.grants.clear();
        self.pending_notifications.clear();
        // Cleared, but not a report: the report count stays.
        self.pending_agent_status = Some(None);
        self.agent_awaits_answer = false;
        self.program_status_active = false;
        self.set_mouse_shape(None);
        self.mouse_shift_capture = None;
        self.pending_bell = false;
        self.pending_window_resize = None;
        self.xt_checksum = self.default_xt_checksum;
        self.glyph_glossary.clear();
        self.kitty_keyboard.reset();
        self.modify_other_keys_2 = false;
        self.kitty_images.clear();
        self.clear_selection();
        self.clear_search();
    }

    fn soft_reset(&mut self) {
        // DECTCEM on, DECOM off — tracked bits only; screen content untouched.
        self.modes.set(25, false, true);
        self.modes.set(6, false, false);
        // IRM (ANSI mode 4) off — DECSTR returns to replace mode — and KAM
        // (ANSI mode 2) off, as in Ghostty.
        self.modes.set(4, true, false);
        self.modes.set(2, true, false);
        self.charset = crate::charset::CharsetState::default();
        self.xt_checksum = self.default_xt_checksum;
        let last_row = self.size.rows.saturating_sub(1);
        let screen = self.active_mut();
        screen.cursor.visible = true;
        screen.region = ScrollRegion {
            top: 0,
            bottom: last_row,
        };
        // Clears the margin value only; the DECLRMM capability bit (mode 69)
        // in `self.modes` is untouched.
        screen.disable_horizontal_margins();
        screen.cursor.fg = Color::Default;
        screen.cursor.bg = Color::Default;
        screen.cursor.underline_color = None;
        screen.cursor.attrs = CellAttrs::empty();
        // Next DECRC restores to the default position/attributes, not
        // whatever was saved before the reset.
        screen.saved_cursor = Some(Cursor::default().into());
    }

    fn insert_blank_chars(&mut self, n: u16) {
        self.active_mut().insert_blank_chars(n);
    }
    fn insert_lines(&mut self, n: u16) {
        self.active_mut().insert_lines(n);
    }
    fn delete_lines(&mut self, n: u16) {
        self.active_mut().delete_lines(n);
    }
    fn delete_chars(&mut self, n: u16) {
        self.active_mut().delete_chars(n);
    }
    fn scroll_up(&mut self, n: u16) {
        self.active_mut().scroll_up(n);
    }
    fn scroll_down(&mut self, n: u16) {
        self.active_mut().scroll_down_region(n);
    }
    fn erase_chars(&mut self, n: u16) {
        self.active_mut().erase_chars(n);
    }
    fn repeat_preceding_char(&mut self, n: u16) {
        // REP repeats the character as received, mapped through the
        // character set in effect now (Ghostty v1.3.1): `x` printed as `│`
        // under DEC Special Graphics repeats as `x` once ASCII is back, and
        // the reverse.
        if let Some(last) = self.active().last_printed() {
            let raw = match self.rep_source {
                Some((shown, raw)) if shown == last => raw,
                _ => last,
            };
            let mapped = self.charset.translate(raw);
            if mapped != last {
                self.active_mut().set_last_printed(mapped);
            }
            self.rep_source = (mapped != raw).then_some((mapped, raw));
        }
        let autowrap = self.modes.autowrap();
        let grapheme_clustering = self.modes.grapheme_clustering();
        let insert_mode = self.modes.insert_mode();
        self.active_mut()
            .repeat_preceding_char(n, autowrap, grapheme_clustering, insert_mode);
    }

    fn seed_set_last_printed(&mut self, ch: char) {
        if !self.seed_input {
            return;
        }
        self.active_mut().set_last_printed(ch);
    }

    fn seed_set_rep_source(&mut self, shown: char, raw: char) {
        if !self.seed_input {
            return;
        }
        self.rep_source = Some((shown, raw));
    }

    fn seed_print_cell(&mut self, ch: char, width: u8) {
        if !self.seed_input {
            return;
        }
        let autowrap = self.modes.autowrap();
        self.active_mut().seed_print_cell(ch, width, autowrap);
    }

    fn seed_append_combining(&mut self, ch: char) {
        if !self.seed_input {
            return;
        }
        self.active_mut().seed_append_combining(ch);
    }

    fn seed_set_cursor_hollow(&mut self) {
        if !self.seed_input {
            return;
        }
        let cursor = &mut self.active_mut().cursor;
        cursor.style = match cursor.style {
            crate::cursor::CursorStyle::BlinkingBlock => {
                crate::cursor::CursorStyle::BlinkingBlockHollow
            }
            crate::cursor::CursorStyle::SteadyBlock => {
                crate::cursor::CursorStyle::SteadyBlockHollow
            }
            other => other,
        };
    }

    fn seed_mark_wide_pad(&mut self) {
        if !self.seed_input {
            return;
        }
        self.active_mut().seed_mark_wide_pad();
    }

    fn seed_set_default_cursor_style(&mut self, ps: u16, hollow: bool) {
        if !self.seed_input {
            return;
        }
        use crate::cursor::CursorStyle;
        // Mirrors the `DECSCUSR` numbering `write_cursor_style` emits, plus
        // the seed-only `hollow` bit for the two block variants standard
        // `DECSCUSR` cannot express (see `seed_set_cursor_hollow`).
        self.default_cursor_style = match ps {
            2 if hollow => CursorStyle::SteadyBlockHollow,
            2 => CursorStyle::SteadyBlock,
            3 => CursorStyle::BlinkingUnderline,
            4 => CursorStyle::SteadyUnderline,
            5 => CursorStyle::BlinkingBar,
            6 => CursorStyle::SteadyBar,
            1 if hollow => CursorStyle::BlinkingBlockHollow,
            _ => CursorStyle::BlinkingBlock,
        };
    }

    fn device_attributes(&mut self, kind: DaKind) {
        match kind {
            // DA1: "I am a VT220 with these features" (matches Ghostty's reply shape).
            DaKind::Primary => self.pending_writes.extend_from_slice(b"\x1b[?62;4;22c"),
            DaKind::Secondary => self.pending_writes.extend_from_slice(b"\x1b[>1;0;0c"),
        }
    }

    fn device_status_report(&mut self, kind: DsrKind) {
        match kind {
            DsrKind::Status => self.pending_writes.extend_from_slice(b"\x1b[0n"),
            DsrKind::CursorPosition => {
                let (row, col) = self
                    .active()
                    .reported_cursor_position(self.modes.origin_mode());
                self.pending_writes
                    .extend_from_slice(format!("\x1b[{row};{col}R").as_bytes());
            }
            // Noa has no page memory, so the page is always 1 (as in Ghostty).
            DsrKind::ExtendedCursorPosition => {
                let (row, col) = self
                    .active()
                    .reported_cursor_position(self.modes.origin_mode());
                self.pending_writes
                    .extend_from_slice(format!("\x1b[?{row};{col};1R").as_bytes());
            }
            DsrKind::ColorScheme => {
                let answers = self.answer_colors.as_deref();
                let scheme = if self.colors.query_default_bg(answers).is_light() {
                    2
                } else {
                    1
                };
                self.pending_writes
                    .extend_from_slice(format!("\x1b[?997;{scheme}n").as_bytes());
            }
            DsrKind::Visibility => self
                .pending_writes
                .extend_from_slice(super::visibility_report(self.visible)),
        }
    }

    fn window_op(&mut self, ps: u16, p1: u16, p2: u16) {
        match ps {
            // Requests in one feed merge per axis: a zero keeps that axis, so
            // `8;30;0t` then `8;0;100t` must still reach the app as 30×100.
            8 => {
                let prev = self
                    .pending_window_resize
                    .unwrap_or(crate::WindowResizeRequest { rows: 0, cols: 0 });
                self.pending_window_resize = Some(crate::WindowResizeRequest {
                    rows: if p1 == 0 { prev.rows } else { p1 },
                    cols: if p2 == 0 { prev.cols } else { p2 },
                });
            }
            14 => self.pending_writes.extend_from_slice(
                format!(
                    "\x1b[4;{};{}t",
                    self.text_area_height_px, self.text_area_width_px
                )
                .as_bytes(),
            ),
            16 => self.pending_writes.extend_from_slice(
                format!("\x1b[6;{};{}t", self.cell_height_px, self.cell_width_px).as_bytes(),
            ),
            18 => self.pending_writes.extend_from_slice(
                format!("\x1b[8;{};{}t", self.size.rows, self.size.cols).as_bytes(),
            ),
            // No knowledge of the physical screen, so like Ghostty (and VTE)
            // the "screen size" is the text area in characters.
            19 => self.pending_writes.extend_from_slice(
                format!("\x1b[9;{};{}t", self.size.rows, self.size.cols).as_bytes(),
            ),
            // Gated on `title-report` (default off, Ghostty parity): the
            // title is program-settable via OSC 0/2, so an unconditional
            // reply lets any displayed byte stream inject text into stdin.
            21 if self.title_report => {
                self.pending_writes.extend_from_slice(b"\x1b]l");
                self.pending_writes.extend_from_slice(self.title.as_bytes());
                self.pending_writes.extend_from_slice(b"\x1b\\");
            }
            // Ps[1] == 0 or 2 both mean "window title" (icon-title tracking
            // is unsupported); Ps[1] == 1 (icon-only) and anything else
            // falls through to the no-op/no-reply arm below.
            22 if matches!(p1, 0 | 2) => self.push_title(),
            23 if matches!(p1, 0 | 2) => self.pop_title(),
            _ => {} // 4/9/10/20, icon-only push/pop, unknown Ps — ignore (Ghostty parity).
        }
    }

    // Both gated on `vt-xt-checksum-report` (default off, Ghostty parity):
    // asking one cell at a time reads back the whole screen, including other
    // programs' output.
    fn request_checksum(&mut self, request: noa_vt::ChecksumRequest) {
        if !self.xt_checksum_report {
            return;
        }
        let screen = self.active();
        let origin = self.modes.origin_mode().then(|| {
            (
                screen.region.top,
                screen.horizontal_margins.map_or(0, |m| m.left),
            )
        });
        let sum = crate::xt_checksum::compute(
            screen,
            crate::xt_checksum::Rect {
                top: request.top,
                left: request.left,
                bottom: request.bottom,
                right: request.right,
            },
            origin,
            self.xt_checksum,
        );
        self.pending_writes
            .extend_from_slice(crate::xt_checksum::reply(request.id, sum).as_bytes());
    }

    fn select_checksum_extension(&mut self, bits: u16) {
        if self.xt_checksum_report {
            self.xt_checksum = crate::XtChecksumFlags::from_bits(bits);
        }
    }

    fn kitty_keyboard_query(&mut self) {
        let flags = self.kitty_keyboard.flags(self.active_is_alt);
        self.pending_writes
            .extend_from_slice(format!("\x1b[?{flags}u").as_bytes());
    }

    fn kitty_keyboard_push(&mut self, flags: u8) {
        self.kitty_keyboard.push(self.active_is_alt, flags);
    }

    fn kitty_keyboard_pop(&mut self, n: u16) {
        self.kitty_keyboard.pop(self.active_is_alt, n);
    }

    fn kitty_keyboard_set(&mut self, flags: u8, mode: u16) {
        self.kitty_keyboard
            .set(self.active_is_alt, flags, SetMode::from_param(mode));
    }

    fn osc_dispatch(&mut self, data: &[u8], terminator: noa_vt::OscTerminator) {
        if crate::osc::is_program_resume_osc(data) {
            if let Some(report) = crate::osc::parse_program_resume_osc(data) {
                self.pending_program_resumes.push(report);
            }
            return;
        }
        if data.starts_with(b"777;noa-agent;") {
            if let Some(status) = crate::osc::parse_agent_status_osc(data) {
                self.set_pending_agent_status(status);
            }
            return;
        }
        if let Some(report) = crate::osc::parse_program_status_osc(data) {
            self.program_status(report);
            return;
        }
        if let Some(name) = data.strip_prefix(b"22;") {
            // Names are short ASCII identifiers (`pointer`, `col-resize`,
            // `left_ptr`); anything else is ignored rather than stored.
            let valid = name.len() <= 32
                && name
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
            if valid {
                let name = String::from_utf8_lossy(name).into_owned();
                self.set_mouse_shape((!name.is_empty() && name != "default").then_some(name));
            }
            return;
        }
        if handle_color_osc(
            data,
            &mut self.colors,
            self.answer_colors.as_deref(),
            &mut self.pending_writes,
        ) {
            return;
        }
        if let Some(body) = data.strip_prefix(crate::kitty_clipboard::OSC_NUMBER) {
            if self.seed_input {
                return;
            }
            let policy = crate::kitty_clipboard::WritePolicy {
                is_served_elsewhere: !self.serves_clipboard,
                deny: !self.osc52_policy.allow_write,
                max_size: self.kitty_clipboard_write_limit,
            };
            let (mut replies, mut requests) = (Vec::new(), Vec::new());
            self.kitty_clipboard
                .handle(body, terminator, &policy, &mut replies, &mut requests);
            if self.serves_clipboard {
                if self.reply_writes_enabled {
                    self.pending_writes.append(&mut replies);
                } else if !replies.is_empty() {
                    requests.push(crate::kitty_clipboard::KittyClipboardRequest::Reply(
                        replies,
                    ));
                }
                self.pending_kitty_clipboard.append(&mut requests);
            }
            return;
        }
        if !self.serves_clipboard && data.starts_with(b"52;") {
            return;
        }
        if handle_clipboard_osc(
            data,
            &self.osc52_policy,
            &mut self.pending_clipboard_writes,
            &mut self.pending_clipboard_reads,
        ) {
            return;
        }
        if let Some(action) = parse_hyperlink_osc(data) {
            match action {
                HyperlinkOsc::Start { uri, id } => self.set_current_hyperlink(uri, id),
                HyperlinkOsc::End => self.clear_current_hyperlink(),
                HyperlinkOsc::Malformed => {}
            }
            return;
        }
        // Progress has a dedicated state channel. Even malformed reports must
        // not fall through and appear as OSC 9 desktop notification text.
        if data.starts_with(b"9;4;") {
            if let Some(update) = parse_progress_osc(data) {
                match update {
                    crate::osc::ProgressUpdate::Clear => self.set_progress(None),
                    crate::osc::ProgressUpdate::Set(progress) => {
                        self.set_progress(Some(progress));
                    }
                }
            }
            return;
        }
        if let Some(notification) = parse_notification_osc(data) {
            self.push_notification(notification);
            return;
        }
        if let Some(action) = parse_cwd_osc(data) {
            let reported = match action {
                CwdOsc::Set(cwd) => {
                    self.cwd = Some(cwd);
                    true
                }
                CwdOsc::Reset => {
                    self.cwd = None;
                    true
                }
                CwdOsc::Malformed => false,
            };
            // A title set earlier in this prompt cycle binds to the cwd
            // reported at the cycle's end, so the order in which the shell's
            // title and cwd hooks fire within one prompt does not matter
            // (tab-title REQ-TTL-5). A malformed payload is not a report.
            if reported && self.title_set_since_cwd_report {
                self.title_cwd = self.cwd.clone();
                self.title_set_since_cwd_report = false;
            }
            return;
        }
        if let Some(action) = parse_shell_integration_osc(data) {
            if let ShellIntegrationOsc::Mark {
                kind,
                exit_status,
                click_events,
                continuation,
            } = action
            {
                if click_events.is_some() {
                    self.active_mut().prompt_click_events = click_events;
                }
                let kind = match kind {
                    ShellIntegrationOscKind::PromptStart => ShellIntegrationMarkKind::PromptStart,
                    ShellIntegrationOscKind::InputStart => ShellIntegrationMarkKind::InputStart,
                    ShellIntegrationOscKind::CommandStart => ShellIntegrationMarkKind::CommandStart,
                    ShellIntegrationOscKind::CommandEnd => ShellIntegrationMarkKind::CommandEnd,
                };
                self.record_shell_mark(kind, exit_status, continuation);
                // Any mark but 133;B comes from the shell running a prompt or a
                // new command: an agent that reported a wait has stopped
                // waiting, even one that died without saying so.
                if kind != ShellIntegrationMarkKind::InputStart {
                    self.agent_awaits_answer = false;
                }
                // The title→cwd rebind window opens at OSC 2, is consumed by the
                // next OSC 7, and closes at 133;A (PromptStart) or 133;C
                // (CommandStart), whichever comes first — bounding it to a
                // single prompt generation (tab-title REQ-TTL-5). Both our
                // integrations emit `133;D → OSC 7 → 133;A` per precmd, so A/C
                // never fall between a precmd's OSC 2 and OSC 7:
                //  - zsh (.zshrc:23): the user's OSC 2 precedes the precmd, so
                //    D → OSC 7 rebinds it, then A closes the window;
                //  - bash (noa.bash:30-41): `_noa_prompt` runs first, so the
                //    user's OSC 2 lands AFTER A/B; the window then closes at the
                //    next C (command start) or A, never letting the next cycle's
                //    OSC 7 re-bind a stale title.
                // D must NOT expire (it precedes the same cycle's OSC 7); B must
                // not either (it precedes bash's user OSC 2).
                if matches!(
                    kind,
                    ShellIntegrationMarkKind::PromptStart | ShellIntegrationMarkKind::CommandStart
                ) {
                    self.title_set_since_cwd_report = false;
                }
            }
            return;
        }

        // OSC 0 (icon+title) / 2 (title): "<code>;<text>".
        let sep = data.iter().position(|&b| b == b';');
        if let Some(i) = sep {
            let code = &data[..i];
            if code == b"0" || code == b"2" {
                self.title = truncated_title(&data[i + 1..]);
                // Provisionally bind to the current cwd; the next OSC 7 in this
                // prompt cycle re-binds it if the cwd hook fires after the title
                // hook (see the OSC 7 branch and `title_set_since_cwd_report`).
                self.title_cwd = self.cwd.clone();
                self.title_set_since_cwd_report = true;
            }
        }
    }

    fn dcs_dispatch(&mut self, data: &[u8]) {
        if let Some(request) = data.strip_prefix(b"$q") {
            self.handle_decrqss(request);
        } else if let Some(payload) = data.strip_prefix(b"+q") {
            self.handle_xtgettcap(payload);
        }
    }

    fn sixel_graphics(&mut self, cmd: SixelGraphicsCommand) {
        Terminal::sixel_graphics(self, cmd);
    }

    fn xtversion_query(&mut self) {
        self.push_dcs_response(format!(">|noa {}", env!("CARGO_PKG_VERSION")).as_bytes());
    }

    fn set_modify_other_keys(&mut self, level: u16) {
        self.modify_other_keys_2 = level == 2;
    }

    fn glyph_protocol(&mut self, req: noa_vt::GlyphRequest) {
        if let Some(reply) = self.glyph_glossary.execute(&req) {
            self.pending_writes.extend_from_slice(reply.as_bytes());
        }
    }

    fn kitty_graphics(&mut self, cmd: KittyGraphicsCommand) {
        if cmd.parse_error {
            self.kitty_reply(
                cmd.image_id,
                cmd.image_number,
                cmd.image_id,
                cmd.placement_id,
                cmd.quiet,
                Err(crate::kitty::KittyError::Invalid),
            );
            return;
        }

        // The protocol makes `i=` and `I=` mutually exclusive for every
        // action; reject before anything can run (Ghostty 1.4.0, #13889).
        if cmd.image_id != 0 && cmd.image_number != 0 {
            self.kitty_reply(
                cmd.image_id,
                cmd.image_number,
                cmd.image_id,
                cmd.placement_id,
                cmd.quiet,
                Err(crate::kitty::KittyError::Invalid),
            );
            return;
        }

        // A non-transmit command arriving mid-chunk aborts the pending transfer
        // (continuation chunks always parse as `Transmit`). Frame transfers
        // (`a=f`) are also chunkable, so they must not abort a pending one.
        // Only direct data is chunked, so a file / temp-file / shared-memory
        // transmit is a new load, never a continuation (Kitty; Ghostty #14811).
        if self.kitty_images.transfer_in_progress()
            && (!matches!(
                cmd.action,
                KittyAction::Transmit
                    | KittyAction::TransmitAndDisplay
                    | KittyAction::TransmitFrame
            ) || cmd.medium != noa_vt::KittyMedium::Direct)
        {
            self.kitty_images.abort();
        }

        match cmd.action {
            KittyAction::Transmit
            | KittyAction::TransmitAndDisplay
            | KittyAction::Query
            | KittyAction::TransmitFrame => {
                self.kitty_transmit(cmd);
            }
            KittyAction::Animate => self.kitty_animate(&cmd),
            KittyAction::Compose => self.kitty_compose(&cmd),
            KittyAction::Put => self.kitty_put(&cmd),
            KittyAction::Delete => self.kitty_delete(&cmd),
        }
        // This is the sole entry point for every Kitty graphics action, so
        // resyncing the shared animation flag once here (rather than at each
        // `ImageStore` mutation site — transmit/animate/compose/delete all
        // funnel through the match above) can't miss a state change.
        self.kitty_images.sync_animation_flag();
    }

    fn set_scroll_region(&mut self, top: u16, bottom: u16) {
        let origin = self.modes.origin_mode();
        let screen = self.active_mut();
        let last = screen.rows.saturating_sub(1);
        let t = top.saturating_sub(1).min(last);
        let b = if bottom == 0 {
            last
        } else {
            bottom.saturating_sub(1).min(last)
        };
        if t < b {
            screen.region = ScrollRegion { top: t, bottom: b };
            screen.home_cursor(origin);
        }
    }
}

fn truncated_title(raw: &[u8]) -> String {
    use super::MAX_TITLE_BYTES;
    let mut title = String::from_utf8_lossy(&raw[..raw.len().min(MAX_TITLE_BYTES)]).into_owned();
    // A cut through a multi-byte sequence decodes to a trailing U+FFFD.
    if raw.len() > MAX_TITLE_BYTES && title.ends_with('\u{FFFD}') {
        title.pop();
    }
    title
}
