//! Synthetic fixtures. No environment, repository, service, Noa or agent access.

use ember::model::{
    AgentKind, AgentSetup, Artifact, ChangeSummary, ContextSnapshot, Delegation, MemoryEntry,
    Message, NoaStatus, Readiness, Role, Run, RunKind, RunStatus, Scope, State, Tier, View,
};

pub(crate) const KINDS: &[&str] = &[
    "welcome",
    "conversation",
    "requests",
    "memory",
    "settings",
    "error",
    "change",
    "delegated",
    "attention",
];
const TIME: u64 = 1_795_843_200_000;
pub(crate) const DOCUMENT: &str = "# エンバーの設計案\n\n## 最初に届ける体験\n\n一人のエンバーと会話を続け、調査や文書作成を任せる。ウィジェットを閉じても、Noaと端末が稼働している間は依頼が進む。\n\n## 画面\n\n- 会話: 選択したプロジェクトや資料を添えて相談する。\n- 依頼: 進行中の作業、成果物、停止状態を確認する。\n- 記憶: 自分で保存した内容と適用範囲を編集する。\n- 設定: エージェント、通知、Noa との接続を確認する。\n\n## 開発への引継ぎ\n\n開発の仕事はWorkflowの開始画面で内容を確認してから進める。エンバーの文書作成と開発工程はそれぞれの依頼として記録する。\n\nこれは画面確認用のサンプルです。実際の調査結果ではありません。";

pub(crate) fn scope() -> Scope {
    Scope::Project {
        root: "/workspace/Noa".into(),
    }
}

pub(crate) fn view(kind: &str) -> View {
    let project = scope();
    let mut state = State {
        revision: 7,
        ..Default::default()
    };
    state.settings.notifications = true;
    state.messages = vec![
        Message {
            id: "message-demo-user".into(), scope: project.clone(), role: Role::User,
            content: "Noaのウィジェットにエンバーを追加したい。まず設計をまとめて。".into(),
            run_id: "run-demo-conversation".into(), created_at: TIME, ..Default::default()
        },
        Message {
            id: "message-demo-assistant".into(), scope: project.clone(), role: Role::Assistant,
            content: "会話を続けながら、任せた仕事とその結果を追える形にします。画面と記憶、Noaの既存機能とのつながりを設計案にまとめました。".into(),
            run_id: "run-demo-conversation".into(), created_at: TIME + 12_000, ..Default::default()
        },
    ];
    state.memories = vec![
        MemoryEntry {
            id: "memory-demo-language".into(),
            scope: Scope::Global,
            text: "説明は日本語で、要点から。".into(),
            revision: 1,
            created_at: TIME,
        },
        MemoryEntry {
            id: "memory-demo-project".into(),
            scope: project.clone(),
            text: "このプロジェクトでは、設計を確認してから実装を進める。".into(),
            revision: 1,
            created_at: TIME + 1,
        },
    ];
    state.runs = vec![
        Run {
            id:"run-demo-conversation".into(), kind:RunKind::Conversation, scope:project.clone(),
            objective:state.messages[0].content.clone(), status:RunStatus::Completed,
            answer:Some(state.messages[1].content.clone()), created_at:TIME, updated_at:TIME+12_000,
            context:ContextSnapshot{scope:project.clone(), ..Default::default()}, ..Default::default()
        },
        Run {
            id:"run-demo-document".into(), kind:RunKind::Document, scope:project.clone(),
            objective:"エンバー機能の設計案を文書にまとめる".into(), status:RunStatus::Completed,
            answer:Some(DOCUMENT.into()), artifact:Some(Artifact{
                path:"artifacts/run-demo-document.md".into(), title:"エンバーの設計案".into(), digest:ember::store::digest(DOCUMENT.as_bytes()),
            }), created_at:TIME+14_000, updated_at:TIME+45_000,
            context:ContextSnapshot{scope:project.clone(), ..Default::default()}, ..Default::default()
        },
        Run {
            id:"run-demo-research".into(), kind:RunKind::Research, scope:project.clone(),
            objective:"選択したウィジェット仕様から、既存機能との役割分担を整理する".into(),
            status:if kind=="error" {RunStatus::Failed} else {RunStatus::Running},
            error:(kind=="error").then(||"接続先から応答を受け取れませんでした。内容を確認し、新しい依頼としてやり直せます。".into()),
            created_at:TIME+50_000, updated_at:TIME+53_000,
            context:ContextSnapshot{scope:project.clone(), ..Default::default()}, ..Default::default()
        },
    ];
    let mut focusable_runs = Vec::new();
    match kind {
        "change" => state
            .runs
            .push(change_run(&project, RunStatus::Completed, None)),
        "delegated" => {
            // One conversation and the change it started, so the note and
            // the card show together.
            state.runs.truncate(1);
            let mut run = change_run(&project, RunStatus::Running, Some("run-demo-conversation"));
            run.change = None;
            // The reply text stays as the agent wrote it; what Ember did with
            // the request is `delegation`, shown beside the message.
            state.runs[0].delegation = Some(Delegation::Started {
                run_id: run.id.clone(),
            });
            focusable_runs.push(run.id.clone());
            state.runs.push(run);
        }
        "attention" => {
            state.runs.push(Run {
                id: "run-demo-attention".into(),
                kind: RunKind::Research,
                scope: project.clone(),
                objective: "選択したウィジェット仕様を、プロジェクトのコードと突き合わせて調べる".into(),
                status: RunStatus::Failed,
                error: Some("要確認: ペイン 14 の claude が確認を待っています。ペインを開いて内容を確認してください。結果は保存していません。".into()),
                agent: Some(AgentKind::Claude),
                setup: AgentSetup::new("sonnet", "medium"),
                tier: Some(Tier::Produce),
                pane_id: Some(14),
                created_at: TIME + 60_000,
                updated_at: TIME + 90_000,
                context: ContextSnapshot { scope: project.clone(), ..Default::default() },
                ..Default::default()
            });
            focusable_runs.push("run-demo-attention".into());
            // A change whose agent committed: HEAD moved, so it is 要確認, and
            // its pane may still be running, so it is held.
            let mut held = change_run(&project, RunStatus::Uncertain, None);
            held.id = "run-demo-held".into();
            held.objective = "ctl の help 文を整える".into();
            held.held = true;
            held.created_at = TIME + 70_000;
            held.worktree = held
                .worktree
                .map(|w| w.replace("run-demo-change", "run-demo-held"));
            held.answer = Some("help 文を直しました。".into());
            held.change = Some(ChangeSummary {
                stat: " crates/noa-app/src/ctl.rs | 6 +++---\n 1 file changed, 3 insertions(+), 3 deletions(-)\n".into(),
                untracked: 0,
                head_moved: true,
                commits: 2,
                error: None,
            });
            state.runs.push(held);
        }
        _ => {}
    }
    if kind == "welcome" {
        state.messages.clear();
        state.runs.clear();
        state.memories.clear();
    }
    View {
        state,
        readiness: if kind == "settings" {
            // agy is not installed: its choice shows as disabled with the reason.
            Readiness {
                noa: NoaStatus::Ready,
                detail: None,
                agents: Some(vec![AgentKind::Claude, AgentKind::Codex]),
            }
        } else if kind == "error" {
            Readiness {
                noa: NoaStatus::ServerOff,
                detail: None,
                agents: Some(vec![AgentKind::Claude, AgentKind::Codex]),
            }
        } else {
            Readiness::ready()
        },
        notice: Some("デモ表示です。外部への送信や実行は行いません。".into()),
        focusable_runs,
    }
}

/// A change run in its own worktree. Completed ones carry a diff summary;
/// `delegated_from` marks one a conversation started without asking.
fn change_run(project: &Scope, status: RunStatus, delegated_from: Option<&str>) -> Run {
    let completed = status == RunStatus::Completed;
    Run {
        id: "run-demo-change".into(),
        kind: RunKind::Change,
        scope: project.clone(),
        objective: "ctl の timeline サブコマンドに --json 出力を追加し、使い方を FEATURES に書く".into(),
        status,
        answer: completed.then(|| {
            "`timeline` に `--json` を追加し、docs/FEATURES.md に使い方を1行足しました。テストはまだ実行していません。".into()
        }),
        created_at: TIME + 56_000,
        updated_at: TIME + 100_000,
        context: ContextSnapshot { scope: project.clone(), ..Default::default() },
        agent: Some(AgentKind::Claude),
        setup: AgentSetup::new("opus", "high"),
        tier: Some(Tier::Change),
        pane_id: Some(21),
        worktree: Some("/Users/x/Library/Application Support/noa/ember/worktrees/3f9a1c/run-demo-change".into()),
        change: completed.then(|| ChangeSummary {
            stat: " crates/noa-app/src/ctl.rs | 14 ++++++++++----\n crates/noa-app/src/ctl/timeline.rs | 31 +++++++++++++++++++++++++++++++\n docs/FEATURES.md | 3 +++\n 3 files changed, 44 insertions(+), 4 deletions(-)\n".into(),
            untracked: 1,
            head_moved: false,
            commits: 0,
            error: None,
        }),
        delegated_from: delegated_from.map(str::to_owned),
        ..Default::default()
    }
}
