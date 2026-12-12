use std::time::{Duration, Instant};

pub(super) const CURSOR_GLIDE_DURATION: Duration = Duration::from_millis(100);

/// `cursor-animation = smooth` for one pane: where its cursor is drawn while
/// it eases from the cell it left to the cell it is in now.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CursorGlide {
    cell: Option<(u16, u16)>,
    motion: Option<Motion>,
}

#[derive(Debug, Clone, Copy)]
struct Motion {
    from: (f32, f32),
    start: Instant,
}

impl CursorGlide {
    /// Records the cursor's cell for this frame and returns where to draw it,
    /// in fractional cells, or `None` when it sits in its cell. A move while
    /// a glide is still running starts the next glide from wherever the
    /// cursor is drawn now. With `animate` off the cell is still recorded,
    /// so turning it back on does not replay a move that already happened.
    pub(super) fn step(
        &mut self,
        cell: (u16, u16),
        animate: bool,
        now: Instant,
    ) -> Option<(f32, f32)> {
        let previous = self.cell.replace(cell);
        if !animate {
            self.motion = None;
            return None;
        }
        if let Some(previous) = previous.filter(|previous| *previous != cell) {
            let from = self
                .position(previous, now)
                .unwrap_or((f32::from(previous.0), f32::from(previous.1)));
            self.motion = Some(Motion { from, start: now });
        }
        let position = self.position(cell, now);
        if position.is_none() {
            self.motion = None;
        }
        position
    }

    fn position(&self, to: (u16, u16), now: Instant) -> Option<(f32, f32)> {
        let motion = self.motion?;
        let t = now.saturating_duration_since(motion.start).as_secs_f32()
            / CURSOR_GLIDE_DURATION.as_secs_f32();
        if t >= 1.0 {
            return None;
        }
        let eased = 1.0 - (1.0 - t).powi(3);
        let lerp = |from: f32, to: u16| from + (f32::from(to) - from) * eased;
        Some((lerp(motion.from.0, to.0), lerp(motion.from.1, to.1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: Duration = Duration::from_millis(50);

    #[test]
    fn the_first_frame_and_a_still_cursor_draw_in_the_cell() {
        let mut glide = CursorGlide::default();
        let now = Instant::now();
        assert_eq!(glide.step((3, 1), true, now), None);
        assert_eq!(glide.step((3, 1), true, now + HALF), None);
    }

    #[test]
    fn a_move_eases_from_the_old_cell_and_lands_after_the_duration() {
        let mut glide = CursorGlide::default();
        let start = Instant::now();
        glide.step((0, 0), true, start);
        assert_eq!(glide.step((8, 2), true, start), Some((0.0, 0.0)));
        assert_eq!(glide.step((8, 2), true, start + HALF), Some((7.0, 1.75)));
        assert_eq!(
            glide.step((8, 2), true, start + CURSOR_GLIDE_DURATION),
            None
        );
        assert_eq!(
            glide.step((8, 2), true, start + CURSOR_GLIDE_DURATION * 2),
            None
        );
    }

    #[test]
    fn a_move_mid_glide_starts_from_the_drawn_position() {
        let mut glide = CursorGlide::default();
        let start = Instant::now();
        glide.step((0, 0), true, start);
        glide.step((8, 0), true, start);
        assert_eq!(glide.step((0, 0), true, start + HALF), Some((7.0, 0.0)));
    }

    #[test]
    fn with_animation_off_moves_are_recorded_but_never_replayed() {
        let mut glide = CursorGlide::default();
        let start = Instant::now();
        glide.step((0, 0), true, start);
        glide.step((8, 0), true, start);
        assert_eq!(glide.step((9, 0), false, start + HALF), None);
        assert_eq!(glide.step((9, 0), true, start + HALF), None);
    }
}
