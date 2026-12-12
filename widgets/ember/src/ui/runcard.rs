//! What a Change run's card says beyond the shared run text: where it works,
//! what it changed, who started it, and the pane actions.

use ember::model::{Message, Role as MessageRole, Run, RunKind, RunStatus};
use ember::reuse::ReuseMode;
use noa_gpui_core::widgets::{Button, Tone};
use noa_gpui_core::{UiTree, WidgetId};

use super::views::{button, label, row};
use super::{Action, excerpt};
use crate::chrome::look::{Look, state_mark};
use crate::chrome::text::Text;

/// The tone of a run's state: the ones that wait on a person are tags in a
/// warning or critical tone; the others are muted words.
fn tone(status: RunStatus) -> Tone {
    match status {
        RunStatus::Failed => Tone::Critical,
        RunStatus::Uncertain => Tone::Warning,
        _ => Tone::Neutral,
    }
}

/// The card's first line: the run's state in its own word, then what kind of run it is.
pub(super) fn heading(tree: &mut UiTree, card: WidgetId, run: &Run, detail: String) {
    let line = row(tree, card);
    state_mark(tree, line, Look::new(tone(run.status), run.status.label()));
    label(tree, line, detail, Text::Note);
}

/// File lines of the diff summary shown on a card.
const STAT_FILES: usize = 5;

/// `…/ember/worktrees/<repo-hash>/run-12`: the last four parts of the path.
pub(super) fn short_path(path: &str) -> String {
    let parts = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.len() <= 4 {
        return path.to_owned();
    }
    format!("…/{}", parts[parts.len() - 4..].join("/"))
}

/// The per-file lines of a `git diff --stat`, at most [`STAT_FILES`], and how
/// many more there were. The last line (the totals) is the headline's job.
pub(super) fn stat_files(stat: &str) -> (Vec<String>, usize) {
    let mut lines = stat
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if lines.last().is_some_and(|line| line.contains("changed")) {
        lines.pop();
    }
    let more = lines.len().saturating_sub(STAT_FILES);
    (
        lines
            .into_iter()
            .take(STAT_FILES)
            .map(|line| excerpt(line, 90))
            .collect(),
        more,
    )
}

/// The conversation message that carries a delegated change's origin.
fn origin_message<'a>(run: &Run, messages: &'a [Message]) -> Option<&'a Message> {
    let from = run.delegated_from.as_deref()?;
    messages
        .iter()
        .find(|message| message.run_id == from && message.role == MessageRole::Assistant)
}

/// Whether a card offers 「ペインを開く」: the service says the pane can be
/// brought forward, and the run is one a person looks in on.
pub(super) fn can_open_pane(run: &Run, focusable: &[String]) -> bool {
    focusable.contains(&run.id)
        && matches!(
            run.status,
            RunStatus::Running
                | RunStatus::CancelRequested
                | RunStatus::Failed
                | RunStatus::Uncertain
        )
}

/// `claude · opus · high`: what a run ran on. Runs from before the agent
/// backend have none.
pub(super) fn ran_on(run: &Run) -> Option<String> {
    let agent = run.agent?;
    let mut parts = vec![agent.command().to_owned()];
    parts.extend(run.setup.model.clone());
    parts.extend(run.setup.effort.clone());
    Some(parts.join(" · "))
}

/// Labels for a run's agent and, for a Change run, its origin, worktree, diff
/// summary and worktree note.
pub(super) fn details(tree: &mut UiTree, card: WidgetId, run: &Run) {
    if let Some(line) = ran_on(run) {
        label(tree, card, line, Text::Note);
    }
    if let Some(origin) = &run.origin {
        label(
            tree,
            card,
            format!(
                "{} · 元の依頼 {}",
                if origin.mode == ReuseMode::Request {
                    "編集して再依頼"
                } else {
                    "結果を参照した依頼"
                },
                excerpt(&origin.run_id, 60)
            ),
            Text::Note,
        );
    }
    if run.kind != RunKind::Change {
        return;
    }
    if run.delegated_from.is_some() {
        label(
            tree,
            card,
            "エンバーが開始 · 会話の依頼から、確認なしで始めた変更です",
            Text::Note,
        );
    }
    if let Some(worktree) = &run.worktree {
        label(
            tree,
            card,
            format!("専用の worktree で作業 · {}", short_path(worktree)),
            Text::Note,
        );
    }
    if let Some(change) = &run.change {
        label(tree, card, excerpt(&change.headline(), 240), Text::Body);
        let (files, more) = stat_files(&change.stat);
        for file in files {
            label(tree, card, file, Text::Note);
        }
        if more > 0 {
            label(tree, card, format!("ほか {more} ファイル"), Text::Note);
        }
    }
    if let Some(change) = &run.change
        && change.head_moved
        && run.status == RunStatus::Uncertain
    {
        label(
            tree,
            card,
            "HEAD が作成時のコミットから動いたため、完了とせず要確認にしています。コミットの内容は差分の確認で見てください。",
            Text::Note,
        );
    }
    if run.held {
        label(
            tree,
            card,
            "エージェントのペインがまだ動いている可能性があります。ペインを閉じるか確認済みにするまで、このリポジトリの新しい変更と、この依頼の削除はできません。",
            Text::Note,
        );
    }
    if let Some(note) = &run.worktree_note {
        label(
            tree,
            card,
            format!("worktree: {}", excerpt(note, 300)),
            Text::Note,
        );
    }
}

/// Buttons for a run: its origin message and its pane.
pub(super) fn controls(
    tree: &mut UiTree,
    controls: WidgetId,
    run: &Run,
    messages: &[Message],
    focusable: &[String],
    actions: &mut Vec<(WidgetId, Action)>,
) {
    if let Some(message) = origin_message(run, messages) {
        button(
            tree,
            controls,
            "開始した会話を見る",
            Action::ReadMessage(message.id.clone()),
            actions,
        );
    }
    if run.held && run.status.terminal() {
        button(
            tree,
            controls,
            "確認済みにする",
            Action::ResolveChange(run.id.clone()),
            actions,
        );
    }
    if can_open_pane(run, focusable) {
        button(
            tree,
            controls,
            "ペインを開く",
            Action::FocusRun(run.id.clone()),
            actions,
        );
    }
    if run.status.terminal() && !run.held {
        button(
            tree,
            controls,
            "依頼を編集して再利用",
            Action::PrepareReuse(run.id.clone(), ReuseMode::Request),
            actions,
        );
        if run.status == RunStatus::Completed && (run.answer.is_some() || run.artifact.is_some()) {
            button(
                tree,
                controls,
                "この結果で依頼",
                Action::PrepareReuse(run.id.clone(), ReuseMode::Result),
                actions,
            );
        }
        if run.kind == RunKind::Change
            && run.worktree_base.is_some()
            && run.worktree.is_some()
            && run.repository.is_some()
        {
            button(
                tree,
                controls,
                "差分を確認",
                Action::ChangePreview(run.id.clone()),
                actions,
            );
        }
    }
}

/// Gives every button in `controls` an accessible name that says what it acts on:
/// a row of 「削除…」 buttons reads as one per card.
pub(super) fn name_controls(tree: &mut UiTree, controls: WidgetId, subject: &str) {
    let subject = excerpt(subject, 60);
    for id in tree.children(controls).to_vec() {
        let title = tree
            .get::<Button>(id)
            .map(|button| button.label().to_owned());
        if let Some(title) = title
            && tree.accessible_label(id).is_none()
        {
            tree.set_accessible_label(id, format!("{title}: {subject}"));
        }
    }
}

/// The handoff button's title: a completed change hands its worktree to
/// Workflow; other results hand over a draft.
pub(super) fn handoff_title(run: &Run) -> &'static str {
    if run.kind == RunKind::Change {
        "Workflow に引き継ぐ"
    } else {
        "開発の引継ぎを準備"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_worktree_path_keeps_its_last_four_parts() {
        assert_eq!(
            short_path(
                "/Users/someone/Library/Application Support/noa/ember/worktrees/3f9a1c/run-12"
            ),
            "…/ember/worktrees/3f9a1c/run-12"
        );
        assert_eq!(
            short_path("/ember/worktrees/h/run-1"),
            "/ember/worktrees/h/run-1"
        );
    }

    #[test]
    fn the_stat_card_lists_a_few_files_and_counts_the_rest() {
        let stat = " a | 1 +\n b | 2 ++\n c | 1 +\n d | 1 +\n e | 1 +\n f | 1 +\n g | 1 +\n 7 files changed, 8 insertions(+)\n";
        let (files, more) = stat_files(stat);
        assert_eq!(files.len(), 5);
        assert_eq!(more, 2);
        assert!(files.iter().all(|line| !line.contains("changed")));
        assert_eq!(stat_files(""), (Vec::new(), 0));
    }

    #[test]
    fn a_run_says_what_it_ran_on() {
        let mut run = Run::default();
        assert_eq!(ran_on(&run), None, "a run from before the agent backend");
        run.agent = Some(ember::model::AgentKind::Codex);
        assert_eq!(ran_on(&run).as_deref(), Some("codex"));
        run.setup = ember::model::AgentSetup::new("gpt-6.2-sol", "high");
        assert_eq!(ran_on(&run).as_deref(), Some("codex · gpt-6.2-sol · high"));
    }

    #[test]
    fn the_pane_button_needs_the_service_and_a_run_worth_looking_in_on() {
        let mut run = Run {
            id: "run-1".into(),
            status: RunStatus::Running,
            ..Default::default()
        };
        assert!(!can_open_pane(&run, &[]), "the service did not offer it");
        assert!(can_open_pane(&run, &["run-1".into()]));
        run.status = RunStatus::Uncertain;
        assert!(can_open_pane(&run, &["run-1".into()]));
        run.status = RunStatus::Completed;
        assert!(!can_open_pane(&run, &["run-1".into()]));
    }
}
