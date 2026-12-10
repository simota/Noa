//! A pane's scrollbar: where its thumb sits and which scrollback offset a
//! thumb position stands for. The compositor and the pointer both read it,
//! so a press lands on the thumb drawn under it.

use crate::split_tree::{Point, Rect};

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

/// Where a press in a pane's strip landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    /// On the thumb, `grab` pixels below its top.
    Thumb { grab: u32 },
    /// On the track above or below the thumb.
    Track,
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

/// What a press at `point` in `pane` grabs, if anything.
pub(super) fn hit(pane: Rect, state: ScrollState, scale: f32, point: Point) -> Option<Hit> {
    if !strip(pane, scale).contains(point) {
        return None;
    }
    let thumb = thumb(pane, state, scale, Emphasis::Hovered)?;
    if (thumb.y..thumb.bottom()).contains(&point.y) {
        Some(Hit::Thumb {
            grab: point.y - thumb.y,
        })
    } else {
        Some(Hit::Track)
    }
}

/// The grab that centres the thumb under a press on the track.
pub(super) fn centred_grab(pane: Rect, state: ScrollState, scale: f32) -> u32 {
    thumb(pane, state, scale, Emphasis::Dragged).map_or(0, |thumb| thumb.h / 2)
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

    const PANE: Rect = Rect::new(100, 50, 800, 606);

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
            hit(PANE, empty, 1.0, Point::new(PANE.right() - 2, 300)),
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
        assert_eq!(hit(PANE, state(0), 1.0, Point::new(x, 600)), None);
    }

    #[test]
    fn press_tells_thumb_from_track() {
        let thumb = thumb(PANE, state(0), 1.0, Emphasis::Hovered).unwrap();
        let x = PANE.right() - 1;

        assert_eq!(
            hit(PANE, state(0), 1.0, Point::new(x, thumb.y + 5)),
            Some(Hit::Thumb { grab: 5 })
        );
        assert_eq!(
            hit(PANE, state(0), 1.0, Point::new(x, thumb.y - 1)),
            Some(Hit::Track)
        );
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
