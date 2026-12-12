use noa_gpui_core::widgets::ButtonClicked;
use noa_gpui_core::{
    Corner, Event, EventCx, Key, PaintCx, PointerButton, Role, Style, Widget, accesskit,
};
use noa_gpui_scene::{Border, Color, Point, Rect};

const SELECTED_TINT: f32 = 0.14;
const PRESSED_TINT: f32 = 0.08;

#[derive(Debug)]
pub struct RowSurface {
    style: Style,
    label: String,
    tooltip: Option<String>,
    selected: bool,
    radius: f32,
    pressed: bool,
}

impl RowSurface {
    pub fn new(style: Style) -> Self {
        Self {
            style,
            label: String::new(),
            tooltip: None,
            selected: false,
            radius: 6.0,
            pressed: false,
        }
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    #[cfg(test)]
    pub fn is_selected(&self) -> bool {
        self.selected
    }

    /// Its accessible name.
    #[cfg(test)]
    pub fn name(&self) -> &str {
        &self.label
    }

    fn activate(&mut self, cx: &mut EventCx) {
        cx.emit(ButtonClicked);
        cx.set_handled();
    }
}

impl Widget for RowSurface {
    fn style(&self) -> Style {
        self.style.clone()
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let bounds = cx.bounds();
        let surface = cx.color(Role::Surface);
        let accent = cx.color(Role::Accent);
        let tint = match (self.selected, self.pressed) {
            (true, _) => SELECTED_TINT,
            (false, true) => PRESSED_TINT,
            (false, false) => 0.0,
        };
        let fill = blend(surface, accent, tint);
        let border = if self.selected {
            Border {
                width: 1.5,
                color: accent,
            }
        } else {
            Border::default()
        };
        let radius = cx.corner(Corner::Control, self.radius, bounds.height);
        cx.rounded_rect(bounds, radius, fill, border);
    }

    fn paint_over(&mut self, cx: &mut PaintCx) {
        if cx.is_focused() {
            let b = cx.bounds();
            let radius = cx.corner(Corner::Control, self.radius, b.height) + 3.0;
            let ring = cx.color(Role::FocusRing);
            cx.rounded_rect(
                Rect::new(b.x - 3.0, b.y - 3.0, b.width + 6.0, b.height + 6.0),
                radius,
                Color::TRANSPARENT,
                Border {
                    width: 3.0,
                    color: ring,
                },
            );
        }
    }

    fn event(&mut self, cx: &mut EventCx, event: &Event) {
        match event {
            Event::CaptureLost => {
                if std::mem::take(&mut self.pressed) {
                    cx.request_paint();
                }
            }
            Event::PointerDown {
                button: PointerButton::Primary,
                ..
            } => {
                self.pressed = true;
                cx.capture_pointer();
                cx.request_paint();
                cx.set_handled();
            }
            Event::PointerUp {
                pos,
                button: PointerButton::Primary,
            } if self.pressed => {
                self.pressed = false;
                cx.release_pointer();
                cx.request_paint();
                if cx.contains(*pos) {
                    cx.emit(ButtonClicked);
                }
                cx.set_handled();
            }
            Event::KeyDown {
                key: Key::Space, ..
            } => self.activate(cx),
            Event::Activate => self.activate(cx),
            _ => {}
        }
    }

    fn tooltip(&self, _local: Point) -> Option<String> {
        self.tooltip.clone()
    }

    fn focusable(&self) -> bool {
        true
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::Button)
    }

    fn accessibility(&self, node: &mut accesskit::Node) {
        if !self.label.is_empty() {
            node.set_label(self.label.clone());
        }
        if self.selected {
            node.set_selected(true);
        }
        node.add_action(accesskit::Action::Click);
    }
}

fn blend(base: Color, over: Color, amount: f32) -> Color {
    let mix = |a: f32, b: f32| a + (b - a) * amount;
    Color {
        r: mix(base.r, over.r),
        g: mix(base.g, over.g),
        b: mix(base.b, over.b),
        a: base.a,
    }
}
