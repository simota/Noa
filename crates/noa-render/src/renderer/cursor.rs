//! Split out of the former monolithic `renderer.rs` — cursor visuals and cell decorations (underline/strikethrough/patterns).
//! Shares the parent module namespace via `use super::*`.

use noa_core::UnfocusedCursorStyle;

use super::*;
use crate::theme::blend;

/// How the cursor renders at its current cell, resolved once per row from
/// pane-wide [`FrameSnapshot`] state (position, DECSCUSR style, focus, blink
/// phase) — never per-cell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CursorVisual {
    /// DECTCEM off, viewport scrolled away from the live cursor, or a
    /// focused `Blinking*` style in its off phase.
    None,
    /// Solid block fill + inverted glyph (steady or blinking-and-visible).
    Block,
    /// Thin vertical bar at the cell's left edge; glyph keeps its own colors.
    Bar,
    /// Thin horizontal strip at the cell's bottom; glyph keeps its own colors.
    Underline,
    /// Hollow rectangle outline: DECSCUSR's hollow block, or an unfocused
    /// pane under the default `cursor-style-unfocused`.
    Hollow,
}

/// The shape a pane's cursor takes this frame. An unfocused pane draws
/// `cursor-style-unfocused` and never blinks; a gliding cursor
/// (`cursor-animation`) is drawn by [`push_cursor_glide`] instead of here.
pub(super) fn cursor_visual_for(snap: &FrameSnapshot, theme: &Theme) -> CursorVisual {
    if !snap.cursor.visible {
        return CursorVisual::None;
    }
    if !snap.focused {
        return match theme.cursor_appearance.unfocused_style {
            UnfocusedCursorStyle::BlockHollow => CursorVisual::Hollow,
            UnfocusedCursorStyle::Block => CursorVisual::Block,
            UnfocusedCursorStyle::Bar => CursorVisual::Bar,
            UnfocusedCursorStyle::Underline => CursorVisual::Underline,
            UnfocusedCursorStyle::Hidden => CursorVisual::None,
        };
    }
    if snap.cursor_glide.is_some() {
        return CursorVisual::None;
    }
    let is_blinking_style = matches!(
        snap.cursor.style,
        CursorStyle::BlinkingBlock
            | CursorStyle::BlinkingUnderline
            | CursorStyle::BlinkingBar
            | CursorStyle::BlinkingBlockHollow
    );
    if is_blinking_style && !snap.cursor_blink_visible {
        return CursorVisual::None;
    }
    match snap.cursor.style {
        CursorStyle::BlinkingBlock | CursorStyle::SteadyBlock => CursorVisual::Block,
        CursorStyle::BlinkingUnderline | CursorStyle::SteadyUnderline => CursorVisual::Underline,
        CursorStyle::BlinkingBar | CursorStyle::SteadyBar => CursorVisual::Bar,
        CursorStyle::BlinkingBlockHollow | CursorStyle::SteadyBlockHollow => CursorVisual::Hollow,
    }
}

/// A cursor's fill, and the ink of the glyph a block cursor covers, over a
/// cell whose effective (post-inverse) colors are `cell_text` / `cell_bg`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct CursorColors {
    pub(super) fill: noa_core::Rgb,
    pub(super) text: noa_core::Rgb,
}

/// Fill precedence: `cursor-color-unfocused` on an unfocused pane, then a
/// program's OSC 12, then `cursor-color`, then the cell's text color. The
/// fill is contrast-adjusted against `cell_bg` so the cursor stays visible
/// on low-contrast themes. `cursor-opacity` fades a focused cursor toward
/// the cell's own colors; Ghostty keeps an unfocused cursor opaque.
pub(super) fn cursor_colors(
    theme: &Theme,
    snap: &FrameSnapshot,
    cell_text: noa_core::Rgb,
    cell_bg: noa_core::Rgb,
) -> CursorColors {
    let appearance = &theme.cursor_appearance;
    let unfocused = (!snap.focused)
        .then_some(appearance.unfocused_color)
        .flatten();
    let base = unfocused
        .map(|color| color.resolve(cell_text, cell_bg))
        .or_else(|| snap.colors.cursor())
        .or_else(|| {
            appearance
                .color
                .map(|color| color.resolve(cell_text, cell_bg))
        })
        .unwrap_or(cell_text);
    let fill = theme.contrast_adjusted_fg(base, cell_bg);
    let text = appearance
        .text
        .map_or(cell_bg, |color| color.resolve(cell_text, cell_bg));
    if !snap.focused || appearance.opacity >= 1.0 {
        return CursorColors { fill, text };
    }
    CursorColors {
        fill: blend(cell_bg, fill, appearance.opacity),
        text: blend(cell_text, text, appearance.opacity),
    }
}

/// `adjust-cursor-thickness` over the underline-derived default stroke, at
/// least 1px and never wider than the cursor's own box.
pub(super) fn cursor_thickness(theme: &Theme, metrics: Metrics, width: u16, height: u16) -> u16 {
    let base = decoration_thickness(metrics);
    let Some(modifier) = theme.cursor_appearance.thickness else {
        return base;
    };
    (modifier.apply(f32::from(base)) as u16).clamp(1, width.min(height).max(1))
}

/// `adjust-cursor-height` as a `(top, height)` band of the cell: Ghostty
/// centers a resized cursor vertically. noa clamps it to the cell.
pub(super) fn cursor_band(theme: &Theme, metrics: Metrics) -> (i16, u16) {
    let cell_h = metrics.cell_h.round().max(1.0) as u16;
    let Some(modifier) = theme.cursor_appearance.height else {
        return (0, cell_h);
    };
    let height = (modifier.apply(f32::from(cell_h)) as u16).clamp(1, cell_h);
    (((cell_h - height) / 2) as i16, height)
}

pub(super) fn surface_output_rgb(rgb: noa_core::Rgb, target_format_is_srgb: bool) -> [f32; 4] {
    surface_output_rgba(rgba(rgb), target_format_is_srgb)
}

/// Emit the decoration-pass rect(s) for a non-block cursor shape. `visual`
/// must not be [`CursorVisual::Block`] or [`CursorVisual::None`] — those are
/// handled by the background-quad path (block) or emit nothing (none).
pub(super) fn push_cursor_decorations(
    instances: &mut Vec<CellInstance>,
    cell: DecorationCell,
    visual: CursorVisual,
    shape: CursorShapeMetrics,
) {
    let CursorShapeMetrics {
        offset: [dx, dy],
        width,
        top,
        height,
        thickness,
        underline_y,
    } = shape;
    let rect = |x: i16, y: i16, w: u16, h: u16| {
        DecorationRect::new(dx.saturating_add(x), dy.saturating_add(y), w, h)
    };
    match visual {
        CursorVisual::Bar => {
            push_cursor_decoration_rect(instances, cell, rect(0, top, thickness, height));
        }
        CursorVisual::Underline => {
            push_cursor_decoration_rect(instances, cell, rect(0, underline_y, width, thickness));
        }
        CursorVisual::Hollow => {
            let right = width.saturating_sub(thickness) as i16;
            let bottom = top + height.saturating_sub(thickness) as i16;
            for edge in [
                rect(0, top, width, thickness),
                rect(0, bottom, width, thickness),
                rect(0, top, thickness, height),
                rect(right, top, thickness, height),
            ] {
                push_cursor_decoration_rect(instances, cell, edge);
            }
        }
        CursorVisual::Block => {
            push_cursor_decoration_rect(instances, cell, rect(0, top, width, height));
        }
        CursorVisual::None => {}
    }
}

/// Pixel geometry of a cursor shape over `span` cells, `offset` pixels away
/// from its anchor cell.
#[derive(Clone, Copy, Debug)]
pub(super) struct CursorShapeMetrics {
    pub(super) offset: [i16; 2],
    pub(super) width: u16,
    pub(super) top: i16,
    pub(super) height: u16,
    pub(super) thickness: u16,
    pub(super) underline_y: i16,
}

impl CursorShapeMetrics {
    pub(super) fn new(theme: &Theme, metrics: Metrics, span: u16) -> Self {
        let width = decoration_width(metrics, span);
        let (top, height) = cursor_band(theme, metrics);
        let thickness = cursor_thickness(theme, metrics, width, height);
        Self {
            offset: [0, 0],
            width,
            top,
            height,
            thickness,
            underline_y: underline_y(metrics, thickness, 0.0),
        }
    }

    /// Copy mode's own cursor ignores the `adjust-cursor-*` keys.
    pub(super) fn copy_mode(metrics: Metrics, span: u16) -> Self {
        let thickness = decoration_thickness(metrics);
        Self {
            offset: [0, 0],
            width: decoration_width(metrics, span),
            top: 0,
            height: metrics.cell_h.round().max(1.0) as u16,
            thickness,
            underline_y: underline_y(metrics, thickness, 0.0),
        }
    }

    pub(super) fn is_full_cell(self, metrics: Metrics) -> bool {
        self.top == 0 && self.height == metrics.cell_h.round().max(1.0) as u16
    }
}

/// `cursor-animation = smooth`: the focused cursor's shape drawn at the
/// glide position, on top of the pane's text, while the cell under the
/// cursor draws no cursor (see [`cursor_visual_for`]). A block glides as
/// its outline so the text it passes over stays readable.
pub(super) fn push_cursor_glide(
    instances: &mut Vec<CellInstance>,
    snap: &FrameSnapshot,
    theme: &Theme,
    metrics: Metrics,
    target_format_is_srgb: bool,
) {
    let Some((glide_x, glide_y)) = snap.cursor_glide else {
        return;
    };
    if !snap.cursor.visible || !snap.focused {
        return;
    }
    let visual = match snap.cursor.style {
        CursorStyle::BlinkingUnderline | CursorStyle::SteadyUnderline => CursorVisual::Underline,
        CursorStyle::BlinkingBar | CursorStyle::SteadyBar => CursorVisual::Bar,
        CursorStyle::BlinkingBlock
        | CursorStyle::SteadyBlock
        | CursorStyle::BlinkingBlockHollow
        | CursorStyle::SteadyBlockHollow => CursorVisual::Hollow,
    };
    let (x, y) = (snap.cursor.x, snap.cursor.y);
    let Some(cell) = snap
        .rows
        .get(usize::from(y))
        .and_then(|row| row.cells.get(usize::from(x)))
    else {
        return;
    };
    let fg = theme.resolve_rgb_with_colors(cell.fg, true, &snap.colors);
    let bg = theme.resolve_rgb_with_colors(cell.bg, false, &snap.colors);
    let (cell_text, cell_bg) = if cell.attrs.contains(CellAttrs::INVERSE) {
        (bg, fg)
    } else {
        (fg, bg)
    };
    let fill = cursor_colors(theme, snap, cell_text, cell_bg).fill;
    let span = if cell.attrs.contains(CellAttrs::WIDE) {
        2
    } else {
        1
    };
    let mut shape = CursorShapeMetrics::new(theme, metrics, span);
    shape.offset = [
        clamp_to_i16(((glide_x - f32::from(x)) * metrics.cell_w).round() as i32),
        clamp_to_i16(((glide_y - f32::from(y)) * metrics.cell_h).round() as i32),
    ];
    push_cursor_decorations(
        instances,
        DecorationCell {
            grid_x: x,
            grid_y: y,
            color: to_u8_color(surface_output_rgb(fill, target_format_is_srgb)),
        },
        visual,
        shape,
    );
}

/// Like [`push_decoration_rect`], but also tags the instance `FLAG_CURSOR`
/// so it's identifiable as a cursor-shape overlay rather than a regular
/// text decoration (underline/strike/etc). The shader only checks
/// `FLAG_DECORATION` for this quad's vertex path, so the extra bit is inert
/// there — it exists for renderer-side introspection (tests).
pub(super) fn push_cursor_decoration_rect(
    instances: &mut Vec<CellInstance>,
    cell: DecorationCell,
    rect: DecorationRect,
) {
    instances.push(CellInstance {
        glyph_pos: [0, 0],
        glyph_size: [rect.width.max(1), rect.height.max(1)],
        bearing: [rect.x, rect.y],
        grid_pos: [cell.grid_x, cell.grid_y],
        color: cell.color,
        flags: CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR,
    });
}

pub(super) fn push_cell_decorations(
    instances: &mut Vec<CellInstance>,
    x: u16,
    y: u16,
    attrs: CellAttrs,
    color: [u8; 4],
    metrics: Metrics,
    span: u16,
) {
    let thickness = decoration_thickness(metrics);
    let width = decoration_width(metrics, span);
    let cell = DecorationCell {
        grid_x: x,
        grid_y: y,
        color,
    };

    if attrs.contains(CellAttrs::OVERLINE) {
        push_decoration_rect(instances, cell, DecorationRect::new(0, 0, width, thickness));
    }
    if attrs.contains(CellAttrs::STRIKETHROUGH) {
        let strike_y = clamp_decoration_y(metrics.ascent * 0.55, thickness, metrics);
        push_decoration_rect(
            instances,
            cell,
            DecorationRect::new(0, strike_y, width, thickness),
        );
    }

    if attrs.contains(CellAttrs::DOUBLE_UNDERLINE) {
        let first_y = underline_y(metrics, thickness, -1.0);
        let second_y = underline_y(metrics, thickness, thickness as f32 + 1.0);
        push_decoration_rect(
            instances,
            cell,
            DecorationRect::new(0, first_y, width, thickness),
        );
        push_decoration_rect(
            instances,
            cell,
            DecorationRect::new(0, second_y, width, thickness),
        );
    } else if attrs.contains(CellAttrs::CURLY_UNDERLINE) {
        let base_y = underline_y(metrics, thickness, 0.0);
        push_segmented_decoration(instances, cell, width, thickness, base_y, CurlPattern);
    } else if attrs.contains(CellAttrs::DOTTED_UNDERLINE) {
        let base_y = underline_y(metrics, thickness, 0.0);
        push_segmented_decoration(instances, cell, width, thickness, base_y, DotPattern);
    } else if attrs.contains(CellAttrs::DASHED_UNDERLINE) {
        let base_y = underline_y(metrics, thickness, 0.0);
        push_segmented_decoration(instances, cell, width, thickness, base_y, DashPattern);
    } else if attrs.contains(CellAttrs::UNDERLINE) {
        let base_y = underline_y(metrics, thickness, 0.0);
        push_decoration_rect(
            instances,
            cell,
            DecorationRect::new(0, base_y, width, thickness),
        );
    }
}

/// Whether `cell` at `(x, y)` falls under the snapshot's current Cmd+hover
/// target (see [`HoverLink`]).
pub(super) fn is_hover_link_cell(snap: &FrameSnapshot, cell: &Cell, x: u16, y: u16) -> bool {
    match snap.hover_link {
        Some(HoverLink::Registry(id)) => cell.hyperlink.is_some_and(|link| link.get() == id),
        Some(HoverLink::Range {
            y_start,
            x_start,
            y_end,
            x_end,
        }) => (y_start, x_start) <= (y, x) && (y, x) <= (y_end, x_end),
        None => false,
    }
}

/// Cmd+hover underline for an OSC 8 hyperlink or auto-detected URL — an
/// extra decoration-pass rect independent of the cell's own UNDERLINE/
/// CURLY_UNDERLINE/etc attrs (both can coexist), using the same plain
/// underline geometry and the cell's own (possibly selection/search-
/// recolored) foreground.
pub(super) fn push_hover_link_underline(
    instances: &mut Vec<CellInstance>,
    x: u16,
    y: u16,
    color: [u8; 4],
    metrics: Metrics,
    span: u16,
) {
    let thickness = decoration_thickness(metrics);
    let width = decoration_width(metrics, span);
    let base_y = underline_y(metrics, thickness, 0.0);
    push_decoration_rect(
        instances,
        DecorationCell {
            grid_x: x,
            grid_y: y,
            color,
        },
        DecorationRect::new(0, base_y, width, thickness),
    );
}

/// Pixel width of a decoration rect spanning `span` grid columns (2 for a
/// wide lead, else 1), so underline/strike/cursor overlays cover a wide
/// glyph's full footprint instead of its left half.
pub(super) fn decoration_width(metrics: Metrics, span: u16) -> u16 {
    (metrics.cell_w * span.max(1) as f32).round().max(1.0) as u16
}

pub(super) fn decoration_thickness(metrics: Metrics) -> u16 {
    metrics
        .underline_thickness
        .round()
        .max(1.0)
        .min(metrics.cell_h.max(1.0)) as u16
}

pub(super) fn underline_y(metrics: Metrics, thickness: u16, offset: f32) -> i16 {
    let center = metrics.ascent - metrics.underline_position + offset;
    clamp_decoration_y(center - thickness as f32 / 2.0, thickness, metrics)
}

pub(super) fn clamp_decoration_y(y: f32, thickness: u16, metrics: Metrics) -> i16 {
    let max_y = (metrics.cell_h - thickness as f32).max(0.0);
    y.round().clamp(0.0, max_y) as i16
}

pub(super) trait SegmentPattern {
    fn segment(
        &self,
        index: u16,
        x: u16,
        width: u16,
        thickness: u16,
        base_y: i16,
    ) -> ([i16; 2], [u16; 2]);
    fn advance(&self, thickness: u16) -> u16;
}

pub(super) struct DotPattern;
pub(super) struct DashPattern;
pub(super) struct CurlPattern;

#[derive(Clone, Copy)]
pub(super) struct DecorationCell {
    pub(super) grid_x: u16,
    pub(super) grid_y: u16,
    pub(super) color: [u8; 4],
}

#[derive(Clone, Copy)]
pub(super) struct DecorationRect {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

impl DecorationRect {
    pub(super) const fn new(x: i16, y: i16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

impl SegmentPattern for DotPattern {
    fn segment(
        &self,
        _index: u16,
        x: u16,
        width: u16,
        thickness: u16,
        base_y: i16,
    ) -> ([i16; 2], [u16; 2]) {
        ([x as i16, base_y], [width.min(thickness), thickness])
    }

    fn advance(&self, thickness: u16) -> u16 {
        thickness.saturating_mul(2).max(2)
    }
}

impl SegmentPattern for DashPattern {
    fn segment(
        &self,
        _index: u16,
        x: u16,
        width: u16,
        thickness: u16,
        base_y: i16,
    ) -> ([i16; 2], [u16; 2]) {
        let dash_width = width.min(thickness.saturating_mul(4).max(4));
        ([x as i16, base_y], [dash_width, thickness])
    }

    fn advance(&self, thickness: u16) -> u16 {
        thickness.saturating_mul(6).max(6)
    }
}

impl SegmentPattern for CurlPattern {
    fn segment(
        &self,
        index: u16,
        x: u16,
        width: u16,
        thickness: u16,
        base_y: i16,
    ) -> ([i16; 2], [u16; 2]) {
        let y_offset = if index.is_multiple_of(2) {
            0
        } else {
            thickness as i16
        };
        (
            [x as i16, base_y.saturating_sub(y_offset)],
            [width.min(thickness.saturating_mul(2).max(2)), thickness],
        )
    }

    fn advance(&self, thickness: u16) -> u16 {
        thickness.saturating_mul(2).max(2)
    }
}

pub(super) fn push_segmented_decoration<P: SegmentPattern>(
    instances: &mut Vec<CellInstance>,
    cell: DecorationCell,
    width: u16,
    thickness: u16,
    base_y: i16,
    pattern: P,
) {
    let advance = pattern.advance(thickness);
    let mut index = 0;
    let mut x = 0;
    while x < width {
        let remaining = width - x;
        let (bearing, size) = pattern.segment(index, x, remaining, thickness, base_y);
        push_decoration_rect(
            instances,
            cell,
            DecorationRect::new(bearing[0], bearing[1], size[0], size[1]),
        );
        index += 1;
        x = x.saturating_add(advance);
    }
}

pub(super) fn push_decoration_rect(
    instances: &mut Vec<CellInstance>,
    cell: DecorationCell,
    rect: DecorationRect,
) {
    instances.push(CellInstance {
        glyph_pos: [0, 0],
        glyph_size: [rect.width.max(1), rect.height.max(1)],
        bearing: [rect.x, rect.y],
        grid_pos: [cell.grid_x, cell.grid_y],
        color: cell.color,
        flags: CellInstance::FLAG_DECORATION,
    });
}
