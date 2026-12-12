//! The limit history's line chart. noa-gpui's `Chart` draws its legend,
//! axes and readout at a fixed 11 pt that no API changes; this one draws
//! every word in the Note role, so they follow the text-scale preference.
//! It behaves as that `Chart` does: a legend entry (a click, or its digit
//! while focused; the window keeps 1 and 2 for its tabs) shows or hides its
//! line, and hovering or the arrow keys inspect a time, whose values a
//! readout lists.

use std::collections::HashMap;

use noa_gpui_core::style::{Size as LayoutSize, length, percent};
use noa_gpui_core::{Event, EventCx, Key, PaintCx, PointerButton, Role, Style, Widget, accesskit};
use noa_gpui_scene::{Border, Color, Point, Rect, Size, TextLayoutId};
use noa_gpui_text::{TextStore, TextStyle};

use crate::chrome::text::Text;

/// The value axis: use in percent.
pub const TICKS: [f64; 5] = [0.0, 25.0, 50.0, 75.0, 100.0];
const LINE_WIDTH: f32 = 2.0;
const AXIS_GAP: f32 = 6.0;
const READOUT_PAD: f32 = 6.0;

/// One line: a window of one agent.
pub struct HistorySeries {
    pub name: String,
    /// One per time label; `NAN` where nothing was recorded.
    pub values: Vec<f64>,
    pub color: Color,
}

/// Where things go, from the text size and the widget's size; plain numbers
/// so tests can check them without a GPU.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub font: f32,
    /// A line of legend or time labels.
    pub row: f32,
    pub swatch: f32,
}

impl Metrics {
    pub fn new(font: f32) -> Metrics {
        Metrics {
            font,
            row: (font * 1.5).ceil(),
            swatch: (font * 0.7).round(),
        }
    }

    /// The plot inside a `width` × `height` widget whose legend takes `top`
    /// and whose value labels are `axis_w` wide: the lowest value label
    /// hangs half a line below the plot, the time labels go under it.
    pub fn plot(&self, width: f32, height: f32, top: f32, axis_w: f32) -> Rect {
        let half = self.font * 0.7;
        Rect::new(
            axis_w + AXIS_GAP,
            top + half,
            (width - axis_w - AXIS_GAP - 4.0).max(1.0),
            (height - top - half - self.row - half).max(1.0),
        )
    }
}

/// Which time labels to draw and where their left edges go: every k-th, k
/// the fewest that keeps the widest apart by `gap`, each centred on its
/// point but held inside `width`; one held against an edge that would come
/// within `gap` of the one before is left out.
pub fn time_labels(centers: &[f32], widths: &[f32], width: f32, gap: f32) -> Vec<(usize, f32)> {
    let n = centers.len();
    if n == 0 {
        return Vec::new();
    }
    let widest = widths.iter().copied().fold(0.0, f32::max);
    let room = match centers {
        [first, .., last] => (last - first) / (n - 1) as f32,
        _ => width,
    };
    let every = ((widest + gap) / room.max(1.0)).ceil().max(1.0) as usize;
    let mut placed: Vec<(usize, f32)> = Vec::new();
    let mut right = f32::NEG_INFINITY;
    for i in (0..n).step_by(every) {
        let left = (centers[i] - widths[i] / 2.0).clamp(0.0, (width - widths[i]).max(0.0));
        if left >= right + gap {
            placed.push((i, left));
            right = left + widths[i];
        }
    }
    placed
}

/// "56%", or "—" for a time with no value.
pub fn value_text(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.0}%")
    } else {
        "—".to_owned()
    }
}

pub struct HistoryChart {
    labels: Vec<String>,
    series: Vec<HistorySeries>,
    hidden: Vec<bool>,
    height: f32,
    inspected: Option<usize>,
    texts: HashMap<(u8, usize), (String, TextLayoutId, Size)>,
    /// From the last paint, relative to the widget.
    plot: Rect,
    legend: Vec<Rect>,
}

impl HistoryChart {
    pub fn new(labels: Vec<String>, series: Vec<HistorySeries>, height: f32) -> HistoryChart {
        let hidden = vec![false; series.len()];
        HistoryChart {
            labels,
            series,
            hidden,
            height,
            inspected: None,
            texts: HashMap::new(),
            plot: Rect::new(0.0, 0.0, 0.0, 0.0),
            legend: Vec::new(),
        }
    }

    pub fn set_height(&mut self, height: f32) {
        self.height = height;
    }

    pub fn is_series_visible(&self, index: usize) -> bool {
        index < self.series.len() && !self.hidden[index]
    }

    fn has_legend(&self) -> bool {
        self.series.len() > 1
    }

    /// The inspected time's label, then each shown line's name and value.
    pub fn readout(&self) -> Option<(String, Vec<(String, String)>)> {
        let i = self.inspected?;
        let values = (self.series.iter().enumerate())
            .filter(|(s, _)| self.is_series_visible(*s))
            .map(|(_, s)| {
                let v = s.values.get(i).copied().unwrap_or(f64::NAN);
                (s.name.clone(), value_text(v))
            })
            .collect();
        Some((self.labels.get(i).cloned().unwrap_or_default(), values))
    }

    fn toggle(&mut self, cx: &mut EventCx, index: usize) {
        if index < self.series.len() {
            self.hidden[index] = !self.hidden[index];
            cx.request_paint();
        }
    }

    fn inspect(&mut self, cx: &mut EventCx, index: Option<usize>) {
        if self.inspected != index {
            self.inspected = index;
            cx.request_paint();
        }
    }

    fn x_of(&self, plot: Rect, i: usize) -> f32 {
        match self.labels.len() {
            n if n > 1 => plot.x + plot.width * i as f32 / (n - 1) as f32,
            _ => plot.x + plot.width / 2.0,
        }
    }

    fn y_of(plot: Rect, v: f64) -> f32 {
        let t = (v.clamp(TICKS[0], TICKS[4]) / TICKS[4]) as f32;
        plot.bottom() - plot.height * t
    }

    /// `x` relative to the widget.
    fn category_at(&self, x: f32) -> Option<usize> {
        let n = self.labels.len();
        if n == 0 || self.plot.width <= 0.0 {
            return None;
        }
        if n == 1 {
            return Some(0);
        }
        let t = ((x - self.plot.x) / self.plot.width).clamp(0.0, 1.0);
        Some(((t * (n - 1) as f32).round() as usize).min(n - 1))
    }

    /// `content` shaped at `font`, kept while it does not change.
    fn shape(
        &mut self,
        store: &mut TextStore,
        key: (u8, usize),
        content: &str,
        font: f32,
    ) -> (TextLayoutId, Size) {
        if let Some((text, id, size)) = self.texts.get(&key)
            && text == content
        {
            return (*id, *size);
        }
        if let Some((_, old, _)) = self.texts.remove(&key) {
            store.remove(old);
        }
        let id = store.create(content, TextStyle::new(font), None);
        let size = store.size(id);
        self.texts.insert(key, (content.to_owned(), id, size));
        (id, size)
    }

    fn paint_legend(&mut self, cx: &mut PaintCx, origin: Point, width: f32, m: Metrics) -> f32 {
        self.legend.clear();
        if !self.has_legend() {
            return 0.0;
        }
        let muted = cx.color(Role::Muted);
        let gap = m.font * 1.2;
        let (mut x, mut y) = (0.0, 0.0);
        for s in 0..self.series.len() {
            let name = self.series[s].name.clone();
            let (id, size) = self.shape(cx.text_store(), (2, s), &name, m.font);
            let w = m.swatch + 4.0 + size.width;
            if x > 0.0 && x + w > width {
                x = 0.0;
                y += m.row;
            }
            let color = self.series[s].color;
            let sy = y + (m.row - m.swatch) / 2.0;
            let swatch = Rect::new(origin.x + x, origin.y + sy, m.swatch, m.swatch);
            if self.is_series_visible(s) {
                cx.rounded_rect(swatch, 2.0, color, Border::default());
            } else {
                let ring = Border {
                    width: 1.5,
                    color: color.with_alpha(color.a * 0.6),
                };
                cx.rounded_rect(swatch, 2.0, Color::TRANSPARENT, ring);
            }
            let r = Rect::new(
                origin.x + x + m.swatch + 4.0,
                origin.y + y + (m.row - size.height) / 2.0,
                size.width,
                size.height,
            );
            cx.text(r, id, muted);
            if !self.is_series_visible(s) {
                // Struck through, not dimmed: muted text is at the 4.5:1 floor.
                let mid = (r.y + r.height / 2.0).round();
                cx.fill_rect(Rect::new(r.x, mid - 0.5, r.width, 1.0), muted);
            }
            self.legend.push(Rect::new(x, y, w, m.row));
            x += w + gap;
        }
        y + m.row + 4.0
    }

    fn paint_readout(&mut self, cx: &mut PaintCx, origin: Point, plot: Rect, x: f32, m: Metrics) {
        let Some((label, values)) = self.readout().filter(|(_, v)| !v.is_empty()) else {
            return;
        };
        let mut lines = vec![self.shape(cx.text_store(), (3, 0), &label, m.font)];
        for (s, (name, value)) in values.iter().enumerate() {
            let text = format!("{name}: {value}");
            lines.push(self.shape(cx.text_store(), (4, s), &text, m.font));
        }
        let line_h = lines.iter().map(|(_, s)| s.height).fold(0.0, f32::max);
        let indent = m.swatch + 4.0;
        let width = (lines.iter().enumerate())
            .map(|(i, (_, s))| s.width + if i > 0 { indent } else { 0.0 })
            .fold(0.0, f32::max)
            + 2.0 * READOUT_PAD;
        let height = line_h * lines.len() as f32 + 2.0 * READOUT_PAD;
        let mut left = x + 10.0;
        if left + width > plot.right() {
            left = x - 10.0 - width;
        }
        let rect = Rect::new(origin.x + left.max(0.0), origin.y + plot.y, width, height);
        let fill = cx.color(Role::Surface);
        let border = Border {
            width: 1.0,
            color: cx.color(Role::Separator),
        };
        cx.floating_surface(rect, 6.0, fill, border);
        let (text, muted) = (cx.color(Role::Text), cx.color(Role::Muted));
        let shown: Vec<usize> = (0..self.series.len())
            .filter(|s| self.is_series_visible(*s))
            .collect();
        for (i, (id, size)) in lines.into_iter().enumerate() {
            let y = rect.y + READOUT_PAD + line_h * i as f32;
            let mut tx = rect.x + READOUT_PAD;
            if i > 0 {
                if let Some(&s) = shown.get(i - 1) {
                    let sy = y + (line_h - m.swatch) / 2.0;
                    let dot = Rect::new(tx, sy, m.swatch, m.swatch);
                    let color = self.series[s].color;
                    cx.rounded_rect(dot, m.swatch / 2.0, color, Border::default());
                }
                tx += indent;
            }
            let color = if i == 0 { muted } else { text };
            cx.text(Rect::new(tx, y, size.width, size.height), id, color);
        }
    }

    fn paint_lines(&self, cx: &mut PaintCx, origin: Point, plot: Rect) {
        let at = |p: Point| Point::new(origin.x + p.x, origin.y + p.y);
        let ground = cx.color(Role::Background);
        for (s, series) in self.series.iter().enumerate() {
            if !self.is_series_visible(s) {
                continue;
            }
            let points: Vec<Option<Point>> = (0..self.labels.len())
                .map(|i| {
                    let v = series.values.get(i).copied().unwrap_or(f64::NAN);
                    v.is_finite()
                        .then(|| Point::new(self.x_of(plot, i), Self::y_of(plot, v)))
                })
                .collect();
            for pair in points.windows(2) {
                if let [Some(a), Some(b)] = pair {
                    cx.line(at(*a), at(*b), LINE_WIDTH, series.color);
                }
            }
            // A value with no neighbour would not show: a dot.
            for (i, p) in points.iter().enumerate() {
                let alone = (i == 0 || points[i - 1].is_none())
                    && points.get(i + 1).is_none_or(Option::is_none);
                if let Some(p) = p
                    && (alone || self.inspected == Some(i))
                {
                    let r = if alone { 2.0 } else { 4.0 };
                    let p = at(*p);
                    let dot = Rect::new(p.x - r, p.y - r, 2.0 * r, 2.0 * r);
                    let ring = Border {
                        width: if alone { 0.0 } else { 2.0 },
                        color: ground,
                    };
                    cx.rounded_rect(dot, r, series.color, ring);
                }
            }
        }
    }
}

impl Widget for HistoryChart {
    fn style(&self) -> Style {
        Style {
            size: LayoutSize {
                width: percent(1.0),
                height: length(self.height),
            },
            flex_shrink: 0.0,
            ..Default::default()
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let bounds = cx.bounds();
        let origin = Point::new(bounds.x, bounds.y);
        let m = Metrics::new(Text::Note.size());
        let muted = cx.color(Role::Muted);
        let grid = cx.color(Role::Separator);

        let top = self.paint_legend(cx, origin, bounds.width, m);
        let ticks: Vec<(TextLayoutId, Size)> = (TICKS.iter().enumerate())
            .map(|(k, v)| self.shape(cx.text_store(), (0, k), &value_text(*v), m.font))
            .collect();
        let axis_w = ticks.iter().map(|(_, s)| s.width).fold(0.0, f32::max);
        let plot = m.plot(bounds.width, bounds.height, top, axis_w);
        self.plot = plot;
        for (v, (id, size)) in TICKS.iter().zip(ticks) {
            let y = origin.y + Self::y_of(plot, *v);
            cx.fill_rect(
                Rect::new(origin.x + plot.x, y.round() - 0.5, plot.width, 1.0),
                grid,
            );
            let r = Rect::new(
                origin.x + axis_w - size.width,
                y - size.height / 2.0,
                size.width,
                size.height,
            );
            cx.text(r, id, muted);
        }

        // Time labels, as many as fit without touching.
        let n = self.labels.len();
        let shaped: Vec<(TextLayoutId, Size)> = (0..n)
            .map(|i| {
                let label = self.labels[i].clone();
                self.shape(cx.text_store(), (1, i), &label, m.font)
            })
            .collect();
        let centers: Vec<f32> = (0..n).map(|i| self.x_of(plot, i)).collect();
        let widths: Vec<f32> = shaped.iter().map(|(_, s)| s.width).collect();
        let y = plot.bottom() + m.font * 0.7;
        for (i, left) in time_labels(&centers, &widths, bounds.width, m.font) {
            let (id, size) = shaped[i];
            let top = y + (m.row - size.height) / 2.0;
            cx.text(
                Rect::new(origin.x + left, origin.y + top, size.width, size.height),
                id,
                muted,
            );
        }

        if let Some(i) = self.inspected {
            let x = origin.x + self.x_of(plot, i);
            cx.fill_rect(
                Rect::new(x.round() - 0.5, origin.y + plot.y, 1.0, plot.height),
                muted.with_alpha(0.5),
            );
        }
        cx.push_clip(Rect::new(
            origin.x + plot.x - 4.0,
            origin.y + plot.y - 4.0,
            plot.width + 8.0,
            plot.height + 8.0,
        ));
        self.paint_lines(cx, origin, plot);
        cx.pop_clip();
        if let Some(i) = self.inspected {
            let x = self.x_of(plot, i);
            self.paint_readout(cx, origin, plot, x, m);
        }
        if cx.is_focused() {
            let ring = cx.color(Role::FocusRing);
            cx.rounded_rect(
                Rect::new(
                    bounds.x - 3.0,
                    bounds.y - 3.0,
                    bounds.width + 6.0,
                    bounds.height + 6.0,
                ),
                7.0,
                Color::TRANSPARENT,
                Border {
                    width: 3.0,
                    color: ring,
                },
            );
        }
    }

    fn event(&mut self, cx: &mut EventCx, event: &Event) {
        let font = Text::Note.size();
        match event {
            Event::PointerMove { pos } => {
                let p = cx.local(*pos);
                let row = Metrics::new(font).row;
                let inside = self.plot.width > 0.0
                    && p.y >= self.plot.y - 4.0
                    && p.y <= self.plot.bottom() + row + font
                    && p.x >= self.plot.x - 8.0
                    && p.x <= self.plot.right() + 8.0;
                let index = if inside { self.category_at(p.x) } else { None };
                self.inspect(cx, index);
            }
            Event::PointerLeave | Event::HoverChanged(false) => self.inspect(cx, None),
            Event::PointerDown {
                pos,
                button: PointerButton::Primary,
            } => {
                let p = cx.local(*pos);
                if let Some(s) = self.legend.iter().position(|r| r.contains(p)) {
                    self.toggle(cx, s);
                    cx.set_handled();
                } else if p.y >= self.plot.y - 4.0
                    && let Some(i) = self.category_at(p.x)
                {
                    self.inspect(cx, Some(i));
                    cx.set_handled();
                }
            }
            Event::ActivateItem(s) if self.has_legend() && *s < self.series.len() => {
                self.toggle(cx, *s);
                cx.set_handled();
            }
            Event::KeyDown { key, modifiers } if cx.is_focused() => {
                if let Key::Char(c @ '1'..='9') = key
                    && !modifiers.command
                    && self.has_legend()
                {
                    let s = *c as usize - '1' as usize;
                    if s < self.series.len() {
                        self.toggle(cx, s);
                        cx.set_handled();
                    }
                    return;
                }
                let n = self.labels.len();
                if n == 0 {
                    return;
                }
                let index = match (key, self.inspected) {
                    (Key::ArrowLeft, Some(i)) => i.saturating_sub(1),
                    (Key::ArrowRight, Some(i)) => (i + 1).min(n - 1),
                    (Key::ArrowLeft | Key::ArrowRight | Key::End, _) => n - 1,
                    (Key::Home, _) => 0,
                    (Key::Escape, Some(_)) => {
                        self.inspect(cx, None);
                        cx.set_handled();
                        return;
                    }
                    _ => return,
                };
                self.inspect(cx, Some(index));
                cx.set_handled();
            }
            _ => {}
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::Figure)
    }

    fn accessibility(&self, node: &mut accesskit::Node) {
        let mut parts: Vec<String> = (self.series.iter().enumerate())
            .map(|(i, s)| {
                if !self.is_series_visible(i) {
                    return format!("{}: 非表示", s.name);
                }
                let finite = s.values.iter().copied().filter(|v| v.is_finite());
                let (min, max) = finite.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
                    (a.min(v), b.max(v))
                });
                if min > max {
                    format!("{}: 値なし", s.name)
                } else {
                    format!("{}: {}〜{}", s.name, value_text(min), value_text(max))
                }
            })
            .collect();
        if let Some((label, values)) = self.readout().filter(|(_, v)| !v.is_empty()) {
            let values: Vec<String> = values.iter().map(|(n, v)| format!("{n} {v}")).collect();
            parts.push(format!("{label}: {}", values.join("、")));
        }
        node.set_description(parts.join("; "));
    }

    fn accessibility_items(&self) -> Vec<accesskit::Node> {
        if !self.has_legend() {
            return Vec::new();
        }
        (self.series.iter().enumerate())
            .map(|(s, series)| {
                let mut node = accesskit::Node::new(accesskit::Role::CheckBox);
                node.set_label(format!("{} の線を表示", series.name));
                node.set_toggled(accesskit::Toggled::from(self.is_series_visible(s)));
                if let Some(r) = self.legend.get(s) {
                    node.set_bounds(accesskit::Rect {
                        x0: r.x as f64,
                        y0: r.y as f64,
                        x1: r.right() as f64,
                        y1: r.bottom() as f64,
                    });
                }
                node.add_action(accesskit::Action::Click);
                node
            })
            .collect()
    }

    fn removed(&mut self, text: &mut TextStore) {
        for (_, (_, id, _)) in self.texts.drain() {
            text.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chart_text_follows_the_note_role_and_the_plot_makes_room_for_it() {
        let at_100 = Metrics::new(12.0);
        let at_150 = Metrics::new(18.0);
        assert_eq!(at_150.row, 27.0);
        // Bigger text: a shorter plot under the same legend, and narrower
        // beside wider value labels; never outside the widget.
        let small = at_100.plot(600.0, 250.0, 22.0, 30.0);
        let large = at_150.plot(600.0, 250.0, 31.0, 45.0);
        assert!(large.height < small.height && large.width < small.width);
        for p in [small, large] {
            assert!(p.x > 0.0 && p.right() <= 600.0 && p.bottom() <= 250.0);
        }
    }

    #[test]
    fn time_labels_never_touch_even_where_the_last_is_held_inside() {
        // Every one fits by spacing, but the last, held inside the right
        // edge (590 - 35 → 530), would run into the one before (485..555).
        let placed = time_labels(&[100.0, 520.0, 590.0], &[70.0; 3], 600.0, 12.0);
        assert_eq!(placed, vec![(0, 65.0), (1, 485.0)]);
        // Many points: thinned evenly, none touching, all inside.
        let n = 85;
        let centers: Vec<f32> = (0..n).map(|i| 40.0 + 556.0 * i as f32 / 84.0).collect();
        let widths = vec![70.0; n];
        let placed = time_labels(&centers, &widths, 600.0, 12.0);
        assert!(placed.len() > 3);
        for pair in placed.windows(2) {
            let ((a, left_a), (_, left_b)) = (pair[0], pair[1]);
            assert!(left_b >= left_a + widths[a] + 12.0, "{placed:?}");
        }
        assert!(
            placed
                .iter()
                .all(|(i, l)| *l >= 0.0 && l + widths[*i] <= 600.0)
        );
        assert!(time_labels(&[], &[], 600.0, 12.0).is_empty());
        assert_eq!(
            time_labels(&[300.0], &[70.0], 600.0, 12.0),
            vec![(0, 265.0)]
        );
    }

    #[test]
    fn missing_values_read_as_a_dash() {
        assert_eq!(value_text(56.4), "56%");
        assert_eq!(value_text(f64::NAN), "—");
    }
}
