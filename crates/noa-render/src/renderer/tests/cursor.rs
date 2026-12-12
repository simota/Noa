use super::*;
use crate::theme::{CursorAppearance, blend};
use noa_core::{MetricModifier, TerminalColor, UnfocusedCursorStyle};

#[test]
fn bar_and_underline_cursors_do_not_fill_or_recolor_the_cell() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };

    for style in [CursorStyle::SteadyBar, CursorStyle::SteadyUnderline] {
        let mut terminal = one_cell_terminal_with_cursor_style(style);
        let snap = FrameSnapshot::from_terminal(&mut terminal);

        let mut instances = Vec::new();
        rebuild_cell_instances(&mut instances, &snap, &mut font, &Theme::new(), false);

        assert!(
            instances
                .iter()
                .all(|i| i.flags != CellInstance::FLAG_CURSOR),
            "{style:?}: must not emit an opaque block-fill background quad"
        );

        let glyph_instance = instances
            .iter()
            .find(|i| i.flags & CellInstance::FLAG_GLYPH != 0)
            .expect("cell glyph must still be drawn");
        assert_eq!(
            glyph_instance.color,
            [240, 10, 20, 255],
            "{style:?}: glyph keeps the cell's own foreground, not inverted to the background"
        );

        let cursor_decorations: Vec<_> = instances
            .iter()
            .filter(|i| i.flags == (CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR))
            .collect();
        assert_eq!(
            cursor_decorations.len(),
            1,
            "{style:?}: exactly one cursor-shape decoration rect"
        );
        assert_eq!(cursor_decorations[0].grid_pos, [0, 0]);
    }
}

#[test]
fn block_cursor_on_wide_lead_also_fills_the_spacer_cell() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };

    let mut terminal = Terminal::new(GridSize::new(3, 1));
    terminal.primary.cursor.x = 0;
    terminal.primary.cursor.y = 0;
    terminal.primary.grid[0].cells[0].ch = 'あ';
    terminal.primary.grid[0].cells[0].attrs = CellAttrs::WIDE;
    terminal.primary.grid[0].cells[1].attrs = CellAttrs::WIDE_SPACER;
    let snap = FrameSnapshot::from_terminal(&mut terminal);

    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, &snap, &mut font, &Theme::new(), false);

    let cursor_fills: Vec<_> = instances
        .iter()
        .filter(|i| i.flags == CellInstance::FLAG_CURSOR && i.glyph_size == [0, 0])
        .map(|i| i.grid_pos)
        .collect();
    assert!(
        cursor_fills.contains(&[0, 0]) && cursor_fills.contains(&[1, 0]),
        "block fill must cover both the wide lead and its spacer, got {cursor_fills:?}"
    );
}

#[test]
fn unfocused_pane_draws_a_hollow_outline_not_a_block_fill() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };

    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let mut snap = FrameSnapshot::from_terminal(&mut terminal);
    snap.focused = false;

    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, &snap, &mut font, &Theme::new(), false);

    assert!(
        instances
            .iter()
            .all(|i| i.flags != CellInstance::FLAG_CURSOR),
        "an unfocused pane must not emit a block-fill background quad, even for a block style"
    );
    let outline_rects: Vec<_> = instances
        .iter()
        .filter(|i| i.flags == (CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR))
        .collect();
    assert_eq!(
        outline_rects.len(),
        4,
        "an unfocused pane's cursor is a 4-sided hollow outline"
    );

    let glyph_instance = instances
        .iter()
        .find(|i| i.flags & CellInstance::FLAG_GLYPH != 0)
        .expect("cell glyph must still be drawn");
    assert_eq!(
        glyph_instance.color,
        [240, 10, 20, 255],
        "glyph keeps its own foreground when unfocused"
    );
}

#[test]
fn copy_cursor_is_steady_hollow_and_suppresses_the_shell_cursor() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };

    let mut terminal = Terminal::new(GridSize::new(2, 1));
    terminal.primary.grid[0].cells[0].ch = 'M';
    terminal.primary.grid[0].cells[1].ch = 'M';
    terminal.primary.cursor.x = 0;
    let mut snap = FrameSnapshot::from_terminal(&mut terminal);
    snap.copy_cursor = Some(SelectionPoint::new(1, 0));
    snap.cursor_blink_visible = false;

    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, &snap, &mut font, &Theme::new(), false);

    let cursor_instances: Vec<_> = instances
        .iter()
        .filter(|instance| instance.flags & CellInstance::FLAG_CURSOR != 0)
        .collect();
    assert_eq!(cursor_instances.len(), 4);
    assert!(cursor_instances.iter().all(|instance| {
        instance.grid_pos == [1, 0]
            && instance.flags == (CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR)
    }));
}

#[test]
fn offscreen_copy_cursor_still_suppresses_the_shell_cursor() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let mut snap = FrameSnapshot::from_terminal(&mut terminal);
    snap.copy_cursor = Some(SelectionPoint::new(0, snap.row_base + 1));

    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, &snap, &mut font, &Theme::new(), false);

    assert!(
        instances
            .iter()
            .all(|instance| instance.flags & CellInstance::FLAG_CURSOR == 0),
        "copy-mode presence hides the shell cursor even when its own cursor is outside the viewport"
    );
}

#[test]
fn focused_blinking_cursor_in_off_phase_emits_no_cursor_instances() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };

    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::BlinkingBlock);
    let mut snap = FrameSnapshot::from_terminal(&mut terminal);
    snap.cursor_blink_visible = false;

    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, &snap, &mut font, &Theme::new(), false);

    assert!(
        instances
            .iter()
            .all(|i| i.flags & CellInstance::FLAG_CURSOR == 0),
        "a blinking cursor's off phase draws no block quad, decoration, or cursor-flagged glyph"
    );
    let glyph_instance = instances
        .iter()
        .find(|i| i.flags & CellInstance::FLAG_GLYPH != 0)
        .expect("cell glyph must still be drawn");
    assert_eq!(
        glyph_instance.color,
        [240, 10, 20, 255],
        "off-phase glyph keeps its own foreground, unaffected by the hidden cursor"
    );
}

#[test]
fn cursor_visual_resolves_per_style_focus_and_blink_phase() {
    let mut snap = baseline_snapshot(['a', 'b', 'c']);
    snap.cursor.style = CursorStyle::BlinkingBlock;

    assert_eq!(
        cursor_visual_for(&snap, &Theme::new()),
        CursorVisual::Block,
        "focused + blink-visible block style fills the cell"
    );

    snap.cursor_blink_visible = false;
    assert_eq!(
        cursor_visual_for(&snap, &Theme::new()),
        CursorVisual::None,
        "a focused blinking cursor's off phase draws nothing"
    );

    snap.cursor.style = CursorStyle::SteadyBar;
    assert_eq!(
        cursor_visual_for(&snap, &Theme::new()),
        CursorVisual::Bar,
        "a steady style ignores blink phase entirely"
    );

    snap.cursor.style = CursorStyle::SteadyUnderline;
    assert_eq!(
        cursor_visual_for(&snap, &Theme::new()),
        CursorVisual::Underline
    );

    snap.focused = false;
    assert_eq!(
        cursor_visual_for(&snap, &Theme::new()),
        CursorVisual::Hollow,
        "an unfocused pane always shows the hollow outline, ignoring style and blink phase"
    );

    snap.cursor.visible = false;
    assert_eq!(
        cursor_visual_for(&snap, &Theme::new()),
        CursorVisual::None,
        "a DECTCEM-hidden cursor never renders, focused or not"
    );
}

#[test]
fn cursor_bar_decoration_is_a_full_height_left_edge_rect() {
    let mut instances = Vec::new();
    push_cursor_decorations(
        &mut instances,
        DecorationCell {
            grid_x: 2,
            grid_y: 5,
            color: [9, 8, 7, 255],
        },
        CursorVisual::Bar,
        CursorShapeMetrics::new(&Theme::new(), metrics(18.0), 1),
    );

    assert_eq!(instances.len(), 1);
    let bar = instances[0];
    assert_eq!(bar.grid_pos, [2, 5]);
    assert_eq!(
        bar.bearing,
        [0, 0],
        "bar sits flush against the cell's left edge"
    );
    assert_eq!(
        bar.glyph_size,
        [1, 24],
        "bar width tracks decoration thickness, full cell height"
    );
    assert_eq!(bar.color, [9, 8, 7, 255]);
    assert_eq!(
        bar.flags,
        CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR
    );
}

#[test]
fn cursor_underline_decoration_reuses_the_text_underline_geometry() {
    let mut instances = Vec::new();
    let m = metrics(18.0);
    push_cursor_decorations(
        &mut instances,
        DecorationCell {
            grid_x: 0,
            grid_y: 0,
            color: [1, 2, 3, 255],
        },
        CursorVisual::Underline,
        CursorShapeMetrics::new(&Theme::new(), m, 1),
    );

    assert_eq!(instances.len(), 1);
    let strip = instances[0];
    assert_eq!(
        strip.glyph_size,
        [10, 1],
        "underline spans the full cell width at decoration thickness"
    );
    assert_eq!(
        strip.bearing[1],
        underline_y(m, decoration_thickness(m), 0.0),
        "y matches the same baseline offset the UNDERLINE attribute decoration uses"
    );
    assert_eq!(
        strip.flags,
        CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR
    );
}

#[test]
fn cursor_hollow_decoration_emits_four_edge_rects() {
    let mut instances = Vec::new();
    push_cursor_decorations(
        &mut instances,
        DecorationCell {
            grid_x: 3,
            grid_y: 1,
            color: [4, 5, 6, 255],
        },
        CursorVisual::Hollow,
        CursorShapeMetrics::new(&Theme::new(), metrics(18.0), 1),
    );

    assert_eq!(
        instances.len(),
        4,
        "hollow outline is exactly top/bottom/left/right"
    );
    assert!(instances.iter().all(|i| {
        i.grid_pos == [3, 1]
            && i.color == [4, 5, 6, 255]
            && i.flags == (CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR)
    }));

    assert_eq!(instances[0].bearing, [0, 0], "top edge");
    assert_eq!(instances[0].glyph_size, [10, 1]);
    assert_eq!(instances[1].bearing, [0, 23], "bottom edge");
    assert_eq!(instances[1].glyph_size, [10, 1]);
    assert_eq!(instances[2].bearing, [0, 0], "left edge");
    assert_eq!(instances[2].glyph_size, [1, 24]);
    assert_eq!(instances[3].bearing, [9, 0], "right edge");
    assert_eq!(instances[3].glyph_size, [1, 24]);
}

fn theme_with(appearance: CursorAppearance) -> Theme {
    Theme {
        cursor_appearance: appearance,
        ..Theme::new()
    }
}

fn block_cursor_parts(snap: &FrameSnapshot, theme: &Theme) -> Option<(Rgb, Rgb)> {
    let mut font = font_with_rasterized_m()?;
    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, snap, &mut font, theme, false);
    let fill = instances
        .iter()
        .find(|i| i.flags == CellInstance::FLAG_CURSOR)
        .map(rgb_from_instance)
        .expect("block cursor fill quad");
    let glyph = instances
        .iter()
        .find(|i| i.flags & CellInstance::FLAG_GLYPH != 0)
        .map(rgb_from_instance)
        .expect("glyph under the cursor");
    Some((fill, glyph))
}

const CELL_FG: Rgb = Rgb::new(240, 10, 20);
const CELL_BG: Rgb = Rgb::new(2, 3, 4);

#[test]
fn unset_cursor_keys_keep_the_text_colored_fill_and_background_ink() {
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let snap = FrameSnapshot::from_terminal(&mut terminal);
    let Some(parts) = block_cursor_parts(&snap, &Theme::new()) else {
        return;
    };
    assert_eq!(parts, (CELL_FG, CELL_BG));
}

#[test]
fn cursor_color_and_cursor_text_recolor_a_block_cursor() {
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let snap = FrameSnapshot::from_terminal(&mut terminal);
    let theme = theme_with(CursorAppearance {
        color: Some(TerminalColor::Rgb(Rgb::new(0, 200, 0))),
        text: Some(TerminalColor::Rgb(Rgb::new(9, 9, 9))),
        ..CursorAppearance::default()
    });
    let Some(parts) = block_cursor_parts(&snap, &theme) else {
        return;
    };
    assert_eq!(parts, (Rgb::new(0, 200, 0), Rgb::new(9, 9, 9)));
}

#[test]
fn cell_keywords_take_the_colors_of_the_cell_under_the_cursor() {
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let snap = FrameSnapshot::from_terminal(&mut terminal);
    let theme = theme_with(CursorAppearance {
        color: Some(TerminalColor::CellBackground),
        text: Some(TerminalColor::CellForeground),
        ..CursorAppearance::default()
    });
    let Some(parts) = block_cursor_parts(&snap, &theme) else {
        return;
    };
    assert_eq!(parts, (CELL_BG, CELL_FG));
}

#[test]
fn cell_keywords_follow_an_inverse_cell() {
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    terminal.primary.grid[0].cells[0].attrs = CellAttrs::INVERSE;
    let snap = FrameSnapshot::from_terminal(&mut terminal);
    let theme = theme_with(CursorAppearance {
        color: Some(TerminalColor::CellForeground),
        ..CursorAppearance::default()
    });
    let Some((fill, _)) = block_cursor_parts(&snap, &theme) else {
        return;
    };
    assert_eq!(fill, CELL_BG);
}

#[test]
fn osc_12_wins_over_cursor_color() {
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let mut snap = FrameSnapshot::from_terminal(&mut terminal);
    snap.colors.set_cursor(Rgb::new(50, 60, 70));
    let theme = theme_with(CursorAppearance {
        color: Some(TerminalColor::Rgb(Rgb::new(0, 200, 0))),
        ..CursorAppearance::default()
    });
    let Some((fill, _)) = block_cursor_parts(&snap, &theme) else {
        return;
    };
    assert_eq!(fill, Rgb::new(50, 60, 70));
}

#[test]
fn cursor_opacity_fades_a_focused_cursor_toward_the_cell() {
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let snap = FrameSnapshot::from_terminal(&mut terminal);
    let theme = theme_with(CursorAppearance {
        color: Some(TerminalColor::Rgb(Rgb::new(200, 200, 200))),
        text: Some(TerminalColor::Rgb(Rgb::new(0, 0, 0))),
        opacity: 0.5,
        ..CursorAppearance::default()
    });
    let Some(parts) = block_cursor_parts(&snap, &theme) else {
        return;
    };
    assert_eq!(
        parts,
        (
            blend(CELL_BG, Rgb::new(200, 200, 200), 0.5),
            blend(CELL_FG, Rgb::new(0, 0, 0), 0.5)
        )
    );
}

#[test]
fn an_unfocused_cursor_ignores_opacity_and_takes_the_unfocused_color() {
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let mut snap = FrameSnapshot::from_terminal(&mut terminal);
    snap.focused = false;
    snap.colors.set_cursor(Rgb::new(50, 60, 70));
    let theme = theme_with(CursorAppearance {
        color: Some(TerminalColor::Rgb(Rgb::new(0, 200, 0))),
        unfocused_style: UnfocusedCursorStyle::Block,
        unfocused_color: Some(TerminalColor::Rgb(Rgb::new(100, 100, 100))),
        opacity: 0.2,
        ..CursorAppearance::default()
    });
    let Some((fill, _)) = block_cursor_parts(&snap, &theme) else {
        return;
    };
    assert_eq!(fill, Rgb::new(100, 100, 100));
}

#[test]
fn cursor_style_unfocused_picks_the_unfocused_shape() {
    let mut snap = baseline_snapshot(['a', 'b', 'c']);
    snap.cursor.style = CursorStyle::SteadyBar;
    snap.focused = false;
    for (style, visual) in [
        (UnfocusedCursorStyle::BlockHollow, CursorVisual::Hollow),
        (UnfocusedCursorStyle::Block, CursorVisual::Block),
        (UnfocusedCursorStyle::Bar, CursorVisual::Bar),
        (UnfocusedCursorStyle::Underline, CursorVisual::Underline),
        (UnfocusedCursorStyle::Hidden, CursorVisual::None),
    ] {
        let theme = theme_with(CursorAppearance {
            unfocused_style: style,
            ..CursorAppearance::default()
        });
        assert_eq!(cursor_visual_for(&snap, &theme), visual, "{style:?}");
    }
}

#[test]
fn adjust_cursor_thickness_widens_bar_underline_and_hollow_strokes() {
    let theme = theme_with(CursorAppearance {
        thickness: Some(MetricModifier::Absolute(2)),
        ..CursorAppearance::default()
    });
    let shape = CursorShapeMetrics::new(&theme, metrics(18.0), 1);
    assert_eq!(shape.thickness, 3);

    let theme = theme_with(CursorAppearance {
        thickness: Some(MetricModifier::Absolute(-5)),
        ..CursorAppearance::default()
    });
    assert_eq!(
        CursorShapeMetrics::new(&theme, metrics(18.0), 1).thickness,
        1,
        "never thinner than one pixel"
    );

    let theme = theme_with(CursorAppearance {
        thickness: Some(MetricModifier::Absolute(100)),
        ..CursorAppearance::default()
    });
    assert_eq!(
        CursorShapeMetrics::new(&theme, metrics(18.0), 1).thickness,
        10,
        "never wider than the cell"
    );
}

#[test]
fn adjust_cursor_height_centers_a_shorter_bar_in_the_cell() {
    let theme = theme_with(CursorAppearance {
        height: Some(MetricModifier::Percent(-50.0)),
        ..CursorAppearance::default()
    });
    let mut instances = Vec::new();
    push_cursor_decorations(
        &mut instances,
        DecorationCell {
            grid_x: 0,
            grid_y: 0,
            color: [1, 1, 1, 255],
        },
        CursorVisual::Bar,
        CursorShapeMetrics::new(&theme, metrics(18.0), 1),
    );
    assert_eq!(instances[0].bearing, [0, 6]);
    assert_eq!(instances[0].glyph_size, [1, 12]);

    let theme = theme_with(CursorAppearance {
        height: Some(MetricModifier::Absolute(40)),
        ..CursorAppearance::default()
    });
    let shape = CursorShapeMetrics::new(&theme, metrics(18.0), 1);
    assert_eq!((shape.top, shape.height), (0, 24), "clamped to the cell");
}

#[test]
fn a_shorter_block_cursor_draws_a_band_under_the_glyph() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };
    let mut terminal = one_cell_terminal_with_cursor_style(CursorStyle::SteadyBlock);
    let snap = FrameSnapshot::from_terminal(&mut terminal);
    let theme = theme_with(CursorAppearance {
        height: Some(MetricModifier::Percent(-50.0)),
        ..CursorAppearance::default()
    });
    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, &snap, &mut font, &theme, false);

    let cell_h = font.metrics().cell_h.round() as u16;
    let first_glyph = instances
        .iter()
        .position(|i| i.flags & CellInstance::FLAG_GLYPH != 0)
        .expect("glyph");
    let band = instances
        .iter()
        .position(|i| i.flags == (CellInstance::FLAG_DECORATION | CellInstance::FLAG_CURSOR))
        .expect("cursor band");
    assert!(band < first_glyph, "the band is drawn before the glyph");
    assert_eq!(
        rgb_from_instance(&instances[first_glyph]),
        CELL_FG,
        "the glyph keeps its own color: it reaches outside the band"
    );
    assert_eq!(
        instances[band].glyph_size[1],
        (cell_h as f32 * 0.5).round() as u16
    );
    assert_eq!(rgb_from_instance(&instances[band]), CELL_FG);
    assert!(
        instances
            .iter()
            .any(|i| i.flags == 0 && rgb_from_instance(i) == CELL_BG),
        "the cell keeps its own background around the band"
    );
    assert!(
        instances
            .iter()
            .all(|i| i.flags != CellInstance::FLAG_CURSOR)
    );
}

#[test]
fn a_gliding_cursor_is_drawn_at_the_glide_position_not_in_its_cell() {
    let Some(mut font) = font_with_rasterized_m() else {
        return;
    };
    let mut terminal = Terminal::new(GridSize::new(3, 1));
    terminal.primary.cursor.x = 2;
    terminal.primary.cursor.style = CursorStyle::SteadyBlock;
    let mut snap = FrameSnapshot::from_terminal(&mut terminal);
    snap.cursor_glide = Some((0.5, 0.0));
    let mut instances = Vec::new();
    rebuild_cell_instances(&mut instances, &snap, &mut font, &Theme::new(), false);

    let cursor: Vec<_> = instances
        .iter()
        .filter(|i| i.flags & CellInstance::FLAG_CURSOR != 0)
        .collect();
    assert_eq!(
        cursor.len(),
        4,
        "a gliding block is its outline, so the text it passes stays readable; no cell fill"
    );
    let cell_w = font.metrics().cell_w;
    assert!(cursor.iter().all(|i| i.grid_pos == [2, 0]));
    assert_eq!(
        cursor[0].bearing,
        [(-1.5 * cell_w).round() as i16, 0],
        "offset back toward the glide position"
    );
}
