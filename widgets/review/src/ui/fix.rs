//! 修正を依頼: the card in the right pane that starts a coding agent on
//! fixing findings (the verdict's must-fix ones, the ones the board shows,
//! or the selected one), in a new Noa tab in the review's workdir.

use noa_gpui_core::style::AlignItems;
use noa_gpui_core::widgets::{Button, Container, ControlSize};
use noa_gpui_core::{UiTree, WidgetId};

use review::model::types::AgentKind;

use super::{Action, CardLook, caption, card, note};
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::text::Text;

/// Which findings a fix request takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixScope {
    /// The live findings the verdict must have fixed.
    MustFix,
    /// The findings the board shows with its filters.
    Shown,
    /// One finding (the selected one).
    Finding(String),
}

impl FixScope {
    fn label(&self, n: usize) -> String {
        match self {
            FixScope::MustFix => format!("要修正 {n} 件"),
            FixScope::Shown => format!("表示中の {n} 件"),
            FixScope::Finding(id) => format!("{id} のみ"),
        }
    }
}

/// What the card offers: the agents to pick from and the scopes with how
/// many findings each takes, or why a fix cannot be asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FixOffer {
    Offered {
        kinds: Vec<AgentKind>,
        scopes: Vec<(FixScope, usize)>,
        /// The review is still running: its reviewers read the work tree
        /// the fix changes.
        running: bool,
        primary: bool,
        /// The request waiting for its confirming press: the agent, the
        /// scope and the findings it would take.
        asking: Option<Asking>,
    },
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Asking {
    pub(super) agent: AgentKind,
    pub(super) scope: FixScope,
    pub(super) ids: Vec<String>,
}

/// A fix starts a coding agent that changes the work tree, so a press
/// first says what will start and waits for 修正を始める (or やめる).
pub(super) fn insert(
    tree: &mut UiTree,
    parent: WidgetId,
    offer: &FixOffer,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let c = card(tree, parent, CardLook::Plain);
    tree.insert(Some(c), Text::Heading.label("修正を依頼"));
    let (kinds, scopes, primary, asking) = match offer {
        FixOffer::Unavailable(why) => {
            note(tree, c, why.clone());
            return;
        }
        FixOffer::Offered {
            kinds,
            scopes,
            running,
            primary,
            asking,
        } => {
            if *running {
                note(
                    tree,
                    c,
                    "レビューの実行中です。レビュアーは作業ツリーも参照するため、修正が見えることがあります（判定はスナップショットに基づきます）",
                );
            }
            (kinds, scopes, *primary, asking.as_ref())
        }
    };
    if scopes.is_empty() {
        note(tree, c, "依頼できる指摘はありません");
        return;
    }
    for (scope, n) in scopes {
        let label = scope.label(*n);
        caption(tree, c, label.clone());
        let row = tree.insert(
            Some(c),
            Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
        );
        for (index, &agent) in kinds.iter().enumerate() {
            // While a request waits for its confirming press, that press is
            // the card's one filled button: the one it came from stays plain.
            let lead = primary && asking.is_none() && index == 0 && *scope == FixScope::MustFix;
            let button = tree.insert(
                Some(row),
                emphasis::button(
                    format!("{} で修正…", agent.command()),
                    if lead {
                        Emphasis::Primary
                    } else {
                        Emphasis::Normal
                    },
                )
                .control_size(ControlSize::Small)
                .tooltip(format!(
                    "{} を新しいタブで起動して{label}を直します。押すと確認が出ます",
                    agent.command()
                )),
            );
            tree.set_accessible_label(
                button,
                format!("{} で{label}の修正を依頼（確認あり）", agent.command()),
            );
            actions.push((
                button,
                Action::AskFix {
                    agent,
                    scope: scope.clone(),
                },
            ));
        }
        if let Some(asking) = asking.filter(|a| a.scope == *scope) {
            confirm(tree, c, asking, &label, actions);
        }
    }
    note(
        tree,
        c,
        "新しいタブでエージェントが起動します（自動承認なし）。依頼の内容は作業ディレクトリの .noa/reviews に残ります",
    );
}

/// What the request asked for will do, with 修正を始める and やめる.
fn confirm(
    tree: &mut UiTree,
    parent: WidgetId,
    asking: &Asking,
    label: &str,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let agent = asking.agent.command();
    let box_ = card(tree, parent, CardLook::Raised);
    tree.insert(
        Some(box_),
        Text::Body
            .label(format!(
                "{agent} を新しいタブで起動し、{label}（{}）の修正を始めます。作業ツリーが書き換わります。",
                asking.ids.join(", ")
            ))
            .wrap(true),
    );
    let row = tree.insert(
        Some(box_),
        Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
    );
    let go = tree.insert(
        Some(row),
        emphasis::button(format!("{agent} で修正を始める"), Emphasis::Primary)
            .control_size(ControlSize::Small),
    );
    tree.set_accessible_label(go, format!("{agent} で{label}の修正を始める"));
    actions.push((
        go,
        Action::RequestFix {
            agent: asking.agent,
            scope: asking.scope.clone(),
        },
    ));
    let cancel = tree.insert(
        Some(row),
        Button::new("やめる")
            .control_size(ControlSize::Small)
            .cancel_button(true),
    );
    tree.set_accessible_label(cancel, format!("{agent} への{label}の修正依頼をやめる"));
    actions.push((cancel, Action::CancelFix));
}
