use std::fmt::Write;

use noa_core::{CellAttrs, Color, Rgb};
use noa_vt::{Charset, CharsetSlot};

use crate::cell::{Cell, Hyperlink, HyperlinkId, Row};
use crate::cursor::{Cursor, CursorStyle, SavedCursor};
use crate::osc::{HyperlinkOsc, parse_hyperlink_osc};
use crate::screen::Screen;

use super::Terminal;
use crate::TerminalProgress;

/// DEC private modes that affect client-mode input encoding or the replayed
/// screen state. Alternate-screen selection is emitted separately because it
/// must happen before repainting the visible grid.
const REPLAYED_PRIVATE_MODES: [u16; 22] = [
    1,    // DECCKM
    6,    // DECOM
    7,    // DECAWM
    9,    // X10 mouse tracking
    25,   // DECTCEM
    66,   // application keypad
    67,   // DECBKM backarrow key
    1000, // normal mouse tracking
    1002, // button-event mouse tracking
    1003, // any-event mouse tracking
    1004, // focus reporting
    1005, // UTF-8 mouse coordinates
    1006, // SGR mouse coordinates
    1007, // alternate scroll
    1015, // urxvt mouse coordinates
    1016, // SGR-pixels mouse coordinates
    1035, // keypad stays numeric under DECKPAM
    2004, // bracketed paste
    2026, // synchronized output
    2027, // grapheme clustering
    2033, // visibility reports
    5522, // Kitty paste events
];

impl Terminal {
    /// Encode the visible terminal state as a synthetic VT repaint stream.
    ///
    /// Feeding the returned bytes through [`noa_vt::Stream`] into a fresh
    /// [`Terminal`] of the same size reconstructs the visible cells, their
    /// hyperlinks, and the VT state needed by client-mode attachment.
    /// Scrollback, most window metadata, images, and the links of saved
    /// cursors and of an alternate screen that was left are intentionally
    /// outside this seed; task progress is included because it is live session
    /// UI state.
    pub fn synthetic_seed(&self) -> Vec<u8> {
        self.seed(CellForm::EachOnItsOwn)
    }

    pub fn compact_seed(&self) -> Vec<u8> {
        self.seed(CellForm::Runs)
    }

    fn seed(&self, form: CellForm) -> Vec<u8> {
        let mut seed = String::new();
        let mut links = LinkPen::new(&self.hyperlinks, form);
        seed.push_str("\x1bc"); // RIS: make the seed independent of replica state.
        write_dynamic_colors(&mut seed, &self.colors);

        // When the source is already inside a synchronized update, keep the
        // synthetic repaint hidden too and leave it held until the matching
        // live DECRST arrives. The mode is replayed again below with the rest
        // of the persistent state so the final seed is self-describing.
        write_private_mode(&mut seed, 2026, self.modes.synchronized_output());

        // Repainting must not wrap, use origin-relative addressing, or translate
        // ASCII through a pre-existing DEC Special Graphics designation.
        write_private_mode(&mut seed, 6, false);
        write_private_mode(&mut seed, 7, false);
        write_private_mode(&mut seed, 2027, true);
        seed.push_str("\x1b(B\x1b)B\x0f");
        write_kitty_keyboard_stack(&mut seed, self.kitty_keyboard.stack_values(false));

        if self.active_is_alt {
            // The primary screen is hidden now, but the next live `?1049l`
            // or equivalent makes it visible without repainting it. Seed it
            // first so leaving vim/another alternate-screen TUI cannot reveal
            // a blank replica screen.
            write_screen_snapshot(&mut seed, &mut links, &self.primary, self.modes.autowrap());

            let mode = if self.modes.get(1049, false) {
                1049
            } else if self.modes.get(1047, false) {
                1047
            } else {
                47
            };
            // `?1049h` saves the cursor again, character sets included: have
            // the primary's saved sets selected so that save keeps them.
            if mode == 1049
                && let Some(saved) = self.primary.saved_cursor
            {
                write_charset(&mut seed, saved.charset.designations());
            }
            write_private_mode(&mut seed, mode, true);
            write_private_mode(&mut seed, 6, false);
            write_private_mode(&mut seed, 7, false);
            seed.push_str("\x1b(B\x1b)B\x0f");
            write_kitty_keyboard_stack(&mut seed, self.kitty_keyboard.stack_values(true));
        } else {
            // DECSET 47 selects the retained alternate buffer without clearing
            // it or changing the primary saved cursor. Rebuild the hidden
            // screen even while primary is visible so a later live `?47h`
            // reveals the same retained contents and geometry.
            write_private_mode(&mut seed, 47, true);
            write_private_mode(&mut seed, 6, false);
            write_private_mode(&mut seed, 7, false);
            seed.push_str("\x1b(B\x1b)B\x0f");
            write_kitty_keyboard_stack(&mut seed, self.kitty_keyboard.stack_values(true));
            if let Some(alt) = &self.alt {
                write_screen_snapshot(
                    &mut seed,
                    &mut LinkPen::without_links(form),
                    alt,
                    self.modes.autowrap(),
                );
            }
            write_private_mode(&mut seed, 47, false);
            write_private_mode(&mut seed, 6, false);
            write_private_mode(&mut seed, 7, false);
            seed.push_str("\x1b(B\x1b)B\x0f");
        }

        let screen = self.active();
        write_screen_snapshot(&mut seed, &mut links, screen, self.modes.autowrap());

        for mode in REPLAYED_PRIVATE_MODES {
            let enabled = if mode == 25 {
                screen.cursor.visible
            } else {
                self.modes.get(mode, false)
            };
            write_private_mode(&mut seed, mode, enabled);
        }
        if self.modes.origin_mode() {
            write_cursor_origin_relative(
                &mut seed,
                &mut links,
                screen,
                screen.cursor,
                self.modes.autowrap(),
            );
        } else {
            write_cursor(
                &mut seed,
                &mut links,
                screen,
                screen.cursor,
                self.modes.autowrap(),
            );
        }
        links.select(&mut seed, screen.cursor.hyperlink);
        write_ansi_mode(&mut seed, 2, self.modes.get(2, true));
        write_ansi_mode(&mut seed, 4, self.modes.insert_mode());
        write_ansi_mode(&mut seed, 12, self.modes.get(12, true));
        write_ansi_mode(&mut seed, 20, self.modes.linefeed_newline());

        // Restoring a screen without explicit horizontal margins disables
        // DECLRMM. Preserve the global mode when the active screen uses the
        // full width so subsequent live DECSLRM sequences keep their meaning.
        // (Enabling it leaves the margins unset, and the hidden screen's
        // margins need no restoring: switching screens carries the active
        // screen's margins over.)
        if screen.horizontal_margins.is_none() && self.modes.left_right_margin() {
            write_private_mode(&mut seed, 69, true);
        }

        write_charset(&mut seed, self.charset.designations());
        // REP's mapped character, last: it names the active screen's last
        // printed character, which the repaint above has settled.
        if let Some((shown, raw)) = self.rep_source
            && self.active().last_printed() == Some(shown)
        {
            let (s, r) = (shown as u32, raw as u32);
            write!(
                seed,
                "\x1b[>{};{};{};{}$s",
                s >> 16,
                s & 0xffff,
                r >> 16,
                r & 0xffff
            )
            .expect("writing to String cannot fail");
        }
        if self.modify_other_keys_2 {
            seed.push_str("\x1b[>4;2m");
        }
        if let Some(capture) = self.mouse_shift_capture {
            seed.push_str(if capture { "\x1b[>1s" } else { "\x1b[>0s" });
        }
        write_default_cursor_style(&mut seed, self.default_cursor_style);
        write_progress(&mut seed, self.progress);
        if let Some(shape) = &self.mouse_shape {
            write!(seed, "\x1b]22;{shape}\x1b\\").expect("writing to String cannot fail");
        }

        seed.into_bytes()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CellForm {
    EachOnItsOwn,
    Runs,
}

struct LinkPen<'a> {
    registry: &'a [Hyperlink],
    open: Option<HyperlinkId>,
    form: CellForm,
}

impl<'a> LinkPen<'a> {
    fn new(registry: &'a [Hyperlink], form: CellForm) -> Self {
        LinkPen {
            registry,
            open: None,
            form,
        }
    }

    fn without_links(form: CellForm) -> Self {
        LinkPen::new(&[], form)
    }

    fn select(&mut self, seed: &mut String, link: Option<HyperlinkId>) {
        if link == self.open {
            return;
        }
        let payload = link
            .and_then(|link| self.registry.get(link.get()))
            .and_then(hyperlink_osc_payload);
        let link = link.filter(|_| payload.is_some());
        if link == self.open {
            return;
        }
        self.open = link;
        let payload = payload.as_deref().unwrap_or("8;;");
        write!(seed, "\x1b]{payload}\x1b\\").expect("writing to String cannot fail");
    }

    fn close(&mut self, seed: &mut String) {
        self.select(seed, None);
    }
}

fn hyperlink_osc_payload(link: &Hyperlink) -> Option<String> {
    let Hyperlink { uri, id } = link;
    let id = id.as_deref();
    let payload = match id {
        Some(id) => format!("8;id={id};{uri}"),
        None => format!("8;;{uri}"),
    };
    let reads_back =
        parse_hyperlink_osc(payload.as_bytes()) == Some(HyperlinkOsc::Start { uri, id });
    reads_back.then_some(payload)
}

fn write_progress(seed: &mut String, progress: Option<TerminalProgress>) {
    let Some(progress) = progress else {
        return;
    };
    match progress {
        TerminalProgress::Normal(value) => write!(seed, "\x1b]9;4;1;{}\x1b\\", value.get()),
        TerminalProgress::Error(Some(value)) => {
            write!(seed, "\x1b]9;4;2;{}\x1b\\", value.get())
        }
        TerminalProgress::Error(None) => write!(seed, "\x1b]9;4;2\x1b\\"),
        TerminalProgress::Indeterminate => write!(seed, "\x1b]9;4;3;0\x1b\\"),
        TerminalProgress::Paused(Some(value)) => {
            write!(seed, "\x1b]9;4;4;{}\x1b\\", value.get())
        }
        TerminalProgress::Paused(None) => write!(seed, "\x1b]9;4;4\x1b\\"),
    }
    .expect("writing to String cannot fail");
}

fn write_screen_snapshot(
    seed: &mut String,
    links: &mut LinkPen<'_>,
    screen: &Screen,
    autowrap: bool,
) {
    // Painting and saved-cursor reconstruction use absolute CUP coordinates.
    // Disable DECLRMM first so a saved coordinate outside the later margins
    // is not clamped before DECSC captures it.
    write_private_mode(seed, 69, false);
    write_screen_geometry(seed, links, screen);
    if let Some(saved) = screen.saved_cursor {
        write_saved_cursor(seed, links, screen, saved, autowrap);
    }
    write_horizontal_margins(seed, screen);
    write_cursor(seed, links, screen, screen.cursor, autowrap);
    write_cursor_style_exact(seed, screen.cursor.style);

    // Restore this screen's REP (`CSI b`) state last, after every other
    // print-through-the-grid write above, so it isn't clobbered by
    // whichever cell the visible-grid repaint happened to touch last (see
    // `Handler::seed_set_last_printed`).
    if let Some(ch) = screen.last_printed() {
        write_seed_last_printed(seed, ch);
    }
    links.close(seed);
}

fn write_dynamic_colors(seed: &mut String, colors: &crate::osc::TerminalColors) {
    for index in u8::MIN..=u8::MAX {
        if let Some(rgb) = colors.palette(index) {
            write!(seed, "\x1b]4;{index};").expect("writing to String cannot fail");
            write_osc_rgb(seed, rgb);
        }
    }
    for (code, rgb) in [
        (10, colors.default_fg()),
        (11, colors.default_bg()),
        (12, colors.cursor()),
    ] {
        if let Some(rgb) = rgb {
            write!(seed, "\x1b]{code};").expect("writing to String cannot fail");
            write_osc_rgb(seed, rgb);
        }
    }
}

fn write_osc_rgb(seed: &mut String, rgb: Rgb) {
    write!(seed, "#{:02x}{:02x}{:02x}\x1b\\", rgb.r, rgb.g, rgb.b)
        .expect("writing to String cannot fail");
}

fn write_screen_geometry(seed: &mut String, links: &mut LinkPen<'_>, screen: &Screen) {
    write_visible_grid(seed, links, screen);
    write_tabstops(seed, screen);
    write!(seed, "\x1b[1;{}r", screen.rows).expect("writing to String cannot fail");
    write_wrapped_rows(seed, links, screen);
    write!(
        seed,
        "\x1b[{};{}r",
        screen.region.top.saturating_add(1),
        screen.region.bottom.saturating_add(1)
    )
    .expect("writing to String cannot fail");
}

fn write_horizontal_margins(seed: &mut String, screen: &Screen) {
    let Some(margins) = screen.horizontal_margins else {
        write_private_mode(seed, 69, false);
        return;
    };
    write_private_mode(seed, 69, true);
    write!(
        seed,
        "\x1b[{};{}s",
        margins.left.saturating_add(1),
        margins.right.saturating_add(1)
    )
    .expect("writing to String cannot fail");
}

fn write_wrapped_rows(seed: &mut String, links: &mut LinkPen<'_>, screen: &Screen) {
    if screen.cols == 0 || screen.grid.len() < 2 {
        return;
    }
    write_private_mode(seed, 7, true);
    for y in 0..screen.grid.len() - 1 {
        if !screen.grid[y].wrapped {
            continue;
        }
        if screen.grid[y].ends_with_wide_pad() {
            write_wide_pad_wrap(seed, links, screen, y);
            continue;
        }

        let (x, last) = pending_wrap_cell(screen, screen.cols - 1, y as u16);
        write_cup(seed, x, y as u16);
        write_pen(seed, last.fg, last.bg, last.underline_color, last.attrs);
        write_cell(seed, links, last);

        // SGR does not clear the deferred-wrap latch. Printing the next row's
        // existing first cell therefore recreates the logical soft-wrap
        // boundary without changing the visible contents.
        let first = &screen.grid[y + 1].cells[0];
        write_pen(seed, first.fg, first.bg, first.underline_color, first.attrs);
        write_cell(seed, links, first);
    }
    write_private_mode(seed, 7, false);
}

/// Recreate the filler a wide glyph left in the last column of row `y`, and
/// the soft wrap it came with, by printing a wide scalar that cannot fit
/// there: the replica lays down the filler (with the pen's background, which
/// is the filler's own) exactly as the source did. Grapheme clustering is off
/// for that print so the scalar never joins a cluster ending in a ZWJ before
/// it. The scalar lands on the next row, which is then repainted from the
/// source.
fn write_wide_pad_wrap(seed: &mut String, links: &mut LinkPen<'_>, screen: &Screen, y: usize) {
    let last_x = screen.cols - 1;
    let pad = &screen.grid[y].cells[usize::from(last_x)];
    write_cup(seed, last_x, y as u16);
    write_pen(seed, Color::Default, pad.bg, None, CellAttrs::empty());
    write_private_mode(seed, 2027, false);
    seed.push('\u{3000}');
    write_private_mode(seed, 2027, true);

    write_cup(seed, 0, y as u16 + 1);
    seed.push_str("\x1b[0m\x1b[2K");
    write_row_cells(seed, links, y + 1, &screen.grid[y + 1]);
}

fn write_kitty_keyboard_stack(seed: &mut String, stack: &[u8]) {
    for flags in stack {
        write!(seed, "\x1b[>{flags}u").expect("writing to String cannot fail");
    }
}

fn write_visible_grid(seed: &mut String, links: &mut LinkPen<'_>, screen: &Screen) {
    for (y, row) in screen.grid.iter().enumerate() {
        write_row_cells(seed, links, y, row);
    }
}

fn write_row_cells(seed: &mut String, links: &mut LinkPen<'_>, y: usize, row: &Row) {
    let pad_x = row.ends_with_wide_pad().then(|| row.cells.len() - 1);
    let mut cursor_x = None;
    let mut pen = None;
    for (x, cell) in row.cells.iter().enumerate() {
        if cell.attrs.contains(CellAttrs::WIDE_SPACER) || cell == &Cell::default() {
            continue;
        }
        let in_runs = links.form == CellForm::Runs;
        if !in_runs || cursor_x != Some(x) {
            write_cup(seed, x as u16, y as u16);
        }
        let cell_pen = (cell.fg, cell.bg, cell.underline_color, cell.attrs);
        if !in_runs || pen != Some(cell_pen) {
            write_pen(seed, cell.fg, cell.bg, cell.underline_color, cell.attrs);
            pen = Some(cell_pen);
        }
        cursor_x = Some(x + cell_width(cell));
        if pad_x == Some(x) {
            // Erase rather than print the filler: a printed space could join a
            // cluster ending in a ZWJ before it. `write_wide_pad_wrap` flags it
            // afterwards unless it sits on the last row.
            seed.push_str("\x1b[X");
        } else if in_runs && x > 0 && is_ascii_text(cell) && is_ascii_text(&row.cells[x - 1]) {
            links.select(seed, cell.hyperlink);
            seed.push(cell.ch);
        } else {
            write_cell(seed, links, cell);
        }
    }
}

fn is_ascii_text(cell: &Cell) -> bool {
    matches!(cell.ch, ' '..='~') && cell.combining().is_empty() && cell_width(cell) == 1
}

fn cell_width(cell: &Cell) -> usize {
    if cell.attrs.contains(CellAttrs::WIDE) {
        2
    } else {
        1
    }
}

/// Repaint explicit cells rather than re-running grapheme segmentation. A
/// screen can contain cells produced under different mode-2027 settings, and
/// its stored width need not equal the width inferred from its current text.
fn write_cell(seed: &mut String, links: &mut LinkPen<'_>, cell: &Cell) {
    links.select(seed, cell.hyperlink);
    let cp = cell.ch as u32;
    let width = cell_width(cell);
    write!(seed, "\x1b[>{};{};{width}$v", cp >> 16, cp & 0xffff)
        .expect("writing to String cannot fail");
    for ch in cell.combining().chars() {
        let cp = ch as u32;
        write!(seed, "\x1b[>{};{}$x", cp >> 16, cp & 0xffff)
            .expect("writing to String cannot fail");
    }
}

fn write_tabstops(seed: &mut String, screen: &Screen) {
    seed.push_str("\x1b[3g");
    for column in screen.tabstops.positions() {
        write_cup(seed, column, 0);
        seed.push_str("\x1bH");
    }
}

fn write_saved_cursor(
    seed: &mut String,
    links: &mut LinkPen<'_>,
    screen: &Screen,
    cursor: SavedCursor,
    autowrap: bool,
) {
    if cursor.origin_mode {
        write!(seed, "\x1b[1;{}r", screen.rows).expect("writing to String cannot fail");
        write_private_mode(seed, 6, true);
    }
    write_cursor_state(
        seed,
        links,
        screen,
        cursor.x,
        cursor.y,
        cursor.pending_wrap,
        cursor.fg,
        cursor.bg,
        cursor.underline_color,
        cursor.attrs,
        autowrap,
    );
    links.close(seed);
    // DECSC captures the character sets too; designate the saved ones for
    // the save, then return to ASCII so later repainting is not translated.
    write_charset(seed, cursor.charset.designations());
    seed.push_str("\x1b7");
    seed.push_str("\x1b(B\x1b)B\x0f");
    if cursor.origin_mode {
        write_private_mode(seed, 6, false);
        write!(
            seed,
            "\x1b[{};{}r",
            screen.region.top.saturating_add(1),
            screen.region.bottom.saturating_add(1)
        )
        .expect("writing to String cannot fail");
    }
}

fn write_cursor(
    seed: &mut String,
    links: &mut LinkPen<'_>,
    screen: &Screen,
    cursor: Cursor,
    autowrap: bool,
) {
    write_cursor_state(
        seed,
        links,
        screen,
        cursor.x,
        cursor.y,
        cursor.pending_wrap,
        cursor.fg,
        cursor.bg,
        cursor.underline_color,
        cursor.attrs,
        autowrap,
    );
}

fn write_cursor_origin_relative(
    seed: &mut String,
    links: &mut LinkPen<'_>,
    screen: &Screen,
    cursor: Cursor,
    autowrap: bool,
) {
    let left = screen.horizontal_margins.map_or(0, |m| m.left);
    let right = screen
        .horizontal_margins
        .map_or(screen.cols.saturating_sub(1), |m| m.right);
    let relative_x = cursor.x.saturating_sub(left);
    let relative_y = cursor.y.saturating_sub(screen.region.top);
    if cursor.pending_wrap && cursor.x == right {
        let (print_x, cell) = pending_wrap_cell(screen, cursor.x, cursor.y);
        write_private_mode(seed, 7, true);
        write_cup(seed, print_x.saturating_sub(left), relative_y);
        write_pen(seed, cell.fg, cell.bg, cell.underline_color, cell.attrs);
        write_cell(seed, links, cell);
        write_wide_pad_after_latch(seed, screen, print_x, cursor.x, cursor.y);
        write_private_mode(seed, 7, autowrap);
    } else {
        write_cup(seed, relative_x, relative_y);
    }
    write_pen(
        seed,
        cursor.fg,
        cursor.bg,
        cursor.underline_color,
        cursor.attrs,
    );
}

#[allow(clippy::too_many_arguments)]
fn write_cursor_state(
    seed: &mut String,
    links: &mut LinkPen<'_>,
    screen: &Screen,
    x: u16,
    y: u16,
    pending_wrap: bool,
    fg: Color,
    bg: Color,
    underline_color: Option<Color>,
    attrs: CellAttrs,
    autowrap: bool,
) {
    if pending_wrap && x == screen.cols.saturating_sub(1) {
        // CUP clears the deferred-wrap latch. Reprint the cell under the
        // cursor with autowrap briefly enabled to recreate it without changing
        // the visible grid, then restore the cursor's independent pen state.
        let (print_x, cell) = pending_wrap_cell(screen, x, y);
        write_private_mode(seed, 7, true);
        write_cup(seed, print_x, y);
        write_pen(seed, cell.fg, cell.bg, cell.underline_color, cell.attrs);
        write_cell(seed, links, cell);
        write_wide_pad_after_latch(seed, screen, print_x, x, y);
        write_private_mode(seed, 7, autowrap);
    } else {
        write_cup(seed, x, y);
    }
    write_pen(seed, fg, bg, underline_color, attrs);
}

/// A latch reprint of the cell under the cursor at (`x`, `y`) turns a
/// wide-wrap filler there into a plain space: flag it again.
fn write_wide_pad_after_latch(seed: &mut String, screen: &Screen, print_x: u16, x: u16, y: u16) {
    if print_x == x && screen.grid[usize::from(y)].ends_with_wide_pad() {
        seed.push_str("\x1b[>$w");
    }
}

fn pending_wrap_cell(screen: &Screen, x: u16, y: u16) -> (u16, &Cell) {
    let row = &screen.grid[y.min(screen.rows.saturating_sub(1)) as usize];
    let cell = &row.cells[x.min(screen.cols.saturating_sub(1)) as usize];
    if cell.attrs.contains(CellAttrs::WIDE_SPACER) && x > 0 {
        (x - 1, &row.cells[(x - 1) as usize])
    } else {
        (x, cell)
    }
}

fn write_cup(seed: &mut String, x: u16, y: u16) {
    write!(
        seed,
        "\x1b[{};{}H",
        y.saturating_add(1),
        x.saturating_add(1)
    )
    .expect("writing to String cannot fail");
}

fn write_private_mode(seed: &mut String, mode: u16, enabled: bool) {
    write!(seed, "\x1b[?{mode}{}", if enabled { 'h' } else { 'l' })
        .expect("writing to String cannot fail");
}

fn write_ansi_mode(seed: &mut String, mode: u16, enabled: bool) {
    write!(seed, "\x1b[{mode}{}", if enabled { 'h' } else { 'l' })
        .expect("writing to String cannot fail");
}

fn write_pen(
    seed: &mut String,
    fg: Color,
    bg: Color,
    underline_color: Option<Color>,
    attrs: CellAttrs,
) {
    seed.push_str("\x1b[0");
    for (attr, parameter) in [
        (CellAttrs::BOLD, ";1"),
        (CellAttrs::FAINT, ";2"),
        (CellAttrs::ITALIC, ";3"),
        (CellAttrs::BLINK, ";5"),
        (CellAttrs::INVERSE, ";7"),
        (CellAttrs::INVISIBLE, ";8"),
        (CellAttrs::STRIKETHROUGH, ";9"),
        (CellAttrs::OVERLINE, ";53"),
    ] {
        if attrs.contains(attr) {
            seed.push_str(parameter);
        }
    }

    if attrs.contains(CellAttrs::DOUBLE_UNDERLINE) {
        seed.push_str(";4:2");
    } else if attrs.contains(CellAttrs::CURLY_UNDERLINE) {
        seed.push_str(";4:3");
    } else if attrs.contains(CellAttrs::DOTTED_UNDERLINE) {
        seed.push_str(";4:4");
    } else if attrs.contains(CellAttrs::DASHED_UNDERLINE) {
        seed.push_str(";4:5");
    } else if attrs.contains(CellAttrs::UNDERLINE) {
        seed.push_str(";4");
    }

    write_color(seed, 38, fg);
    write_color(seed, 48, bg);
    if let Some(color) = underline_color {
        write_color(seed, 58, color);
    }
    seed.push('m');
}

fn write_color(seed: &mut String, parameter: u8, color: Color) {
    match color {
        Color::Default => {}
        Color::Palette(index) => {
            write!(seed, ";{parameter};5;{index}").expect("writing to String cannot fail");
        }
        Color::Rgb(rgb) => {
            write!(seed, ";{parameter};2;{};{};{}", rgb.r, rgb.g, rgb.b)
                .expect("writing to String cannot fail");
        }
    }
}

fn write_cursor_style(seed: &mut String, style: CursorStyle) {
    let parameter = match style {
        CursorStyle::BlinkingBlock | CursorStyle::BlinkingBlockHollow => 1,
        CursorStyle::SteadyBlock | CursorStyle::SteadyBlockHollow => 2,
        CursorStyle::BlinkingUnderline => 3,
        CursorStyle::SteadyUnderline => 4,
        CursorStyle::BlinkingBar => 5,
        CursorStyle::SteadyBar => 6,
    };
    write!(seed, "\x1b[{parameter} q").expect("writing to String cannot fail");
}

/// [`write_cursor_style`] plus, for the hollow variants standard `DECSCUSR`
/// cannot express, the seed-only follow-up that recovers the exact shape
/// (see `Handler::seed_set_cursor_hollow`). Without it `block_hollow`
/// round-trips as a plain block and the replica's cursor shape diverges
/// from the source immediately after attach.
fn write_cursor_style_exact(seed: &mut String, style: CursorStyle) {
    write_cursor_style(seed, style);
    if matches!(
        style,
        CursorStyle::BlinkingBlockHollow | CursorStyle::SteadyBlockHollow
    ) {
        seed.push_str("\x1b[>$t");
    }
}

/// Seed-only `CSI > Ps ; Ph $ q` restoration of the DECSCUSR-0 default
/// cursor style (see `Handler::seed_set_default_cursor_style`). This is
/// independent of the active cursor's own style, which
/// [`write_cursor_style_exact`] already restored above; without it a
/// replica's own configured default (`noa-app`'s `cursor-style`) leaks back
/// in the moment a live `CSI 0 q` arrives after attach.
fn write_default_cursor_style(seed: &mut String, style: CursorStyle) {
    let ps = match style {
        CursorStyle::BlinkingBlock | CursorStyle::BlinkingBlockHollow => 1,
        CursorStyle::SteadyBlock | CursorStyle::SteadyBlockHollow => 2,
        CursorStyle::BlinkingUnderline => 3,
        CursorStyle::SteadyUnderline => 4,
        CursorStyle::BlinkingBar => 5,
        CursorStyle::SteadyBar => 6,
    };
    let hollow = matches!(
        style,
        CursorStyle::BlinkingBlockHollow | CursorStyle::SteadyBlockHollow
    );
    write!(seed, "\x1b[>{ps};{}$q", u8::from(hollow)).expect("writing to String cannot fail");
}

/// Seed-only `REP` (`CSI b`) state restoration (see
/// `Handler::seed_set_last_printed`). `ch` is split across two `u16`
/// parameters (`Ph << 16 | Pl`) because a `CSI` parameter caps out at
/// `u16::MAX`, short of the full Unicode scalar range.
fn write_seed_last_printed(seed: &mut String, ch: char) {
    let codepoint = ch as u32;
    write!(seed, "\x1b[>{};{}$s", codepoint >> 16, codepoint & 0xffff)
        .expect("writing to String cannot fail");
}

fn write_charset(seed: &mut String, state: (Charset, Charset, CharsetSlot)) {
    let (g0, g1, active) = state;
    seed.push_str(match g0 {
        Charset::Ascii => "\x1b(B",
        Charset::DecSpecialGraphics => "\x1b(0",
    });
    seed.push_str(match g1 {
        Charset::Ascii => "\x1b)B",
        Charset::DecSpecialGraphics => "\x1b)0",
    });
    seed.push(match active {
        CharsetSlot::G0 => '\x0f',
        CharsetSlot::G1 => '\x0e',
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn shift_capture_request_survives_client_seed_and_resets() {
        let mut source = super::Terminal::new(noa_core::GridSize::new(80, 24));
        let mut stream = noa_vt::Stream::new();
        assert_eq!(source.mouse_shift_capture, None);
        for (sequence, expected) in [
            (b"\x1b[>1s".as_slice(), Some(true)),
            (b"\x1b[>2s", Some(true)),
            (b"\x1b[>0s", Some(false)),
            (b"\x1b[>1;0s", Some(false)),
            (b"\x1b[>1s", Some(true)),
            (b"\x1b[>s", Some(false)),
            (b"\x1bc", None),
        ] {
            stream.feed(sequence, &mut source);
            assert_eq!(source.mouse_shift_capture, expected);
            let mut replica = super::Terminal::new(noa_core::GridSize::new(80, 24));
            replica.set_seed_input(true);
            noa_vt::Stream::new().feed(&source.synthetic_seed(), &mut replica);
            replica.set_seed_input(false);
            assert_eq!(replica.mouse_shift_capture, expected);
        }
    }
    use noa_core::{GridSize, Rgb};
    use noa_vt::Stream;

    use super::*;

    #[test]
    fn synthetic_seed_round_trips_client_mode_state() {
        let size = GridSize::new(12, 6);
        let mut source = Terminal::new(size);
        let mut stream = Stream::new();
        stream.feed(
            b"primary\x1b[?1049h\
              \x1b[1;2H\x1b[1;3;4:3;38;2;10;20;30;48;5;17;58;5;123mA\
              \x1b[2;4H\x1b[2;9;38;5;200mB\
              \x1b[3;2H\x1b[4:5;53;48;2;1;2;3mC\
              \x1b[4;8H\x1b[1;38;5;123;48;2;4;5;6m\x1b7\
              \x1b[3g\x1b[1;3H\x1bH\x1b[1;7H\x1bH\
              \x1b[2;5r\x1b[?2004h\x1b[?1003h\x1b[?1006h\
              \x1b[?7l\x1b[?6h\x1b[?1h\x1b[?25l\
              \x1b[3;5H\x1b[3;4:2;38;2;90;80;70;48;5;42;58;2;7;8;9m\
              \x1b[6 q\x1b(0\x1b)0\x0e",
            &mut source,
        );

        let seed = source.synthetic_seed();
        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&seed, &mut replica);
        replica.set_seed_input(false);

        assert_eq!(replica.active_is_alt, source.active_is_alt);
        assert_screen_state(source.active(), replica.active());
        for mode in REPLAYED_PRIVATE_MODES {
            assert_eq!(
                replica.modes.get(mode, false),
                source.modes.get(mode, false),
                "DEC private mode {mode}"
            );
        }
        assert_eq!(
            replica.charset.designations(),
            source.charset.designations()
        );
    }

    #[test]
    fn synthetic_seed_recreates_deferred_wrap_for_cursor_and_saved_cursor() {
        let size = GridSize::new(4, 2);
        let mut source = Terminal::new(size);
        let mut stream = Stream::new();
        stream.feed(b"abcd\x1b7\x1b[2;1Hxyzq", &mut source);

        let seed = source.synthetic_seed();
        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&seed, &mut replica);
        replica.set_seed_input(false);

        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn compact_seed_of_a_large_screen_of_text_is_small() {
        let size = GridSize::new(200, 60);
        let mut source = Terminal::new(size);
        let line = "\x1b[32mINFO\x1b[0m a line of a build log, with a path/to/a/file.rs:12 ";
        Stream::new().feed(line.repeat(200).as_bytes(), &mut source);
        let seed = source.compact_seed();
        assert!(seed.len() < 64 * 1024, "{}", seed.len());

        let mut replica = Terminal::new(size);
        replica.set_seed_input(true);
        Stream::new().feed(&seed, &mut replica);
        replica.set_seed_input(false);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn compact_seed_joins_no_text_to_the_cluster_before_it() {
        let size = GridSize::new(12, 4);
        for before in [
            "\u{1f469}\u{200d}",
            "e\u{301}",
            "\u{1f1ef}",
            "\u{600}",
            "界",
            "#\u{fe0f}",
        ] {
            for clustering in ["\x1b[?2027h", "\x1b[?2027l"] {
                let mut source = Terminal::new(size);
                let line =
                    format!("{clustering}ab{before}\x1b[1mcd\x1b[m e{before}{before}f 123456789");
                Stream::new().feed(line.as_bytes(), &mut source);

                let mut replica = Terminal::new(size);
                replica.set_seed_input(true);
                Stream::new().feed(&source.compact_seed(), &mut replica);
                replica.set_seed_input(false);
                assert_screen_state(source.active(), replica.active());
            }
        }
    }

    #[test]
    fn synthetic_seed_recreates_the_wide_wrap_filler() {
        let size = GridSize::new(4, 3);
        let mut source = Terminal::new(size);
        Stream::new().feed("abc界Z".as_bytes(), &mut source);

        let mut replica = Terminal::new(size);
        replica.set_seed_input(true);
        Stream::new().feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        assert_screen_state(source.active(), replica.active());
        replica.select_all();
        assert_eq!(
            replica.selected_text().as_deref().map(str::trim_end),
            Some("abc界Z")
        );

        let wider = GridSize::new(8, 3);
        source.resize(wider);
        replica.resize(wider);
        assert_screen_state(source.active(), replica.active());
    }

    fn assert_seed_round_trips(size: GridSize, bytes: &[u8]) -> Terminal {
        let mut source = Terminal::new(size);
        Stream::new().feed(bytes, &mut source);
        let mut replica = Terminal::new(size);
        replica.set_seed_input(true);
        Stream::new().feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert_screen_state(source.active(), replica.active());
        replica
    }

    #[test]
    fn synthetic_seed_keeps_independent_cell_boundaries() {
        for text in ["ᄀᄀX", "👍🏽X", "🇯🇵X", "❤️X", "กำX", "👩‍💻X"] {
            for mode in ["\x1b[?2027l", "\x1b[?2027h"] {
                assert_seed_round_trips(GridSize::new(12, 3), format!("{mode}{text}").as_bytes());
            }
        }
    }

    #[test]
    fn seed_cell_commands_ignore_invalid_scalars_controls_and_widths() {
        let mut terminal = Terminal::new(GridSize::new(4, 1));
        Stream::new().feed(
            b"A\x1b[>0;66;0$v\x1b[>0;66;3$v\x1b[>0;55296;1$v\x1b[>17;0;1$v\x1b[>0;10;1$v\x1b[>0;10$x",
            &mut terminal,
        );
        assert_eq!(terminal.active().cursor.x, 1);
        assert_eq!(terminal.active().grid[0].cells[0].text(), "A");
        assert_eq!(terminal.active().grid[0].cells[1], Cell::default());
    }

    #[test]
    fn synthetic_seed_preserves_mixed_cluster_widths_wraps_and_hidden_screen() {
        for bytes in [
            "\x1b[?2027labc❤️\x1b7\x1b[?2027h\x1b[2;1H❤️X",
            "\x1b[?2027h\x1b[1;4H🇯🇵X\x1b7",
            "\x1b[?2027h😀︎X\x1b[1;4H😀︎\x1b7\x1b[2;4H😀︎",
            "\x1b[?2027l👍🏽X\x1b[?1049h\x1b[?2027h👩‍💻X",
            "\x1b[?2027hᄀᄀ\x1b[?2027lᄀX",
        ] {
            let mut source = Terminal::new(GridSize::new(4, 4));
            let mut source_stream = Stream::new();
            source_stream.feed(bytes.as_bytes(), &mut source);
            let seed = source.synthetic_seed();
            for chunk in [1, 17, seed.len()] {
                let mut replica = Terminal::new(source.size);
                let mut stream = Stream::new();
                replica.set_seed_input(true);
                for bytes in seed.chunks(chunk) {
                    stream.feed(bytes, &mut replica);
                }
                replica.set_seed_input(false);
                assert_screen_state(source.active(), replica.active());
                assert_screen_state(&source.primary, &replica.primary);
                assert_eq!(
                    source.modes.grapheme_clustering(),
                    replica.modes.grapheme_clustering()
                );
                // Live output must see the same pending wrap and clustering state.
                let mut continued = Terminal::new(source.size);
                Stream::new().feed(bytes.as_bytes(), &mut continued);
                Stream::new().feed("Z👍🏽".as_bytes(), &mut continued);
                stream.feed("Z👍🏽".as_bytes(), &mut replica);
                assert_screen_state(continued.active(), replica.active());
            }
        }
    }

    #[test]
    fn synthetic_seed_recreates_the_filler_before_a_widened_cluster() {
        let mut source = Terminal::new(GridSize::new(8, 3));
        Stream::new().feed("\x1b[?2027habc\u{2764}\u{FE0F}Z".as_bytes(), &mut source);
        source.resize(GridSize::new(4, 3));

        let mut replica = Terminal::new(GridSize::new(4, 3));
        replica.set_seed_input(true);
        Stream::new().feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_recreates_the_filler_after_the_next_row_is_overwritten() {
        let mut replica =
            assert_seed_round_trips(GridSize::new(4, 3), "abc界Z\x1b[2;1HA".as_bytes());

        replica.select_all();
        assert_eq!(
            replica.selected_text().as_deref().map(str::trim_end),
            Some("abcA Z")
        );
    }

    #[test]
    fn synthetic_seed_recreates_a_filler_left_at_an_old_right_margin() {
        assert_seed_round_trips(
            GridSize::new(8, 3),
            "\x1b[?69h\x1b[1;4sabc界Z\x1b[?69l".as_bytes(),
        );
    }

    #[test]
    fn synthetic_seed_keeps_fillers_from_an_old_margin_and_the_last_column() {
        let mut replica = assert_seed_round_trips(
            GridSize::new(8, 3),
            "\x1b[?69h\x1b[1;4sabc界Z\x1b[?69l\x1b[1;8H界Q".as_bytes(),
        );

        replica.select_all();
        let text = replica.selected_text().expect("text on screen");
        assert!(text.starts_with("abc    界"), "{text:?}");
    }

    #[test]
    fn synthetic_seed_does_not_join_the_filler_to_a_zwj_cluster() {
        assert_seed_round_trips(
            GridSize::new(8, 3),
            "\x1b[?69h\x1b[1;4sabc\u{200D}界\x1b[?69l\x1b[1;5HWXYZ".as_bytes(),
        );
        assert_seed_round_trips(GridSize::new(4, 3), "abc\u{200D}界".as_bytes());
    }

    #[test]
    fn synthetic_seed_keeps_the_filler_under_a_latched_saved_cursor() {
        let mut replica =
            assert_seed_round_trips(GridSize::new(4, 3), "abcd\x1b7\x1b[1;4H界Z".as_bytes());

        replica.select_all();
        assert_eq!(
            replica.selected_text().as_deref().map(str::trim_end),
            Some("abc界Z")
        );
    }

    #[test]
    fn synthetic_seed_keeps_the_filler_under_a_latched_live_cursor() {
        let mut replica =
            assert_seed_round_trips(GridSize::new(4, 3), "abcd\x1b7\x1b[1;4H界Z\x1b8".as_bytes());

        replica.select_all();
        assert_eq!(
            replica.selected_text().as_deref().map(str::trim_end),
            Some("abc界Z")
        );
    }

    #[test]
    fn synthetic_seed_keeps_the_filler_under_a_latched_origin_relative_cursor() {
        let mut replica = assert_seed_round_trips(
            GridSize::new(4, 3),
            "\x1b[?6habcd\x1b7\x1b[1;4H界Z\x1b8".as_bytes(),
        );

        replica.select_all();
        assert_eq!(
            replica.selected_text().as_deref().map(str::trim_end),
            Some("abc界Z")
        );
    }

    #[test]
    fn synthetic_seed_keeps_the_background_of_a_filler_on_the_last_row() {
        // The last row's soft wrap has no row to continue into, so the seed
        // cannot re-create it (or the filler flag); the painted cell must
        // still match.
        let size = GridSize::new(4, 2);
        let mut source = Terminal::new(size);
        Stream::new().feed(
            b"abc\x1b[41m\xe7\x95\x8c\x1b[0m\x1b[1;1H\x1b[L",
            &mut source,
        );
        let mut replica = Terminal::new(size);
        replica.set_seed_input(true);
        Stream::new().feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        let pad = source.active().grid[1].cells[3];
        assert!(pad.attrs.contains(CellAttrs::WIDE_PAD));
        let copy = replica.active().grid[1].cells[3];
        assert_eq!((copy.ch, copy.bg), (pad.ch, pad.bg));
    }

    #[test]
    fn synthetic_seed_keeps_the_filler_background() {
        assert_seed_round_trips(GridSize::new(4, 3), "abc界Z\x1b[2;1H\x1b[41m界".as_bytes());
    }

    #[test]
    fn synthetic_seed_preserves_saved_origin_mode() {
        let size = GridSize::new(8, 6);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"\x1b[2;5r\x1b[?6h\x1b[2;2H\x1b7\x1b[?6l", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        source_stream.feed(b"\x1b8\x1b[2;2H", &mut source);
        replica_stream.feed(b"\x1b8\x1b[2;2H", &mut replica);
        assert!(source.modes.origin_mode());
        assert!(replica.modes.origin_mode());
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_preserves_primary_screen_across_alternate_screen_exit() {
        let size = GridSize::new(8, 3);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"primary\x1b[2;3H\x1b[?1049halt\x1b[2;2H", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert_screen_state(source.active(), replica.active());

        source_stream.feed(b"\x1b[?1049l", &mut source);
        replica_stream.feed(b"\x1b[?1049l", &mut replica);
        assert!(!source.active_is_alt);
        assert!(!replica.active_is_alt);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_preserves_retained_alternate_screen_while_primary_is_active() {
        let size = GridSize::new(10, 4);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(
            b"\x1b[?47halt\x1b[2;5H\x1bH\x1b[?69h\x1b[2;8s\x1b[3;7H\x1b7\x1b[?47lprimary",
            &mut source,
        );

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert!(!replica.active_is_alt);
        assert_screen_state(source.active(), replica.active());

        source_stream.feed(b"\x1b[?47h", &mut source);
        replica_stream.feed(b"\x1b[?47h", &mut replica);
        assert!(replica.active_is_alt);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_saves_cursor_before_horizontal_margins_can_clamp_it() {
        let size = GridSize::new(10, 4);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"\x1b[2;9H\x1b7\x1b[?69h\x1b[2;6s\x1b[3;4H", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert_screen_state(source.active(), replica.active());

        source_stream.feed(b"\x1b8X", &mut source);
        replica_stream.feed(b"\x1b8X", &mut replica);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_preserves_soft_wraps_for_copy_and_reflow() {
        let size = GridSize::new(4, 3);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"abcdef", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert_screen_state(source.active(), replica.active());

        source.resize(GridSize::new(3, 3));
        replica.resize(GridSize::new(3, 3));
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_preserves_input_modes_and_kitty_stacks_per_screen() {
        let size = GridSize::new(8, 3);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(
            b"\x1b[4h\x1b[?66h\x1b[?1004h\x1b[?1007l\x1b[>4;2m\x1b[>1u\x1b[>5u\x1b[?1049h\x1b[>8u\x1b[>3u",
            &mut source,
        );

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        for mode in [66, 1004, 1007] {
            assert_eq!(
                replica.modes.get(mode, false),
                source.modes.get(mode, false)
            );
        }
        assert_eq!(replica.modes.insert_mode(), source.modes.insert_mode());
        assert!(replica.modify_other_keys_2);
        assert_eq!(replica.kitty_keyboard_flags(), 3);
        replica_stream.feed(b"\x1b[<1u", &mut replica);
        assert_eq!(replica.kitty_keyboard_flags(), 8);
        replica_stream.feed(b"\x1b[?1049l", &mut replica);
        assert_eq!(replica.kitty_keyboard_flags(), 5);
        replica_stream.feed(b"\x1b[<1u", &mut replica);
        assert_eq!(replica.kitty_keyboard_flags(), 1);
    }

    #[test]
    fn synthetic_seed_preserves_lnm_and_horizontal_margins_for_live_bytes() {
        let size = GridSize::new(8, 4);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(
            b"\x1b[2h\x1b[12l\x1b[20h\x1b[?69h\x1b[2;6s\x1b[2;6H\x1b[?47h\x1b[3;7s\x1b[2;7H",
            &mut source,
        );

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        assert!(replica.modes.linefeed_newline());
        assert!(replica.modes.left_right_margin());
        assert!(replica.modes.get(2, true), "KAM");
        assert!(!replica.modes.get(12, true), "SRM");
        assert_eq!(
            replica.primary.horizontal_margins,
            source.primary.horizontal_margins
        );
        assert_eq!(
            replica.active().horizontal_margins,
            source.active().horizontal_margins
        );

        source_stream.feed(b"\nZ", &mut source);
        replica_stream.feed(b"\nZ", &mut replica);
        assert_screen_state(source.active(), replica.active());

        source_stream.feed(b"\x1b[?47l\nP", &mut source);
        replica_stream.feed(b"\x1b[?47l\nP", &mut replica);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_restores_inactive_margins_with_origin_mode_enabled() {
        let size = GridSize::new(10, 6);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(
            b"\x1b[?69h\x1b[?47h\x1b[3;8s\x1b[2;5r\x1b[?6h\x1b[2;3H\x1b[?47l\x1b[!p\x1b[?6h",
            &mut source,
        );

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert_screen_state(source.active(), replica.active());

        source_stream.feed(b"\x1b[?47h", &mut source);
        replica_stream.feed(b"\x1b[?47h", &mut replica);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_preserves_dynamic_color_overrides() {
        let size = GridSize::new(4, 2);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(
            b"\x1b]4;1;#123456;200;#abcdef\x1b\\\
              \x1b]10;#102030\x1b\\\
              \x1b]11;#405060\x1b\\\
              \x1b]12;#708090\x1b\\\
              \x1b[31;48;5;200mX",
            &mut source,
        );

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        assert_eq!(replica.colors, source.colors);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_ris_preserves_replica_scrollback_limit() {
        let source = Terminal::new(GridSize::new(4, 2));

        for limit in [0, 1_234] {
            let mut replica = Terminal::new(source.size);
            replica.set_scrollback_limit_bytes(limit);
            let mut stream = Stream::new();
            replica.set_seed_input(true);
            stream.feed(&source.synthetic_seed(), &mut replica);
            replica.set_seed_input(false);

            assert_eq!(replica.primary.scrollback_limit_bytes(), limit);
        }
    }

    #[test]
    fn synthetic_seed_preserves_synchronized_output_through_live_release() {
        let size = GridSize::new(8, 3);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"before\x1b[?2026h\x1b[2;2H", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert!(replica.modes.synchronized_output());

        source_stream.feed(b"live\x1b[?2026l", &mut source);
        replica_stream.feed(b"live\x1b[?2026l", &mut replica);
        assert!(!replica.modes.synchronized_output());
        assert_screen_state(source.active(), replica.active());
    }

    fn assert_screen_state(expected: &Screen, actual: &Screen) {
        for (y, (expected_row, actual_row)) in
            expected.grid.iter().zip(actual.grid.iter()).enumerate()
        {
            assert_eq!(actual_row.cells, expected_row.cells, "grid row {y}");
            assert_eq!(
                actual_row.wrapped, expected_row.wrapped,
                "grid row {y} wrap"
            );
        }

        assert_cursor(expected.cursor, actual.cursor);
        match (expected.saved_cursor, actual.saved_cursor) {
            (Some(expected), Some(actual)) => assert_saved_cursor(expected, actual),
            (None, None) => {}
            states => panic!("saved cursor mismatch: {states:?}"),
        }
        assert_eq!(actual.region.top, expected.region.top);
        assert_eq!(actual.region.bottom, expected.region.bottom);
        assert_eq!(actual.horizontal_margins, expected.horizontal_margins);
        assert_eq!(
            actual.tabstops.positions().collect::<Vec<_>>(),
            expected.tabstops.positions().collect::<Vec<_>>()
        );
    }

    fn assert_cursor(expected: Cursor, actual: Cursor) {
        assert_eq!((actual.x, actual.y), (expected.x, expected.y));
        assert_eq!(actual.pending_wrap, expected.pending_wrap);
        assert_eq!(actual.fg, expected.fg);
        assert_eq!(actual.bg, expected.bg);
        assert_eq!(actual.underline_color, expected.underline_color);
        assert_eq!(actual.attrs, expected.attrs);
        assert_eq!(actual.visible, expected.visible);
        assert_eq!(actual.style, expected.style);
    }

    fn assert_saved_cursor(expected: SavedCursor, actual: SavedCursor) {
        assert_eq!((actual.x, actual.y), (expected.x, expected.y));
        assert_eq!(actual.pending_wrap, expected.pending_wrap);
        assert_eq!(actual.fg, expected.fg);
        assert_eq!(actual.bg, expected.bg);
        assert_eq!(actual.underline_color, expected.underline_color);
        assert_eq!(actual.attrs, expected.attrs);
        assert_eq!(actual.origin_mode, expected.origin_mode);
        assert_eq!(actual.charset, expected.charset);
    }

    #[test]
    fn seed_carries_reps_mapped_character() {
        // After `ESC ( 0 x` the source repeats `x` once ASCII is back; the
        // replica must too.
        let size = GridSize::new(8, 2);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"\x1b(0x", &mut source);
        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        source_stream.feed(b"\x1b(B\x1b[3b", &mut source);
        replica_stream.feed(b"\x1b(B\x1b[3b", &mut replica);
        assert_eq!(source.active().grid[0].cells[1].ch, 'x');
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn seed_keeps_the_primary_saved_charset_under_1049() {
        // Leaving `?1049` restores the character sets saved on entry; the
        // seed's own `?1049h` must not replace them with the repaint's ASCII.
        let size = GridSize::new(8, 2);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"\x1b(0\x1b[?1049h\x1b(B", &mut source);
        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        source_stream.feed(b"\x1b[?1049lq", &mut source);
        replica_stream.feed(b"\x1b[?1049lq", &mut replica);
        assert_eq!(source.active().grid[0].cells[0].ch, '\u{2500}');
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn seed_only_controls_are_ignored_in_program_output() {
        // Only a seed marked with `set_seed_input` may write cells past the
        // print path or replace the configured default cursor style; from a
        // program they would override the user's configuration.
        let mut t = Terminal::new(GridSize::new(6, 2));
        t.set_default_cursor_style(CursorStyle::SteadyBar);
        let mut stream = Stream::new();
        stream.feed(b"\x1b[>2$q\x1b[>0;65;2$v\x1b[>0;66$s", &mut t);
        assert_eq!(t.default_cursor_style, CursorStyle::SteadyBar);
        assert_eq!(t.active().grid[0].cells[0].ch, ' ');
        stream.feed(b"\x1b[0 q", &mut t);
        assert_eq!(t.active().cursor.style, CursorStyle::SteadyBar);

        t.set_seed_input(true);
        stream.feed(b"\x1b[>0;65;1$v", &mut t);
        t.set_seed_input(false);
        assert_eq!(t.active().grid[0].cells[0].ch, 'A');
    }

    #[test]
    fn synthetic_seed_restores_last_printed_char_independent_of_repaint_order() {
        let size = GridSize::new(6, 3);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        // Z lands on a later grid row, but the cursor then moves back and
        // prints X on an earlier row — X is the source's true REP target
        // even though a row-major grid repaint visits Z's cell last.
        source_stream.feed(b"\x1b[3;1HZ\x1b[1;1HX", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        // A live REP after attach must repeat the same character on both:
        // if the replica's `last_printed` had been left as 'Z' by the
        // repaint order, this would diverge from the source.
        source_stream.feed(b"\x1b[2;1H\x1b[3b", &mut source);
        replica_stream.feed(b"\x1b[2;1H\x1b[3b", &mut replica);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_restores_last_printed_char_per_screen() {
        let size = GridSize::new(6, 3);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        // Primary's REP target is 'P'; entering the alternate screen and
        // printing 'A' there must not disturb primary's independent state,
        // and the alt screen gets its own REP target too.
        source_stream.feed(b"\x1b[1;1HP\x1b[?1049h\x1b[1;1HA", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        source_stream.feed(b"\x1b[2;1H\x1b[3b", &mut source);
        replica_stream.feed(b"\x1b[2;1H\x1b[3b", &mut replica);
        assert_screen_state(source.active(), replica.active());

        source_stream.feed(b"\x1b[?1049l\x1b[2;1H\x1b[3b", &mut source);
        replica_stream.feed(b"\x1b[?1049l\x1b[2;1H\x1b[3b", &mut replica);
        assert!(!source.active_is_alt);
        assert!(!replica.active_is_alt);
        assert_screen_state(source.active(), replica.active());
    }

    #[test]
    fn synthetic_seed_preserves_hollow_cursor_style() {
        let size = GridSize::new(4, 2);
        for style in [
            CursorStyle::BlinkingBlockHollow,
            CursorStyle::SteadyBlockHollow,
        ] {
            let mut source = Terminal::new(size);
            source.set_default_cursor_style(style);
            let mut source_stream = Stream::new();
            // DECSCUSR 0 resets to the configured default, the only VT path
            // that can land the cursor on a hollow style.
            source_stream.feed(b"\x1b[0 q", &mut source);
            assert_eq!(source.active().cursor.style, style);

            let mut replica = Terminal::new(size);
            let mut replica_stream = Stream::new();
            replica.set_seed_input(true);
            replica_stream.feed(&source.synthetic_seed(), &mut replica);
            replica.set_seed_input(false);
            assert_eq!(
                replica.active().cursor.style,
                style,
                "hollow cursor style should round-trip exactly for {style:?}"
            );
        }
    }

    #[test]
    fn synthetic_seed_restores_default_cursor_style_independent_of_replica_config() {
        let size = GridSize::new(4, 2);
        for default_style in [
            CursorStyle::SteadyUnderline,
            CursorStyle::BlinkingBlockHollow,
            CursorStyle::SteadyBlockHollow,
        ] {
            let mut source = Terminal::new(size);
            source.set_default_cursor_style(default_style);
            // Move the *live* cursor style away from the default so the seed
            // exercises both `write_cursor_style_exact` (current) and
            // `write_default_cursor_style` (DECSCUSR-0 target) independently.
            let mut source_stream = Stream::new();
            source_stream.feed(b"\x1b[6 q", &mut source);

            // The replica has a different configured default (as a real
            // client-mode attach would, before any seed arrives).
            let mut replica = Terminal::new(size);
            replica.set_default_cursor_style(CursorStyle::BlinkingBar);
            let mut replica_stream = Stream::new();
            replica.set_seed_input(true);
            replica_stream.feed(&source.synthetic_seed(), &mut replica);
            replica.set_seed_input(false);

            assert_eq!(replica.active().cursor.style, source.active().cursor.style);

            // A live DECSCUSR-0 after attach must resolve to the source's
            // configured default on both sides, hollow shapes included.
            source_stream.feed(b"\x1b[0 q", &mut source);
            replica_stream.feed(b"\x1b[0 q", &mut replica);
            assert_eq!(
                replica.active().cursor.style,
                source.active().cursor.style,
                "default cursor style should round-trip exactly for {default_style:?}"
            );
            assert_eq!(replica.active().cursor.style, default_style);
        }
    }

    #[test]
    fn synthetic_seed_encodes_rgb_color_without_allocating_terminal_metadata() {
        let mut source = Terminal::new(GridSize::new(2, 1));
        source.primary.grid[0].cells[0].fg = Color::Rgb(Rgb::new(1, 2, 3));
        source.primary.grid[0].cells[0].ch = 'X';

        let mut replica = Terminal::new(source.size);
        let mut stream = Stream::new();
        replica.set_seed_input(true);
        stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        assert_eq!(replica.primary.grid[0].cells, source.primary.grid[0].cells);
    }

    #[test]
    fn synthetic_seed_replaces_or_clears_task_progress() {
        let size = GridSize::new(4, 2);
        let mut source = Terminal::new(size);
        let mut source_stream = Stream::new();
        source_stream.feed(b"\x1b]9;4;4;37\x07", &mut source);

        let mut replica = Terminal::new(size);
        let mut replica_stream = Stream::new();
        replica_stream.feed(b"\x1b]9;4;2;80\x07", &mut replica);
        let _ = replica.take_pending_progress_update();
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);

        assert_eq!(replica.progress(), source.progress());
        let progress = replica.progress().unwrap();
        assert!(matches!(progress, crate::TerminalProgress::Paused(Some(_))));
        assert_eq!(
            replica.take_pending_progress_update(),
            Some(crate::ProgressUpdate::Set(progress))
        );

        source_stream.feed(b"\x1b]9;4;4\x07", &mut source);
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert_eq!(
            replica.progress(),
            Some(crate::TerminalProgress::Paused(None))
        );
        assert_eq!(
            replica.take_pending_progress_update(),
            Some(crate::ProgressUpdate::Set(crate::TerminalProgress::Paused(
                None
            )))
        );

        source_stream.feed(b"\x1b]9;4;0;0\x07", &mut source);
        replica.set_seed_input(true);
        replica_stream.feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        assert_eq!(replica.progress(), None);
        assert_eq!(
            replica.take_pending_progress_update(),
            Some(crate::ProgressUpdate::Clear)
        );
    }

    fn fed(size: GridSize, bytes: &str) -> Terminal {
        let mut terminal = Terminal::new(size);
        Stream::new().feed(bytes.as_bytes(), &mut terminal);
        terminal
    }

    fn replay(source: &Terminal) -> Terminal {
        let mut replica = Terminal::new(source.size);
        replica.set_seed_input(true);
        Stream::new().feed(&source.synthetic_seed(), &mut replica);
        replica.set_seed_input(false);
        replica
    }

    fn seed_text(source: &Terminal) -> String {
        String::from_utf8(source.synthetic_seed()).unwrap()
    }

    fn link_of(terminal: &Terminal, link: Option<HyperlinkId>) -> Option<&Hyperlink> {
        link.map(|link| &terminal.hyperlinks[link.get()])
    }

    fn uri_at(terminal: &Terminal, x: usize, y: usize) -> Option<&str> {
        link_of(terminal, terminal.active().grid[y].cells[x].hyperlink)
            .map(|link| link.uri.as_str())
    }

    fn assert_same_links(source: &Terminal, replica: &Terminal) {
        let mut groups = std::collections::HashMap::new();
        for (from, to) in [
            (source.active(), replica.active()),
            (&source.primary, &replica.primary),
        ] {
            for (y, (from, to)) in from.grid.iter().zip(to.grid.iter()).enumerate() {
                assert_eq!(from.wrapped, to.wrapped, "row {y} wrap");
                for (x, (from, to)) in from.cells.iter().zip(&to.cells).enumerate() {
                    assert_eq!(from.text(), to.text(), "text at {x},{y}");
                    assert_eq!(
                        link_of(source, from.hyperlink),
                        link_of(replica, to.hyperlink),
                        "link at {x},{y}"
                    );
                    let group = groups.entry(from.hyperlink).or_insert(to.hyperlink);
                    assert_eq!(*group, to.hyperlink, "group at {x},{y}");
                }
            }
        }
        let hosts = groups.len();
        let viewers: std::collections::HashSet<_> = groups.into_values().collect();
        assert_eq!(viewers.len(), hosts);
    }

    #[test]
    fn seed_keeps_adjacent_links_apart_and_writes_each_run_once() {
        let source = fed(
            GridSize::new(20, 3),
            "\x1b]8;id=a;https://x.test/1\x1b\\on e\x1b]8;id=b;https://x.test/1\x1b\\two\
             \x1b]8;;https://x.test/1\x1b\\tre\x1b]8;;https://x.test/2\x1b\\日本\
             \x1b]8;;\x1b\\end",
        );
        let replica = replay(&source);

        assert_same_links(&source, &replica);
        assert_eq!(uri_at(&replica, 2, 0), Some("https://x.test/1"));
        assert_eq!(uri_at(&replica, 13, 0), Some("https://x.test/2"));
        assert_eq!(uri_at(&replica, 14, 0), None);
        let cells = &replica.active().grid[0].cells;
        assert_ne!(cells[3].hyperlink, cells[4].hyperlink);
        assert_ne!(cells[6].hyperlink, cells[7].hyperlink);
        assert_eq!(seed_text(&source).matches("\x1b]8;").count(), 5);
    }

    #[test]
    fn seed_keeps_one_link_in_two_places_together() {
        let source = fed(
            GridSize::new(12, 3),
            "\x1b]8;id=a;https://x.test/\x1b\\one\x1b]8;;\x1b\\ plain\
             \x1b[3;1H\x1b]8;id=a;https://x.test/\x1b\\two\x1b]8;;\x1b\\",
        );
        let replica = replay(&source);

        assert_same_links(&source, &replica);
        let grid = &replica.active().grid;
        assert!(grid[0].cells[0].hyperlink.is_some());
        assert_eq!(grid[0].cells[0].hyperlink, grid[2].cells[0].hyperlink);
        assert_eq!(grid[0].cells[4].hyperlink, None);
    }

    #[test]
    fn seed_keeps_links_over_soft_wraps_and_wide_margins_on_both_screens() {
        for open in [
            "\x1b]8;id=w;https://x.test/w\x1b\\",
            "\x1b]8;;https://x.test/w\x1b\\",
        ] {
            for text in [
                format!("ab{open}cdefghi\x1b]8;;\x1b\\j"),
                format!("{open}abcdef\x1b]8;;\x1b\\g"),
                format!("abcdef{open}g\x1b]8;;\x1b\\"),
                format!("abc{open}de界fgh界i\x1b]8;;\x1b\\j"),
                format!("abcde\x1b]8;;https://x.test/before\x1b\\{open}界\x1b]8;;\x1b\\界"),
                format!("abcd{open}界\x1b]8;;\x1b\\界"),
            ] {
                let visible = fed(GridSize::new(6, 4), &text);
                assert_same_links(&visible, &replay(&visible));
                assert!(visible.active().grid[0].wrapped);
                assert!(seed_text(&visible).contains("https://x.test/w"));

                let mut hidden = fed(GridSize::new(6, 4), &format!("{text}\x1b[?1049hvim"));
                let mut replica = replay(&hidden);
                assert_same_links(&hidden, &replica);
                for terminal in [&mut hidden, &mut replica] {
                    Stream::new().feed(b"\x1b[?1049l", terminal);
                }
                assert_same_links(&hidden, &replica);
            }
        }
    }

    #[test]
    fn text_after_the_seed_joins_the_open_link_of_the_active_screen() {
        let open = "\x1b]8;id=p;https://x.test/pen\x1b\\";
        for bytes in [
            open.to_owned(),
            format!("{open}abcdef"),
            format!("{open}ab\x1b[?7labcdefg"),
            format!("\x1b[2;3r\x1b[?6h{open}ab"),
            format!("\x1b[2;3r\x1b[?6habcdef{open}"),
            format!("{open}a\x1b]8;;https://x.test/next\x1b\\"),
            format!("\x1b]8;;https://x.test/cell\x1b\\abcdef{open}"),
            format!("{open}abcdef\x1b]8;;\x1b\\"),
            format!("a\x1b[?1049h{open}b"),
            format!("{open}a\x1b[?1049h\x1b]8;;\x1b\\b"),
        ] {
            let mut source = fed(GridSize::new(6, 4), &bytes);
            let mut replica = replay(&source);
            for terminal in [&mut source, &mut replica] {
                Stream::new().feed(b"cd", terminal);
            }
            assert_same_links(&source, &replica);
            assert_eq!(
                link_of(&replica, replica.active().cursor.hyperlink),
                link_of(&source, source.active().cursor.hyperlink),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn seed_keeps_a_link_at_the_limits_of_osc_8() {
        const PAYLOAD_BYTES: usize = 2048;
        let every_ascii: String = (' '..='~').collect();
        let special = format!("https://x.test/{every_ascii};;\u{a0}本✓😀\u{10ffff}");
        let every_id_character: String = (' '..='~').filter(|c| !matches!(c, ':' | ';')).collect();
        for params in [
            String::new(),
            format!("id={every_id_character}"),
            format!("foo=bar:id={every_id_character}:baz"),
            format!("id={}", "i".repeat(1000)),
        ] {
            let room = PAYLOAD_BYTES - params.len() - 1 - special.len();
            let longest = format!("{special}{}", "u".repeat(room));
            for uri in [special.as_str(), longest.as_str()] {
                let source = fed(
                    GridSize::new(6, 2),
                    &format!("\x1b]8;{params};{uri}\x07ab\x1b]8;;\x07c"),
                );
                assert_eq!(uri_at(&source, 0, 0), Some(uri));
                let replica = replay(&source);
                assert_same_links(&source, &replica);
                assert_eq!(replica.active().grid[0].cells[3], Cell::default());
            }
        }
    }

    #[test]
    fn seed_holds_no_uri_that_is_neither_painted_nor_open() {
        let link = "\x1b]8;id=s;https://secret.test/\x1b\\abcdef\x1b]8;;\x1b\\";
        let open = "\x1b]8;;https://secret.test/\x1b\\";
        for bytes in [
            format!("{link}\x1b[2J\x1b[3J"),
            format!("{link}\r\n1\r\n2\r\n3\r\n4"),
            format!("{link}\x1b[1;1Habcdef"),
            format!("{open}\x1b]8;;\x1b\\"),
            format!("\x1b[?1049h{link}\x1b[?1049l"),
            format!("\x1b[?1047h{link}\x1b[?1047l"),
            format!("\x1b[?47h{link}\x1b[?47l"),
            format!("\x1b[?1049h{open}\x1b[?1049l"),
            format!("{open}\x1b7\x1b]8;;\x1b\\a"),
            format!("{open}\x1b[?1049h\x1b]8;;\x1b\\a"),
            format!("\x1b[?1049h{open}\x1b7\x1b]8;;\x1b\\\x1b[?1049l"),
        ] {
            let source = fed(GridSize::new(6, 4), &bytes);
            assert!(!source.hyperlinks.is_empty());
            let seed = seed_text(&source);
            assert!(!seed.contains("secret.test"), "{bytes:?}");
            assert!(!seed.contains("\x1b]8;"), "{bytes:?}");
        }
    }

    #[test]
    fn seed_paints_a_restored_link_that_osc_8_cannot_carry_as_plain_text() {
        let injected = "\x1b[31m\x1b]2;title\x07Z";
        for (uri, id) in [
            (format!("https://bad.test/\x1b\\{injected}"), None),
            (format!("https://bad.test/\x07{injected}"), None),
            (format!("https://bad.test/\x18{injected}"), None),
            ("https://bad.test/\u{9c}".to_owned(), None),
            ("https://bad.test/\x7f".to_owned(), None),
            (String::new(), None),
            (
                "https://bad.test/".to_owned(),
                Some(format!("a\x1b\\{injected}")),
            ),
            ("https://bad.test/".to_owned(), Some("a;b".to_owned())),
            ("https://bad.test/".to_owned(), Some("a:b".to_owned())),
            ("https://bad.test/".to_owned(), Some("é".to_owned())),
            ("https://bad.test/".to_owned(), Some(String::new())),
        ] {
            let good = |uri: &str| Hyperlink {
                uri: uri.to_owned(),
                id: None,
            };
            let hyperlinks = vec![
                good("https://x.test/1"),
                Hyperlink { uri, id },
                good("https://x.test/2"),
            ];
            let mut row = fed(GridSize::new(6, 1), "abcdef").primary.grid[0].clone();
            for (x, cell) in row.cells.iter_mut().enumerate() {
                cell.hyperlink = HyperlinkId::new(x / 2);
            }
            let mut source = fed(GridSize::new(6, 2), "1\r\n2");
            source.restore_scrollback_snapshot(crate::ScrollbackSnapshot {
                cols: 6,
                saved_at: 0,
                rows: vec![row],
                hyperlinks,
            });
            source.resize(GridSize::new(6, 3));
            let bad = &source.hyperlinks[1];
            assert_eq!(
                link_of(&source, source.active().grid[0].cells[2].hyperlink),
                Some(bad)
            );

            let replica = replay(&source);

            let links: Vec<_> = (0..6).map(|x| uri_at(&replica, x, 0)).collect();
            let (first, last) = (Some("https://x.test/1"), Some("https://x.test/2"));
            assert_eq!(links, [first, first, None, None, last, last], "{bad:?}");
            for (from, to) in source.active().grid.iter().zip(&replica.active().grid) {
                for (from, to) in from.cells.iter().zip(&to.cells) {
                    assert_eq!((from.text(), from.fg), (to.text(), to.fg), "{bad:?}");
                }
            }
            assert_cursor(source.active().cursor, replica.active().cursor);
            assert_eq!(replica.title, source.title, "{bad:?}");
            assert!(!seed_text(&source).contains("bad.test"), "{bad:?}");
        }
    }

    #[test]
    fn a_restored_cursor_in_the_viewer_carries_no_link_of_a_painted_cell() {
        let link = "\x1b]8;;https://x.test/\x1b\\abcdef\x1b]8;;\x1b\\";
        for (bytes, restore) in [
            (format!("{link}\x1b7"), "\x1b8"),
            (format!("{link}\x1b[1;1H\x1b7\x1b[2;1H"), "\x1b8"),
            (format!("{link}\x1b[?1049h{link}"), "\x1b[?1049l"),
            (format!("{link}\x1b[?47h{link}"), "\x1b[?47l"),
        ] {
            let mut source = fed(GridSize::new(6, 4), &bytes);
            let mut replica = replay(&source);
            for terminal in [&mut source, &mut replica] {
                Stream::new().feed(format!("{restore}Z").as_bytes(), terminal);
            }
            assert_same_links(&source, &replica);
        }
    }

    #[test]
    fn seed_of_a_screen_without_links_is_unchanged() {
        let source = fed(
            GridSize::new(4, 2),
            "ab\x1b[31mc日\x1b[?1049h\x1b[2;3H\x1b[1mé",
        );
        let unchanged = b"\x1bc\x1b[?2026l\x1b[?6l\x1b[?7l\x1b[?2027h\x1b(B\x1b)B\x0f\x1b[?69l\
              \x1b[1;1H\x1b[0m\x1b[>0;97;1$v\x1b[1;2H\x1b[0m\x1b[>0;98;1$v\x1b[1;3H\
              \x1b[0;38;5;1m\x1b[>0;99;1$v\x1b[1;4H\x1b[0;38;5;1m\x1b[X\x1b[2;1H\
              \x1b[0;38;5;1m\x1b[>0;26085;2$v\
              \x1b[3g\x1b[1;2r\x1b[?7h\x1b[1;4H\x1b[0m\x1b[?2027l\xe3\x80\x80\x1b[?2027h\
              \x1b[2;1H\x1b[0m\x1b[2K\x1b[2;1H\x1b[0;38;5;1m\x1b[>0;26085;2$v\x1b[?7l\
              \x1b[1;2r\x1b[2;3H\x1b[0;38;5;1m\x1b(B\x1b)B\x0f\x1b7\x1b(B\x1b)B\x0f\
              \x1b[?69l\x1b[2;3H\x1b[0;38;5;1m\x1b[1 q\x1b[>0;26085$s\x1b(B\x1b)B\x0f\
              \x1b[?1049h\x1b[?6l\x1b[?7l\x1b(B\x1b)B\x0f\x1b[?69l\x1b[2;3H\
              \x1b[0;1;38;5;1m\x1b[>0;233;1$v\
              \x1b[3g\x1b[1;2r\x1b[?7h\x1b[?7l\x1b[1;2r\x1b[?69l\x1b[2;4H\x1b[0;1;38;5;1m\
              \x1b[1 q\x1b[>0;233$s\
              \x1b[?1l\x1b[?6l\x1b[?7h\x1b[?9l\x1b[?25h\x1b[?66l\x1b[?67l\x1b[?1000l\
              \x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1007h\
              \x1b[?1015l\x1b[?1016l\x1b[?1035h\x1b[?2004l\x1b[?2026l\x1b[?2027h\
              \x1b[?2033l\x1b[?5522l\
              \x1b[2;4H\x1b[0;1;38;5;1m\x1b[2l\x1b[4l\x1b[12h\x1b[20l\x1b(B\x1b)B\x0f\
              \x1b[>1;0$q";
        assert_eq!(
            source.synthetic_seed().escape_ascii().to_string(),
            unchanged.escape_ascii().to_string()
        );
    }
}
