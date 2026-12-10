//! A live view of delegation, using the same pane relationships as the board.
//! Arrows mean that one pane spawned another; they do not imply task
//! dependencies, execution order, or that a completed turn passed review.

use super::*;

/// Below this width, keep the selected worker's card full-width and put its
/// delegation path above it instead of squeezing three cards side by side.
const FLOW_COLUMNS: usize = 90;
const CARD_ROWS: usize = 4;
const FLOW_GAP: usize = 3;
const FAN_CARD_ROWS: usize = 6;
const FAN_MIN_CARD_COLS: usize = 26;
const FAN_CONNECTOR_ROWS: usize = 2;
const FAN_ROWS: usize = (FAN_CARD_ROWS + 2) * 2 + FAN_CONNECTOR_ROWS + 1;

struct Card {
    pane: Option<u64>,
    role: String,
    name: String,
    state: String,
    detail: String,
    facts: String,
    context: String,
    color: Rgb,
    state_color: Rgb,
}

#[derive(Default)]
struct Laid {
    body: Vec<String>,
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
        let mut lines = self.header(cols, now);
        let room = rows.saturating_sub(lines.len() + 1);
        let nodes = self.tree();
        if nodes.is_empty() && self.lead().is_none() {
            lines.extend(self.empty_lines(cols, room, now));
            return lines;
        }

        let fans_out =
            self.of.is_some() && !nodes.is_empty() && cols >= FLOW_COLUMNS && room > FAN_ROWS;
        let laid = if fans_out {
            self.fan_body(&nodes, cols, now)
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
            selected_line,
            selected_start,
            selected_end,
            shows_top_while_selection_fits,
        } = laid;
        let anchor = selected_line.unwrap_or(0);
        let offset = if body.len() <= available
            || (shows_top_while_selection_fits && selected_end <= available)
        {
            0
        } else if selected_end.saturating_sub(selected_start) <= available {
            selected_start.min(body.len().saturating_sub(available))
        } else {
            anchor.min(body.len().saturating_sub(available))
        };
        let drawn = body.len().saturating_sub(offset).min(available);
        lines.extend(body.into_iter().skip(offset).take(available));
        if fans_out && offset == 0 {
            lines.extend(self.log_strip(&nodes, cols, available - drawn, now));
        }
        lines
    }

    fn log_strip(&self, nodes: &[Node<'_>], cols: usize, rows: usize, now: Instant) -> Vec<String> {
        if rows < 2 {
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
        let shown = &reports[reports.len().saturating_sub(rows - 1)..];
        let title = self.lang.pick("最近の報告", "Latest reports").to_string();
        let mut lines = vec![rule(cols, &[(Some(DIM), title)], None)];
        for (at, pane, report) in shown {
            let mark_color = if self.offline.is_some() {
                DIM
            } else {
                report.status.color()
            };
            let mut line = Line::default();
            line.plain(" ")
                .fg(DIM, &ago(Some(*at), now, self.lang))
                .plain(" ")
                .plain(&self.name(*pane))
                .plain(" ")
                .fg(mark_color, report.status.mark())
                .plain(" ")
                .fg(DIM, &clean(&report.detail));
            lines.push(line.finish(cols));
        }
        lines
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
        }
        for node in nodes {
            let cards = self.flow_path(node, now);
            let selected = Some(node.panel.pane_id.0) == self.selected;
            let start = laid.body.len();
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

    fn fan_body(&self, nodes: &[Node<'_>], cols: usize, now: Instant) -> Laid {
        let mut laid = Laid {
            shows_top_while_selection_fits: true,
            ..Laid::default()
        };
        let mut lead = self.flow_lead(self.of, now);
        lead.context = group_tally(nodes);
        laid.body.extend(self.fan_card(&lead, cols));
        if lead.pane.is_some() && lead.pane == self.selected {
            laid.mark_selected(0, 2);
        }

        let per_row = ((cols + FLOW_GAP) / (FAN_MIN_CARD_COLS + FLOW_GAP)).clamp(1, nodes.len());
        let card_cols = (cols - FLOW_GAP * (per_row - 1)) / per_row;
        let centers: Vec<usize> = (0..per_row)
            .map(|index| index * (card_cols + FLOW_GAP) + card_cols / 2)
            .collect();
        let hub = if per_row % 2 == 1 {
            centers[per_row / 2]
        } else {
            cols / 2
        };
        for row in fan_connector(cols, hub, &centers) {
            let mut line = Line::default();
            line.fg(DIM, &row);
            laid.body.push(line.finish(cols));
        }

        let cards: Vec<Card> = nodes
            .iter()
            .map(|node| self.fan_worker(node, now))
            .collect();
        for chunk in cards.chunks(per_row) {
            let start = laid.body.len();
            let drawn: Vec<Vec<String>> = chunk
                .iter()
                .map(|card| self.fan_card(card, card_cols))
                .collect();
            for row in 0..FAN_CARD_ROWS + 2 {
                let mut line = drawn
                    .iter()
                    .map(|card| card[row].as_str())
                    .collect::<Vec<_>>()
                    .join(&" ".repeat(FLOW_GAP));
                line.push_str(
                    &" ".repeat(cols - card_cols * chunk.len() - FLOW_GAP * (chunk.len() - 1)),
                );
                laid.body.push(line);
            }
            if chunk
                .iter()
                .any(|card| card.pane.is_some() && card.pane == self.selected)
            {
                laid.mark_selected(start, start + 2);
            }
        }

        laid.body.push(self.return_bar(nodes, &lead.name, cols));
        laid
    }

    fn fan_worker(&self, node: &Node<'_>, now: Instant) -> Card {
        let mut card = self.flow_worker(node.panel, matches!(node.branch, Branch::Kid { .. }), now);
        if let Branch::Kid { parent, .. } = node.branch {
            card.role = format!(
                "{} ↳ {}",
                self.number(node.panel.pane_id.0),
                self.name(parent)
            );
        }
        card
    }

    fn return_bar(&self, nodes: &[Node<'_>], lead: &str, cols: usize) -> String {
        let done = nodes
            .iter()
            .filter(|node| matches!(Status::of(node.panel).group(), Group::Done | Group::Exited))
            .count();
        let (color, text) = if done == nodes.len() {
            (
                GREEN,
                self.lang.pick(
                    format!("└─ 全員完了 → {lead} へ戻る ─┘"),
                    format!("└─ all done → back to {lead} ─┘"),
                ),
            )
        } else {
            let total = nodes.len();
            (
                DIM,
                self.lang.pick(
                    format!("└─ 完了 {done}/{total} → {lead} ─┘"),
                    format!("└─ done {done}/{total} → {lead} ─┘"),
                ),
            )
        };
        let color = if self.offline.is_some() { DIM } else { color };
        let mut line = Line::default();
        line.plain(" ")
            .fg(color, &fit(&text, cols.saturating_sub(1)));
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
                    format!("pane {}", panel.pane_id.0)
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
                    |pane| format!("pane {pane}"),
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
        self.card_box(card, cols, false)
    }

    fn fan_card(&self, card: &Card, cols: usize) -> Vec<String> {
        self.card_box(card, cols, true)
    }

    fn card_box(&self, card: &Card, cols: usize, fanned: bool) -> Vec<String> {
        let selected = card.pane.is_some() && card.pane == self.selected;
        let color = if self.offline.is_some() {
            DIM
        } else {
            card.color
        };
        let state_color = if self.offline.is_some() {
            DIM
        } else {
            card.state_color
        };
        let role = (Some(color), card.role.clone());
        let name = (
            None,
            format!("{}{}", if selected { "▶ " } else { "" }, card.name),
        );
        let state = (Some(state_color), card.state.clone());
        let detail = (Some(DIM), card.detail.clone());
        let (body, rows) = if fanned {
            let facts = (Some(DIM), card.facts.clone());
            let context = (Some(DIM), card.context.clone());
            (
                vec![role, name, facts, state, context, detail],
                FAN_CARD_ROWS,
            )
        } else {
            (vec![role, name, state, detail], CARD_ROWS)
        };
        boxed(&body, cols, rows, if selected { color } else { BORDER })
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

fn fan_connector(cols: usize, hub: usize, centers: &[usize]) -> [String; 2] {
    let low = centers[0].min(hub);
    let high = centers[centers.len() - 1].max(hub);
    let bus: String = (0..cols)
        .map(|x| {
            if x < low || x > high {
                return ' ';
            }
            let up = x == hub;
            let down = centers.contains(&x);
            match (up, down, x > low, x < high) {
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
        .collect();
    let arrows: String = (0..cols)
        .map(|x| if centers.contains(&x) { '▼' } else { ' ' })
        .collect();
    [bus, arrows]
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
        board.header(cols, Instant::now()).len() + 1 + FAN_ROWS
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
        assert!(text.contains('┼'), "{text}");
        assert!(!text.contains("┬┴") && !text.contains("┴┬"), "{text}");
        assert!(text.contains("▶ api-tests"), "{text}");
        assert!(text.contains("↳ api"), "{text}");
        assert!(text.contains("!1 ●1 ✓1"), "{text}");
        assert!(text.contains("└─ done 1/3 → lead ─┘"), "{text}");
        assert!(!text.contains("other-board"));
        assert!(!text.contains(" → api"), "path arrows drawn: {text}");
        let Rgb(r, g, b) = DIM;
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
        assert!(screen_text(&board, 120, threshold + 1).contains('▼'));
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
        let docs = panels
            .iter_mut()
            .find(|panel| panel.pane_id.0 == 4)
            .unwrap();
        docs.branch = Some("docs-pass".to_string());
        board.update(panels, Instant::now());
        let text = screen_text(&board, 140, 40);
        assert!(text.contains("claude · opus · effort high"), "{text}");
        assert!(text.contains("│ orch/api "), "{text}");
        assert!(text.contains("│ docs-pass "), "{text}");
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
        assert!(text.contains("└─ all done → back to lead ─┘"), "{text}");
    }

    #[test]
    fn connector_joins_the_hub_to_every_card_centre() {
        let [bus, arrows] = fan_connector(20, 10, &[2, 10, 17]);
        assert_eq!(bus, "  ┌───────┼──────┐  ");
        assert_eq!(arrows, "  ▼       ▼      ▼  ");
        let [bus, _] = fan_connector(20, 10, &[3, 14]);
        assert_eq!(bus, "   ┌──────┴───┐     ");
        let [bus, _] = fan_connector(20, 1, &[3, 14]);
        assert_eq!(bus, " └─┬──────────┐     ");
        let [bus, arrows] = fan_connector(20, 10, &[10]);
        assert_eq!(bus, "          │         ");
        assert_eq!(arrows, "          ▼         ");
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
        let screen = rendered_at(&board, 140, 40, start + Duration::from_secs(20));
        let bar = screen
            .iter()
            .position(|line| line.contains("└─ done"))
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
            (bar + 1, bar + 2, bar + 3),
            "{screen:#?}"
        );
        assert!(screen[older].contains("15s ago"), "{}", screen[older]);

        let threshold = fan_rows_threshold(&board, 140);
        let tight = rendered_at(&board, 140, threshold + 3, start + Duration::from_secs(20));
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
        let full = rendered_at(&board, 140, threshold + 2, start + Duration::from_secs(20));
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
}
