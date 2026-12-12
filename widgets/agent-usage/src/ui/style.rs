//! Colours, layout helpers and number formatting shared by both tabs.

use noa_gpui_core::style::{
    AlignItems, Dimension, FlexDirection, FlexWrap, JustifyContent, LengthPercentage,
    Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::theme::{MARK_CONTRAST, readable};
use noa_gpui_core::widgets::{Container, Label, Tone, Truncation};
use noa_gpui_core::{
    MeasureCx, MeasureInput, PaintCx, Role, Style, Theme, UiTree, Widget, WidgetId, accesskit,
};
use noa_gpui_scene::{Color, Point, Size};
use noa_gpui_text::TextStore;

use agent_usage::model::{Agent, Severity};

use crate::chrome::series;
use crate::chrome::tag::{grounds, tone_ink};
use crate::chrome::text::Text;

pub const GUTTER: f32 = 16.0;

/// An agent's series index: the same hue for it in every chart and widget.
pub fn agent_series(agent: Agent) -> usize {
    series::of_agent(agent.id())
}

/// An agent's colour for chart lines, bars and swatches in `theme`.
pub fn agent_mark(theme: &Theme, agent: Agent) -> Color {
    series::mark(theme, agent_series(agent))
}

/// Series colour indices for marks that share one chart or bar, each given
/// its owner's hue (an agent's, [`agent_series`]): the first mark of an owner
/// takes the owner's hue, a further one the next hue that no owner and no
/// earlier mark takes, so no two marks look alike while there are hues left.
pub fn distinct_hues(owners: &[usize]) -> Vec<usize> {
    let mut taken: Vec<usize> = Vec::new();
    owners
        .iter()
        .map(|hue| {
            let hue = if taken.contains(hue) {
                (1..=series::COUNT)
                    .map(|k| (hue + k) % series::COUNT)
                    .find(|h| !taken.contains(h) && !owners.contains(h))
                    .or_else(|| {
                        (1..=series::COUNT)
                            .map(|k| (hue + k) % series::COUNT)
                            .find(|h| !taken.contains(h))
                    })
                    .unwrap_or(*hue)
            } else {
                *hue
            };
            taken.push(hue);
            hue
        })
        .collect()
}

/// The state tone of a severity: caution and warning are both a warning.
pub fn severity_tone(severity: Severity) -> Tone {
    match severity {
        Severity::Normal => Tone::Accent,
        Severity::Caution | Severity::Warning => Tone::Warning,
        Severity::Critical => Tone::Critical,
    }
}

/// Text in a severity's colour, readable on every ground of `theme`.
pub fn severity_ink(theme: &Theme, severity: Severity) -> Color {
    tone_ink(theme, severity_tone(severity))
}

/// A gauge's fill for a severity: the accent, then the theme's warning, a
/// warning half way to critical, and critical; each at least 3:1 on every
/// ground of `theme`.
pub fn severity_mark(theme: &Theme, severity: Severity) -> Color {
    let base = match severity {
        Severity::Normal => return theme.accent,
        Severity::Caution => theme.warning,
        Severity::Warning => mix(theme.warning, theme.critical, 0.5),
        Severity::Critical => theme.critical,
    };
    readable(base, theme.text, &grounds(theme), MARK_CONTRAST)
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color::rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

pub fn gap(px: f32) -> LayoutSize<LengthPercentage> {
    LayoutSize {
        width: length(crate::appearance::space(px)),
        height: length(crate::appearance::space(px)),
    }
}

pub fn full() -> LayoutSize<Dimension> {
    LayoutSize {
        width: percent(1.0),
        height: percent(1.0),
    }
}

/// Takes the space left in a flex container, and may shrink to nothing.
pub fn fill() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        ..Default::default()
    }
}

pub fn column(gap_px: f32) -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        gap: gap(gap_px),
        flex_shrink: 0.0,
        ..Default::default()
    }
}

pub fn row(gap_px: f32) -> Style {
    Style {
        flex_direction: FlexDirection::Row,
        align_items: AlignItems::CENTER,
        gap: gap(gap_px),
        flex_shrink: 0.0,
        ..Default::default()
    }
}

/// A row whose children move to the next line when they do not fit side by
/// side; each child keeps at least its `flex_basis` while there is room.
pub fn wrap_row(gap_px: f32) -> Style {
    Style {
        flex_direction: FlexDirection::Row,
        flex_wrap: FlexWrap::Wrap,
        gap: gap(gap_px),
        flex_shrink: 0.0,
        ..Default::default()
    }
}

/// A child of a [`wrap_row`]: `basis` wide where it fits, then a share of
/// the line's spare width by `grow`; it shrinks only on a line of its own.
pub fn wrap_item(basis: f32, grow: f32) -> Style {
    Style {
        flex_grow: grow,
        flex_shrink: 1.0,
        flex_basis: length(basis),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        ..Default::default()
    }
}

/// A rounded card on the surface colour.
pub fn card(tree: &mut UiTree, parent: WidgetId, style: Style) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            padding: LayoutRect::length(crate::appearance::space(12.0)),
            gap: gap(6.0),
            ..style
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator)
        .radius(10.0)
        .clip(true),
    )
}

/// A cell's line of text, cut with an ellipsis where `cut` says to the
/// width the cell gives it, so it never runs into the next column; when cut,
/// its whole text is the tooltip.
pub struct CellText(Label);

impl CellText {
    pub fn new(label: Label, cut: Truncation) -> CellText {
        CellText(label.truncation(cut))
    }

    pub fn text(&self) -> &str {
        self.0.text()
    }

    /// What is drawn: the text, or its cut form.
    pub fn shown_text(&self) -> &str {
        self.0.shown_text()
    }
}

impl Widget for CellText {
    fn style(&self) -> Style {
        self.0.style()
    }

    fn measures(&self) -> bool {
        true
    }

    fn measure(&mut self, cx: &mut MeasureCx, input: MeasureInput) -> Size {
        self.0.measure(cx, input)
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        self.0.paint(cx);
    }

    fn tooltip(&self, _local: Point) -> Option<String> {
        (self.shown_text() != self.text()).then(|| self.text().to_owned())
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        self.0.accessibility_role()
    }

    fn accessibility(&self, node: &mut accesskit::Node) {
        self.0.accessibility(node);
    }

    fn removed(&mut self, text: &mut TextStore) {
        self.0.removed(text);
    }
}

/// A fixed-width cell holding one line, its text at the start or the end,
/// cut at its end when longer than the cell.
pub fn cell(tree: &mut UiTree, parent: WidgetId, width: f32, end: bool, label: Label) -> WidgetId {
    cut_cell(tree, parent, width, end, label, Truncation::Tail)
}

/// [`cell`], the text cut where `cut` says ([`Truncation::Middle`] keeps
/// both ends of a path).
pub fn cut_cell(
    tree: &mut UiTree,
    parent: WidgetId,
    width: f32,
    end: bool,
    label: Label,
    cut: Truncation,
) -> WidgetId {
    let host = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            justify_content: if end {
                JustifyContent::FLEX_END
            } else {
                JustifyContent::FLEX_START
            },
            size: LayoutSize {
                width: length(width),
                height: auto(),
            },
            flex_shrink: 0.0,
            overflow: noa_gpui_core::style::Point {
                x: noa_gpui_core::style::Overflow::Hidden,
                y: noa_gpui_core::style::Overflow::Visible,
            },
            ..Default::default()
        }),
    );
    tree.insert(Some(host), CellText::new(label, cut));
    host
}

pub fn heading(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) -> WidgetId {
    tree.insert(Some(parent), Text::Heading.label(text))
}

/// A note: [`Text::Note`], muted.
pub fn caption(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) -> WidgetId {
    tree.insert(Some(parent), Text::Note.label(text))
}

/// A note that wraps onto further lines in the width it is given.
pub fn note(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) -> WidgetId {
    tree.insert(Some(parent), Text::Note.label(text).wrap(true))
}

pub fn spacer(tree: &mut UiTree, parent: WidgetId) {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_grow: 1.0,
            ..Default::default()
        }),
    );
}

/// "12,345".
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "950", "12.3K", "4.56M", "1.20B".
pub fn tokens(n: u64) -> String {
    let v = n as f64;
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1}K", v / 1e3)
    } else if n < 1_000_000_000 {
        format!("{:.2}M", v / 1e6)
    } else {
        format!("{:.2}B", v / 1e9)
    }
}

/// "$12.34".
pub fn usd(v: f64) -> String {
    if v >= 1000.0 {
        format!("${}", count(v.round() as u64))
    } else {
        format!("${v:.2}")
    }
}

/// "3時間12分", "45分", "0分".
pub fn duration(secs: u64) -> String {
    let (h, m) = (secs / 3600, (secs % 3600) / 60);
    if h > 0 {
        format!("{h}時間{m:02}分")
    } else {
        format!("{m}分")
    }
}

/// "12秒前" / "3分前" / "2時間前" / "4日前".
pub fn ago(at: i64, now: i64) -> String {
    let s = (now - at).max(0);
    if s < 60 {
        format!("{s}秒前")
    } else if s < 3600 {
        format!("{}分前", s / 60)
    } else if s < 86_400 {
        format!("{}時間前", s / 3600)
    } else {
        format!("{}日前", s / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_fills_and_ink_read_on_every_ground_in_both_appearances() {
        use noa_gpui_core::Appearance;
        use noa_gpui_core::theme::{Design, TEXT_CONTRAST, contrast};
        for design in Design::ALL {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let theme = Theme::new(design, appearance);
                let marks: Vec<Color> = [Severity::Caution, Severity::Warning, Severity::Critical]
                    .into_iter()
                    .map(|s| severity_mark(&theme, s))
                    .collect();
                for (mark, ground) in marks.iter().flat_map(|m| grounds(&theme).map(|g| (*m, g))) {
                    let ratio = contrast(mark, ground);
                    assert!(
                        ratio >= MARK_CONTRAST,
                        "{design:?} {appearance:?}: {ratio:.2}"
                    );
                }
                assert!(marks[0] != marks[1] && marks[1] != marks[2], "{marks:?}");
                for severity in [Severity::Caution, Severity::Critical] {
                    let ink = severity_ink(&theme, severity);
                    for ground in grounds(&theme) {
                        assert!(contrast(ink, ground) >= TEXT_CONTRAST);
                    }
                }
            }
        }
    }

    #[test]
    fn marks_sharing_a_chart_take_distinct_hues() {
        // Claude, Codex, then two more agy windows: agy keeps its hue for the
        // first, the second takes a hue no other owner uses.
        let claude = series::of_agent("claude");
        let codex = series::of_agent("codex");
        let agy = series::of_agent("agy");
        let hues = distinct_hues(&[claude, codex, agy, agy]);
        assert_eq!(&hues[..3], &[claude, codex, agy]);
        assert!(![claude, codex, agy].contains(&hues[3]), "{hues:?}");
    }

    #[test]
    fn numbers_format_for_reading() {
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(count(999), "999");
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(12_340), "12.3K");
        assert_eq!(tokens(4_560_000), "4.56M");
        assert_eq!(usd(12.345), "$12.35");
        assert_eq!(duration(3 * 3600 + 12 * 60), "3時間12分");
        assert_eq!(ago(0, 720), "12分前");
    }
}
