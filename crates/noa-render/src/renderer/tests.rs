//! Split out of the former monolithic `renderer.rs` — unit tests.

use super::*;
use noa_core::{Color, GridSize, Rgb};
use noa_font::{FontConfig, ShapeCell, StyleKey};
use noa_grid::{Cell, Cursor, HyperlinkId, SearchMatch, SelectionPoint, Terminal};
use noa_vt::Stream;

use crate::segment::CellRenderInfo;

mod atlas;
mod cache;
mod cell;
mod color;
mod cursor;
mod overlay;
mod shape;

fn skip_font() -> Option<FontGrid> {
    match FontGrid::new(14.0, FontConfig::default()) {
        Ok(font) => Some(font),
        Err(err) => {
            eprintln!("skipping: no system monospace font available: {err}");
            None
        }
    }
}

/// Acquire a real device+queue, or `None` when no adapter exists (skip).
/// Mirrors `noa-render/tests/pipeline.rs`'s headless-GPU skip pattern.
fn device_queue() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("noa-renderer-test-device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .ok()?;
    Some((device, queue))
}

fn metrics(ascent: f32) -> Metrics {
    Metrics {
        cell_w: 10.0,
        cell_h: 24.0,
        ascent,
        descent: 6.0,
        line_gap: 0.0,
        underline_position: 0.0,
        underline_thickness: 1.0,
    }
}

fn font_with_rasterized_m() -> Option<FontGrid> {
    let mut font = match FontGrid::new(14.0, FontConfig::default()) {
        Ok(font) => font,
        Err(err) => {
            eprintln!("skipping: no system monospace font available: {err}");
            return None;
        }
    };
    if font.get_or_raster('M').atlas_size == [0, 0] {
        eprintln!("skipping: installed monospace font did not rasterize 'M'");
        return None;
    }
    Some(font)
}

fn rgb_from_instance(instance: &CellInstance) -> Rgb {
    Rgb::new(instance.color[0], instance.color[1], instance.color[2])
}

fn one_cell_terminal_with_cursor_style(style: CursorStyle) -> Terminal {
    let mut terminal = Terminal::new(GridSize::new(1, 1));
    terminal.primary.cursor.x = 0;
    terminal.primary.cursor.y = 0;
    terminal.primary.cursor.style = style;
    terminal.primary.grid[0].cells[0].ch = 'M';
    terminal.primary.grid[0].cells[0].fg = Color::Rgb(Rgb::new(240, 10, 20));
    terminal.primary.grid[0].cells[0].bg = Color::Rgb(Rgb::new(2, 3, 4));
    terminal.primary.grid[0].mark_occupied(1);
    terminal
}

fn baseline_snapshot(chars: [char; 3]) -> FrameSnapshot {
    let rows: Vec<_> = chars
        .into_iter()
        .map(|ch| {
            Row::from_cells(
                vec![Cell {
                    ch,
                    ..Cell::default()
                }],
                false,
                false,
            )
        })
        .collect();
    FrameSnapshot {
        scroll_shift: 0,
        rows: rows.into(),
        row_dirty: vec![false, false, false],
        cursor: Cursor::default(),
        copy_cursor: None,
        colors: TerminalColors::default(),
        selection: None,
        search: SearchState::default(),
        row_base: 0,
        abs_row_base: 0,
        viewport_offset: 0,
        active_is_alt: false,
        cols: 1,
        rows_n: 3,
        focused: true,
        cursor_blink_visible: true,
        cursor_glide: None,
        hover_link: None,
        search_prompt: None,
        search_prompt_caret_tail: 0,
        zoom_badge: None,
        command_palette: None,
        confirm_dialog: None,
        preedit: None,
        image_placements: Vec::new(),
        images: Vec::new(),
        record_rows: None,
    }
}

/// A backdrop rect entirely outside the target resolves to a transparent
/// base with no fill; the zoom underlay must replay exactly that (clear the
/// rect transparent, no background fill), not fill the whole rect opaque.
#[test]
fn zoom_underlay_follows_a_backdrop_outside_the_target() {
    let viewport = PixelSize { w: 240, h: 64 };
    let clip = PaneRect::new(60, 0, 180, 64);
    let base = FrameBase::resolve(Some(PaneRect::new(240, 0, 40, 64)), viewport);
    assert_eq!(base, FrameBase::Transparent);
    assert!(base.clears_transparent());
    assert_eq!(base.backdrop(), None);
    assert_eq!(
        base.underlay_steps(clip),
        UnderlaySteps {
            clear_transparent: true,
            fill: None,
            image_scissor: Some(clip),
        }
    );
}

#[test]
fn zoom_underlay_follows_the_frame_base() {
    let viewport = PixelSize { w: 240, h: 64 };
    let clip = PaneRect::new(60, 0, 180, 64);

    let opaque = FrameBase::resolve(None, viewport);
    assert_eq!(opaque, FrameBase::Opaque);
    assert!(!opaque.clears_transparent());
    assert_eq!(
        opaque.underlay_steps(clip),
        UnderlaySteps {
            clear_transparent: false,
            fill: None,
            image_scissor: Some(clip),
        }
    );

    // Clipped to the target, then the underlay fills only its share of it.
    let base = FrameBase::resolve(Some(PaneRect::new(0, 0, 100, 200)), viewport);
    let backdrop = PaneRect::new(0, 0, 100, 64);
    assert_eq!(base, FrameBase::Backdrop(backdrop));
    assert!(base.clears_transparent());
    assert_eq!(base.backdrop(), Some(backdrop));
    let inside = PaneRect::new(60, 0, 40, 64);
    assert_eq!(
        base.underlay_steps(clip),
        UnderlaySteps {
            clear_transparent: true,
            fill: Some(inside),
            image_scissor: Some(inside),
        }
    );
    // A rect outside the backdrop is only cleared transparent.
    assert_eq!(
        base.underlay_steps(PaneRect::new(150, 0, 90, 64)),
        UnderlaySteps {
            clear_transparent: true,
            fill: None,
            image_scissor: None,
        }
    );
}
