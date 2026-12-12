//! A native, scrollable canvas. Cards and ports are ordinary accessible controls;
//! only the grid and connections use custom paint.

use super::{Action, style};
use noa_gpui_core::style::{
    FlexDirection, Position, Rect as LayoutRect, Size as LayoutSize, length,
};
use noa_gpui_core::widgets::{Container, Label, Pressable, Tone};

use crate::chrome::look::{Look, state_mark, tone_ink};
use crate::chrome::text::STRONG;
use noa_gpui_core::{PaintCx, Role, Style, UiTree, Widget, WidgetId};
use noa_gpui_scene::Point;
use workflow::model::{Edge, NodeKind, NodeState, Run, WorkflowDefinition};

pub(super) const CARD_W: f32 = 204.0;
pub(super) const CARD_H: f32 = 132.0;
const OVERVIEW_ZOOM: f32 = 0.8;
/// The word a stage with a validation issue carries on the canvas.
pub(super) const FLAGGED: &str = "! 修正が必要";

/// How a connection is drawn. Shape, not colour, tells the states apart:
/// solid once its input was handed over (or while editing), dotted before,
/// and dashed for the change handed straight to the approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stroke {
    Solid,
    Dotted,
    Dashed,
}

impl Stroke {
    /// The (on, off) lengths of one dash in canvas units, or None for a solid line.
    fn pattern(self) -> Option<(f32, f32)> {
        match self {
            Stroke::Solid => None,
            Stroke::Dotted => Some((2.0, 5.0)),
            Stroke::Dashed => Some((8.0, 5.0)),
        }
    }
}

pub(super) struct Wire {
    pub points: Vec<(f32, f32)>,
    pub stroke: Stroke,
    pub handed_over: bool,
}

/// The stroke of `edge`: `handed` is None outside a run, else whether its
/// source finished and handed its output over.
pub(super) fn stroke(auxiliary: bool, handed: Option<bool>) -> Stroke {
    if auxiliary {
        Stroke::Dashed
    } else if handed == Some(false) {
        Stroke::Dotted
    } else {
        Stroke::Solid
    }
}

struct Background {
    size: (f32, f32),
    scale: f32,
    wires: Vec<Wire>,
}
impl Widget for Background {
    fn style(&self) -> Style {
        style::absolute(0.0, 0.0, self.size.0, self.size.1)
    }
    fn paint(&mut self, cx: &mut PaintCx) {
        let origin = cx.bounds();
        let grid = cx.color(Role::Separator);
        let step = 24.0 * self.scale;
        let at =
            |(x, y): (f32, f32)| Point::new(origin.x + x * self.scale, origin.y + y * self.scale);
        let mut x = step;
        while x < self.size.0.min(2400.0) {
            let mut y = step;
            while y < self.size.1.min(2400.0) {
                cx.line(
                    Point::new(origin.x + x, origin.y + y),
                    Point::new(origin.x + x + 1.0, origin.y + y),
                    1.0,
                    grid,
                );
                y += step;
            }
            x += step;
        }
        // Muted ink reads at least 3:1 on the canvas in both appearances.
        let color = cx.color(Role::Muted);
        for wire in &self.wires {
            let width = if wire.handed_over { 2.0 } else { 1.5 };
            for pair in wire.points.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let Some((on, off)) = wire.stroke.pattern() else {
                    cx.line(at(a), at(b), width, color);
                    continue;
                };
                let distance = (b.0 - a.0).abs() + (b.1 - a.1).abs();
                let mut cursor = 0.0;
                while cursor < distance {
                    let t = cursor / distance;
                    let u = (cursor + on).min(distance) / distance;
                    cx.line(
                        at((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)),
                        at((a.0 + (b.0 - a.0) * u, a.1 + (b.1 - a.1) * u)),
                        width,
                        color,
                    );
                    cursor += on + off;
                }
            }
            if let Some(&(x, y)) = wire.points.last() {
                cx.line(at((x - 5.0, y - 4.0)), at((x, y)), 1.5, color);
                cx.line(at((x - 5.0, y + 4.0)), at((x, y)), 1.5, color);
            }
        }
    }
}

pub(super) fn extent(definition: &WorkflowDefinition) -> (f32, f32) {
    definition
        .nodes
        .iter()
        .fold((780.0_f32, 660.0_f32), |(w, h), n| {
            (
                w.max(n.position.x + CARD_W + 48.0),
                h.max(n.position.y + CARD_H + 56.0),
            )
        })
}

pub(super) fn is_direct_change(definition: &WorkflowDefinition, edge: &Edge) -> bool {
    definition.node(&edge.from).map(|n| n.kind) == Some(NodeKind::Implement)
        && definition.node(&edge.to).map(|n| n.kind) == Some(NodeKind::Approval)
}

pub(super) struct Card {
    pub id: String,
    pub widget: WidgetId,
}
pub(super) struct Canvas {
    pub cards: Vec<Card>,
}

pub(super) struct Options<'a> {
    pub definition: &'a WorkflowDefinition,
    pub run: Option<&'a Run>,
    pub selected: Option<&'a str>,
    pub source: Option<&'a str>,
    /// The person's zoom (the toolbar's percentage).
    pub zoom: f32,
    /// The text scale: the whole graph grows with it, so cards keep their
    /// full layout at enlarged text instead of falling back to the overview.
    pub text_scale: f32,
    pub editable: bool,
    pub flagged: &'a [String],
}

/// Font sizes and the layout of one card at a zoom and text scale.
pub(super) struct CardLayout {
    pub overview: bool,
    pub title_size: f32,
    pub detail_size: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub gap: f32,
}

pub(super) fn card_layout(zoom: f32, text_scale: f32, editable: bool) -> CardLayout {
    let scale = zoom * text_scale;
    let note = 12.0 * text_scale;
    let title_size = (16.0 * scale).max(note);
    let detail_size = (12.0 * scale).max(note);
    let title_line = noa_gpui_text::TextStyle::new(title_size).line_height;
    let detail_line = noa_gpui_text::TextStyle::new(detail_size).line_height;
    let gap = (6.0 * scale).max(3.0);
    let pad_y = 10.0 * scale;
    // The heading, the title, two detail lines and the output line.
    let overview = zoom < OVERVIEW_ZOOM
        || title_line + 4.0 * detail_line + 2.0 * pad_y + 3.0 * gap > CARD_H * scale;
    let pad_y = if overview { 6.0 } else { pad_y };
    // The ports sit on the card's left and right edges; text keeps clear of them.
    let port_clearance = port_target(scale) / 2.0 + 4.0;
    let pad_x = if editable {
        (13.0 * scale).max(port_clearance)
    } else if overview {
        6.0
    } else {
        13.0 * scale
    };
    CardLayout {
        overview,
        title_size,
        detail_size,
        pad_x,
        pad_y,
        gap,
    }
}

fn port_target(scale: f32) -> f32 {
    (22.0 * scale).max(style::MIN_CONNECTION_TARGET)
}

pub(super) fn wires(definition: &WorkflowDefinition, run: Option<&Run>, width: f32) -> Vec<Wire> {
    let mut wires = Vec::new();
    for edge in &definition.edges {
        let (Some(from), Some(to)) = (definition.node(&edge.from), definition.node(&edge.to))
        else {
            continue;
        };
        let a = (from.position.x + CARD_W, from.position.y + CARD_H / 2.0);
        let b = (to.position.x, to.position.y + CARD_H / 2.0);
        let auxiliary = is_direct_change(definition, edge);
        let points = if b.0 > a.0 && (a.1 - b.1).abs() < 1.0 {
            vec![a, b]
        } else if auxiliary {
            let x = width - 24.0;
            let y = to.position.y + CARD_H + 26.0;
            vec![a, (x, a.1), (x, y), (b.0 - 20.0, y), (b.0 - 20.0, b.1), b]
        } else if b.1 > a.1 {
            let y = (from.position.y + CARD_H + to.position.y) / 2.0;
            vec![
                a,
                (a.0 + 18.0, a.1),
                (a.0 + 18.0, y),
                (b.0 - 18.0, y),
                (b.0 - 18.0, b.1),
                b,
            ]
        } else {
            let y = from.position.y - 22.0;
            vec![
                a,
                (a.0 + 18.0, a.1),
                (a.0 + 18.0, y),
                (b.0 - 18.0, y),
                (b.0 - 18.0, b.1),
                b,
            ]
        };
        let handed = run.map(|r| {
            r.nodes
                .get(&edge.from)
                .is_some_and(|n| n.state == NodeState::Succeeded)
        });
        wires.push(Wire {
            points,
            stroke: stroke(auxiliary, handed),
            handed_over: handed == Some(true),
        });
    }
    wires
}

pub(super) fn insert(
    tree: &mut UiTree,
    host: WidgetId,
    options: Options<'_>,
    actions: &mut Vec<(WidgetId, Action)>,
) -> Canvas {
    let Options {
        definition,
        run,
        selected,
        source,
        zoom,
        text_scale,
        editable,
        flagged,
    } = options;
    let scale = zoom * text_scale;
    let (w, h) = extent(definition);
    let size = (w * scale, h * scale);
    let canvas = tree.insert(
        Some(host),
        Container::new(Style {
            position: Position::Relative,
            flex_shrink: 0.0,
            size: LayoutSize {
                width: length(size.0),
                height: length(size.1),
            },
            ..Default::default()
        }),
    );
    let wires = wires(definition, run, w);
    tree.insert(Some(canvas), Background { size, scale, wires });
    let layout = card_layout(zoom, text_scale, editable);
    let mut cards = Vec::new();
    for (index, node) in definition.nodes.iter().enumerate() {
        let CardLayout {
            overview,
            title_size,
            detail_size,
            pad_x,
            pad_y,
            gap,
        } = layout;
        let title_line = noa_gpui_text::TextStyle::new(title_size).line_height;
        let detail_line = noa_gpui_text::TextStyle::new(detail_size).line_height;
        let title_lines =
            if overview && 2.0 * title_line + detail_line + gap + 12.0 <= CARD_H * scale {
                2
            } else {
                1
            };
        let port_target = port_target(scale);
        let x = node.position.x * scale;
        let y = node.position.y * scale;
        let is_selected = selected == Some(node.id.as_str());
        let state = run
            .and_then(|r| r.nodes.get(&node.id))
            .map_or(NodeState::Pending, |n| n.state);
        let flag = flagged.contains(&node.id);
        let attention = if flag {
            Some(Tone::Critical)
        } else {
            run.map(|_| style::state_look(state))
                .filter(|look| look.needs_attention())
                .map(|look| look.tone)
        };
        let outer = tree.insert(
            Some(canvas),
            Pressable::new(style::absolute(x, y, CARD_W * scale, CARD_H * scale))
                .label(format!(
                    "{}、{}、{}{}",
                    node.title,
                    node.kind.label(),
                    if flag { FLAGGED } else { state.label() },
                    if is_selected { "、選択中" } else { "" }
                ))
                .tooltip(format!(
                    "{} · {}\n選択すると詳細と担当設定を表示します",
                    node.title,
                    node.kind.description()
                ))
                .selected(is_selected)
                .radius(10.0),
        );
        actions.push((outer, Action::Select(node.id.clone())));
        // Selection is the accent edge all round; a stage that needs a person
        // carries a bar on its left edge and its state word, never a second
        // coloured edge that could be mistaken for the selection.
        let body = tree.insert(
            Some(outer),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                padding: LayoutRect {
                    left: length(pad_x),
                    right: length(pad_x),
                    top: length(pad_y),
                    bottom: length(pad_y),
                },
                gap: LayoutSize {
                    width: length(gap),
                    height: length(gap),
                },
                ..style::root()
            })
            .background(Role::Surface)
            .border(
                if is_selected { 2.0 } else { 1.0 },
                if is_selected {
                    noa_gpui_core::Paint::Role(Role::Accent)
                } else {
                    Role::Separator.into()
                },
            )
            .radius(10.0),
        );
        if let Some(tone) = attention {
            let bar = (4.0 * scale).max(3.0);
            tree.insert(
                Some(outer),
                Container::new(style::absolute(
                    0.0,
                    10.0 * scale,
                    bar,
                    (CARD_H - 20.0) * scale,
                ))
                .background(tone_ink(tree.theme(), tone))
                .radius(bar / 2.0),
            );
        }
        if !overview {
            tree.insert(
                Some(body),
                Label::new(format!("{:02}   {}", index + 1, node.kind.label()))
                    .font_size(detail_size)
                    .weight(STRONG)
                    .color(Role::Muted),
            );
        }
        tree.insert(
            Some(body),
            Label::new(&node.title)
                .font_size(title_size)
                .weight(STRONG)
                .wrap(overview)
                .max_lines(title_lines),
        );
        if run.is_some() {
            let row = tree.insert(Some(body), Container::row());
            state_mark(tree, row, style::state_look(state));
        } else if flag {
            let row = tree.insert(Some(body), Container::row());
            state_mark(tree, row, Look::new(Tone::Critical, FLAGGED));
        } else {
            let detail = if overview {
                // The kind is only worth a line when the name does not already say it.
                (node.kind.label() != node.title).then(|| node.kind.label())
            } else if node.kind == NodeKind::Approval {
                Some("◇  変更と根拠を確認")
            } else if node.kind == NodeKind::PullRequest {
                Some("↗  承認後に公開")
            } else {
                Some(node.kind.description())
            };
            if let Some(detail) = detail {
                tree.insert(
                    Some(body),
                    Label::new(detail)
                        .font_size(detail_size)
                        .color(Role::Muted)
                        .wrap(true)
                        .max_lines(if overview { 1 } else { 2 }),
                );
            }
        }
        if !overview {
            tree.insert(
                Some(body),
                Label::new(format!("{}  →", node.kind.output_kind().label()))
                    .font_size(detail_size)
                    .color(Role::Muted),
            );
        }
        if editable {
            if node.kind != NodeKind::Trigger {
                let input = tree.insert(
                    Some(canvas),
                    Pressable::new(style::absolute(
                        x - port_target / 2.0,
                        y + CARD_H * scale / 2.0 - port_target / 2.0,
                        port_target,
                        port_target,
                    ))
                    .label(format!("{}へ接続", node.title))
                    .tooltip("出力ポートを選び、この入力ポートを選択")
                    .radius(port_target / 2.0),
                );
                tree.insert(
                    Some(input),
                    Label::new("○")
                        .font_size((18.0 * scale).max(14.0 * text_scale))
                        .color(if source.is_some() {
                            Role::Accent
                        } else {
                            Role::Muted
                        }),
                );
                actions.push((input, Action::Connect(node.id.clone())));
            }
            if node.kind != NodeKind::PullRequest {
                let output = tree.insert(
                    Some(canvas),
                    Pressable::new(style::absolute(
                        x + CARD_W * scale - port_target / 2.0,
                        y + CARD_H * scale / 2.0 - port_target / 2.0,
                        port_target,
                        port_target,
                    ))
                    .label(format!("{}から接続", node.title))
                    .selected(source == Some(node.id.as_str()))
                    .tooltip("ここから接続先の入力へドラッグ、または順に選択")
                    .radius(port_target / 2.0),
                );
                tree.insert(
                    Some(output),
                    Label::new("●")
                        .font_size((15.0 * scale).max(14.0 * text_scale))
                        .color(if source == Some(node.id.as_str()) {
                            Role::Accent
                        } else {
                            Role::Muted
                        }),
                );
                actions.push((output, Action::Source(node.id.clone())));
            }
        }
        cards.push(Card {
            id: node.id.clone(),
            widget: outer,
        });
    }
    Canvas { cards }
}
