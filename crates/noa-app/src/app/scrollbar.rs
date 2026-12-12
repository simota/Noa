//! A pane's scrollbar: where its thumb sits and which scrollback offset a
//! thumb position stands for. The compositor and the pointer both read it,
//! so a press lands on the thumb drawn under it.

use winit::dpi::PhysicalPosition;

use crate::split_tree::{PaneId, Point, Rect};

/// Logical width of the strip along a pane's right edge that reveals the
/// scrollbar under the pointer and takes a press as a scrollbar press.
const STRIP_WIDTH: f32 = 14.0;
const THUMB_WIDTH: f32 = 6.0;
const THUMB_WIDTH_EMPHASIZED: f32 = 8.0;
/// Gap between the thumb and the pane's right, top and bottom edges.
const INSET: f32 = 3.0;
const MIN_THUMB_HEIGHT: f32 = 24.0;

/// The scrollback a scrollbar is drawn from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScrollState {
    /// Rows scrolled back from the bottom.
    pub(super) offset: usize,
    /// Rows of scrollback above the viewport.
    pub(super) scrollback: usize,
    pub(super) viewport_rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Emphasis {
    /// Shown because the pane is scrolled back.
    Resting,
    /// The pointer is over the strip.
    Hovered,
    /// The thumb is being dragged.
    Dragged,
}

impl Emphasis {
    pub(super) fn thumb_opacity(self) -> f32 {
        match self {
            Self::Resting => 0.38,
            Self::Hovered => 0.58,
            Self::Dragged => 0.74,
        }
    }

    /// The faint pill behind the thumb's travel; none at rest.
    pub(super) fn track_opacity(self) -> Option<f32> {
        match self {
            Self::Resting => None,
            Self::Hovered | Self::Dragged => Some(0.10),
        }
    }
}

/// The thumb's tint and its least opacity on `ground` (the terminal
/// background it is laid over): the resting thumb is the only cue that the
/// pane is scrolled back, so it must reach the non-text floor (3:1) there.
/// The tint is first held at 3:1 itself, then the least opacity at or above
/// [`Emphasis::Resting`]'s whose wash reaches the floor is found.
pub(super) fn thumb_ink(tint: noa_core::Rgb, ground: noa_core::Rgb) -> (noa_core::Rgb, f32) {
    let floor = crate::chrome::MARK_MIN_CONTRAST;
    let tint = noa_render::ensure_minimum_contrast(tint, ground, floor);
    let resting = Emphasis::Resting.thumb_opacity();
    let opacity = (0..=20)
        .map(|step| resting + (1.0 - resting) * step as f32 / 20.0)
        .find(|&alpha| {
            noa_render::contrast_ratio(noa_render::blend(ground, tint, alpha), ground) >= floor
        })
        .unwrap_or(1.0);
    (tint, opacity)
}

/// A thumb held by the left button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Drag {
    pub(super) pane: PaneId,
    /// The pointer y the thumb was taken at, and the offset shown then: the
    /// drag moves the view by how far the pointer moved since, never by
    /// reading an offset back from the thumb's rounded position.
    anchor_y: f64,
    anchor_offset: usize,
}

/// A window's scrollbar pointer state: the pane whose strip the pointer is
/// over, and the thumb being dragged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Pointer {
    pub(super) hover: Option<PaneId>,
    pub(super) drag: Option<Drag>,
}

impl Pointer {
    /// End a drag and the hover it held; `true` if one was under way.
    pub(super) fn end_drag(&mut self) -> bool {
        let ended = self.drag.take().is_some();
        if ended {
            self.hover = None;
        }
        ended
    }

    /// Forget hover and drag; `true` if either was set.
    pub(super) fn clear(&mut self) -> bool {
        let was_set = self.hover.is_some() || self.drag.is_some();
        *self = Self::default();
        was_set
    }
}

/// The floats drawn over `pane`: every float when `pane` is a split pane,
/// the floats stacked above it when it is a float. `order` is back to front.
pub(super) fn covers_above(order: &[(PaneId, Rect)], pane: PaneId) -> Vec<Rect> {
    let above = order
        .iter()
        .position(|(id, _)| *id == pane)
        .map_or(0, |at| at + 1);
    order[above..].iter().map(|(_, rect)| *rect).collect()
}

/// Whether the scrollbar is drawn at all: the strip must be clear of every
/// float drawn over the pane.
pub(super) fn drawn(pane: Rect, scale: f32, covers: &[Rect]) -> bool {
    super::floating::scroll_thumb_shown(strip(pane, scale), covers)
}

/// Whether the pointer at `point` is on `pane`'s scrollbar.
pub(super) fn takes_pointer(pane: Rect, scale: f32, point: Point, covers: &[Rect]) -> bool {
    strip(pane, scale).contains(point) && drawn(pane, scale, covers)
}

/// The pointer y a held thumb follows for a motion to `position`, which may
/// lie above or left of the window.
pub(super) fn drag_pointer_y(position: PhysicalPosition<f64>) -> Option<f64> {
    position.y.is_finite().then_some(position.y)
}

fn px(logical: f32, scale: f32) -> u32 {
    (logical * scale).round().max(1.0) as u32
}

/// The strip along `pane`'s right edge the scrollbar answers to.
pub(super) fn strip(pane: Rect, scale: f32) -> Rect {
    let w = px(STRIP_WIDTH, scale).min(pane.w);
    Rect::new(pane.right() - w, pane.y, w, pane.h)
}

fn track_span(pane: Rect, scale: f32) -> Option<(u32, u32)> {
    let inset = px(INSET, scale);
    let h = pane.h.checked_sub(2 * inset).filter(|h| *h > 0)?;
    Some((pane.y + inset, h))
}

fn thumb_height(track_h: u32, state: ScrollState, scale: f32) -> u32 {
    let total = state.scrollback as f64 + f64::from(state.viewport_rows.max(1));
    let h = (f64::from(track_h) * f64::from(state.viewport_rows.max(1)) / total) as u32;
    h.clamp(px(MIN_THUMB_HEIGHT, scale).min(track_h), track_h)
}

fn column(pane: Rect, width: f32, scale: f32) -> (u32, u32) {
    let w = px(width, scale).max(2);
    (pane.right().saturating_sub(w + px(INSET, scale)), w)
}

/// The thumb's rect, or `None` when there is no scrollback to scroll.
pub(super) fn thumb(
    pane: Rect,
    state: ScrollState,
    scale: f32,
    emphasis: Emphasis,
) -> Option<Rect> {
    if state.scrollback == 0 {
        return None;
    }
    let (track_y, track_h) = track_span(pane, scale)?;
    let h = thumb_height(track_h, state, scale);
    let travel = track_h - h;
    let from_top = state.scrollback - state.offset.min(state.scrollback);
    let y =
        track_y + (f64::from(travel) * from_top as f64 / state.scrollback as f64).round() as u32;
    let width = match emphasis {
        Emphasis::Resting => THUMB_WIDTH,
        Emphasis::Hovered | Emphasis::Dragged => THUMB_WIDTH_EMPHASIZED,
    };
    let (x, w) = column(pane, width, scale);
    Some(Rect::new(x, y, w, h))
}

/// The pill the thumb travels along, drawn behind it while emphasized.
pub(super) fn track(pane: Rect, scale: f32) -> Option<Rect> {
    let (y, h) = track_span(pane, scale)?;
    let (x, w) = column(pane, THUMB_WIDTH_EMPHASIZED, scale);
    Some(Rect::new(x, y, w, h))
}

/// A left press at `point` on `pane_id`'s scrollbar: the drag it starts and
/// the offset to scroll to at once, if any. A press on the thumb takes it
/// where it was grabbed; one on the track centres the thumb under it.
pub(super) fn press(
    pane_id: PaneId,
    pane: Rect,
    state: ScrollState,
    scale: f32,
    point: Point,
    covers: &[Rect],
) -> Option<(Drag, Option<usize>)> {
    if !takes_pointer(pane, scale, point, covers) {
        return None;
    }
    let thumb = thumb(pane, state, scale, Emphasis::Hovered)?;
    let jump = (!(thumb.y..thumb.bottom()).contains(&point.y))
        .then(|| offset_for_pointer(pane, state, scale, point.y, thumb.h / 2));
    let drag = Drag {
        pane: pane_id,
        anchor_y: f64::from(point.y),
        anchor_offset: jump.unwrap_or(state.offset),
    };
    Some((drag, jump))
}

impl Drag {
    /// The offset the held thumb shows with the pointer at `pointer_y`.
    pub(super) fn offset_at(
        &self,
        pane: Rect,
        state: ScrollState,
        scale: f32,
        pointer_y: f64,
    ) -> usize {
        let Some((_, track_h)) = track_span(pane, scale) else {
            return state.offset;
        };
        let travel = track_h - thumb_height(track_h, state, scale);
        if travel == 0 || state.scrollback == 0 {
            return state.offset;
        }
        let rows_per_px = state.scrollback as f64 / f64::from(travel);
        let moved = (pointer_y - self.anchor_y) * rows_per_px;
        (self.anchor_offset as f64 - moved)
            .round()
            .clamp(0.0, state.scrollback as f64) as usize
    }
}

/// The scrollback offset that puts the thumb's top at `pointer_y - grab`,
/// clamped to the track.
pub(super) fn offset_for_pointer(
    pane: Rect,
    state: ScrollState,
    scale: f32,
    pointer_y: u32,
    grab: u32,
) -> usize {
    let Some((track_y, track_h)) = track_span(pane, scale) else {
        return state.offset;
    };
    let travel = track_h - thumb_height(track_h, state, scale);
    if travel == 0 || state.scrollback == 0 {
        return state.offset;
    }
    let top = f64::from(pointer_y) - f64::from(grab) - f64::from(track_y);
    let from_top = (top / f64::from(travel)).clamp(0.0, 1.0);
    ((1.0 - from_top) * state.scrollback as f64).round() as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    // SCR-1: the resting thumb (the only scrolled-back cue) reaches 3:1 on
    // the terminal background in every bundled theme, and hover/drag never
    // draw it fainter than rest.
    #[test]
    fn resting_thumb_clears_the_mark_floor_in_every_theme() {
        let rgb = |c: [f32; 4]| {
            noa_core::Rgb::new(
                (c[0] * 255.0).round() as u8,
                (c[1] * 255.0).round() as u8,
                (c[2] * 255.0).round() as u8,
            )
        };
        for (name, _) in noa_theme::THEMES {
            let theme = crate::theme::resolve_theme(Some(name));
            let muted = rgb(noa_render::OverlayStyle::from_theme(&theme).muted_fg());
            let ground = theme.default_bg;
            let (tint, least) = thumb_ink(muted, ground);
            for emphasis in [Emphasis::Resting, Emphasis::Hovered, Emphasis::Dragged] {
                let alpha = emphasis.thumb_opacity().max(least);
                let ratio =
                    noa_render::contrast_ratio(noa_render::blend(ground, tint, alpha), ground);
                assert!(
                    ratio >= crate::chrome::MARK_MIN_CONTRAST,
                    "{name} {emphasis:?}: {ratio}"
                );
            }
        }
    }

    const PANE: Rect = Rect::new(100, 50, 800, 606);
    const PANE_ID: PaneId = PaneId::new(3);

    fn state(offset: usize) -> ScrollState {
        ScrollState {
            offset,
            scrollback: 100,
            viewport_rows: 25,
        }
    }

    #[test]
    fn thumb_sits_at_the_bottom_live_and_at_the_top_fully_scrolled_back() {
        let live = thumb(PANE, state(0), 1.0, Emphasis::Resting).unwrap();
        let top = thumb(PANE, state(100), 1.0, Emphasis::Resting).unwrap();

        assert_eq!(top.y, PANE.y + 3);
        assert_eq!(live.bottom(), PANE.bottom() - 3);
        assert_eq!(live.right(), PANE.right() - 3);
        assert_eq!(live.h, 600 * 25 / 125);
    }

    #[test]
    fn no_scrollback_means_no_thumb_and_no_hit() {
        let empty = ScrollState {
            offset: 0,
            scrollback: 0,
            viewport_rows: 25,
        };
        assert_eq!(thumb(PANE, empty, 1.0, Emphasis::Hovered), None);
        assert_eq!(
            press(
                PANE_ID,
                PANE,
                empty,
                1.0,
                Point::new(PANE.right() - 2, 300),
                &[]
            ),
            None
        );
    }

    #[test]
    fn emphasis_widens_the_thumb_without_moving_it_vertically() {
        let resting = thumb(PANE, state(40), 2.0, Emphasis::Resting).unwrap();
        let hovered = thumb(PANE, state(40), 2.0, Emphasis::Hovered).unwrap();

        assert_eq!((resting.y, resting.h), (hovered.y, hovered.h));
        assert_eq!((resting.w, hovered.w), (12, 16));
        assert_eq!(resting.right(), hovered.right());
    }

    #[test]
    fn press_outside_the_strip_is_not_a_scrollbar_press() {
        let x = strip(PANE, 1.0).x - 1;
        assert_eq!(
            press(PANE_ID, PANE, state(0), 1.0, Point::new(x, 600), &[]),
            None
        );
    }

    #[test]
    fn a_press_on_the_track_centres_the_thumb_under_it() {
        let x = PANE.right() - 1;
        let (_, jump) = press(PANE_ID, PANE, state(0), 1.0, Point::new(x, 200), &[]).unwrap();
        let centred = thumb(PANE, state(jump.unwrap()), 1.0, Emphasis::Dragged).unwrap();

        assert!(centred.y.abs_diff(200 - centred.h / 2) <= 1, "{centred:?}");
    }

    /// Review finding: with a long history the thumb's drawn position is
    /// rounded to whole pixels, so reading the offset back from it moved the
    /// view on a press that had not moved at all.
    #[test]
    fn pressing_and_holding_the_thumb_keeps_the_offset_with_a_long_history() {
        let long = ScrollState {
            offset: 80,
            scrollback: 100_000,
            viewport_rows: 25,
        };
        let at = thumb(PANE, long, 1.0, Emphasis::Hovered).unwrap();
        let point = Point::new(PANE.right() - 1, at.y + 5);

        let (drag, jump) = press(PANE_ID, PANE, long, 1.0, point, &[]).unwrap();

        assert_eq!(jump, None);
        assert_eq!(drag.offset_at(PANE, long, 1.0, f64::from(point.y)), 80);
    }

    #[test]
    fn dragging_the_thumb_its_whole_travel_crosses_the_whole_history() {
        let at = thumb(PANE, state(0), 1.0, Emphasis::Hovered).unwrap();
        let start = Point::new(PANE.right() - 1, at.y + 5);
        let (drag, _) = press(PANE_ID, PANE, state(0), 1.0, start, &[]).unwrap();
        let travel = f64::from(at.y - (PANE.y + 3));

        assert_eq!(
            drag.offset_at(PANE, state(0), 1.0, f64::from(start.y) - travel),
            100
        );
    }

    /// Review finding: a float over part of the strip hides the whole
    /// scrollbar, yet the uncovered part still took presses.
    #[test]
    fn a_hidden_scrollbar_takes_no_pointer() {
        let x = PANE.right() - 1;
        let float = Rect::new(PANE.right() - 200, 400, 300, 200);

        assert!(!drawn(PANE, 1.0, &[float]));
        assert!(!takes_pointer(PANE, 1.0, Point::new(x, 100), &[float]));
        assert_eq!(
            press(PANE_ID, PANE, state(10), 1.0, Point::new(x, 100), &[float]),
            None
        );
        assert!(takes_pointer(PANE, 1.0, Point::new(x, 100), &[]));
    }

    #[test]
    fn only_floats_stacked_above_a_pane_cover_it() {
        let a = (PaneId::new(7), Rect::new(0, 0, 10, 10));
        let b = (PaneId::new(8), Rect::new(5, 5, 10, 10));

        assert_eq!(covers_above(&[a, b], PANE_ID), vec![a.1, b.1]);
        assert_eq!(covers_above(&[a, b], a.0), vec![b.1]);
        assert_eq!(covers_above(&[a, b], b.0), vec![]);
    }

    /// Review finding: the hover stayed set after a drag ended outside the
    /// strip, so the widened thumb and track lingered.
    #[test]
    fn ending_a_drag_drops_the_hover_it_held() {
        let (drag, _) = press(
            PANE_ID,
            PANE,
            state(10),
            1.0,
            Point::new(PANE.right() - 1, 300),
            &[],
        )
        .unwrap();
        let mut pointer = Pointer {
            hover: Some(PANE_ID),
            drag: Some(drag),
        };

        assert!(pointer.end_drag());
        assert_eq!(pointer, Pointer::default());
        assert!(!pointer.end_drag());
    }

    #[test]
    fn clearing_drops_hover_and_drag() {
        let (drag, _) = press(
            PANE_ID,
            PANE,
            state(10),
            1.0,
            Point::new(PANE.right() - 1, 300),
            &[],
        )
        .unwrap();
        let mut pointer = Pointer {
            hover: None,
            drag: Some(drag),
        };

        assert!(pointer.clear());
        assert_eq!(pointer, Pointer::default());
        assert!(!pointer.clear());
    }

    /// Review finding: a drag pulled above or left of the window stopped
    /// where the last in-window motion left it instead of reaching the top.
    #[test]
    fn a_drag_follows_the_pointer_past_the_window_edges() {
        let at = thumb(PANE, state(0), 1.0, Emphasis::Hovered).unwrap();
        let (drag, _) = press(
            PANE_ID,
            PANE,
            state(0),
            1.0,
            Point::new(PANE.right() - 1, at.y + 5),
            &[],
        )
        .unwrap();

        let above = drag_pointer_y(PhysicalPosition::new(-30.0, -40.0));

        assert_eq!(above, Some(-40.0));
        assert_eq!(drag.offset_at(PANE, state(0), 1.0, above.unwrap()), 100);
    }

    #[test]
    fn pointer_position_maps_back_to_the_offset_it_draws() {
        for offset in [0, 1, 37, 99, 100] {
            let at = thumb(PANE, state(offset), 1.0, Emphasis::Dragged).unwrap();
            assert_eq!(
                offset_for_pointer(PANE, state(offset), 1.0, at.y + 7, 7),
                offset,
                "{offset}"
            );
        }
    }

    #[test]
    fn dragging_past_either_end_clamps() {
        assert_eq!(offset_for_pointer(PANE, state(50), 1.0, 0, 10), 100);
        assert_eq!(offset_for_pointer(PANE, state(50), 1.0, 5_000, 10), 0);
    }

    #[test]
    fn a_thumb_filling_the_track_leaves_the_offset_alone() {
        let tiny = Rect::new(0, 0, 400, 30);
        assert_eq!(offset_for_pointer(tiny, state(3), 1.0, 20, 0), 3);
    }
}
