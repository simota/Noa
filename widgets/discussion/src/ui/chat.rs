//! The meeting chat: the pinned brief of the current round with one receipt
//! badge per recipient, then every message of the log (or those about the
//! filtered issue), with issue tags and reply links.

use crate::chrome::series;
use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::Container;
use noa_gpui_core::widgets::{Button, ControlSize, Label, Pressable, Tone, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use discussion::model::types::{Author, IssueId, Message, MsgKind, PartId, RoundKind, Session};

use super::{
    Action, Delivery, author_color, author_name, caption, debate_in_play, gap, is_about,
    keep_scroll, kind_label, part_name, phase_label, spacer, subtree, tag, tail_column,
};
use crate::chrome::emphasis::Emphasis;
use crate::chrome::tag::Tag;

/// The messages the chat shows: all of them, or those about `filter` and
/// its sub-issues.
pub(crate) fn visible<'a>(session: &'a Session, filter: Option<&IssueId>) -> Vec<&'a Message> {
    match filter {
        None => session.messages.iter().collect(),
        Some(root) => {
            let issues = subtree(session, root);
            session
                .messages
                .iter()
                .filter(|m| is_about(session, m, &issues))
                .collect()
        }
    }
}

pub(super) fn insert(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    filter: Option<&IssueId>,
    live: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    brief_bar(tree, host, session, live, actions);
    debate_banner(tree, host, session, actions);
    if let Some(issue) = filter {
        filter_bar(tree, host, session, issue, actions);
    }
    let list = tail_column(tree, host, 8.0);
    let pane = match filter {
        Some(issue) => format!("chat/{issue}"),
        None => "chat".into(),
    };
    keep_scroll(tree, list, session, &pane);
    let messages = visible(session, filter);
    if messages.is_empty() {
        caption(
            tree,
            list,
            if filter.is_some() {
                "この論点に関する発言はまだありません"
            } else {
                "まだ発言はありません。最初のブリーフが届くとここに並びます"
            },
        );
    }
    for message in messages {
        message_card(tree, list, session, message, live, actions);
    }
}

fn bar(tree: &mut UiTree, host: WidgetId, background: Role) -> WidgetId {
    tree.insert(
        Some(host),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_wrap: noa_gpui_core::style::FlexWrap::Wrap,
            align_items: AlignItems::CENTER,
            flex_shrink: 0.0,
            gap: gap(6.0),
            padding: LayoutRect {
                left: length(12.0),
                right: length(12.0),
                top: length(8.0),
                bottom: length(8.0),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(background),
    )
}

/// 📌 The current round's brief: who got it and how far each got.
fn brief_bar(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    live: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let row = bar(tree, host, Role::SurfaceAlt);
    let Some(round) = session.current_round() else {
        caption(tree, row, "ブリーフはまだ送られていません");
        return;
    };
    tree.insert(
        Some(row),
        Label::new(format!("▍ブリーフ R{}", round.no))
            .font_size(crate::appearance::font(13.0))
            .weight(600),
    );
    if let RoundKind::Debate(id) = &round.kind {
        // The debate this round belongs to, and the state it is in now: an
        // ended one is not shown as going on above its verdict.
        let label = debate_label(session, id);
        caption(tree, row, format!("{label}:"));
        if let Some(debate) = session.debate(id) {
            let (state, tone) = super::debate_status(Some(debate.status));
            let shown = super::state(tree, row, state, tone);
            tree.set_accessible_label(shown, format!("{label}: {state}（討論 {id}）"));
        }
    }
    caption(tree, row, phase_label(round.phase));
    if session.waits_to_continue() {
        tag(tree, row, "一時停止中", Tone::Warning);
        caption(tree, row, "介入は次のラウンドのブリーフに入ります");
    }
    for brief in round.briefs.iter().chain(&round.moderator_brief) {
        let delivery = Delivery::of(&brief.receipt);
        let (state, tone) = delivery.tag();
        let name = part_name(&brief.to);
        // A click shows the agent's pane: what it is doing, or the prompt
        // it waits on.
        let link = pane_link(tree, row, &brief.to, live, actions);
        let parent = link.unwrap_or(row);
        let shown = if tone != Tone::Critical {
            let quiet = tree.insert(
                Some(parent),
                Container::row()
                    .align_items(AlignItems::CENTER)
                    .gap(crate::appearance::space(4.0)),
            );
            caption(tree, quiet, name.clone());
            super::state(tree, quiet, state, tone);
            quiet
        } else {
            tag(tree, parent, &format!("{name} {state}"), tone)
        };
        let label = match (&brief.receipt.failed, link) {
            (Some(why), Some(_)) => format!("{name}: {why}（クリックでペインを表示）"),
            (None, Some(_)) => format!("{name} のペインを表示"),
            (Some(why), None) => format!("{name}: {why}"),
            (None, None) => continue,
        };
        tree.set_accessible_label(link.unwrap_or(shown), label);
    }
    // Offered only when the engine would take it (the same rule).
    if !session.closed && !round.retryable().is_empty() {
        spacer(tree, row);
        let retry = tree.insert(
            Some(row),
            Button::new("失敗分を再送").control_size(ControlSize::Small),
        );
        actions.push((retry, Action::Retry));
    }
}

/// A debate waiting for the user, or running: one click away.
fn debate_banner(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let Some(debate) = debate_in_play(session) else {
        return;
    };
    let row = bar(tree, host, Role::Surface);
    let title = session
        .issues
        .get(&debate.issue)
        .map_or(String::new(), |i| i.title.clone());
    let proposed = debate.status == discussion::model::types::DebateStatus::Proposed;
    let (text, button, emphasis) = if proposed {
        (
            format!(
                "Noa が論点 {} の討論を提案しています: {title}",
                debate.issue
            ),
            "確認する",
            Emphasis::Primary,
        )
    } else {
        (
            format!("論点 {} の討論: {title}", debate.issue),
            "討論を表示",
            Emphasis::Normal,
        )
    };
    // The state in the same word as the debate view's.
    let (state, tone) = super::debate_status(Some(debate.status));
    super::state(tree, row, state, tone);
    tree.insert(
        Some(row),
        Label::new(text.clone())
            .font_size(crate::appearance::font(12.0))
            .truncation(Truncation::Tail),
    );
    spacer(tree, row);
    // Return stays with the composer or the next round: the proposal is
    // decided in the debate view, after the sides are seen.
    let open = tree.insert(
        Some(row),
        crate::chrome::emphasis::button(button, emphasis).control_size(ControlSize::Small),
    );
    tree.set_accessible_label(open, format!("{button}: {text}"));
    actions.push((open, Action::ShowDebate(debate.id.clone())));
}

fn filter_bar(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    issue: &IssueId,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let row = bar(tree, host, Role::Surface);
    caption(tree, row, "絞り込み中");
    tag(tree, row, issue.as_str(), Tone::Accent);
    if let Some(found) = session.issues.get(issue) {
        tree.insert(
            Some(row),
            Label::new(found.title.clone())
                .font_size(crate::appearance::font(12.0))
                .truncation(Truncation::Tail),
        );
    }
    spacer(tree, row);
    let clear = tree.insert(
        Some(row),
        crate::chrome::emphasis::button("すべて表示", Emphasis::Quiet)
            .control_size(ControlSize::Small),
    );
    actions.push((clear, Action::ClearFilter));
}

/// One message: author, kind, addressees, issue tags (click to filter),
/// reply links, then the full body.
pub(super) fn message_card(
    tree: &mut UiTree,
    parent: WidgetId,
    session: &Session,
    message: &Message,
    live: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    let question = message.kind == MsgKind::Brief;
    let emphasis = matches!(
        message.kind,
        MsgKind::Summary | MsgKind::Verdict | MsgKind::Conclusion
    );
    let mut card = Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_shrink: 0.0,
        gap: gap(4.0),
        padding: LayoutRect {
            left: length(10.0),
            right: length(10.0),
            top: length(if question { 5.0 } else { 8.0 }),
            bottom: length(if question { 5.0 } else { 8.0 }),
        },
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Default::default()
    })
    .radius(6.0);
    card = match message.kind {
        MsgKind::Brief => card,
        MsgKind::Intervention => card
            .background(Role::SurfaceAlt)
            .border(1.0, Role::Separator),
        _ if emphasis => card
            .background(Role::Surface)
            .border(1.0, series::mark(tree.theme(), series::of_agent("noa"))),
        _ => card.background(Role::Surface),
    };
    let card = tree.insert(Some(parent), card);

    let head = tree.insert(
        Some(card),
        Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
    );
    let author = Label::new(author_name(&message.author))
        .font_size(crate::appearance::font(13.0))
        .weight(600)
        .color(author_color(tree.theme(), session, &message.author));
    let link = match &message.author {
        Author::Part(part) => pane_link(tree, head, part, live, actions),
        Author::User => None,
    };
    if let (Some(link), Author::Part(part)) = (link, &message.author) {
        tree.set_accessible_label(link, format!("{} のペインを表示", part_name(part)));
    }
    tree.insert(Some(link.unwrap_or(head)), author);
    if !message.to.is_empty() {
        caption(
            tree,
            head,
            format!(
                "→ {}",
                message
                    .to
                    .iter()
                    .map(part_name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    caption(tree, head, kind_label(message.kind));
    if !message.issues.is_empty() {
        caption(tree, head, "論点");
    }
    for issue in &message.issues {
        issue_link(tree, head, issue, actions);
    }
    for target in &message.reply_to {
        let who = session
            .message(target)
            .map_or_else(|| target.to_string(), |m| author_name(&m.author));
        caption(tree, head, format!("↪ {who} ({target})"));
    }
    caption(tree, head, format!("R{} · {}", message.round, message.id));

    let verdict = (message.kind == MsgKind::Verdict)
        .then(|| verdict_of(session, message))
        .flatten();
    let body = match verdict {
        Some(verdict) => {
            let (outcome, tone) = super::state_tag(verdict.outcome);
            let row = tree.insert(
                Some(card),
                Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
            );
            super::state(tree, row, outcome, tone);
            verdict.rationale.clone()
        }
        None => match default_question_ja(message) {
            Some(question) => {
                caption(
                    tree,
                    card,
                    "既定の質問（エージェントには英語の原文で届いています）",
                );
                question.to_owned()
            }
            None => message.body.clone(),
        },
    };
    tree.insert(
        Some(card),
        Label::new(body)
            .font_size(crate::appearance::font(if question { 13.0 } else { 14.0 }))
            .color(if question { Role::Muted } else { Role::Text })
            .wrap(true)
            .selectable(true),
    );
    card
}

/// How a debate is named where a person reads it: by the issue it is on.
pub(crate) fn debate_label(session: &Session, id: &discussion::model::types::DebateId) -> String {
    match session.debate(id) {
        Some(debate) => format!("論点 {} の討論", debate.issue),
        None => format!("討論 {id}"),
    }
}

/// The Japanese reading of a question the moderator left to the default
/// (`brief::DEBATE_SIDE_QUESTION` and `DEBATE_OBSERVER_QUESTION`), which the
/// agents get in English.
fn default_question_ja(message: &Message) -> Option<&'static str> {
    use discussion::model::brief::{DEBATE_OBSERVER_QUESTION, DEBATE_SIDE_QUESTION};
    if message.kind != MsgKind::Brief {
        return None;
    }
    match message.body.as_str() {
        DEBATE_SIDE_QUESTION => {
            Some("自分の側の最も強い主張を示し、相手側の直近の論点に答えてください。")
        }
        DEBATE_OBSERVER_QUESTION => Some(
            "討論に足りない点があれば補足してください。補足がなければ、その旨を短く答えてください。",
        ),
        _ => None,
    }
}

/// The verdict a verdict message carries: the engine logs it as
/// `outcome — rationale` with the outcome's English name, which people
/// read from the debate's verdict instead.
fn verdict_of<'a>(
    session: &'a Session,
    message: &Message,
) -> Option<&'a discussion::model::types::Verdict> {
    session
        .debates
        .iter()
        .filter(|debate| message.issues.contains(&debate.issue))
        .filter_map(|debate| debate.verdict.as_ref())
        .find(|verdict| message.body.ends_with(verdict.rationale.as_str()))
}

/// A participant's name or tag (the caller puts it inside): a click brings
/// the participant's pane to the front in Noa. `None` when nothing runs
/// the discussion (`live` false): the name is then plain, not a control.
pub(super) fn pane_link(
    tree: &mut UiTree,
    parent: WidgetId,
    part: &PartId,
    live: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) -> Option<WidgetId> {
    if !live {
        return None;
    }
    let link = tree.insert(Some(parent), Pressable::new(Style::default()).radius(9.0));
    actions.push((link, Action::Focus(part.clone())));
    Some(link)
}

/// The issue's id as a pill that filters the chat to the issue.
pub(super) fn issue_link(
    tree: &mut UiTree,
    parent: WidgetId,
    issue: &IssueId,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    let link = tree.insert(
        Some(parent),
        Pressable::new(Style::default())
            .label(format!("{issue} で絞り込む"))
            .tooltip(format!("論点 {issue} の発言だけを表示"))
            .radius(10.0),
    );
    tree.insert(Some(link), Tag::new(issue.as_str()).tone(Tone::Neutral));
    actions.push((link, Action::Filter(issue.clone())));
    link
}
