//! The previous findings and the evidence from this run. A missing reply is
//! visible as unverified; finding ids are never matched by name or location.

use crate::chrome::text::Text;
use noa_gpui_core::style::AlignItems;
use noa_gpui_core::widgets::{Button, Container, ControlSize, Tone};
use noa_gpui_core::{UiTree, WidgetId};

use review::model::recheck::{self, Outcome};
use review::model::types::{FileStatus, Millis, Session};

use super::{Action, CardLook, caption, card, keep_scroll, note, scroll_column, tag};
use crate::chrome::look::{Look, state_mark};

fn tone(outcome: Outcome) -> Tone {
    match outcome {
        Outcome::Resolved => Tone::Success,
        Outcome::Persists => Tone::Critical,
        Outcome::Unverified => Tone::Warning,
        Outcome::OutOfScope => Tone::Neutral,
    }
}

/// A snapshot version as a person compares it: the commit's short id and
/// how long ago it was taken (`a71be09 · 3日前`). The whole version, which
/// tells two captures of one commit apart, is the line's accessible name.
fn short_version(version: &str, now: Millis) -> String {
    let (head, rest) = version.split_once('@').unwrap_or((version, ""));
    let head = if head == "snapshot" {
        "スナップショット".to_owned()
    } else {
        head.chars().take(7).collect()
    };
    let taken = rest
        .split_once('-')
        .and_then(|(at, _)| at.parse::<Millis>().ok());
    match taken {
        Some(at) => format!("{head} · {}", super::start::age(now, at)),
        None => head,
    }
}

fn version_note(tree: &mut UiTree, parent: WidgetId, what: &str, version: &str, now: Millis) {
    let line = tree.insert(
        Some(parent),
        Text::Note
            .label(format!("{what} · 版 {}", short_version(version, now)))
            .wrap(true),
    );
    tree.set_accessible_label(line, format!("{what} · 版 {version}"));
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
    let now = super::system_now();
    for (when, manifest) in [
        ("前回", &comparison.baseline.manifest),
        ("今回", &session.manifest),
    ] {
        let version = recheck::snapshot_version(manifest);
        version_note(
            tree,
            list,
            &format!("{when}: {}", manifest.label),
            &version,
            now,
        );
    }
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
        let item = card(tree, list, CardLook::Plain);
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
            Text::Heading
                .label(previous.claim.clone())
                .wrap(true)
                .selectable(true),
        );
        if let Some(location) = &previous.location {
            note(tree, item, format!("前回の場所: {location}"));
        }
        if !previous.source_version.is_empty() {
            version_note(tree, item, "指摘時の版", &previous.source_version, now);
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

#[cfg(test)]
mod version_tests {
    use super::short_version;

    #[test]
    fn a_version_shows_its_commit_and_age() {
        let day = 86_400_000;
        let now = 10 * day;
        assert_eq!(
            short_version(&format!("a71be09d2c@{}-d4bed957825612b9", 7 * day), now),
            "a71be09 · 3日前"
        );
        assert_eq!(
            short_version(&format!("snapshot@{now}-00"), now),
            "スナップショット · たった今"
        );
        assert_eq!(short_version("odd", now), "odd");
    }
}
