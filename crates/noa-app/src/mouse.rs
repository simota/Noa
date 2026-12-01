//! Mouse-position and click gesture handling for local selection.

use std::time::{Duration, Instant};

use noa_core::{GridPadding, GridSize, Point};
use noa_grid::modes::{MouseFormat, MouseTracking};
use winit::event::{ElementState, MouseButton};
use winit::keyboard::ModifiersState;

const MULTI_CLICK_MAX_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClickKind {
    Single,
    Double,
    Triple,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SelectionGesture {
    None,
    /// A fresh left press: clear the selection and pin the drag anchor at
    /// `anchor` (viewport cell at press time).
    Clear {
        anchor: Point,
    },
    Extend {
        anchor: Point,
        focus: Point,
    },
    SelectWord(Point),
    SelectLine(Point),
}

#[derive(Clone, Debug)]
pub struct MouseSelectionState {
    last_cell: Option<Point>,
    left_down: bool,
    drag_anchor: Option<Point>,
    drag_started: bool,
    click_tracker: ClickTracker,
}

impl Default for MouseSelectionState {
    fn default() -> Self {
        Self {
            last_cell: None,
            left_down: false,
            drag_anchor: None,
            drag_started: false,
            click_tracker: ClickTracker::new(MULTI_CLICK_MAX_DELAY),
        }
    }
}

impl MouseSelectionState {
    pub fn cursor_moved(&mut self, cell: Point) -> SelectionGesture {
        self.last_cell = Some(cell);
        if !self.left_down {
            return SelectionGesture::None;
        }

        let Some(anchor) = self.drag_anchor else {
            return SelectionGesture::None;
        };
        if cell != anchor {
            self.drag_started = true;
        }
        if self.drag_started {
            SelectionGesture::Extend {
                anchor,
                focus: cell,
            }
        } else {
            SelectionGesture::None
        }
    }

    pub fn left_pressed(&mut self, now: Instant) -> SelectionGesture {
        let Some(cell) = self.last_cell else {
            return SelectionGesture::None;
        };

        self.left_down = true;
        self.drag_anchor = Some(cell);
        self.drag_started = false;

        match self.click_tracker.record_press(cell, now) {
            ClickKind::Single => SelectionGesture::Clear { anchor: cell },
            ClickKind::Double => {
                self.cancel_drag();
                SelectionGesture::SelectWord(cell)
            }
            ClickKind::Triple => {
                self.cancel_drag();
                SelectionGesture::SelectLine(cell)
            }
        }
    }

    /// Whether a release now ends a plain click: the press reached this
    /// pane's selection handling (not the sidebar, tab bar or a mouse
    /// report) and never moved off its cell.
    pub fn is_plain_click(&self) -> bool {
        self.left_down && !self.drag_started
    }

    pub fn left_released(&mut self) -> SelectionGesture {
        self.cancel_drag();
        SelectionGesture::None
    }

    fn cancel_drag(&mut self) {
        self.left_down = false;
        self.drag_anchor = None;
        self.drag_started = false;
    }
}

#[derive(Clone, Debug)]
struct ClickTracker {
    max_delay: Duration,
    last_cell: Option<Point>,
    last_at: Option<Instant>,
    count: u8,
}

impl ClickTracker {
    fn new(max_delay: Duration) -> Self {
        Self {
            max_delay,
            last_cell: None,
            last_at: None,
            count: 0,
        }
    }

    fn record_press(&mut self, cell: Point, now: Instant) -> ClickKind {
        let continues = self.last_cell == Some(cell)
            && self
                .last_at
                .and_then(|last| now.checked_duration_since(last))
                .is_some_and(|elapsed| elapsed <= self.max_delay);

        self.count = if continues { (self.count % 3) + 1 } else { 1 };
        self.last_cell = Some(cell);
        self.last_at = Some(now);

        match self.count {
            2 => ClickKind::Double,
            3 => ClickKind::Triple,
            _ => ClickKind::Single,
        }
    }
}

pub fn physical_position_to_grid_point(
    x: f64,
    y: f64,
    cell_w: f32,
    cell_h: f32,
    grid_size: GridSize,
    padding: GridPadding,
) -> Point {
    let col = coord_to_cell(x - f64::from(padding.left), cell_w, grid_size.cols);
    let row = coord_to_cell(y - f64::from(padding.top), cell_h, grid_size.rows);
    Point { x: col, y: row }
}

/// A mouse report position: a 0-based grid cell for the cell formats, or
/// under [`MouseFormat::SgrPixels`] a pixel offset from the grid's top-left.
/// Signed because DEC 1016 reports a drag beyond the grid as it is — negative
/// or past the last pixel — where the cell formats clamp to the edge cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MousePos {
    pub x: i32,
    pub y: i32,
}

impl From<Point> for MousePos {
    fn from(cell: Point) -> Self {
        Self {
            x: i32::from(cell.x),
            y: i32::from(cell.y),
        }
    }
}

/// The DEC 1016 (SGR-pixels) report position: the pane-local physical
/// position minus padding, rounded and unclamped (Ghostty `posToPixels`).
pub fn physical_position_to_grid_pixel(x: f64, y: f64, padding: GridPadding) -> MousePos {
    MousePos {
        x: (x - f64::from(padding.left)).round() as i32,
        y: (y - f64::from(padding.top)).round() as i32,
    }
}

/// The position a report in `format` carries: `cell` for the cell-based
/// formats; for DEC 1016 the pane's last pixel position, or — never handing
/// a cell to the pixel encoder — the cell's top-left pixel.
pub fn report_point(
    format: MouseFormat,
    cell: Point,
    last_pixel: Option<MousePos>,
    cell_size: Option<(f32, f32)>,
) -> MousePos {
    if format != MouseFormat::SgrPixels {
        return cell.into();
    }
    last_pixel.unwrap_or_else(|| {
        let (cell_w, cell_h) = cell_size.unwrap_or((0.0, 0.0));
        MousePos {
            x: (f32::from(cell.x) * cell_w) as i32,
            y: (f32::from(cell.y) * cell_h) as i32,
        }
    })
}

/// Inverse of [`physical_position_to_grid_point`]: the top-left physical
/// pixel offset of grid cell `point`, relative to the pane's own local
/// origin (the caller adds the pane rect's offset for a window-relative
/// position). Used by Quick Look (REQ-QLK-4) to anchor the definition popup
/// at a word's start cell.
pub fn grid_point_to_physical(
    point: Point,
    cell_w: f32,
    cell_h: f32,
    padding: GridPadding,
) -> (f64, f64) {
    let x = f64::from(padding.left) + f64::from(point.x) * f64::from(cell_w);
    let y = f64::from(padding.top) + f64::from(point.y) * f64::from(cell_h);
    (x, y)
}

/// Physical px (top-left origin) → AppKit `NSView` point (bottom-left
/// origin), for `showDefinitionForAttributedString:atPoint:` (REQ-QLK-4):
/// divide by `scale_factor`, then flip `y` against the view's height in
/// points.
pub fn physical_to_appkit_point(
    physical_x: f64,
    physical_y: f64,
    scale_factor: f64,
    view_height_points: f64,
) -> (f64, f64) {
    (
        physical_x / scale_factor,
        view_height_points - physical_y / scale_factor,
    )
}

pub fn encode_mouse_input(
    format: MouseFormat,
    tracking: MouseTracking,
    button: MouseButton,
    state: ElementState,
    pos: impl Into<MousePos>,
    mods: ModifiersState,
) -> Option<Vec<u8>> {
    let button_code = button_code(button)?;
    // X10 compatibility mode (DECSET 9): presses only, no modifier bits, and
    // only the three buttons it predates the others with.
    if tracking == MouseTracking::X10 {
        if button_code > 2 {
            return None;
        }
        return match state {
            ElementState::Pressed => encode_mouse_report(format, button_code, false, pos.into()),
            ElementState::Released => None,
        };
    }
    match state {
        ElementState::Pressed => {
            encode_mouse_report(format, button_code + modifier_bits(mods), false, pos.into())
        }
        // SGR is the only format that can name the released button; the
        // legacy encodings all report a release as button value 3.
        ElementState::Released => {
            let code = if matches!(format, MouseFormat::Sgr | MouseFormat::SgrPixels) {
                button_code
            } else {
                3
            };
            encode_mouse_report(format, code + modifier_bits(mods), true, pos.into())
        }
    }
}

pub fn encode_mouse_motion(
    format: MouseFormat,
    tracking: MouseTracking,
    pressed_button: Option<MouseButton>,
    pos: impl Into<MousePos>,
    mods: ModifiersState,
) -> Option<Vec<u8>> {
    let button_code = match tracking {
        MouseTracking::Off | MouseTracking::X10 | MouseTracking::Press => return None,
        MouseTracking::ButtonMotion => button_code(pressed_button?)?,
        // Mode 1003 reports all motion, not just dragging: no button held
        // still reports, using button code 3 (xterm/Ghostty convention).
        MouseTracking::AnyMotion => pressed_button.and_then(button_code).unwrap_or(3),
    };

    encode_mouse_report(
        format,
        button_code + 32 + modifier_bits(mods),
        false,
        pos.into(),
    )
}

pub fn encode_mouse_wheel(
    format: MouseFormat,
    tracking: MouseTracking,
    delta_y: f32,
    pos: impl Into<MousePos>,
    mods: ModifiersState,
) -> Option<Vec<u8>> {
    // X10 compatibility mode predates wheel buttons: never reported.
    if tracking == MouseTracking::X10 {
        return None;
    }
    let button_code = if delta_y > 0.0 {
        64
    } else if delta_y < 0.0 {
        65
    } else {
        return None;
    };
    encode_mouse_report(format, button_code + modifier_bits(mods), false, pos.into())
}

/// Route a wheel event: `Some(bytes)` to report to the pty, `None` to scroll
/// the local viewport instead. A tracked mode that doesn't report this wheel
/// event (X10, or a zero delta) falls through to local scrolling rather than
/// swallowing it; so do tracking-off, a Shift override, and a missing mouse
/// cell.
pub fn route_mouse_wheel(
    tracking: MouseTracking,
    format: MouseFormat,
    shift: bool,
    delta_y: f32,
    pos: Option<MousePos>,
    mods: ModifiersState,
) -> Option<Vec<u8>> {
    if tracking == MouseTracking::Off || shift {
        return None;
    }
    encode_mouse_wheel(format, tracking, delta_y, pos?, mods)
}

/// DECSET 1007 alternate scroll: on the alternate screen with mouse tracking
/// off, a wheel tick is delivered as cursor up/down key presses instead of a
/// (no-op) viewport scroll — SS3 A/B under DECCKM application cursor keys,
/// CSI A/B otherwise, one press per scrolled row.
pub fn alternate_scroll_bytes(up: bool, rows: usize, app_cursor_keys: bool) -> Vec<u8> {
    let seq: &[u8] = match (app_cursor_keys, up) {
        (true, true) => b"\x1bOA",
        (true, false) => b"\x1bOB",
        (false, true) => b"\x1b[A",
        (false, false) => b"\x1b[B",
    };
    seq.repeat(rows)
}

/// Serialize one mouse report in the active format. `code` is the final
/// button value (button + modifier + motion bits) *without* the +32 bias;
/// `release` only matters for SGR, whose final byte distinguishes it.
/// `pos` is a [`MousePos`]: a cell for the cell formats (never negative),
/// a signed pixel offset for [`MouseFormat::SgrPixels`].
fn encode_mouse_report(
    format: MouseFormat,
    code: u16,
    release: bool,
    pos: MousePos,
) -> Option<Vec<u8>> {
    let (cx, cy) = (pos.x + 1, pos.y + 1);
    match format {
        MouseFormat::Sgr => {
            let final_byte = if release { b'm' } else { b'M' };
            Some(sgr_mouse_sequence(code, cx, cy, final_byte))
        }
        // Pixels are reported as-is, without the cell formats' 1-based
        // bias (Ghostty `mouseReport` `.sgr_pixels`).
        MouseFormat::SgrPixels => {
            let final_byte = if release { b'm' } else { b'M' };
            Some(sgr_mouse_sequence(code, pos.x, pos.y, final_byte))
        }
        MouseFormat::Legacy => {
            // Each field is one raw byte: 223 + 32 = 255 is the last
            // representable coordinate; xterm drops events past it.
            if cx > 223 || cy > 223 {
                return None;
            }
            Some(vec![
                0x1b,
                b'[',
                b'M',
                (code + 32) as u8,
                (cx + 32) as u8,
                (cy + 32) as u8,
            ])
        }
        MouseFormat::Utf8 => {
            // Same values as Legacy but written as UTF-8 code points, which
            // extends the range to 2015 + 32 = 2047 (the two-byte limit).
            if cx > 2015 || cy > 2015 {
                return None;
            }
            let mut bytes = vec![0x1b, b'[', b'M'];
            for value in [i32::from(code) + 32, cx + 32, cy + 32] {
                push_utf8(&mut bytes, value as u16);
            }
            Some(bytes)
        }
        MouseFormat::Urxvt => Some(format!("\x1b[{};{cx};{cy}M", code + 32).into_bytes()),
    }
}

fn push_utf8(bytes: &mut Vec<u8>, value: u16) {
    let mut buf = [0u8; 4];
    let ch = char::from_u32(u32::from(value)).expect("mouse report values stay below surrogates");
    bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
}

/// The report code of a button: 0-2 for left, middle and right, and xterm's
/// extended buttons 8 and 9 (128, 129) for back and forward, as Ghostty
/// reports them.
fn button_code(button: MouseButton) -> Option<u16> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::Back => Some(128),
        MouseButton::Forward => Some(129),
        MouseButton::Other(_) => None,
    }
}

/// The buttons held down over a pane, so a motion report names one that is
/// still held after another is released.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PressedButtons(u8);

impl PressedButtons {
    /// In the order a motion report picks from: the first held one
    /// (Ghostty's button order).
    const ORDER: [MouseButton; 5] = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::Back,
        MouseButton::Forward,
    ];

    fn bit(button: MouseButton) -> u8 {
        Self::ORDER
            .iter()
            .position(|&b| b == button)
            .map_or(0, |i| 1 << i)
    }

    pub fn press(&mut self, button: MouseButton) {
        self.0 |= Self::bit(button);
    }

    pub fn release(&mut self, button: MouseButton) {
        self.0 &= !Self::bit(button);
    }

    pub fn contains(self, button: MouseButton) -> bool {
        Self::bit(button) != 0 && self.0 & Self::bit(button) != 0
    }

    pub fn clear(&mut self) {
        self.0 = 0;
    }

    /// The button a motion report carries: the first one held.
    pub fn reported(self) -> Option<MouseButton> {
        Self::ORDER.into_iter().find(|&b| self.contains(b))
    }
}

fn modifier_bits(mods: ModifiersState) -> u16 {
    let mut bits = 0;
    if mods.shift_key() {
        bits |= 4;
    }
    if mods.alt_key() {
        bits |= 8;
    }
    if mods.control_key() {
        bits |= 16;
    }
    bits
}

fn sgr_mouse_sequence(code: u16, x: i32, y: i32, final_byte: u8) -> Vec<u8> {
    format!("\x1b[<{code};{x};{y}{}", final_byte as char).into_bytes()
}

fn coord_to_cell(coord: f64, cell: f32, max_cells: u16) -> u16 {
    if max_cells == 0 {
        return 0;
    }
    let cell = f64::from(cell).max(f64::EPSILON);
    ((coord / cell).floor().max(0.0) as u16).min(max_cells - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: u16, y: u16) -> Point {
        Point { x, y }
    }

    #[test]
    fn plain_click_needs_a_press_that_stayed_on_its_cell() {
        let mut state = MouseSelectionState::default();
        state.cursor_moved(point(1, 1));
        assert!(!state.is_plain_click(), "a release with no press seen here");

        state.left_pressed(Instant::now());
        assert!(state.is_plain_click());
        state.cursor_moved(point(2, 1));
        assert!(!state.is_plain_click(), "dragged off the pressed cell");
        state.left_released();
        assert!(!state.is_plain_click());
    }

    #[test]
    fn physical_position_maps_to_clamped_grid_cell() {
        let padding = GridPadding::ZERO;
        let grid_size = GridSize::new(3, 2);

        assert_eq!(
            physical_position_to_grid_point(25.0, 39.0, 10.0, 20.0, grid_size, padding),
            point(2, 1)
        );
        assert_eq!(
            physical_position_to_grid_point(-5.0, -1.0, 10.0, 20.0, grid_size, padding),
            point(0, 0)
        );
        assert_eq!(
            physical_position_to_grid_point(500.0, 500.0, 10.0, 20.0, grid_size, padding),
            point(2, 1)
        );
    }

    #[test]
    fn physical_position_subtracts_grid_padding_before_mapping_cells() {
        let padding = GridPadding::new(4.0, 0.0, 0.0, 8.0);
        let grid_size = GridSize::new(3, 3);

        assert_eq!(
            physical_position_to_grid_point(27.0, 43.0, 10.0, 20.0, grid_size, padding),
            point(1, 1)
        );
        assert_eq!(
            physical_position_to_grid_point(4.0, 2.0, 10.0, 20.0, grid_size, padding),
            point(0, 0)
        );
    }

    #[test]
    fn click_tracker_detects_single_double_triple_same_cell() {
        let mut tracker = ClickTracker::new(Duration::from_millis(500));
        let start = Instant::now();

        assert_eq!(tracker.record_press(point(1, 1), start), ClickKind::Single);
        assert_eq!(
            tracker.record_press(point(1, 1), start + Duration::from_millis(100)),
            ClickKind::Double
        );
        assert_eq!(
            tracker.record_press(point(1, 1), start + Duration::from_millis(200)),
            ClickKind::Triple
        );
    }

    #[test]
    fn click_tracker_resets_after_delay_or_cell_change() {
        let mut tracker = ClickTracker::new(Duration::from_millis(500));
        let start = Instant::now();

        assert_eq!(tracker.record_press(point(1, 1), start), ClickKind::Single);
        assert_eq!(
            tracker.record_press(point(2, 1), start + Duration::from_millis(100)),
            ClickKind::Single
        );
        assert_eq!(
            tracker.record_press(point(2, 1), start + Duration::from_millis(700)),
            ClickKind::Single
        );
    }

    #[test]
    fn drag_extends_after_cell_changes() {
        let mut state = MouseSelectionState::default();
        let start = Instant::now();

        assert_eq!(state.cursor_moved(point(1, 1)), SelectionGesture::None);
        assert_eq!(
            state.left_pressed(start),
            SelectionGesture::Clear {
                anchor: point(1, 1)
            }
        );
        assert_eq!(state.cursor_moved(point(1, 1)), SelectionGesture::None);
        assert_eq!(
            state.cursor_moved(point(3, 2)),
            SelectionGesture::Extend {
                anchor: point(1, 1),
                focus: point(3, 2)
            }
        );
        assert_eq!(state.left_released(), SelectionGesture::None);
    }

    #[test]
    fn double_and_triple_click_emit_word_and_line_gestures() {
        let mut state = MouseSelectionState::default();
        let start = Instant::now();

        state.cursor_moved(point(2, 0));
        assert_eq!(
            state.left_pressed(start),
            SelectionGesture::Clear {
                anchor: point(2, 0)
            }
        );
        state.left_released();
        assert_eq!(
            state.left_pressed(start + Duration::from_millis(100)),
            SelectionGesture::SelectWord(point(2, 0))
        );
        state.left_released();
        assert_eq!(
            state.left_pressed(start + Duration::from_millis(200)),
            SelectionGesture::SelectLine(point(2, 0))
        );
    }

    #[test]
    fn sgr_pixels_reports_raw_pixel_offsets() {
        let px = physical_position_to_grid_pixel(110.6, 47.2, GridPadding::new(5.0, 0.0, 0.0, 8.0));
        assert_eq!(px, MousePos { x: 103, y: 42 });
        assert_eq!(
            encode_mouse_input(
                MouseFormat::SgrPixels,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Released,
                px,
                ModifiersState::empty()
            ),
            Some(b"\x1b[<0;103;42m".to_vec())
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::SgrPixels,
                MouseTracking::AnyMotion,
                None,
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<35;0;0M".to_vec())
        );
    }

    #[test]
    fn report_point_never_mixes_cell_and_pixel_units() {
        let cell = point(3, 2);
        assert_eq!(
            report_point(
                MouseFormat::Sgr,
                cell,
                Some(MousePos { x: 99, y: 99 }),
                None
            ),
            MousePos::from(cell)
        );
        // A drag released outside the window keeps its last pixel position.
        assert_eq!(
            report_point(
                MouseFormat::SgrPixels,
                cell,
                Some(MousePos { x: -37, y: 450 }),
                Some((10.0, 20.0))
            ),
            MousePos { x: -37, y: 450 }
        );
        assert_eq!(
            report_point(MouseFormat::SgrPixels, cell, None, Some((10.0, 20.0))),
            MousePos { x: 30, y: 40 }
        );
    }

    #[test]
    fn sgr_pixels_reports_drags_beyond_the_grid_unclamped() {
        let pad = GridPadding::new(5.0, 0.0, 0.0, 8.0);
        let outside = physical_position_to_grid_pixel(-3.0, 0.0, pad);
        assert_eq!(outside, MousePos { x: -11, y: -5 });
        assert_eq!(
            physical_position_to_grid_pixel(5000.0, 5000.0, pad),
            MousePos { x: 4992, y: 4995 }
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::SgrPixels,
                MouseTracking::ButtonMotion,
                Some(MouseButton::Left),
                outside,
                ModifiersState::empty()
            ),
            Some(b"\x1b[<32;-11;-5M".to_vec())
        );
    }

    #[test]
    fn sgr_mouse_input_uses_one_based_coordinates() {
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Sgr,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(2, 3),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<0;3;4M".to_vec())
        );
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Sgr,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Released,
                point(2, 3),
                ModifiersState::SHIFT | ModifiersState::CONTROL
            ),
            Some(b"\x1b[<20;3;4m".to_vec())
        );
    }

    /// Back and forward are xterm's buttons 8 and 9 (codes 128 and 129), as
    /// Ghostty reports them; X10 mode reports only the first three.
    #[test]
    fn back_and_forward_buttons_are_reported_as_buttons_8_and_9() {
        let press = |format, tracking, button| {
            encode_mouse_input(
                format,
                tracking,
                button,
                ElementState::Pressed,
                point(0, 0),
                ModifiersState::empty(),
            )
        };
        assert_eq!(
            press(MouseFormat::Sgr, MouseTracking::Press, MouseButton::Back),
            Some(b"\x1b[<128;1;1M".to_vec())
        );
        assert_eq!(
            press(MouseFormat::Sgr, MouseTracking::Press, MouseButton::Forward),
            Some(b"\x1b[<129;1;1M".to_vec())
        );
        assert_eq!(
            press(MouseFormat::Legacy, MouseTracking::Press, MouseButton::Back),
            Some(vec![0x1b, b'[', b'M', 128 + 32, 33, 33])
        );
        assert_eq!(
            press(MouseFormat::Sgr, MouseTracking::X10, MouseButton::Back),
            None
        );
        assert_eq!(
            press(
                MouseFormat::Sgr,
                MouseTracking::Press,
                MouseButton::Other(12)
            ),
            None
        );
    }

    /// With two buttons held, releasing one leaves the other reported in
    /// drags (Ghostty: the first held button in its order).
    #[test]
    fn pressed_buttons_report_the_one_still_held() {
        let mut held = PressedButtons::default();
        held.press(MouseButton::Left);
        held.press(MouseButton::Right);
        assert_eq!(held.reported(), Some(MouseButton::Left));
        held.release(MouseButton::Right);
        assert_eq!(held.reported(), Some(MouseButton::Left));
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::ButtonMotion,
                held.reported(),
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<32;1;1M".to_vec())
        );
        held.press(MouseButton::Middle);
        held.release(MouseButton::Left);
        assert_eq!(held.reported(), Some(MouseButton::Middle));
        assert!(held.contains(MouseButton::Middle));
        held.clear();
        assert_eq!(held.reported(), None);
        assert!(!held.contains(MouseButton::Other(3)));
    }

    #[test]
    fn sgr_mouse_motion_respects_tracking_mode() {
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::Press,
                Some(MouseButton::Left),
                point(0, 0),
                ModifiersState::empty()
            ),
            None
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::ButtonMotion,
                Some(MouseButton::Left),
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<32;1;1M".to_vec())
        );
        // ButtonMotion (1002) only reports while a button is held.
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::ButtonMotion,
                None,
                point(0, 0),
                ModifiersState::empty()
            ),
            None
        );
        // AnyMotion (1003) reports even with no button pressed, using
        // button code 3.
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::AnyMotion,
                None,
                point(0, 0),
                ModifiersState::ALT
            ),
            Some(b"\x1b[<43;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::AnyMotion,
                Some(MouseButton::Left),
                point(0, 0),
                ModifiersState::ALT
            ),
            Some(b"\x1b[<40;1;1M".to_vec())
        );
    }

    #[test]
    fn any_motion_reports_without_pressed_button_but_button_motion_does_not() {
        // Regression test for a merge that collapsed the AnyMotion and
        // ButtonMotion arms, silently dropping all mode-1003 motion reports
        // when no button was pressed.
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::AnyMotion,
                None,
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<35;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Sgr,
                MouseTracking::ButtonMotion,
                None,
                point(0, 0),
                ModifiersState::empty()
            ),
            None
        );
    }

    #[test]
    fn sgr_mouse_wheel_encodes_vertical_delta() {
        assert_eq!(
            encode_mouse_wheel(
                MouseFormat::Sgr,
                MouseTracking::Press,
                1.0,
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<64;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_wheel(
                MouseFormat::Sgr,
                MouseTracking::Press,
                -1.0,
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<65;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_wheel(
                MouseFormat::Sgr,
                MouseTracking::Press,
                0.0,
                point(0, 0),
                ModifiersState::empty()
            ),
            None
        );
    }

    #[test]
    fn legacy_mouse_input_emits_raw_bytes() {
        // Press: Cb = 0 + 32, coordinates 1-based + 32.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Legacy,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(2, 3),
                ModifiersState::empty()
            ),
            Some(vec![0x1b, b'[', b'M', 32, 35, 36])
        );
        // Release: button value 3, modifiers still encoded.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Legacy,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Released,
                point(0, 0),
                ModifiersState::SHIFT
            ),
            Some(vec![0x1b, b'[', b'M', 32 + 3 + 4, 33, 33])
        );
        // Middle/right buttons map to Cb 1 and 2.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Legacy,
                MouseTracking::Press,
                MouseButton::Right,
                ElementState::Pressed,
                point(0, 0),
                ModifiersState::CONTROL
            ),
            Some(vec![0x1b, b'[', b'M', 32 + 2 + 16, 33, 33])
        );
    }

    #[test]
    fn legacy_mouse_motion_and_wheel_share_the_raw_encoding() {
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Legacy,
                MouseTracking::ButtonMotion,
                Some(MouseButton::Left),
                point(4, 5),
                ModifiersState::empty()
            ),
            Some(vec![0x1b, b'[', b'M', 32 + 32, 37, 38])
        );
        assert_eq!(
            encode_mouse_wheel(
                MouseFormat::Legacy,
                MouseTracking::Press,
                1.0,
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(vec![0x1b, b'[', b'M', 32 + 64, 33, 33])
        );
    }

    #[test]
    fn legacy_mouse_drops_coordinates_past_223() {
        // Column 223 (0-based 222) is the last representable byte: 255.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Legacy,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(222, 0),
                ModifiersState::empty()
            ),
            Some(vec![0x1b, b'[', b'M', 32, 255, 33])
        );
        // Column 224 (0-based 223) would overflow a byte: dropped.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Legacy,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(223, 0),
                ModifiersState::empty()
            ),
            None
        );
    }

    #[test]
    fn utf8_mouse_encodes_wide_coordinates_as_two_bytes() {
        // Coordinates that fit in one byte match the Legacy encoding.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Utf8,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(2, 3),
                ModifiersState::empty()
            ),
            Some(vec![0x1b, b'[', b'M', 32, 35, 36])
        );
        // Column 300 (0-based 299): 300 + 32 = 332 = U+014C → 0xC5 0x8C.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Utf8,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(299, 0),
                ModifiersState::empty()
            ),
            Some(vec![0x1b, b'[', b'M', 32, 0xC5, 0x8C, 33])
        );
        // Column 2015 is the two-byte UTF-8 limit (2047 = U+07FF)…
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Utf8,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(2014, 0),
                ModifiersState::empty()
            ),
            Some(vec![0x1b, b'[', b'M', 32, 0xDF, 0xBF, 33])
        );
        // …and column 2016 is past it: dropped.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Utf8,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(2015, 0),
                ModifiersState::empty()
            ),
            None
        );
    }

    #[test]
    fn urxvt_mouse_uses_decimal_csi_with_unlimited_coordinates() {
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Urxvt,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(2, 3),
                ModifiersState::empty()
            ),
            Some(b"\x1b[32;3;4M".to_vec())
        );
        // Release reports button value 3 with the press final byte.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Urxvt,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Released,
                point(2, 3),
                ModifiersState::empty()
            ),
            Some(b"\x1b[35;3;4M".to_vec())
        );
        // No coordinate ceiling: columns past the legacy limits still encode.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Urxvt,
                MouseTracking::Press,
                MouseButton::Left,
                ElementState::Pressed,
                point(2999, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[32;3000;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Urxvt,
                MouseTracking::AnyMotion,
                None,
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[67;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Urxvt,
                MouseTracking::AnyMotion,
                Some(MouseButton::Left),
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[64;1;1M".to_vec())
        );
        assert_eq!(
            encode_mouse_wheel(
                MouseFormat::Urxvt,
                MouseTracking::Press,
                -1.0,
                point(0, 0),
                ModifiersState::empty()
            ),
            Some(b"\x1b[97;1;1M".to_vec())
        );
    }

    #[test]
    fn wheel_routes_to_local_scroll_when_mode_does_not_report_it() {
        // X10 never reports wheels → route yields None so the caller scrolls
        // the local viewport instead of eating the event.
        assert_eq!(
            route_mouse_wheel(
                MouseTracking::X10,
                MouseFormat::Sgr,
                false,
                1.0,
                Some(point(0, 0).into()),
                ModifiersState::empty()
            ),
            None
        );
        // A reporting mode produces bytes and suppresses local scroll.
        assert_eq!(
            route_mouse_wheel(
                MouseTracking::Press,
                MouseFormat::Sgr,
                false,
                1.0,
                Some(point(0, 0).into()),
                ModifiersState::empty()
            ),
            Some(b"\x1b[<64;1;1M".to_vec())
        );
        // Shift is a temporary override → local scroll even while tracking.
        assert_eq!(
            route_mouse_wheel(
                MouseTracking::Press,
                MouseFormat::Sgr,
                true,
                1.0,
                Some(point(0, 0).into()),
                ModifiersState::empty()
            ),
            None
        );
        // Tracking off and a missing cell both fall through to local scroll.
        assert_eq!(
            route_mouse_wheel(
                MouseTracking::Off,
                MouseFormat::Sgr,
                false,
                1.0,
                Some(point(0, 0).into()),
                ModifiersState::empty()
            ),
            None
        );
        assert_eq!(
            route_mouse_wheel(
                MouseTracking::Press,
                MouseFormat::Sgr,
                false,
                1.0,
                None,
                ModifiersState::empty()
            ),
            None
        );
    }

    #[test]
    fn alternate_scroll_encodes_cursor_keys_per_row() {
        // Normal cursor keys → CSI A/B, one press per scrolled row.
        assert_eq!(alternate_scroll_bytes(true, 1, false), b"\x1b[A");
        assert_eq!(
            alternate_scroll_bytes(false, 3, false),
            b"\x1b[B\x1b[B\x1b[B"
        );
        // DECCKM application cursor keys → SS3 A/B.
        assert_eq!(alternate_scroll_bytes(true, 2, true), b"\x1bOA\x1bOA");
        assert_eq!(alternate_scroll_bytes(false, 1, true), b"\x1bOB");
    }

    #[test]
    fn x10_tracking_reports_presses_only_without_modifiers() {
        // Press: reported, and modifier bits are omitted.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Legacy,
                MouseTracking::X10,
                MouseButton::Left,
                ElementState::Pressed,
                point(0, 0),
                ModifiersState::SHIFT | ModifiersState::CONTROL
            ),
            Some(vec![0x1b, b'[', b'M', 32, 33, 33])
        );
        // Release, motion, and wheel are all suppressed.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Legacy,
                MouseTracking::X10,
                MouseButton::Left,
                ElementState::Released,
                point(0, 0),
                ModifiersState::empty()
            ),
            None
        );
        assert_eq!(
            encode_mouse_motion(
                MouseFormat::Legacy,
                MouseTracking::X10,
                Some(MouseButton::Left),
                point(0, 0),
                ModifiersState::empty()
            ),
            None
        );
        assert_eq!(
            encode_mouse_wheel(
                MouseFormat::Legacy,
                MouseTracking::X10,
                1.0,
                point(0, 0),
                ModifiersState::empty()
            ),
            None
        );
        // The format stays orthogonal: X10 presses honor SGR encoding too.
        assert_eq!(
            encode_mouse_input(
                MouseFormat::Sgr,
                MouseTracking::X10,
                MouseButton::Left,
                ElementState::Pressed,
                point(2, 3),
                ModifiersState::CONTROL
            ),
            Some(b"\x1b[<0;3;4M".to_vec())
        );
    }

    #[test]
    fn grid_point_to_physical_is_the_inverse_of_physical_position_to_grid_point() {
        let padding = GridPadding::new(4.0, 0.0, 0.0, 8.0);

        assert_eq!(
            grid_point_to_physical(point(1, 1), 10.0, 20.0, padding),
            (18.0, 24.0)
        );
        assert_eq!(
            grid_point_to_physical(point(0, 0), 10.0, 20.0, padding),
            (8.0, 4.0)
        );
    }

    #[test]
    fn physical_to_appkit_point_scales_and_flips_y() {
        // AC-QLK-6: matches `(physical.x / scale, view_height - physical.y /
        // scale)` exactly.
        assert_eq!(
            physical_to_appkit_point(100.0, 40.0, 2.0, 300.0),
            (50.0, 280.0)
        );
        assert_eq!(physical_to_appkit_point(0.0, 0.0, 1.0, 100.0), (0.0, 100.0));
    }
}
