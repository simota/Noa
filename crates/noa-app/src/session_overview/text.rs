use unicode_width::UnicodeWidthChar;

/// Title label associated with a live or placeholder overview tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverviewTileLabel<Id> {
    pub id: Id,
    pub label: String,
}

/// Placeholder shown in the "Search sessions" field while the query is empty
/// (REQ-OV-16). Compile-time constant (⚠G precedent: no config knob).
pub const OVERVIEW_SEARCH_PLACEHOLDER: &str = "Search sessions";

/// The text to render in the top search field (REQ-OV-16): the live query, or
/// the [`OVERVIEW_SEARCH_PLACEHOLDER`] when it is empty. Kept pure so the
/// empty-vs-typed switch is unit-testable without a GPU.
pub fn overview_search_field_text(query: &str) -> String {
    if query.is_empty() {
        OVERVIEW_SEARCH_PLACEHOLDER.to_string()
    } else {
        query.to_string()
    }
}

/// What the search field says after the query when the filter leaves no tab.
pub const OVERVIEW_SEARCH_NO_MATCHES: &str = "No matching tabs \u{00B7} Esc clears";

/// The caret drawn after the typed query, so the field reads as editable.
const OVERVIEW_SEARCH_CARET: char = '\u{258F}';

/// Compose the single terminal row rendered into the rounded search field:
/// the placeholder in the dim tone while the query is empty, otherwise the
/// query in the normal tone followed by a caret and, when `no_matches`, the
/// empty-result notice. The leading search glyph is a visual affordance
/// only; if the font cannot render it, the row still degrades to readable
/// placeholder/query text. `dim` is the placeholder colour, already clamped
/// against the pill by the caller.
pub fn overview_search_field_row(
    query: &str,
    cols: u16,
    no_matches: bool,
    dim: noa_core::Rgb,
) -> String {
    let cols = cols as usize;
    if cols == 0 {
        return String::new();
    }
    const RESET_FG: &str = "\x1b[39m";
    let prefix = "  \u{2315}  ";
    let room = cols.saturating_sub(text_cell_width(prefix));
    if query.is_empty() {
        let (text, _) = ellipsize_to_cols(&overview_search_field_text(query), room);
        return format!("{prefix}{}{text}{RESET_FG}", ansi_fg(dim));
    }
    // Cell-width clip (not char count): a wide char in the typed query must
    // not push the row past `cols`, or the single-row `Terminal` wraps. The
    // tail of a long query is what was just typed, so the head gives way.
    let query_room = room.saturating_sub(1);
    let query_text = if text_cell_width(query) <= query_room {
        query.to_string()
    } else {
        let reversed: String = query.chars().rev().collect();
        let (tail, _) = ellipsize_to_cols(&reversed, query_room);
        tail.chars().rev().collect()
    };
    let mut row = format!("{prefix}{query_text}{OVERVIEW_SEARCH_CARET}");
    if no_matches {
        let notice_room = room.saturating_sub(text_cell_width(&query_text) + 1 + 3);
        if notice_room >= 8 {
            let (notice, _) = ellipsize_to_cols(OVERVIEW_SEARCH_NO_MATCHES, notice_room);
            row.push_str("   ");
            row.push_str(&notice);
        }
    }
    row
}

/// The close glyph pinned to a title bar's final column (REQ-OV-13).
/// `'✕'` (U+2715) for mockup parity; falls back to font-fallback rendering —
/// if it tofus on some setup, swap back to ASCII `'x'` at this one site
/// (manual-verify caveat, same as [`overview_hint_bar_text`]).
pub const TITLE_BAR_CLOSE_GLYPH: char = '✕';

/// Compose one title-bar row: the centered tab `label` with the close glyph
/// pinned to the final column (REQ-OV-13). The label is centered within the
/// columns left of the glyph and clipped if it would overrun them, so the
/// close glyph is always visible.
pub fn title_bar_row_with_close(label: &str, cols: u16) -> String {
    let cols = cols as usize;
    if cols == 0 {
        return String::new();
    }
    if cols < 2 {
        // Too narrow for both a label and the glyph — show the glyph alone.
        return TITLE_BAR_CLOSE_GLYPH.to_string();
    }
    // Reserve the last column for the close glyph; center the label in the
    // rest, cut by cell width a column short of the glyph.
    let label_field = cols - 1;
    let (label, _) = ellipsize_to_cols(label, label_field - 1);
    let mut row = center_label(&label, label_field as u16);
    let width = text_cell_width(&row);
    row.extend(std::iter::repeat_n(' ', label_field.saturating_sub(width)));
    row.push(TITLE_BAR_CLOSE_GLYPH);
    row
}

/// A truecolor SGR foreground prefix for the ANSI title-bar composer.
fn ansi_fg(color: noa_core::Rgb) -> String {
    format!("\x1b[38;2;{};{};{}m", color.r, color.g, color.b)
}

/// What a tab tile's title band reports about the tab's panes, weakest
/// first so `Ord` picks the one to show when several panes differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TileStatus {
    /// A program is busy.
    Busy,
    /// An unread bell.
    Bell,
    /// A pane waits on the person (approval, a reply, an error, or an
    /// attention request).
    Attention,
}

impl TileStatus {
    /// Each state has its own shape, so the band never says it by hue alone.
    pub const fn glyph(self) -> char {
        match self {
            Self::Busy => '\u{25CF}',
            Self::Bell => '\u{25C6}',
            Self::Attention => '!',
        }
    }
}

/// The state mark drawn before a tile's title: the state's glyph, the
/// agent's own state word when it reported one, and the colour both are
/// drawn in (already clamped against the band by the caller).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleMark {
    pub status: TileStatus,
    pub word: Option<&'static str>,
    pub color: noa_core::Rgb,
}

/// `text` clipped to at most `cols` grid cells, ending in `…` when it was
/// cut; returns the clipped text and its cell width. Control characters are
/// dropped: every caller feeds the result through a VT stream.
pub fn ellipsize_to_cols(text: &str, cols: usize) -> (String, usize) {
    let full = text_cell_width(text);
    let clean = || text.chars().filter(|c| !c.is_control());
    if full <= cols {
        let out: String = clean().collect();
        let width = text_cell_width(&out);
        return (out, width);
    }
    if cols == 0 {
        return (String::new(), 0);
    }
    let mut out = String::new();
    let mut used = 0;
    for c in clean() {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > cols - 1 {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push('\u{2026}');
    (out, used + 1)
}

/// Compose one title-bar row with inline SGR styling, visually identical in
/// layout to [`title_bar_row_with_close`] but adding: an optional dim `⌘n`
/// switch badge before the label (REQ-OV-15c affordance), the tile's state
/// mark ([`TitleMark`]: a per-state glyph, bold with the agent's state word
/// when the tab waits on the person), and an accent-bold highlight of the
/// first case-insensitive `query` match inside the label (REQ-OV-16).
/// Every width is measured in grid cells, so a CJK title is cut with `…`
/// before the close glyph instead of wrapping the single-row band. The
/// state word gives way before the title does; the glyph never does.
pub fn title_bar_row_ansi(
    label: &str,
    cols: u16,
    badge: Option<usize>,
    mark: Option<TitleMark>,
    query: &str,
) -> String {
    let cols = cols as usize;
    if cols == 0 {
        return String::new();
    }
    if cols < 2 {
        return TITLE_BAR_CLOSE_GLYPH.to_string();
    }
    let field = cols - 1;

    let badge_text = badge.map(|n| format!("{n} ")).unwrap_or_default();
    let badge_len = text_cell_width(&badge_text);
    let glyph_text = mark.map(|mark| format!("{} ", mark.status.glyph()));
    let glyph_len = glyph_text.as_deref().map_or(0, text_cell_width);
    // A column short of the close glyph so a cut title never touches the ✕.
    let room = field.saturating_sub(1);
    let label_width = text_cell_width(label);
    let word_text = mark
        .and_then(|mark| mark.word)
        .map(|word| format!("{word} \u{00B7} "))
        .filter(|word| badge_len + glyph_len + text_cell_width(word) + label_width.min(8) <= room);
    let word_len = word_text.as_deref().map_or(0, text_cell_width);
    let label_room = room.saturating_sub(badge_len + glyph_len + word_len);
    let (label, label_len) = ellipsize_to_cols(label, label_room);
    let vis_len = badge_len + glyph_len + word_len + label_len;
    let pad = field.saturating_sub(vis_len) / 2;

    const RESET_FG: &str = "\x1b[39m";
    let dim = ansi_fg(crate::chrome::palette().dim_fg);
    let accent = ansi_fg(crate::chrome::palette().accent);

    let mut out = String::new();
    out.extend(std::iter::repeat_n(' ', pad));
    if !badge_text.is_empty() {
        out.push_str(&dim);
        out.push_str(&badge_text);
        out.push_str(RESET_FG);
    }
    if let (Some(mark), Some(glyph_text)) = (mark, glyph_text.as_deref()) {
        let urgent = mark.status == TileStatus::Attention;
        if urgent {
            out.push_str("\x1b[1m");
        }
        out.push_str(&ansi_fg(mark.color));
        out.push_str(glyph_text);
        if let Some(word_text) = word_text.as_deref() {
            out.push_str(word_text);
        }
        out.push_str(RESET_FG);
        if urgent {
            out.push_str("\x1b[22m");
        }
    }
    let rest = label.as_str();

    // First case-insensitive match of `query` within the rest of the label.
    // `to_ascii_lowercase` preserves byte offsets, so the byte range found in
    // the lowered copy slices the original safely.
    let match_range = if query.is_empty() {
        None
    } else {
        rest.to_ascii_lowercase()
            .find(&query.to_ascii_lowercase())
            .map(|start| (start, start + query.len()))
    };
    match match_range {
        Some((start, end))
            if end <= rest.len() && rest.is_char_boundary(start) && rest.is_char_boundary(end) =>
        {
            out.push_str(&rest[..start]);
            out.push_str("\x1b[1m");
            out.push_str(&accent);
            out.push_str(&rest[start..end]);
            out.push_str(RESET_FG);
            out.push_str("\x1b[22m");
            out.push_str(&rest[end..]);
        }
        _ => out.push_str(rest),
    }

    // Right-pad the label field, then pin the dim close glyph to the last col.
    let visible = pad + vis_len;
    out.extend(std::iter::repeat_n(' ', field.saturating_sub(visible)));
    out.push_str(&dim);
    out.push(TITLE_BAR_CLOSE_GLYPH);
    out.push_str(RESET_FG);
    out
}

/// Map source tabs to display labels using already-known tab titles.
pub fn overview_tile_labels<Id: Copy>(
    source_ids: &[Id],
    mut title_for_id: impl FnMut(Id) -> Option<String>,
) -> Vec<OverviewTileLabel<Id>> {
    source_ids
        .iter()
        .copied()
        .map(|id| OverviewTileLabel {
            id,
            label: title_for_id(id).unwrap_or_else(|| "Noa".to_string()),
        })
        .collect()
}

/// Overflow window ids relegated to title-only placeholder rows (REQ-OV-10):
/// the tail of `source_ids` beyond the live tile cap. Index-parallel with
/// `OverviewLayout::placeholders` (both walk the same overflow ids in order).
pub fn overview_placeholder_source_ids<Id: Copy>(
    source_ids: &[Id],
    live_tile_count: usize,
) -> &[Id] {
    source_ids.get(live_tile_count..).unwrap_or(&[])
}

/// Sanitize a tab title for display in a single-row placeholder tile: tab
/// titles arrive via OSC 0/2 with no control-character filtering, and a
/// placeholder tile has no live mirror to clip an overlong string visually,
/// so this strips control characters and clamps to `max_cols` grid cells
/// (a wide CJK character counts two).
pub fn sanitize_placeholder_label(label: &str, max_cols: u16) -> String {
    let clean: String = label.chars().filter(|c| !c.is_control()).collect();
    clip_to_cols(&clean, max_cols as usize)
}

/// The "Page p/N" segment appended to the hint bar when the Overview spans
/// more than one page (v3 paging, REQ-OV-19); `None` for a single page, so
/// callers append nothing and the hint bar is unchanged from before paging
/// existed. `page` is the 0-indexed current page; the segment displays it
/// 1-indexed (`page + 1`) to match `⌘1-N`'s 1-indexed tile numbering.
fn overview_page_segment(page: usize, page_count: usize) -> Option<String> {
    (page_count > 1).then(|| format!("Page {}/{page_count}", page + 1))
}

/// The chord prefix that switches to tile N, as the platform spells it:
/// `⌘` on macOS, `Alt+` elsewhere (the tab-select chord there).
fn switch_chord_label(n: usize) -> String {
    if cfg!(target_os = "macos") {
        format!("\u{2318}1-{n}")
    } else {
        format!("Alt+1-{n}")
    }
}

/// Build the bottom hint-bar text (REQ-OV-17). `live_tile_count` is the number
/// of live thumbnail tiles on the current page (`min(remaining_tabs, cap)`);
/// the `⌘1-N` range tracks it dynamically rather than hard-coding the
/// mockup's "1-6". `page`/`page_count` add a trailing "Page p/N" segment when
/// the Overview spans more than one page (v3 paging, REQ-OV-19); a
/// single-page Overview (`page_count <= 1`) renders exactly as before.
///
/// NOTE (manual-verify): the `⌘`, arrow, and `・` glyphs depend on font
/// fallback. If they render as tofu, swap to the ASCII form returned by
/// [`overview_hint_bar_text_ascii`] (a compile-time swap at the one call site)
/// and record the deviation.
pub fn overview_hint_bar_text(live_tile_count: usize, page: usize, page_count: usize) -> String {
    let n = live_tile_count.max(1);
    let mut text = format!(
        "{} to switch・↑↓←→ to navigate・Return to open・Tab to zoom・Esc to close",
        switch_chord_label(n)
    );
    if let Some(segment) = overview_page_segment(page, page_count) {
        text.push('・');
        text.push_str(&segment);
    }
    text
}

/// ASCII fallback for [`overview_hint_bar_text`] when the Unicode glyphs tofu.
pub fn overview_hint_bar_text_ascii(
    live_tile_count: usize,
    page: usize,
    page_count: usize,
) -> String {
    let n = live_tile_count.max(1);
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "alt"
    };
    let mut text = format!(
        "{modifier}+1-{n} to switch / arrows to navigate / return to open / tab to zoom / esc to close"
    );
    if let Some(segment) = overview_page_segment(page, page_count) {
        text.push_str(" / ");
        text.push_str(&segment);
    }
    text
}

/// The compact hint's segments, in display order, each with its drop
/// priority (lower drops first when even the compact text is too wide).
/// `Esc close` and the page position never drop: how to leave and where you
/// are matter most.
fn compact_hint_segments(n: usize, page: usize, page_count: usize) -> Vec<(String, u8)> {
    let mut segments = vec![
        (format!("{} switch", switch_chord_label(n)), 1),
        ("↑↓←→ navigate".to_string(), 3),
        ("Return open".to_string(), 4),
        ("Tab zoom".to_string(), 2),
        ("Esc close".to_string(), u8::MAX),
    ];
    if let Some(segment) = overview_page_segment(page, page_count) {
        segments.push((segment, u8::MAX));
    }
    segments
}

/// Compact fallback for [`overview_hint_bar_text`] when the hint bar is too
/// narrow for the full sentence: same key hints, connective words dropped.
pub fn overview_hint_bar_text_compact(
    live_tile_count: usize,
    page: usize,
    page_count: usize,
) -> String {
    compact_hint_segments(live_tile_count.max(1), page, page_count)
        .into_iter()
        .map(|(text, _)| text)
        .collect::<Vec<_>>()
        .join("・")
}

/// Grid-cell width of `text` (the same `unicode-width` semantics `noa-grid`
/// lays cells out with — `・` is 2 cells, the arrows and `⌘` are 1).
pub(super) fn text_cell_width(text: &str) -> usize {
    text.chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum()
}

/// Clip `text` to at most `cols` grid cells (never splitting a wide char).
fn clip_to_cols(text: &str, cols: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > cols {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

/// Compose the single terminal row rendered into the hint bar: the full hint
/// if it fits `cols`, otherwise the compact variant, centered and
/// hard-clipped. The clip matters — the row is fed to a synthetic single-row
/// `Terminal`, where overflow wraps-and-scrolls and would leave only the tail
/// of the sentence visible. `page`/`page_count` thread through to
/// [`overview_hint_bar_text`]/[`overview_hint_bar_text_compact`] for the v3
/// paging segment.
pub fn overview_hint_bar_row(
    live_tile_count: usize,
    page: usize,
    page_count: usize,
    cols: u16,
) -> String {
    let cols = cols as usize;
    let full = overview_hint_bar_text(live_tile_count, page, page_count);
    let text = if text_cell_width(&full) <= cols {
        full
    } else {
        // Drop whole segments, least useful first, rather than cutting a
        // hint mid-word ("Tab zoo").
        let mut segments = compact_hint_segments(live_tile_count.max(1), page, page_count);
        let join = |segments: &[(String, u8)]| {
            segments
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<Vec<_>>()
                .join("・")
        };
        while text_cell_width(&join(&segments)) > cols {
            let Some(drop) = segments
                .iter()
                .enumerate()
                .filter(|(_, (_, priority))| *priority < u8::MAX)
                .min_by_key(|(_, (_, priority))| *priority)
                .map(|(index, _)| index)
            else {
                break;
            };
            segments.remove(drop);
        }
        join(&segments)
    };
    clip_to_cols(&center_label(&text, cols as u16), cols)
}

/// Horizontally center `text` within `cols` columns by left-padding with
/// spaces (used for title-bar and hint-bar labels rendered through a synthetic
/// single-row `Terminal`). Longer-than-`cols` text is returned unpadded; the
/// renderer clips it to the tile.
pub fn center_label(text: &str, cols: u16) -> String {
    // Display width, not chars: `・` and CJK titles take two cells each, and
    // counting them as one pads past the row and clips the tail off.
    let width = text_cell_width(text);
    let cols = cols as usize;
    if width >= cols {
        return text.to_string();
    }
    let pad = (cols - width) / 2;
    let mut out = String::with_capacity(cols);
    out.extend(std::iter::repeat_n(' ', pad));
    out.push_str(text);
    out
}
