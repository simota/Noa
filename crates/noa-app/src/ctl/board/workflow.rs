//! A live view of delegation, using the same pane relationships as the board.
//! Arrows mean that one pane spawned another; they do not imply task
//! dependencies, execution order, or that a completed turn passed review.

use super::*;

/// Below this width, keep the selected worker's card full-width and put its
/// delegation path above it instead of squeezing three cards side by side.
const FLOW_COLUMNS: usize = 90;
const CARD_ROWS: usize = 4;
const FLOW_GAP: usize = 3;
const FAN_CARD_ROWS: usize = 4;
const FAN_MIN_CARD_COLS: usize = 26;
const FAN_CONNECTOR_ROWS: usize = 2;
const FAN_LEAD_ROWS: usize = 4;
const FAN_MIN_LEAD_COLS: usize = 40;
const TRUNK_COLS: usize = 2;
const FAN_RETURN_ROWS: usize = 1;
const FAN_ROWS: usize =
    (FAN_LEAD_ROWS + 2) + FAN_CONNECTOR_ROWS + (FAN_CARD_ROWS + 2) + 1 + (FAN_RETURN_ROWS + 2);
const BAR_COLS: (usize, usize) = (8, 40);
const LOG_NAME_COLS: usize = 16;

/// One styled run of text: in its colour, or bold when it has none.
type Piece = (Option<Ink>, String);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Solid,
    Heavy,
    Dashed,
    HeavyDashed,
}

impl Edge {
    /// The horizontal and vertical strokes, then ┌ ┐ └ ┘.
    fn glyphs(self) -> (char, char, [char; 4]) {
        match self {
            Self::Solid => ('─', '│', ['┌', '┐', '└', '┘']),
            Self::Heavy => ('━', '┃', ['┏', '┓', '┗', '┛']),
            Self::Dashed => ('╌', '┆', ['┌', '┐', '└', '┘']),
            Self::HeavyDashed => ('╍', '┇', ['┏', '┓', '┗', '┛']),
        }
    }

    /// A light line's joint `light` where it meets this edge.
    fn joint(self, light: char) -> char {
        match (self, light) {
            (Self::Heavy | Self::HeavyDashed, '┬') => '┯',
            (Self::Heavy | Self::HeavyDashed, '┴') => '┷',
            _ => light,
        }
    }
}

/// A box whose top border can carry a label on the left and a tag on the
/// right, and whose borders can carry a joint where a connector meets them.
struct Frame {
    edge: Edge,
    border: Ink,
    label: Vec<Piece>,
    tag: Vec<Piece>,
    top: Option<(usize, char)>,
    bottom: Option<(usize, char)>,
    centred: bool,
}

impl Frame {
    fn new(edge: Edge, border: Ink) -> Self {
        Self {
            edge,
            border,
            label: Vec::new(),
            tag: Vec::new(),
            top: None,
            bottom: None,
            centred: false,
        }
    }

    /// `body` in `height` rows inside a frame exactly `cols` wide.
    fn draw(&self, body: &[Vec<Piece>], cols: usize, height: usize) -> Vec<String> {
        let (across, down, [top_left, top_right, bottom_left, bottom_right]) = self.edge.glyphs();
        let inner = cols - 4;
        let mut out = Vec::with_capacity(height + 2);
        out.push(self.border_line(
            (top_left, across, top_right),
            &self.label,
            &self.tag,
            self.top,
            cols,
        ));
        for index in 0..height {
            let mut content = Line::default();
            put(
                &mut content,
                body.get(index).map_or(&[][..], Vec::as_slice),
                inner,
            );
            let before = if self.centred {
                (inner - content.width) / 2
            } else {
                0
            };
            let after = inner - before - content.width;
            let mut line = Line::default();
            line.fg(self.border, &format!("{down} "))
                .plain(&" ".repeat(before));
            line.text.push_str(&content.text);
            line.width += content.width;
            line.plain(&" ".repeat(after))
                .fg(self.border, &format!(" {down}"));
            out.push(line.finish(cols));
        }
        out.push(self.border_line(
            (bottom_left, across, bottom_right),
            &[],
            &[],
            self.bottom,
            cols,
        ));
        out
    }

    fn border_line(
        &self,
        (left, across, right): (char, char, char),
        label: &[Piece],
        tag: &[Piece],
        mark: Option<(usize, char)>,
        cols: usize,
    ) -> String {
        let mut label_text = Line::default();
        put(&mut label_text, label, cols.saturating_sub(6));
        let mut tag_text = Line::default();
        if 3 + label_text.width + 2 + pieces_width(tag) + 3 <= cols {
            put(&mut tag_text, tag, cols);
        }
        let spans = [(2, label_text), (cols - 3 - tag_text.width - 1, tag_text)];
        let mut line = Line::default();
        let mut run = String::from(left);
        let mut x = 1;
        while x < cols - 1 {
            if let Some((_, text)) = spans.iter().find(|(at, text)| *at == x && text.width > 0) {
                line.fg(self.border, &std::mem::take(&mut run)).plain(" ");
                line.text.push_str(&text.text);
                line.width += text.width;
                line.plain(" ");
                x += text.width + 2;
                continue;
            }
            run.push(match mark {
                Some((at, joint)) if at == x => self.edge.joint(joint),
                _ => across,
            });
            x += 1;
        }
        run.push(right);
        line.fg(self.border, &run);
        line.finish(cols)
    }
}

fn pieces_width(pieces: &[Piece]) -> usize {
    pieces.iter().map(|(_, text)| text.width()).sum()
}

/// `pieces` written into `line`, cut with `…` to `room` columns.
fn put(line: &mut Line, pieces: &[Piece], room: usize) {
    let mut left = room;
    for (color, text) in pieces {
        if left == 0 {
            break;
        }
        let text = fit(text, left);
        left -= text.width();
        match color {
            Some(color) => line.fg(*color, &text),
            None => line.bold(&text),
        };
    }
}

struct Card {
    pane: Option<u64>,
    role: String,
    name: String,
    state: String,
    detail: String,
    facts: String,
    context: String,
    color: Ink,
    state_color: Ink,
}

#[derive(Default)]
struct Laid {
    body: Vec<String>,
    /// Where each worker's lines start in `body`, and its group, where the
    /// layout knows them: what a scrolled flow hides is said from these.
    spans: Vec<(usize, Group)>,
    selected_line: Option<usize>,
    selected_start: usize,
    selected_end: usize,
    shows_top_while_selection_fits: bool,
}

impl Laid {
    fn mark_selected(&mut self, start: usize, line: usize) {
        self.selected_start = start;
        self.selected_end = self.body.len();
        self.selected_line = Some(line);
    }
}

impl Board {
    pub(crate) fn open_workflow(&mut self) {
        if self.in_timeline() {
            self.leave_timeline(View::Workflow);
        } else {
            self.view = View::Workflow;
        }
        self.overview = View::Workflow;
        self.result_shown = false;
        self.result_scroll = 0;
        self.past = 0;
    }

    pub(super) fn toggle_workflow(&mut self) {
        if self.view == View::Workflow {
            self.view = View::List;
            self.overview = View::List;
            // The flow shows folded workers too. Reveal the selected one
            // when returning to the list, without changing its number.
            if let Some(pane) = self.selected {
                self.select(pane);
            }
        } else {
            self.open_workflow();
        }
    }

    pub(super) fn focus_orchestrator(&mut self) -> Option<Action> {
        let pane = self
            .orchestrator()
            .and_then(|pane| self.panel(pane))
            .filter(|panel| panel.exit.is_none())
            .map(|panel| panel.pane_id.0);
        if let Some(pane) = pane {
            return Some(Action::Focus(pane));
        }
        self.message = Some(Notice::warn(
            self.lang
                .pick(
                    "移動できるオーケストレーターのペインがありません",
                    "no live orchestrator pane to go to",
                )
                .to_string(),
        ));
        None
    }

    pub(super) fn render_workflow(&self, cols: usize, rows: usize, now: Instant) -> Vec<String> {
        let mut lines = self.header(cols, rows, now);
        let room = rows.saturating_sub(lines.len() + 1);
        let nodes = self.tree();
        if nodes.is_empty() && self.lead().is_none() {
            lines.extend(self.empty_lines(cols, room, now));
            return lines;
        }

        let fans_out =
            self.of.is_some() && !nodes.is_empty() && cols >= FLOW_COLUMNS && room > FAN_ROWS;
        let laid = if fans_out {
            self.fan_body(&nodes, cols, room, now)
        } else {
            self.path_body(&nodes, cols, now)
        };

        // A minimum-height pane still shows the selected worker, not only
        // the top border of a card. Taller panes keep its entire path visible.
        let mut available = room;
        if room >= 4 {
            let picks = self.picks();
            let position = self
                .selected
                .and_then(|selected| picks.iter().position(|pane| *pane == selected))
                .map_or(0, |index| index + 1);
            let title = if fans_out {
                let prefix = self.lang.pick(
                    format!(" 委譲フロー {position}/{}", picks.len()),
                    format!(" Delegation flow {position}/{}", picks.len()),
                );
                let legend = legend(&nodes);
                if legend.is_empty() {
                    prefix
                } else {
                    format!("{prefix} · {legend}")
                }
            } else {
                self.lang.pick(
                    format!(
                        " 委譲フロー {position}/{} · 指揮 → ワーカー → 子ワーカー",
                        picks.len()
                    ),
                    format!(
                        " Delegation flow {position}/{} · orchestrator → worker → child",
                        picks.len()
                    ),
                )
            };
            let mut heading = Line::default();
            heading.fg(BLUE, &fit(&title, cols));
            lines.push(heading.finish(cols));
            available -= 1;
        }
        let Laid {
            body,
            spans,
            selected_line,
            selected_start,
            selected_end,
            shows_top_while_selection_fits,
        } = laid;
        let anchor = selected_line.unwrap_or(0);
        let offset_in = |available: usize| {
            if body.len() <= available
                || (shows_top_while_selection_fits && selected_end <= available)
            {
                0
            } else if selected_end.saturating_sub(selected_start) <= available {
                selected_start.min(body.len().saturating_sub(available))
            } else {
                anchor.min(body.len().saturating_sub(available))
            }
        };
        // A scrolled flow says what it hides above and below, and how many
        // of those need someone, as the list does: a worker waiting on a
        // person is never out of view unsaid.
        let marks = !spans.is_empty() && available >= 6;
        let (mut above, mut below) = (false, false);
        let mut offset = offset_in(available);
        for _ in 0..3 {
            let room = available - above as usize - below as usize;
            offset = offset_in(room);
            let now_above = marks && offset > 0;
            let now_below = marks && offset + room < body.len();
            if (now_above, now_below) == (above, below) {
                break;
            }
            (above, below) = (now_above, now_below);
        }
        let room = available - above as usize - below as usize;
        let hidden = |keep: &dyn Fn(usize) -> bool| {
            let hid: Vec<_> = spans.iter().filter(|span| keep(span.0)).collect();
            let needs = hid.iter().filter(|span| span.1 == Group::Needs).count();
            (hid.len(), needs)
        };
        if above {
            let up = hidden(&|line| line < offset);
            lines.push(more_line("↑", up, 0, cols, self.lang));
        }
        let drawn = body.len().saturating_sub(offset).min(room);
        let body_len = body.len();
        lines.extend(body.into_iter().skip(offset).take(room));
        if below {
            let down = hidden(&|line| line >= offset + room && line < body_len);
            lines.push(more_line("↓", down, 0, cols, self.lang));
        }
        if fans_out && offset == 0 {
            lines.extend(self.log_strip(&nodes, cols, room - drawn, now));
        }
        lines
    }

    fn log_strip(&self, nodes: &[Node<'_>], cols: usize, rows: usize, now: Instant) -> Vec<String> {
        if rows < 3 {
            return Vec::new();
        }
        let mut reports: Vec<(Instant, u64, &Report)> = nodes
            .iter()
            .flat_map(|node| {
                let pane = node.panel.pane_id.0;
                self.history
                    .get(&pane)
                    .into_iter()
                    .flatten()
                    .filter_map(move |report| report.at.map(|at| (at, pane, report)))
            })
            .collect();
        if reports.is_empty() {
            return Vec::new();
        }
        reports.sort_by_key(|(at, pane, report)| (*at, *pane, report.seq));
        let shown = &reports[reports.len().saturating_sub(rows - 2)..];
        let rows: Vec<(String, String, &Report)> = shown
            .iter()
            .map(|(at, pane, report)| (self.report_time(*at, now), self.name(*pane), *report))
            .collect();
        let time_cols = rows
            .iter()
            .map(|(time, ..)| time.width())
            .max()
            .unwrap_or(0);
        let name_cols = rows
            .iter()
            .map(|(_, name, _)| name.width())
            .max()
            .unwrap_or(0)
            .min(LOG_NAME_COLS);
        let body: Vec<Vec<Piece>> = rows
            .iter()
            .map(|(time, name, report)| {
                let mark_color = if self.offline.is_some() {
                    DIM
                } else {
                    report.status.color()
                };
                vec![
                    (Some(DIM), pad(time, time_cols)),
                    (Some(DIM), "  ".to_string()),
                    (None, pad(name, name_cols)),
                    (Some(DIM), "  ".to_string()),
                    (Some(mark_color), report.status.mark().to_string()),
                    (Some(DIM), format!(" {}", clean(&report.detail))),
                ]
            })
            .collect();
        let mut frame = Frame::new(Edge::Solid, BORDER);
        frame.label = vec![(
            Some(DIM),
            self.lang.pick("最近の報告", "Latest reports").to_string(),
        )];
        if self.offline.is_none() {
            frame.tag = vec![(Some(BLUE), self.lang.pick("● 受信中", "● live").to_string())];
        }
        frame.draw(&body, cols, body.len())
    }

    fn report_time(&self, at: Instant, now: Instant) -> String {
        let ago = ago(Some(at), now, self.lang);
        let Some((unix, seen)) = self.wall else {
            return ago;
        };
        let unix = if at >= seen {
            unix as i64 + at.duration_since(seen).as_secs() as i64
        } else {
            unix as i64 - seen.duration_since(at).as_secs() as i64
        };
        let clock = super::timeline::clock(unix + super::timeline::local_offset_at(unix));
        format!("{clock} {ago}")
    }

    fn path_body(&self, nodes: &[Node<'_>], cols: usize, now: Instant) -> Laid {
        let mut laid = Laid::default();
        // The lead can itself hold up every worker. Give it its own card
        // while it needs an answer, including in the narrow layout.
        if let Some(lead) = self.lead() {
            let card = self.flow_lead(Some(lead.pane_id.0), now);
            laid.body.extend(self.flow_card(&card, cols));
            if self.selected == Some(lead.pane_id.0) {
                laid.mark_selected(0, 2);
            }
            laid.spans.push((0, Status::of(lead).group()));
        }
        for node in nodes {
            let cards = self.flow_path(node, now);
            let selected = Some(node.panel.pane_id.0) == self.selected;
            let start = laid.body.len();
            laid.spans.push((start, Status::of(node.panel).group()));
            let line = if cols >= FLOW_COLUMNS {
                let card_cols = (cols - FLOW_GAP * (cards.len() - 1)) / cards.len();
                let drawn: Vec<Vec<String>> = cards
                    .iter()
                    .map(|card| self.flow_card(card, card_cols))
                    .collect();
                for row in 0..CARD_ROWS + 2 {
                    let mut line = String::new();
                    for (index, card) in drawn.iter().enumerate() {
                        if index > 0 {
                            let mut arrow = Line::default();
                            arrow.fg(BORDER, if row == 2 { " → " } else { "   " });
                            line.push_str(&arrow.finish(FLOW_GAP));
                        }
                        line.push_str(&card[row]);
                    }
                    line.push_str(
                        &" ".repeat(cols - card_cols * cards.len() - FLOW_GAP * (cards.len() - 1)),
                    );
                    laid.body.push(line);
                }
                start + 2
            } else {
                // Keep the target's name/state readable in a narrow pane.
                // Ancestors stay in the breadcrumb in actual parent order.
                let ancestors = cards[..cards.len() - 1]
                    .iter()
                    .map(|card| card.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" → ");
                let mut path = Line::default();
                path.plain(" ").fg(
                    DIM,
                    &fit(
                        &format!("{}: {ancestors} ↓", self.lang.pick("委譲元", "from")),
                        cols.saturating_sub(1),
                    ),
                );
                laid.body.push(path.finish(cols));
                laid.body
                    .extend(self.flow_card(cards.last().unwrap(), cols));
                start + 3
            };
            if selected {
                laid.mark_selected(start, line);
            }
        }
        laid
    }

    fn fan_body(&self, nodes: &[Node<'_>], cols: usize, room: usize, now: Instant) -> Laid {
        let mut laid = Laid {
            shows_top_while_selection_fits: true,
            ..Laid::default()
        };
        let (active, settled): (Vec<&Node<'_>>, Vec<&Node<'_>>) =
            nodes.iter().partition(|node| !settled_worker(node));
        let fit = |width: usize| ((width + FLOW_GAP) / (FAN_MIN_CARD_COLS + FLOW_GAP)).max(1);
        let trunk = active.len() > fit(cols);
        let left = if trunk { TRUNK_COLS } else { 0 };
        let grid = cols - left;
        let per_row = fit(grid).min(active.len()).max(1);
        let card_cols = (grid - FLOW_GAP * (per_row - 1)) / per_row;
        let centers = |count: usize| -> Vec<usize> {
            (0..count)
                .map(|index| left + index * (card_cols + FLOW_GAP) + card_cols / 2)
                .collect()
        };
        let first_row = active.len().min(per_row);
        let hub = if first_row % 2 == 1 {
            centers(first_row)[first_row / 2]
        } else {
            left + grid / 2
        };

        let mut lead = self.flow_lead(self.of, now);
        lead.context = group_tally(nodes);
        let lead_cols = if active.is_empty() {
            FAN_MIN_LEAD_COLS
        } else {
            card_cols.max(FAN_MIN_LEAD_COLS)
        }
        .min(cols);
        let lead_left = hub.saturating_sub(lead_cols / 2).min(cols - lead_cols);
        let lead_hub = hub - lead_left;
        let place = |lines: Vec<String>| -> Vec<String> {
            lines
                .into_iter()
                .map(|line| {
                    format!(
                        "{}{line}{}",
                        " ".repeat(lead_left),
                        " ".repeat(cols - lead_left - lead_cols)
                    )
                })
                .collect()
        };
        laid.body
            .extend(place(self.lead_box(&lead, lead_cols, lead_hub)));
        if lead.pane.is_some() && lead.pane == self.selected {
            laid.mark_selected(0, 1);
        }

        let layer = self.state_layer(nodes, cols, hub);
        let card_rows = active.len().div_ceil(per_row).max(1);
        let height =
            FAN_ROWS + (card_rows - 1) * (FAN_CONNECTOR_ROWS + FAN_CARD_ROWS + 2) + settled.len();
        if room > height + layer.len() {
            laid.body.extend(layer);
        }

        let cards: Vec<Card> = active
            .iter()
            .map(|node| self.fan_worker(node, now))
            .collect();
        let chunks: Vec<&[Card]> = cards.chunks(per_row).collect();
        let last = chunks.len().saturating_sub(1);
        for (index, chunk) in chunks.iter().enumerate() {
            let row_centers = centers(chunk.len());
            let continues = trunk && index < last;
            let mut downs = row_centers.clone();
            if continues {
                downs.push(0);
            }
            let from = if index == 0 { hub } else { 0 };
            self.push_dim(&mut laid, &bus(cols, &[from], &downs), cols);
            self.push_dim(&mut laid, &arrows(cols, &row_centers, continues), cols);

            let start = laid.body.len();
            let drawn: Vec<Vec<String>> = chunk
                .iter()
                .map(|card| self.fan_card(card, card_cols, index == last))
                .collect();
            for row in 0..FAN_CARD_ROWS + 2 {
                let mut line = Line::default();
                if trunk {
                    line.fg(DIM, if continues { "│ " } else { "  " });
                }
                let mut text = line.finish(left);
                text.push_str(
                    &drawn
                        .iter()
                        .map(|card| card[row].as_str())
                        .collect::<Vec<_>>()
                        .join(&" ".repeat(FLOW_GAP)),
                );
                text.push_str(
                    &" ".repeat(grid - card_cols * chunk.len() - FLOW_GAP * (chunk.len() - 1)),
                );
                laid.body.push(text);
            }
            if chunk
                .iter()
                .any(|card| card.pane.is_some() && card.pane == self.selected)
            {
                laid.mark_selected(start, start + 1);
            }
            if index == last {
                self.push_dim(&mut laid, &bus(cols, &row_centers, &[hub]), cols);
            }
        }

        let joint = if active.is_empty() { '┴' } else { '▼' };
        laid.body.extend(place(self.return_box(
            nodes,
            &lead,
            lead_cols,
            (lead_hub, joint),
        )));
        for node in settled {
            let start = laid.body.len();
            laid.body.push(self.settled_line(node, cols, now));
            if Some(node.panel.pane_id.0) == self.selected {
                laid.mark_selected(start, start);
            }
        }
        laid
    }

    fn push_dim(&self, laid: &mut Laid, text: &str, cols: usize) {
        let mut line = Line::default();
        line.fg(DIM, text);
        laid.body.push(line.finish(cols));
    }

    fn ink(&self, color: Ink) -> Ink {
        if self.offline.is_some() { DIM } else { color }
    }

    fn lead_box(&self, lead: &Card, cols: usize, hub: usize) -> Vec<String> {
        let selected = lead.pane.is_some() && lead.pane == self.selected;
        let color = self.ink(lead.color);
        let body = [
            vec![(
                Some(color),
                format!(
                    "{} · {}{}",
                    lead.role,
                    if selected { "▶ " } else { "" },
                    lead.name
                ),
            )],
            vec![(Some(DIM), lead.facts.clone())],
            vec![
                (Some(self.ink(lead.state_color)), lead.state.clone()),
                (Some(DIM), format!("  {}", lead.context)),
            ],
            vec![(Some(DIM), lead.detail.clone())],
        ];
        let mut frame = Frame::new(
            if selected {
                Edge::HeavyDashed
            } else {
                Edge::Dashed
            },
            color,
        );
        frame.centred = true;
        frame.bottom = Some((hub, '┬'));
        frame.draw(&body, cols, FAN_LEAD_ROWS)
    }

    /// How many workers stand in each state, as bars of one scale, between
    /// the lead and its workers; nothing when there are none.
    fn state_layer(&self, nodes: &[Node<'_>], cols: usize, hub: usize) -> Vec<String> {
        let total = nodes.len();
        if total == 0 {
            return Vec::new();
        }
        let groups: Vec<(Group, Vec<&Node<'_>>)> = Group::ALL
            .iter()
            .map(|group| {
                let members = nodes
                    .iter()
                    .filter(|node| Status::of(node.panel).group() == *group)
                    .collect::<Vec<_>>();
                (*group, members)
            })
            .filter(|(_, members)| !members.is_empty())
            .collect();
        let title_cols = groups
            .iter()
            .map(|(group, _)| group.title(self.lang).width())
            .max()
            .unwrap_or(0);
        let bar_cols = ((cols - 4) / 3).clamp(BAR_COLS.0, BAR_COLS.1);
        let count_cols = total.to_string().width() * 2 + 1;
        let body: Vec<Vec<Piece>> = groups
            .iter()
            .map(|(group, members)| {
                let color = self.ink(group.color());
                let filled = (members.len() * bar_cols).div_ceil(total);
                let names = members
                    .iter()
                    .map(|node| self.name(node.panel.pane_id.0))
                    .collect::<Vec<_>>()
                    .join(", ");
                vec![
                    (Some(color), format!("{} ", group.mark())),
                    (Some(color), pad(group.title(self.lang), title_cols)),
                    (Some(color), format!("  {}", "█".repeat(filled))),
                    (Some(BORDER), "░".repeat(bar_cols - filled)),
                    (
                        None,
                        format!("  {:>count_cols$}", format!("{}/{total}", members.len())),
                    ),
                    (Some(DIM), format!("  {names}")),
                ]
            })
            .collect();
        let mut frame = Frame::new(Edge::Solid, BORDER);
        frame.label = vec![(
            Some(BLUE),
            self.lang
                .pick("ワーカーの状態", "Worker states")
                .to_string(),
        )];
        frame.tag = vec![(
            Some(DIM),
            self.lang
                .pick(format!("ワーカー {total}"), format!("workers {total}")),
        )];
        frame.top = Some((hub, '┴'));
        frame.bottom = Some((hub, '┬'));
        frame.draw(&body, cols, body.len())
    }

    fn fan_worker(&self, node: &Node<'_>, now: Instant) -> Card {
        let pane = node.panel.pane_id.0;
        let mut card = self.flow_worker(node.panel, matches!(node.branch, Branch::Kid { .. }), now);
        let status = Status::of(node.panel);
        card.state = format!(
            "{} {}",
            status.mark(),
            self.state_text(pane, status, StateForm::Full, now)
        );
        if let Branch::Kid { parent, .. } = node.branch {
            card.role = format!("{} ↳ {}", self.number(pane), self.name(parent));
        }
        card
    }

    /// The bar the workers merge back into: how many are done, and where
    /// their work goes back to.
    fn return_box(
        &self,
        nodes: &[Node<'_>],
        lead: &Card,
        cols: usize,
        top: (usize, char),
    ) -> Vec<String> {
        let group = |group| {
            nodes
                .iter()
                .filter(|node| Status::of(node.panel).group() == group)
                .count()
        };
        let (ended, exited) = (group(Group::Done), group(Group::Exited));
        let done = ended + exited;
        let total = nodes.len();
        let lead_name = &lead.name;
        // An ended response and an exited worker are told apart with the
        // words the board's header uses for them, each counted on its own.
        let mut counts = Vec::new();
        if ended > 0 || exited == 0 {
            counts.push(format!(
                "{} {ended}",
                self.lang.pick("応答終了", "response ended")
            ));
        }
        if exited > 0 {
            counts.push(format!("{} {exited}", self.lang.pick("終了", "exited")));
        }
        let counts = counts.join(" · ");
        // Workers that stopped are no verified success: the bar stays
        // neutral, and says it in words once every one has.
        let (border, color, text) = if done == total {
            (
                DIM,
                DIM,
                self.lang.pick(
                    format!("全員 {counts} → {lead_name} へ戻る"),
                    format!("all: {counts} → back to {lead_name}"),
                ),
            )
        } else {
            (
                lead.color,
                DIM,
                self.lang.pick(
                    format!("{counts} / {total} → {lead_name}"),
                    format!("{counts} of {total} → {lead_name}"),
                ),
            )
        };
        let mut frame = Frame::new(Edge::Dashed, self.ink(border));
        frame.centred = true;
        frame.top = Some(top);
        frame.draw(
            &[vec![(Some(self.ink(color)), text)]],
            cols,
            FAN_RETURN_ROWS,
        )
    }

    fn settled_line(&self, node: &Node<'_>, cols: usize, now: Instant) -> String {
        let pane = node.panel.pane_id.0;
        let status = Status::of(node.panel);
        let color = if self.offline.is_some() {
            DIM
        } else {
            status.color()
        };
        let selected = Some(pane) == self.selected;
        let name = match node.branch {
            Branch::Kid { parent, .. } => format!("{} ↳ {}", self.name(parent), self.name(pane)),
            Branch::Top { .. } => self.name(pane),
        };
        let mut line = Line::default();
        line.plain(" ")
            .fg(color, if selected { "▶ " } else { "  " })
            .plain(&format!("{} ", self.number(pane)))
            .fg(color, status.mark())
            .plain(&format!(" {name}"))
            .fg(
                DIM,
                &format!(" · {}", self.state_text(pane, status, StateForm::Full, now)),
            );
        let detail = clean(&self.last_word(node.panel));
        if !detail.is_empty() {
            line.fg(DIM, &format!(" · {detail}"));
        }
        line.finish(cols)
    }

    fn flow_path(&self, node: &Node<'_>, now: Instant) -> Vec<Card> {
        let mut cards = Vec::new();
        match node.branch {
            Branch::Top { .. } => {
                cards.push(self.flow_lead(node.panel.parent_pane_id.map(|id| id.0), now));
                cards.push(self.flow_worker(node.panel, false, now));
            }
            Branch::Kid { parent, .. } => {
                let parent = self.panel(parent).expect("tree parents are listed");
                cards.push(self.flow_lead(parent.parent_pane_id.map(|id| id.0), now));
                cards.push(self.flow_worker(parent, false, now));
                cards.push(self.flow_worker(node.panel, true, now));
            }
        }
        cards
    }

    fn flow_lead(&self, pane: Option<u64>, now: Instant) -> Card {
        let role = self.lang.pick("◆ 指揮", "◆ Orchestrator").to_string();
        let own = self.orchestrates_itself() && pane == self.me;
        if let Some(panel) = pane.and_then(|pane| self.panel(pane)).filter(|_| !own) {
            let status = Status::of(panel);
            return Card {
                pane,
                role,
                name: if panel.name.trim().is_empty() {
                    pane_word(panel.pane_id.0, self.lang)
                } else {
                    clean(&panel.name)
                },
                state: format!(
                    "{} {}",
                    status.mark(),
                    self.state_text(panel.pane_id.0, status, StateForm::Short, now)
                ),
                detail: clean(&self.last_word(panel)),
                facts: card_facts(self, panel, now),
                context: String::new(),
                color: BLUE,
                state_color: status.color(),
            };
        }
        Card {
            pane,
            role,
            name: if own {
                self.lang.pick("このボード", "this board").to_string()
            } else {
                pane.map_or_else(
                    || self.lang.pick("不明", "unknown").to_string(),
                    |pane| pane_word(pane, self.lang),
                )
            },
            state: if own {
                self.lang.pick("ワーカーを統括", "coordinates workers")
            } else {
                self.lang.pick("ペイン未表示", "pane not listed")
            }
            .to_string(),
            detail: String::new(),
            facts: String::new(),
            context: String::new(),
            color: BLUE,
            state_color: DIM,
        }
    }

    fn flow_worker(&self, panel: &Panel, child: bool, now: Instant) -> Card {
        let pane = panel.pane_id.0;
        let status = Status::of(panel);
        let role = if child {
            self.lang.pick("子ワーカー", "Child worker")
        } else {
            self.lang.pick("ワーカー", "Worker")
        };
        let detail = clean(&self.last_word(panel));
        let detail = if detail.is_empty() {
            match self.insight.task(pane) {
                Some(Task::Sent { text, .. }) => clean(text),
                _ => self.lang.pick("報告なし", "no report yet").to_string(),
            }
        } else {
            detail
        };
        Card {
            pane: Some(pane),
            role: format!("{} {role}", self.number(pane)),
            name: self.name(pane),
            state: format!(
                "{} {}",
                status.mark(),
                self.state_text(pane, status, StateForm::Short, now)
            ),
            detail,
            facts: card_facts(self, panel, now),
            context: worker_place(panel),
            color: status.color(),
            state_color: status.color(),
        }
    }

    fn flow_card(&self, card: &Card, cols: usize) -> Vec<String> {
        let selected = card.pane.is_some() && card.pane == self.selected;
        let color = self.ink(card.color);
        let body = [
            (Some(color), card.role.clone()),
            (
                None,
                format!("{}{}", if selected { "▶ " } else { "" }, card.name),
            ),
            (Some(self.ink(card.state_color)), card.state.clone()),
            (Some(DIM), card.detail.clone()),
        ];
        boxed(
            &body,
            cols,
            CARD_ROWS,
            if selected { color } else { BORDER },
        )
    }

    /// A worker's card in the fan: framed in its state's colour, heavy while
    /// selected, its number on the frame and its name, model, latest word and
    /// state centred inside. The last row joins the line back to the lead.
    fn fan_card(&self, card: &Card, cols: usize, merges: bool) -> Vec<String> {
        let selected = card.pane.is_some() && card.pane == self.selected;
        let color = self.ink(card.color);
        let mut state = vec![(Some(self.ink(card.state_color)), card.state.clone())];
        if !card.context.is_empty() {
            state.push((Some(DIM), format!("  [ {} ]", card.context)));
        }
        let body = [
            vec![(
                None,
                format!("{}{}", if selected { "▶ " } else { "" }, card.name),
            )],
            vec![(Some(color), card.facts.clone())],
            vec![(Some(DIM), card.detail.clone())],
            state,
        ];
        let mut frame = Frame::new(if selected { Edge::Heavy } else { Edge::Solid }, color);
        frame.label = vec![(Some(color), card.role.clone())];
        frame.centred = true;
        if merges {
            frame.bottom = Some((cols / 2, '┬'));
        }
        frame.draw(&body, cols, FAN_CARD_ROWS)
    }
}

fn card_facts(board: &Board, panel: &Panel, now: Instant) -> String {
    let kind = worker_kind(panel);
    (!kind.is_empty())
        .then_some(kind)
        .into_iter()
        .chain(board.spawn_facts(panel, now))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn worker_place(panel: &Panel) -> String {
    panel
        .label
        .as_deref()
        .filter(|label| in_label_worktree(&panel.cwd, label))
        .map(|label| format!("orch/{}", clean(label)))
        .or_else(|| branch_of(panel))
        .unwrap_or_default()
}

fn legend(nodes: &[Node<'_>]) -> String {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for node in nodes {
        let kind = Some(worker_kind(node.panel)).filter(|kind| !kind.is_empty());
        let model = node
            .panel
            .spawn
            .as_ref()
            .and_then(|spawn| model_and_effort(&spawn.argv).0);
        let key = kind.into_iter().chain(model).collect::<Vec<_>>().join(" ");
        if key.is_empty() {
            continue;
        }
        match seen.iter_mut().find(|(known, _)| *known == key) {
            Some((_, count)) => *count += 1,
            None => seen.push((key, 1)),
        }
    }
    seen.iter()
        .map(|(key, count)| format!("{key} ×{count}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn group_tally(nodes: &[Node<'_>]) -> String {
    Group::ALL
        .iter()
        .filter_map(|group| {
            let count = nodes
                .iter()
                .filter(|node| Status::of(node.panel).group() == *group)
                .count();
            (count > 0).then(|| format!("{}{count}", group.mark()))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn settled_worker(node: &Node<'_>) -> bool {
    matches!(Status::of(node.panel).group(), Group::Done | Group::Exited)
}

fn bus(cols: usize, ups: &[usize], downs: &[usize]) -> String {
    let low = ups.iter().chain(downs).copied().min().unwrap_or(0);
    let high = ups.iter().chain(downs).copied().max().unwrap_or(0);
    (0..cols)
        .map(|x| {
            if x < low || x > high {
                return ' ';
            }
            match (ups.contains(&x), downs.contains(&x), x > low, x < high) {
                (true, true, true, true) => '┼',
                (true, true, true, false) => '┤',
                (true, true, false, true) => '├',
                (true, false, true, true) => '┴',
                (true, false, true, false) => '┘',
                (true, false, false, true) => '└',
                (false, true, true, true) => '┬',
                (false, true, true, false) => '┐',
                (false, true, false, true) => '┌',
                (_, _, false, false) => '│',
                (false, false, _, _) => '─',
            }
        })
        .collect()
}

fn arrows(cols: usize, centers: &[usize], trunk: bool) -> String {
    (0..cols)
        .map(|x| {
            if centers.contains(&x) {
                '▼'
            } else if trunk && x == 0 {
                '│'
            } else {
                ' '
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_ipc::{PanelExit, WireId};

    fn panel(id: u64, parent: Option<u64>, label: &str, state: &str) -> Panel {
        serde_json::from_value(serde_json::json!({
            "windowGroupId": "1", "windowId": "1", "paneId": id.to_string(),
            "parentPaneId": parent.map(|id| id.to_string()),
            "name": label, "label": label, "cwd": "/repo", "busy": false,
            "attention": false, "preview": [],
            "agent": {"kind": "claude", "state": state, "seq": 1}
        }))
        .unwrap()
    }

    fn board() -> Board {
        let mut board = Board::new(Some(1), Some(9));
        board.update(
            vec![
                panel(1, None, "lead", "running"),
                panel(2, Some(1), "api", "running"),
                panel(3, Some(2), "api-tests", "permission"),
                panel(4, Some(1), "docs", "finished"),
                panel(7, Some(6), "other-board", "running"),
            ],
            Instant::now(),
        );
        board
    }

    fn plain(line: &str) -> String {
        let mut text = String::new();
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                text.push(ch);
            }
        }
        text
    }

    #[test]
    fn flow_keeps_selection_and_returns_after_details_and_timeline() {
        let mut board = board();
        board.select(3);
        board.key(Key::Char('v'));
        assert_eq!(board.view, View::Workflow);
        assert_eq!(board.selected, Some(3));
        board.key(Key::Enter);
        assert_eq!(board.view, View::Detail(3));
        assert!(plain(&board.render(80, 24, Instant::now())[0]).contains("← フロー"));
        board.key(Key::Esc);
        assert_eq!(board.view, View::Workflow);
        board.key(Key::Char('t'));
        assert!(board.in_timeline());
        board.key(Key::Char('t'));
        assert_eq!(board.view, View::Workflow);
        assert_eq!(board.key(Key::Char('g')), Some(Action::Focus(3)));
        board.key(Key::Char('v'));
        assert_eq!(board.view, View::List);
        assert_eq!(board.selected, Some(3));
    }

    #[test]
    fn flow_navigation_reaches_folded_children_and_finished_workers() {
        let mut board = board();
        board
            .panels
            .iter_mut()
            .find(|panel| panel.pane_id.0 == 3)
            .unwrap()
            .agent
            .as_mut()
            .unwrap()
            .state = Some("running".to_string());
        board.collapsed.insert(2);
        board.open_workflow();
        board.select(2);
        board.key(Key::Char('j'));
        assert_eq!(board.selected, Some(3));
        board.key(Key::Char('j'));
        assert_eq!(board.selected, Some(4));
        board.key(Key::Char('k'));
        assert_eq!(board.selected, Some(3));
        assert!(!board.picks().contains(&7));
    }

    #[test]
    fn delegation_paths_and_selected_worker_fit_narrow_and_wide_panes() {
        let mut board = board();
        board.open_workflow();
        board.select(3);
        for lang in [Lang::Ja, Lang::En] {
            board.lang = lang;
            for cols in [24, 40, 69, 80, 90, 120, 180] {
                for rows in [6, 8, 12, 24, 40] {
                    let screen = board.render(cols, rows, Instant::now());
                    assert_eq!(screen.len(), rows);
                    for line in &screen {
                        assert_eq!(plain(line).width(), cols, "{cols}x{rows}: {line:?}");
                    }
                    let text = screen
                        .iter()
                        .map(|line| plain(line))
                        .collect::<Vec<_>>()
                        .join("\n");
                    assert!(text.contains("▶ api-tests"), "{cols}x{rows}: {text}");
                    assert!(!text.contains("other-board"));
                }
            }
        }
        board.lang = Lang::En;
        let node = board
            .tree()
            .into_iter()
            .find(|node| node.panel.pane_id.0 == 3)
            .unwrap();
        let cards = board.flow_path(&node, Instant::now());
        assert_eq!(
            cards
                .iter()
                .map(|card| card.name.as_str())
                .collect::<Vec<_>>(),
            ["lead", "api", "api-tests"]
        );
        assert_eq!(cards[0].role, "◆ Orchestrator");
        assert!(cards[2].role.contains("Child worker"));
    }

    #[test]
    fn a_selected_lead_is_visible_in_narrow_panes_while_workers_are_present() {
        let mut board = board();
        let mut panels = board.panels.clone();
        panels[0].agent.as_mut().unwrap().state = Some("permission".to_string());
        board.update(panels, Instant::now());
        board.open_workflow();
        board.select(1);
        for (cols, rows) in [(24, 6), (40, 8), (80, 24), (120, 24)] {
            let text = board
                .render(cols, rows, Instant::now())
                .iter()
                .map(|line| plain(line))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains("▶ lead"), "{cols}x{rows}: {text}");
            assert!(text.contains("承認"), "{cols}x{rows}: {text}");
            assert_eq!(board.key(Key::Char('g')), Some(Action::Focus(1)));
        }
    }

    #[test]
    fn closed_workers_leave_the_flow_and_exited_workers_remain_inspectable() {
        let mut board = board();
        board.open_workflow();
        board.select(3);
        board.key(Key::Enter);
        let mut panels = board.panels.clone();
        panels.retain(|panel| panel.pane_id.0 != 3);
        panels
            .iter_mut()
            .find(|panel| panel.pane_id.0 == 2)
            .unwrap()
            .exit = Some(PanelExit { code: Some(1) });
        board.update(panels, Instant::now());
        assert_eq!(board.view, View::Workflow);
        assert!(!board.picks().contains(&3));
        assert!(board.picks().contains(&2));
        board.select(2);
        board.key(Key::Char('s'));
        assert_eq!(board.mode, Mode::Normal);
        assert!(board.message.is_some());
    }

    #[test]
    fn an_empty_flow_can_scroll_its_closed_workers() {
        let mut board = board();
        board.open_workflow();
        board.update(Vec::new(), Instant::now());
        assert!(board.picks().is_empty());
        let before = board.render(80, 6, Instant::now());
        for _ in 0..10 {
            board.key(Key::Char('j'));
        }
        let after = board.render(80, 6, Instant::now());
        assert_ne!(before, after);
        assert!(after.iter().any(|line| plain(line).contains("閉じた")));
        let past = board.past;
        board.key(Key::Char('k'));
        assert!(board.past < past);
    }

    #[test]
    fn orchestrator_shortcut_needs_a_live_scoped_orchestrator() {
        let mut board = board();
        assert_eq!(board.key(Key::Char('o')), Some(Action::Focus(1)));
        board.of = None;
        assert_eq!(board.key(Key::Char('o')), None);
        board.of = Some(1);
        board.panels[0].exit = Some(PanelExit { code: Some(0) });
        assert_eq!(board.key(Key::Char('o')), None);
        board.panels[0].exit = None;
        board
            .timeline
            .set_board_id(Some("bd-000000000000000a".to_string()));
        assert_eq!(board.key(Key::Char('o')), None);
        board.open_workflow();
        assert!(board.picks().is_empty());
        // A malformed cyclic parent list cannot bring a foreign worker back.
        board.panels[0].parent_pane_id = Some(WireId(2));
        assert!(board.picks().is_empty());
    }

    fn screen_text(board: &Board, cols: usize, rows: usize) -> String {
        let screen = board.render(cols, rows, Instant::now());
        assert_eq!(screen.len(), rows);
        for line in &screen {
            assert_eq!(plain(line).width(), cols, "{cols}x{rows}: {line:?}");
        }
        screen
            .iter()
            .map(|line| plain(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn fan_rows_threshold(board: &Board, cols: usize) -> usize {
        board.header(cols, 60, Instant::now()).len() + 1 + FAN_ROWS
    }

    #[test]
    fn wide_tall_panes_fan_out_from_one_lead_box() {
        let mut board = board();
        board.lang = Lang::En;
        board.open_workflow();
        board.select(3);
        let text = screen_text(&board, 140, 40);
        assert_eq!(text.matches("◆ Orchestrator").count(), 1, "{text}");
        assert_eq!(text.matches('▼').count(), 3, "{text}");
        assert_eq!(text.matches('┴').count(), 2, "{text}");
        assert_eq!(text.matches('┬').count(), 4, "{text}");
        assert_eq!(text.matches('┯').count(), 1, "{text}");
        assert!(text.contains("┏━ 2 ↳ api ━"), "{text}");
        assert!(text.contains("─ Worker states ─"), "{text}");
        assert!(text.contains("! needs you"), "{text}");
        assert!(text.contains("1/3  api-tests"), "{text}");
        assert!(text.contains("approval"), "{text}");
        assert!(text.contains("▶ api-tests"), "{text}");
        assert!(text.contains("!1 ●1 ✓1"), "{text}");
        assert!(text.contains("response ended 1 of 3 → lead"), "{text}");
        assert!(
            text.lines()
                .any(|line| line.trim_end() == "   3 ✓ docs · response ended"),
            "{text}"
        );
        assert!(!text.contains("│ docs"), "{text}");
        assert!(!text.contains("other-board"));
        assert!(!text.contains(" → api"), "path arrows drawn: {text}");
        let Rgb { r, g, b } = ink_rgb(DIM);
        let connector = board
            .render(140, 40, Instant::now())
            .into_iter()
            .find(|line| line.contains('▼'))
            .unwrap();
        assert!(
            connector.contains(&format!("\x1b[38;2;{r};{g};{b}m")),
            "{connector:?}"
        );
    }

    #[test]
    fn narrow_short_or_unscoped_panes_keep_the_path_layout() {
        let mut board = board();
        board.lang = Lang::En;
        board.open_workflow();
        board.select(3);
        assert!(!screen_text(&board, 89, 40).contains('▼'));
        let threshold = fan_rows_threshold(&board, 120);
        let short = screen_text(&board, 120, threshold);
        assert!(!short.contains('▼'), "{short}");
        assert!(short.contains(" → "), "{short}");
        let minimum = screen_text(&board, 120, threshold + 1);
        assert!(minimum.contains('▼'), "{minimum}");
        assert!(!minimum.contains("Worker states"), "{minimum}");
        assert!(!screen_text(&board, 120, threshold + 6).contains("Worker states"));
        assert!(screen_text(&board, 120, threshold + 7).contains("Worker states"));
        assert!(screen_text(&board, 90, 24).contains('▼'));
        board.of = None;
        assert!(!screen_text(&board, 140, 40).contains('▼'));
    }

    #[test]
    fn fan_cards_show_only_what_the_panels_report() {
        let mut board = board();
        board.lang = Lang::En;
        board.open_workflow();
        let bare = screen_text(&board, 140, 40);
        assert!(!bare.contains("effort"), "{bare}");
        assert!(!bare.contains("started"), "{bare}");
        assert!(!bare.contains("orch/"), "{bare}");
        assert!(bare.contains("claude"), "{bare}");

        let mut panels = board.panels.clone();
        let api = panels
            .iter_mut()
            .find(|panel| panel.pane_id.0 == 2)
            .unwrap();
        api.cwd = "/src/noa-wt/api".to_string();
        api.spawn = Some(
            serde_json::from_value(serde_json::json!({
                "argv": ["claude", "--model", "opus", "--effort", "high"],
                "startedAt": 100
            }))
            .unwrap(),
        );
        let tests = panels
            .iter_mut()
            .find(|panel| panel.pane_id.0 == 3)
            .unwrap();
        tests.branch = Some("docs-pass".to_string());
        board.update(panels, Instant::now());
        let text = screen_text(&board, 140, 40);
        assert!(text.contains("claude · opus · effort high"), "{text}");
        assert!(text.contains("[ orch/api ]"), "{text}");
        assert!(text.contains("[ docs-pass ]"), "{text}");
    }

    #[test]
    fn fan_scrolls_to_the_selected_card_row() {
        let mut board = Board::new(Some(1), Some(9));
        board.lang = Lang::En;
        let mut panels = vec![panel(1, None, "lead", "running")];
        panels.extend((10..=17).map(|id| {
            let name = format!("w{id}");
            panel(id, Some(1), &name, "running")
        }));
        board.update(panels, Instant::now());
        board.open_workflow();
        board.select(17);
        let text = screen_text(&board, 90, 24);
        assert!(text.contains("▶ w17"), "{text}");
        assert!(!text.contains("◆ Orchestrator"), "{text}");
        board.select(10);
        let text = screen_text(&board, 90, 24);
        assert!(text.contains("▶ w10"), "{text}");
        assert!(text.contains("◆ Orchestrator"), "{text}");
    }

    #[test]
    fn the_return_bar_says_when_every_worker_is_done() {
        let mut board = Board::new(Some(1), Some(9));
        board.lang = Lang::En;
        board.update(
            vec![
                panel(1, None, "lead", "running"),
                panel(2, Some(1), "api", "finished"),
                panel(3, Some(1), "docs", "finished"),
            ],
            Instant::now(),
        );
        board.open_workflow();
        let text = screen_text(&board, 140, 40);
        assert!(
            text.contains("all: response ended 2 → back to lead"),
            "{text}"
        );
        assert!(!text.contains('▼'), "{text}");
        assert!(text.contains("✓ api · response ended"), "{text}");
        assert!(text.contains("✓ docs · response ended"), "{text}");
    }

    #[test]
    fn connector_joins_the_hub_to_every_card_centre() {
        assert_eq!(bus(20, &[10], &[2, 10, 17]), "  ┌───────┼──────┐  ");
        assert_eq!(arrows(20, &[2, 10, 17], false), "  ▼       ▼      ▼  ");
        assert_eq!(bus(20, &[10], &[3, 14]), "   ┌──────┴───┐     ");
        assert_eq!(bus(20, &[1], &[3, 14]), " └─┬──────────┐     ");
        assert_eq!(bus(20, &[10], &[10]), "          │         ");
        assert_eq!(arrows(20, &[10], false), "          ▼         ");
        assert_eq!(bus(20, &[2, 17], &[10]), "  └───────┬──────┘  ");
        assert_eq!(bus(20, &[0], &[0, 5]), "├────┐              ");
        assert_eq!(arrows(20, &[5], true), "│    ▼              ");
    }

    fn report(board: &mut Board, pane: u64, seq: u64, detail: &str, at: Instant) {
        let mut panels = board.panels.clone();
        let agent = panels
            .iter_mut()
            .find(|panel| panel.pane_id.0 == pane)
            .unwrap()
            .agent
            .as_mut()
            .unwrap();
        agent.seq = seq;
        agent.detail = Some(detail.to_string());
        board.update(panels, at);
    }

    fn rendered_at(board: &Board, cols: usize, rows: usize, now: Instant) -> Vec<String> {
        board
            .render(cols, rows, now)
            .iter()
            .map(|line| plain(line))
            .collect()
    }

    fn words(line: &str) -> String {
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_log_strip_lists_dated_reports_oldest_first_below_the_diagram() {
        let start = Instant::now();
        let mut board = board();
        board.lang = Lang::En;
        board.open_workflow();
        assert!(
            !rendered_at(&board, 140, 40, start)
                .join("\n")
                .contains("Latest reports")
        );
        report(
            &mut board,
            2,
            2,
            "mapped the routes",
            start + Duration::from_secs(5),
        );
        report(
            &mut board,
            4,
            2,
            "wrote the guide",
            start + Duration::from_secs(10),
        );
        let screen: Vec<String> = rendered_at(&board, 140, 40, start + Duration::from_secs(20))
            .iter()
            .map(|line| words(line))
            .collect();
        let settled = screen
            .iter()
            .position(|line| line.contains("✓ docs · response ended"))
            .unwrap();
        let rule = screen
            .iter()
            .position(|line| line.contains("Latest reports"))
            .unwrap();
        let older = screen
            .iter()
            .position(|line| line.contains("api ● mapped the routes"))
            .unwrap();
        let newer = screen
            .iter()
            .position(|line| line.contains("docs ✓ wrote the guide"))
            .unwrap();
        assert_eq!(
            (rule, older, newer),
            (settled + 1, settled + 2, settled + 3),
            "{screen:#?}"
        );
        assert!(screen[older].contains("15s ago"), "{}", screen[older]);
        assert!(screen[newer + 1].starts_with('└'), "{screen:#?}");

        let threshold = fan_rows_threshold(&board, 140);
        let tight: Vec<String> =
            rendered_at(&board, 140, threshold + 5, start + Duration::from_secs(20))
                .iter()
                .map(|line| words(line))
                .collect();
        assert!(tight.iter().any(|line| line.contains("Latest reports")));
        assert!(
            tight
                .iter()
                .any(|line| line.contains("docs ✓ wrote the guide"))
        );
        assert!(
            !tight
                .iter()
                .any(|line| line.contains("api ● mapped the routes"))
        );
        let full = rendered_at(&board, 140, threshold + 4, start + Duration::from_secs(20));
        assert!(!full.iter().any(|line| line.contains("Latest reports")));
        let path = rendered_at(&board, 89, 40, start + Duration::from_secs(20));
        assert!(!path.iter().any(|line| line.contains("Latest reports")));
    }

    #[test]
    fn the_diagram_heading_counts_workers_by_kind_and_model() {
        let mut board = board();
        board.lang = Lang::En;
        board.open_workflow();
        let mut panels = board.panels.clone();
        for pane in [2, 4] {
            panels
                .iter_mut()
                .find(|panel| panel.pane_id.0 == pane)
                .unwrap()
                .spawn = Some(
                serde_json::from_value(serde_json::json!({
                    "argv": ["claude", "--model", "opus"], "startedAt": 100
                }))
                .unwrap(),
            );
        }
        board.update(panels, Instant::now());
        let diagram = rendered_at(&board, 140, 40, Instant::now()).join("\n");
        assert!(
            diagram.contains("/3 · claude opus ×2 · claude ×1"),
            "{diagram}"
        );
        let path = rendered_at(&board, 89, 40, Instant::now()).join("\n");
        assert!(path.contains("orchestrator → worker → child"), "{path}");
        assert!(!path.contains("×2"), "{path}");
    }

    #[test]
    fn rows_past_the_first_hang_off_a_trunk_and_the_last_merges_back() {
        let mut board = Board::new(Some(1), Some(9));
        board.lang = Lang::En;
        let mut panels = vec![panel(1, None, "lead", "running")];
        panels.extend((10..=14).map(|id| panel(id, Some(1), &format!("w{id}"), "running")));
        board.update(panels, Instant::now());
        board.open_workflow();
        let screen = rendered_at(&board, 90, 60, Instant::now());
        let arrow_rows: Vec<&String> = screen.iter().filter(|line| line.contains('▼')).collect();
        assert_eq!(arrow_rows.len(), 3, "{screen:#?}");
        assert!(arrow_rows[0].starts_with('│'), "{screen:#?}");
        assert!(!arrow_rows[1].starts_with('│'), "{screen:#?}");
        assert!(arrow_rows[2].trim_start().starts_with('┌'), "{screen:#?}");
        let branch = screen
            .iter()
            .position(|line| line.starts_with('└') && line.contains('┬'))
            .unwrap();
        assert!(screen[branch - 1].starts_with('│'), "{screen:#?}");
        let done = screen
            .iter()
            .position(|line| line.contains("response ended 0 of 5 → lead"))
            .unwrap();
        let hub = screen
            .iter()
            .find(|line| line.contains('┼'))
            .unwrap()
            .chars()
            .position(|ch| ch == '┼')
            .unwrap();
        let merge: Vec<char> = screen[done - 2].chars().collect();
        assert_eq!(merge[hub], '┤', "{}", screen[done - 2]);
        assert!(
            screen[done - 2].trim_start().starts_with('└'),
            "{}",
            screen[done - 2]
        );
        let joint: Vec<char> = screen[done - 1].chars().collect();
        assert_eq!(joint[hub], '▼', "{}", screen[done - 1]);
        for line in board.render(90, 60, Instant::now()) {
            assert_eq!(plain(&line).width(), 90);
        }
    }

    #[test]
    fn the_lead_box_is_compact_and_centred_over_the_hub() {
        let mut board = board();
        board.lang = Lang::En;
        board.open_workflow();
        let screen = rendered_at(&board, 140, 40, Instant::now());
        let top = screen
            .iter()
            .position(|line| line.contains('┌') && line.contains('┐'))
            .unwrap();
        let bottom = top + FAN_LEAD_ROWS + 1;
        assert!(
            screen[top + 1].contains("◆ Orchestrator · lead"),
            "{screen:#?}"
        );
        assert!(screen[top + 3].contains("!1 ●1 ✓1"), "{screen:#?}");
        let column = |line: &str, mark: char| line.chars().position(|ch| ch == mark).unwrap();
        let left = column(&screen[bottom], '└');
        let right = column(&screen[bottom], '┘');
        let hub = column(&screen[bottom + 1], '┴');
        assert!((left + right).abs_diff(2 * hub) <= 2, "{screen:#?}");
        assert!(right - left + 1 < 140 - 2, "{screen:#?}");
    }

    #[test]
    fn dated_reports_show_the_wall_clock_when_the_board_knows_it() {
        let start = Instant::now();
        let mut board = board();
        board.lang = Lang::En;
        board.open_workflow();
        report(
            &mut board,
            2,
            2,
            "mapped the routes",
            start + Duration::from_secs(5),
        );
        board.wall = Some((1_700_000_000, start));
        let unix = 1_700_000_005;
        let clock =
            super::super::timeline::clock(unix + super::super::timeline::local_offset_at(unix));
        let text = words(&rendered_at(&board, 140, 40, start + Duration::from_secs(20)).join("\n"));
        assert!(
            text.contains(&format!("{clock} 15s ago api ● mapped the routes")),
            "{text}"
        );
    }
}
