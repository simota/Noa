//! The canned data of `--demo` (and `--snapshot`): a repository with
//! cards in every column, local tasks `t-1`… and issues `#12`…, a local
//! file that does not parse, and runs with reports; `t-3`'s 関連成果
//! show the task-links picture (v2 current, a review approved on v2, a
//! verification passed on v1, 検証 v2 未登録, a PR). Nothing is read,
//! started or written.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;

use tasks::auto_assign::{Assignment, Cancel, Job, Pick, Planning};
use tasks::model::types::{
    AgentKind, AgentState, Comment, GitHubView, IssueDetail, Liveness, Millis, Report, ResultFact,
    Run, RunId, RunView, State, Task, TaskRef,
};
use tasks::related::{self, Related};
use tasks::task_links::{LinkEvent, MatchedBy, SessionKind, TaskKey};

use crate::ui::auto::PlanFn;
use crate::ui::{Feed, Intent, View};

/// The demo's clock: 2026-11-25 10:00 JST.
pub const NOW: Millis = 1_795_568_400_000;
pub const REPO: &str = "noa-dev/noa";
const MIN: Millis = 60_000;
const DAY: Millis = 86_400_000;

fn local(id: &str, title: &str, labels: &[&str], state: State, updated: Millis) -> Task {
    Task {
        r#ref: TaskRef::Local(id.to_owned()),
        title: title.to_owned(),
        body: Some(format!("{title}。\n\n手順と完了条件はこの本文に書きます。")),
        state,
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        updated,
        url: None,
        closed: None,
        problem: None,
    }
}

fn issue(number: u64, title: &str, labels: &[&str], state: State, updated: Millis) -> Task {
    Task {
        r#ref: TaskRef::GitHub {
            repo: REPO.to_owned(),
            number,
        },
        title: title.to_owned(),
        body: None,
        state,
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        updated,
        url: Some(format!("https://github.com/{REPO}/issues/{number}")),
        closed: None,
        problem: None,
    }
}

fn gh(number: u64) -> TaskRef {
    TaskRef::GitHub {
        repo: REPO.to_owned(),
        number,
    }
}

fn run(
    task: TaskRef,
    agent: AgentKind,
    started: Millis,
    liveness: Liveness,
    report: Option<&str>,
) -> RunView {
    let id = format!("run-{started}");
    let gone = liveness == Liveness::Gone;
    RunView {
        run: Run {
            run: RunId::new(id.clone()),
            task,
            agent,
            workdir: PathBuf::from(format!("/src/noa-wt/task-{id}")),
            branch: Some(format!("task-{id}")),
            pane: (liveness != Liveness::Starting).then_some(40),
            board: Some(7),
            started,
            closed: gone.then_some(started + 20 * MIN),
        },
        liveness,
        result: match report {
            Some(text) => ResultFact::Written {
                bytes: text.len() as u64,
                modified: started + 15 * MIN,
            },
            None => ResultFact::Missing,
        },
        report: report.map(|text| Report {
            text: text.to_owned(),
            cut: false,
        }),
    }
}

/// The demo's view.
pub fn view() -> View {
    let broken = Task {
        r#ref: TaskRef::Local("t-5".into()),
        title: "t-5".into(),
        body: None,
        state: State::Open,
        labels: Vec::new(),
        updated: NOW - 50 * MIN,
        url: None,
        closed: None,
        problem: Some("読めません: 1 行目が --- ではありません".into()),
    };
    let tasks = vec![
        local(
            "t-1",
            "設定ファイルの再読み込みでフォントサイズを保つ",
            &["config"],
            State::Open,
            NOW - 2 * DAY,
        ),
        local(
            "t-2",
            "リサイズ時のちらつきを直す",
            &["bug", "render"],
            State::Open,
            NOW - DAY,
        ),
        local(
            "t-3",
            "noa-tasks スキルの例を最新の形式にする",
            &["docs"],
            State::Open,
            NOW - 3 * DAY,
        ),
        local(
            "t-4",
            "スクロールバックの検索結果をハイライトする",
            &["ui"],
            State::Closed,
            NOW - DAY,
        ),
        broken,
        local(
            "t-6",
            "古い完了タスク（7 日より前）",
            &[],
            State::Closed,
            NOW - 10 * DAY,
        ),
    ];
    // Two markers in the code, as `git grep` lists them.
    let mut tasks = tasks;
    tasks.extend(tasks::code::parse(
        b"crates/noa-grid/src/screen/reflow.rs\x00212\x00        // TODO: keep the cursor row on a narrow resize\n\
          crates/noa-app/src/app/ipc.rs\x0088\x00    // FIXME(simota): drop the retry once 0.9.16 is the floor\n",
        |_| NOW - 4 * DAY,
    ));
    let issues = vec![
        issue(
            12,
            "タブの並べ替えをキーボードでできるようにする",
            &["enhancement"],
            State::Open,
            NOW - 5 * 60 * MIN,
        ),
        issue(
            15,
            "Linux で IME の候補窓がずれる",
            &["bug", "linux"],
            State::Open,
            NOW - 2 * DAY,
        ),
        issue(
            18,
            "README に Linux パッケージの手順を足す",
            &["docs"],
            State::Open,
            NOW - 4 * DAY,
        ),
        issue(
            21,
            "テーマ一覧を名前で絞り込む",
            &["enhancement", "ui"],
            State::Open,
            NOW - 6 * DAY,
        ),
        issue(
            9,
            "起動直後のウィンドウサイズが設定と違う",
            &["bug"],
            State::Closed,
            NOW - 2 * DAY,
        ),
        issue(
            3,
            "古い完了 issue（30 日前）",
            &[],
            State::Closed,
            NOW - 30 * DAY,
        ),
    ];
    let runs = vec![
        run(
            TaskRef::Local("t-2".into()),
            AgentKind::Claude,
            NOW - 140 * MIN,
            Liveness::Alive {
                agent: Some(AgentState::Running),
            },
            None,
        ),
        run(
            gh(15),
            AgentKind::Codex,
            NOW - 40 * MIN,
            Liveness::Alive {
                agent: Some(AgentState::Permission),
            },
            None,
        ),
        run(
            TaskRef::Local("t-3".into()),
            AgentKind::Claude,
            NOW - 19 * 60 * MIN,
            Liveness::Gone,
            Some(
                "# 報告\n\nSKILL.md の例を新しい見出しの形式に書き換えました。\n\n- 例のファイルが parse されることを確かめました",
            ),
        ),
        run(
            gh(18),
            AgentKind::Agy,
            NOW - 8 * 60 * MIN,
            Liveness::Alive {
                agent: Some(AgentState::Finished),
            },
            Some("# 報告\n\nREADME に Linux の tar.gz の手順を追加しました（Fixes #18）。"),
        ),
        run(
            gh(9),
            AgentKind::Claude,
            NOW - 3 * DAY,
            Liveness::Gone,
            Some("# 報告\n\n起動時に保存済みのサイズを先に読むようにしました。"),
        ),
    ];
    let mut details = BTreeMap::new();
    details.insert(
        12,
        Ok(IssueDetail {
            body: "タブを Cmd+Shift+[ / ] で左右に動かしたい。\n\nマウスのドラッグでは並べ替えられる。"
                .into(),
            comments: vec![Comment {
                author: "reviewer".into(),
                body: "split の移動と同じキー割り当ての考え方でよさそう。".into(),
                at: NOW - 3 * 60 * MIN,
            }],
        }),
    );
    View {
        repo: PathBuf::from("/src/noa"),
        tasks,
        runs,
        github: GitHubView {
            repo: Some(REPO.into()),
            tasks: issues,
            fetched: Some(NOW - 3 * MIN),
            refreshing: false,
            failure: None,
            details,
        },
        agents: Some(vec![AgentKind::Claude, AgentKind::Codex, AgentKind::Agy]),
        notice: None,
        now: NOW,
    }
}

pub const DEMO_SENTENCE: &str = "実エージェントは起動せず、変更も保存しません";

/// The task whose 関連成果 the demo fills.
pub const LINKED_TASK: &str = "t-3";

/// The demo's link log: `t-3`'s run started at c0, committed c1 (v1),
/// verified (合格) on v1, committed c2 (v2), reviewed (承認) on v2, and a
/// PR linked by hand.
pub fn link_events(view: &View) -> Vec<LinkEvent> {
    let task = TaskRef::Local(LINKED_TASK.into());
    let run = view
        .runs
        .iter()
        .find(|v| v.run.task == task)
        .expect("the demo runs t-3")
        .run
        .clone();
    let key = TaskKey(serde_json::to_value(&task).expect("a task ref is JSON"));
    let id = run.run.to_string();
    let at = |min: Millis| run.started + min * MIN;
    let commit = |seed: &str| format!("{seed:0<40}");
    let linked = |kind, session: &str, c: &str, min| LinkEvent::SessionLinked {
        kind,
        session: session.to_owned(),
        task: key.clone(),
        run: id.clone(),
        commit: Some(commit(c)),
        uncommitted: false,
        by: MatchedBy::Worktree,
        at: at(min),
    };
    let decided = |kind, session: &str, decision: &str, min| LinkEvent::SessionOutcome {
        kind,
        session: session.to_owned(),
        decision: Some(decision.to_owned()),
        closed: true,
        at: at(min),
    };
    let ver = format!("ver-{}", at(6));
    let rev = format!("rev-{}", at(14));
    vec![
        LinkEvent::Repo {
            path: view.repo.clone(),
            at: at(0),
        },
        LinkEvent::ChangeBase {
            run: id.clone(),
            commit: commit("c0ffee0"),
            at: at(0),
        },
        LinkEvent::ChangeSeen {
            run: id.clone(),
            commit: commit("9f8e7d6"),
            at: at(5),
        },
        linked(SessionKind::Verify, &ver, "9f8e7d6", 6),
        decided(SessionKind::Verify, &ver, "pass", 9),
        LinkEvent::ChangeSeen {
            run: id.clone(),
            commit: commit("1a2b3c4"),
            at: at(12),
        },
        linked(SessionKind::Review, &rev, "1a2b3c4", 14),
        decided(SessionKind::Review, &rev, "approve", 18),
        LinkEvent::PrLinked {
            id: format!("pr-{}", at(19)),
            task: key.clone(),
            url: format!("https://github.com/{REPO}/pull/45"),
            at: at(19),
        },
    ]
}

/// Each task's 関連成果 in the demo: [`link_events`] folded over the
/// demo's runs.
pub fn related_of(view: &View) -> BTreeMap<TaskRef, Related> {
    let runs: Vec<Run> = view.runs.iter().map(|v| v.run.clone()).collect();
    related::fold(&runs, &link_events(view))
}

/// The reason the demo's 「自動で割り当て」 gives.
pub const PLANNED: &str = "デモの割り当てです（エージェントは起動していません）";

/// 「自動で割り当て」 in the demo: no CLI starts. The planner picks its own
/// agent (an installed one, so one of the form's) for every slot, and the
/// answer is on the channel before this returns: the demo has no waker.
fn canned_plan(job: Job) -> Planning {
    let request = (job.request)();
    let picks = request
        .slots
        .iter()
        .map(|slot| Pick {
            slot: slot.id.clone(),
            agent: job.planner.agent.to_owned(),
            model: None,
            effort: None,
            reason: PLANNED.to_owned(),
        })
        .collect();
    let (tx, rx) = mpsc::channel();
    tx.send(Ok(Assignment {
        planner: job.planner.label(),
        picks,
    }))
    .expect("the receiver is held here");
    Planning {
        rx,
        cancel: Cancel::default(),
    }
}

/// The demo's [`Feed`]: [`view`], with 完了にする / 再開 applied in memory,
/// 「自動で割り当て」 answered by [`canned_plan`], and every other intent
/// answered with a notice.
pub struct DemoFeed {
    view: View,
    related: BTreeMap<TaskRef, Related>,
    changed: bool,
    plans: BTreeMap<String, Vec<TaskRef>>,
}

impl Default for DemoFeed {
    fn default() -> Self {
        let view = view();
        DemoFeed {
            related: related_of(&view),
            view,
            changed: true,
            plans: BTreeMap::new(),
        }
    }
}

impl Feed for DemoFeed {
    fn poll(&mut self) -> Option<View> {
        std::mem::replace(&mut self.changed, false).then(|| self.view.clone())
    }

    fn act(&mut self, intent: Intent) {
        let notice = match intent {
            Intent::SetState { id, state } => {
                for task in &mut self.view.tasks {
                    if task.r#ref == TaskRef::Local(id.clone()) {
                        task.state = state;
                        task.updated = NOW;
                    }
                }
                match state {
                    State::Closed => format!("{id} を完了にしました（デモ）"),
                    State::Open => format!("{id} を再開しました（デモ）"),
                }
            }
            Intent::LoadDetail(_) => return,
            Intent::Refresh => "デモ表示では取得しません".into(),
            other => format!("デモ表示では何もしません: {other:?}"),
        };
        self.view.notice = Some(notice);
        self.changed = true;
    }

    fn related(&self) -> Option<&BTreeMap<TaskRef, Related>> {
        Some(&self.related)
    }

    fn presence(&self) -> Option<crate::chrome::status::Presence> {
        Some(crate::chrome::status::Presence::demo(DEMO_SENTENCE))
    }

    fn planner(&self) -> Option<Box<PlanFn>> {
        Some(Box::new(|job, _wake| canned_plan(job)))
    }

    fn task_planner(&self) -> Option<Box<crate::ui::task_plan::PlanFn>> {
        Some(Box::new(|job, _wake| canned_task_plan(job)))
    }

    fn create_plan(
        &mut self,
        batch: tasks::task_plan::Batch,
    ) -> mpsc::Receiver<crate::ui::task_plan::SaveResult> {
        let refs = self.plans.entry(batch.id.clone()).or_insert_with(|| {
            let refs = batch.task_refs();
            batch
                .plan
                .steps
                .iter()
                .zip(refs.iter())
                .for_each(|(step, reference)| {
                    let TaskRef::Local(id) = reference else {
                        return;
                    };
                    let mut task = local(id, &step.title, &[], State::Open, NOW);
                    task.body = Some(step.body.clone());
                    task.labels = step.labels.clone();
                    self.view.tasks.push(task);
                });
            refs
        });
        self.view.notice = Some(format!("{} 工程を作成しました（デモ）", refs.len()));
        self.changed = true;
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(Ok(refs.clone()));
        rx
    }
}

/// A complete plan for the demo without launching a CLI or reading files.
pub(crate) fn canned_task_plan(job: tasks::task_plan::Job) -> tasks::task_plan::Planning {
    use tasks::task_plan::{Plan, Planning, Step};
    use tasks::workspace::Priority;

    let plan = Plan {
        project: "Noaの計画デモ".into(),
        summary: format!("依頼: {}\n調査から実装・検証までを順番に進めます。", job.request.objective),
        steps: vec![
            Step {
                id: "research".into(),
                title: "要件と現在の動作を整理".into(),
                body: "関連する画面・処理・テストを確認し、変更する範囲をまとめる。\n完了条件: 実現する動作と確認項目が明確になっている。".into(),
                labels: vec!["計画".into()],
                priority: Priority::High,
                estimate: 1,
                blocked_by: Vec::new(),
            },
            Step {
                id: "implement".into(),
                title: "必要な変更を実装".into(),
                body: "整理した要件に沿って画面と処理を変更する。\n完了条件: 依頼された操作が一通りでき、既存機能も利用できる。".into(),
                labels: vec!["実装".into()],
                priority: Priority::High,
                estimate: 3,
                blocked_by: vec!["research".into()],
            },
            Step {
                id: "verify".into(),
                title: "動作と回帰を検証".into(),
                body: "正常操作・失敗時・追加編集を確認し、結果を記録する。\n完了条件: 必要なチェックが通り、未確認事項が明記されている。".into(),
                labels: vec!["検証".into()],
                priority: Priority::Normal,
                estimate: 2,
                blocked_by: vec!["implement".into()],
            },
        ],
    };
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(Ok(plan));
    Planning {
        rx,
        cancel: Cancel::default(),
    }
}
