//! The previous findings and the evidence from this run. A missing reply is
//! visible as unverified; finding ids are never matched by name or location.

use noa_gpui_core::style::AlignItems;
use noa_gpui_core::widgets::{Button, Container, ControlSize, Label, Tone};
use noa_gpui_core::{UiTree, WidgetId};

use review::model::recheck::{self, Outcome};
use review::model::types::{FileStatus, Session};

use super::{Action, caption, card, keep_scroll, note, scroll_column, tag};
use crate::chrome::look::{Look, state_mark};

fn tone(outcome: Outcome) -> Tone {
    match outcome {
        Outcome::Resolved => Tone::Success,
        Outcome::Persists => Tone::Critical,
        Outcome::Unverified => Tone::Warning,
        Outcome::OutOfScope => Tone::Neutral,
    }
}

pub(super) fn insert(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    filter: Option<Outcome>,
    has_snapshot: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let list = scroll_column(tree, host, 8.0);
    keep_scroll(tree, list, session, "comparison");
    let Some(comparison) = recheck::compare(session) else {
        note(
            tree,
            list,
            "このレビューには比較元がありません。「同じ設定で再レビュー」から前回の指摘を引き継げます。",
        );
        return;
    };
    caption(
        tree,
        list,
        format!(
            "比較元: {} · {} 件",
            comparison.baseline.parent,
            comparison.findings.len()
        ),
    );
    note(
        tree,
        list,
        format!(
            "前回: {} · {}",
            comparison.baseline.manifest.label,
            recheck::snapshot_version(&comparison.baseline.manifest)
        ),
    );
    note(
        tree,
        list,
        format!(
            "今回: {} · {}",
            session.manifest.label,
            recheck::snapshot_version(&session.manifest)
        ),
    );
    if !comparison
        .baseline
        .same_source(&session.target, &session.manifest)
    {
        note(
            tree,
            list,
            "レビュー対象が前回と異なります。元の対象で確認できない指摘は解消として扱いません。",
        );
    }
    let state = match comparison.round {
        Some(round) if session.verdict().is_some() => format!("R{round} の確定結果"),
        Some(round) => format!("R{round} の暫定結果"),
        None => "このラウンドの確認結果はまだありません".into(),
    };
    note(
        tree,
        list,
        format!("{state}。未検出・未回答は解消の証明になりません。"),
    );

    let filters = tree.insert(
        Some(list),
        Container::wrapping_row(6.0, 6.0).align_items(AlignItems::CENTER),
    );
    let all = tree.insert(
        Some(filters),
        Button::new(format!("すべて {}", comparison.findings.len()))
            .control_size(ControlSize::Small)
            .selected(filter.is_none()),
    );
    tree.set_accessible_label(all, "前回の指摘をすべて表示");
    actions.push((all, Action::FilterComparison(None)));
    for outcome in Outcome::ALL {
        let label = format!("{} {}", outcome.label(), comparison.count(outcome));
        let button = tree.insert(
            Some(filters),
            Button::new(label)
                .control_size(ControlSize::Small)
                .selected(filter == Some(outcome)),
        );
        tree.set_accessible_label(button, format!("前回の指摘: {}で絞り込み", outcome.label()));
        actions.push((button, Action::FilterComparison(Some(outcome))));
    }
    let mut shown = 0;
    for entry in &comparison.findings {
        let outcome = entry.outcome();
        if filter.is_some_and(|wanted| wanted != outcome) {
            continue;
        }
        shown += 1;
        let previous = entry.previous;
        let item = card(tree, list, false);
        let row = tree.insert(
            Some(item),
            Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
        );
        state_mark(tree, row, Look::new(tone(outcome), outcome.label()));
        caption(tree, row, previous.id.clone());
        if previous.must_fix {
            tag(tree, row, "前回の要修正", Tone::Warning);
        }
        tree.insert(
            Some(item),
            Label::new(previous.claim.clone())
                .wrap(true)
                .selectable(true)
                .font_size(crate::appearance::font(13.0))
                .weight(600),
        );
        if let Some(location) = &previous.location {
            note(tree, item, format!("前回の場所: {location}"));
        }
        if !previous.source_version.is_empty() {
            note(
                tree,
                item,
                format!("指摘時の版: {}", previous.source_version),
            );
        }
        note(tree, item, format!("前回の根拠: {}", previous.rationale));
        if let Some(fix) = &previous.fix {
            note(tree, item, format!("前回の修正案: {fix}"));
        }
        match entry.assessment {
            None => note(
                tree,
                item,
                "今回未確認: このラウンドの判定が届いていません。",
            ),
            Some(assessment) => {
                note(tree, item, format!("今回の確認: {}", assessment.rationale));
                for evidence in &assessment.evidence {
                    note(
                        tree,
                        item,
                        format!("今回の根拠: {} — {}", evidence.location, evidence.note),
                    );
                    if has_snapshot {
                        let deleted = session
                            .manifest
                            .file(&evidence.location.path)
                            .is_some_and(|file| file.status == FileStatus::Deleted);
                        if deleted && session.manifest.diff_digest.is_none() {
                            note(tree, item, "削除ファイルの内容は保存されていません。");
                            continue;
                        }
                        let button = tree.insert(
                            Some(item),
                            Button::new(if deleted {
                                "削除を確認できる差分を開く"
                            } else {
                                "根拠のファイルを開く"
                            })
                            .tooltip(evidence.location.to_string())
                            .control_size(ControlSize::Small),
                        );
                        tree.set_accessible_label(
                            button,
                            format!("{} の今回の根拠を開く: {}", previous.id, evidence.location),
                        );
                        actions.push((
                            button,
                            if deleted {
                                Action::OpenSnapshotDiff
                            } else {
                                Action::OpenSnapshot(Some(evidence.location.path.clone()))
                            },
                        ));
                    }
                }
                for id in &assessment.current_findings {
                    let button = tree.insert(
                        Some(item),
                        Button::new(format!("今回の {id} を確認・修正依頼"))
                            .control_size(ControlSize::Small),
                    );
                    tree.set_accessible_label(
                        button,
                        format!("{} に対応する今回の指摘 {id} を開く", previous.id),
                    );
                    actions.push((button, Action::RevealFinding(id.clone())));
                }
            }
        }
    }
    if shown == 0 {
        note(
            tree,
            list,
            if comparison.findings.is_empty() {
                "引き継ぐ有効な指摘はありません。今回の新しい指摘は「指摘」タブで確認できます。"
            } else {
                "この条件に該当する前回の指摘はありません。"
            },
        );
    }
    if !comparison.unlinked_findings.is_empty() {
        caption(
            tree,
            list,
            format!(
                "前回と未対応付けの今回の指摘 {} 件",
                comparison.unlinked_findings.len()
            ),
        );
        note(
            tree,
            list,
            "対応付けがない指摘です。新たに発生した問題とは限りません。",
        );
        for finding in &comparison.unlinked_findings {
            let row = tree.insert(Some(list), Container::wrapping_row(6.0, 4.0));
            let button = tree.insert(
                Some(row),
                Button::new(format!("{} を開く", finding.id)).control_size(ControlSize::Small),
            );
            actions.push((button, Action::RevealFinding(finding.id.clone())));
            note(tree, row, finding.claim.clone());
        }
    }
}
