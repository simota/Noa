//! The レポート tab: the Markdown report as it stands, drawn as text
//! (headings larger, list items as lines, nested items indented, tables as
//! rows and columns). Media links are shown relative
//! to the judge's reply dir, as the report's own text lists them.

use crate::chrome::text::Text;
use noa_gpui_core::style::{AlignItems, Rect as LayoutRect, Size as LayoutSize, auto, length};
use noa_gpui_core::widgets::{Button, Container, ControlSize};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use verify::model::export;
use verify::model::types::{EvidenceKey, Session};

use super::{Action, keep_scroll, scroll_column};

/// Only references that exist in this session become actions. Markdown
/// paths and external links never become executable commands or URLs.
fn references(line: &str, session: &Session) -> Vec<(String, Action)> {
    let mut found = Vec::new();
    for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/')))
    {
        if token.is_empty() {
            continue;
        }
        let key = EvidenceKey::new(token);
        let action = if session.evidence_item(&key).is_some() {
            Some(Action::ShowEvidence(key))
        } else if session.criterion(token).is_some() {
            Some(Action::InspectCriterion(token.to_owned()))
        } else if session.defect(token).is_some() {
            Some(Action::InspectDefect(token.to_owned()))
        } else if let Some((part, criterion)) = token.split_once('/') {
            session
                .verifiers
                .iter()
                .find(|p| p.id.as_str() == part)
                .filter(|_| session.criterion(criterion).is_some())
                .map(|p| Action::ShowResultEvidence(p.id.clone(), criterion.to_owned()))
        } else {
            None
        };
        if let Some(action) = action {
            if !found.iter().any(|(_, a)| a == &action) {
                found.push((token.to_owned(), action));
            }
        }
    }
    found
}

/// One report line as shown, as Markdown renders its inline marks: a code
/// span (a run of backticks closed by a run of the same length) loses its
/// backticks and keeps its text as written; outside code, `**` pairs that
/// open before text and close after it are dropped, across code spans too.
/// A mark that pairs with nothing is text, and stays.
fn plain(line: &str) -> String {
    // Each char, and whether it is code (never a mark).
    let mut chars: Vec<(char, bool)> = Vec::with_capacity(line.len());
    let src: Vec<char> = line.chars().collect();
    let run = |at: usize| src[at..].iter().take_while(|c| **c == '`').count();
    let mut i = 0;
    while i < src.len() {
        if src[i] != '`' {
            chars.push((src[i], false));
            i += 1;
            continue;
        }
        let n = run(i);
        let mut j = i + n;
        let close = loop {
            match src[j..].iter().position(|c| *c == '`') {
                None => break None,
                Some(k) => {
                    let at = j + k;
                    let m = run(at);
                    if m == n {
                        break Some(at);
                    }
                    j = at + m;
                }
            }
        };
        match close {
            Some(end) => {
                let mut code = &src[i + n..end];
                if code.len() > 2
                    && code[0] == ' '
                    && code[code.len() - 1] == ' '
                    && code.iter().any(|c| *c != ' ')
                {
                    code = &code[1..code.len() - 1];
                }
                chars.extend(code.iter().map(|c| (*c, true)));
                i = end + n;
            }
            None => {
                chars.extend(src[i..i + n].iter().map(|c| (*c, false)));
                i += n;
            }
        }
    }
    // `**` delimiters outside code: an opener has text after it, a closer
    // text before it; a closer pairs with the nearest open opener.
    let mut dropped = vec![false; chars.len()];
    let mut openers: Vec<usize> = Vec::new();
    let mut k = 0;
    while k + 1 < chars.len() {
        if chars[k] != ('*', false) || chars[k + 1] != ('*', false) {
            k += 1;
            continue;
        }
        let before = k.checked_sub(1).map(|b| chars[b].0);
        let after = chars.get(k + 2).map(|c| c.0);
        let can_close = before.is_some_and(|c| !c.is_whitespace());
        let can_open = after.is_some_and(|c| !c.is_whitespace());
        if can_close && let Some(open) = openers.pop() {
            for at in [open, open + 1, k, k + 1] {
                dropped[at] = true;
            }
        } else if can_open {
            openers.push(k);
        }
        k += 2;
    }
    chars
        .iter()
        .zip(dropped)
        .filter(|(_, gone)| !gone)
        .map(|((c, _), _)| *c)
        .collect()
}

pub(super) fn insert(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let list = scroll_column(tree, host, 4.0);
    keep_scroll(tree, list, session, "report");
    let md = export::report_markdown(session, None);
    let mut lines = md.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with('|') {
            let mut rows = vec![line];
            while let Some(next) = lines.next_if(|l| l.starts_with('|')) {
                rows.push(next);
            }
            table(tree, list, &rows, session, actions);
            continue;
        }
        let label = if let Some(rest) = line.strip_prefix("# ") {
            Text::Screen.label(plain(rest))
        } else if let Some(rest) = line.strip_prefix("## ") {
            // A little air above each section.
            tree.insert(
                Some(list),
                noa_gpui_core::widgets::Container::column().padding(crate::appearance::space(4.0)),
            );
            Text::Screen.label(plain(rest))
        } else if let Some(rest) = line.strip_prefix("### ") {
            Text::Heading.label(plain(rest)).wrap(true)
        } else if line.trim().is_empty() {
            continue;
        } else if line.starts_with("  ") {
            // A nested item: indented under its parent, read like any line.
            let depth = (line.len() - line.trim_start().len()) / 2;
            let indent = tree.insert(
                Some(list),
                Container::new(Style {
                    padding: LayoutRect {
                        left: length(crate::appearance::space(16.0) * depth as f32),
                        right: length(0.0),
                        top: length(0.0),
                        bottom: length(0.0),
                    },
                    ..Default::default()
                }),
            );
            tree.insert(
                Some(indent),
                Text::Body
                    .label(plain(line.trim_start()))
                    .wrap(true)
                    .selectable(true),
            );
            links(tree, list, line, session, actions);
            continue;
        } else {
            Text::Body.label(plain(line)).wrap(true)
        };
        tree.insert(Some(list), label.selectable(true));
        links(tree, list, line, session, actions);
    }
}

/// The 「… を確認」 buttons for what `line` refers to.
fn links(
    tree: &mut UiTree,
    list: WidgetId,
    line: &str,
    session: &Session,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let references = references(line, session);
    if references.is_empty() {
        return;
    }
    let row = tree.insert(Some(list), Container::wrapping_row(6.0, 4.0));
    for (label, action) in references {
        let link = tree.insert(
            Some(row),
            Button::new(format!("{label} を確認")).control_size(ControlSize::Small),
        );
        actions.push((link, action));
    }
}

/// A Markdown table's cells: the text between the pipes, trimmed; an
/// escaped pipe (`\\|`) is a pipe in the cell.
fn cells(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row
        .strip_suffix('|')
        .filter(|r| !r.ends_with('\\'))
        .unwrap_or(row);
    let mut out = vec![String::new()];
    let mut chars = row.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                out.last_mut().expect("one cell at least").push('|');
                chars.next();
            }
            '|' => out.push(String::new()),
            c => out.last_mut().expect("one cell at least").push(c),
        }
    }
    out.iter().map(|cell| plain(cell.trim())).collect()
}

/// A delimiter row (`|---|:--:|`): draws nothing.
fn delimiter(row: &str) -> bool {
    cells(row)
        .iter()
        .all(|cell| !cell.is_empty() && cell.chars().all(|c| matches!(c, '-' | ':')))
}

/// A Markdown table as rows of equal columns that wrap, the header row
/// strong; what its rows refer to follows it.
fn table(
    tree: &mut UiTree,
    list: WidgetId,
    rows: &[&str],
    session: &Session,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let grid = tree.insert(
        Some(list),
        Container::column()
            .padding(crate::appearance::space(6.0))
            .background(Role::Surface)
            .border(1.0, Role::Separator)
            .radius(6.0),
    );
    let body: Vec<Vec<String>> = rows
        .iter()
        .filter(|row| !delimiter(row))
        .map(|row| cells(row))
        .collect();
    // A column takes room by its longest text: the statement wide, the
    // marks narrow.
    let columns = body.iter().map(Vec::len).max().unwrap_or(0);
    let weights: Vec<f32> = (0..columns)
        .map(|at| {
            let longest = body
                .iter()
                .filter_map(|row| row.get(at))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(1);
            (longest as f32 / 6.0).clamp(1.0, 6.0)
        })
        .collect();
    let mut header = true;
    for row in &body {
        let line = tree.insert(
            Some(grid),
            Container::row()
                .align_items(AlignItems::START)
                .gap(crate::appearance::space(8.0))
                .padding(crate::appearance::space(4.0))
                .background(if header {
                    Role::SurfaceAlt
                } else {
                    Role::Surface
                }),
        );
        for (at, cell) in row.iter().enumerate() {
            let at = tree.insert(
                Some(line),
                Container::new(Style {
                    flex_grow: weights[at],
                    flex_shrink: 1.0,
                    flex_basis: length(0.0),
                    // Room for an id such as AC-12 on one line.
                    min_size: LayoutSize {
                        width: length(crate::appearance::font(40.0)),
                        height: auto(),
                    },
                    ..Default::default()
                }),
            );
            let label = if header {
                Text::Heading.label(cell.clone())
            } else {
                Text::Body.label(cell.clone())
            };
            tree.insert(Some(at), label.wrap(true).selectable(true));
        }
        header = false;
    }
    let all = rows.join(" ");
    links(tree, list, &all, session, actions);
}

#[cfg(test)]
mod tests {
    use super::{cells, delimiter, plain, references};

    #[test]
    fn a_table_row_splits_at_its_pipes_and_keeps_an_escaped_one() {
        assert_eq!(
            cells("| AC-1 | 必須 | `a \\| b` を **出す** | 不合格 |"),
            ["AC-1", "必須", "a | b を 出す", "不合格"]
        );
        assert!(delimiter("|---|:--:|---|"));
        assert!(!delimiter("| ID | 優先度 |"));
    }

    #[test]
    fn references_link_only_whole_known_ids_and_never_external_paths() {
        use super::Action;
        use verify::model::types::EvidenceKey;
        let session = crate::demo::session();
        let links = references(
            "**AC-1** AC-1x AC-100 D1 D100 `claude/r1/e1` https://example.com/AC-1 AC-1",
            &session,
        );
        assert_eq!(
            links,
            vec![
                ("AC-1".into(), Action::InspectCriterion("AC-1".into())),
                ("D1".into(), Action::InspectDefect("D1".into())),
                (
                    "claude/r1/e1".into(),
                    Action::ShowEvidence(EvidenceKey::new("claude/r1/e1"))
                ),
            ]
        );
    }

    #[test]
    fn the_report_view_drops_only_the_marks_markdown_renders() {
        // (input, as shown) for each form of inline mark.
        let cases = [
            ("- **AC-1** [必須] 新しいタブ", "- AC-1 [必須] 新しいタブ"),
            (
                "- 証跡: `evidence/r1/claude/logs/1.log`",
                "- 証跡: evidence/r1/claude/logs/1.log",
            ),
            ("- コマンド: `a ** b` で再現", "- コマンド: a ** b で再現"),
            ("- 根拠: `x` と `**`", "- 根拠: x と **"),
            ("**D1** は `x**y` を見る", "D1 は x**y を見る"),
            ("``a`b``", "a`b"),
            ("`` `x` ``", "`x`"),
            ("**before `x` after**", "before x after"),
            ("- 根拠: 2 ** 3 を返す", "- 根拠: 2 ** 3 を返す"),
            ("2 ** 3 と 4 ** 5", "2 ** 3 と 4 ** 5"),
            ("- 根拠: a`b", "- 根拠: a`b"),
            ("``a`", "``a`"),
        ];
        for (input, shown) in cases {
            assert_eq!(plain(input), shown, "{input}");
        }
    }
}
