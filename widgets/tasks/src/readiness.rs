//! The task relationships available in this repository, before any view
//! filter is applied. An index connects planning properties to source and
//! run facts so the next-work view and the run guard use the same answer.

use std::collections::{HashMap, HashSet};

use crate::model::types::{RunView, Task, TaskRef};
use crate::runs;
use crate::workspace::{self, TaskMeta, Workflow, WorkspaceData};

/// A relationship's display data. A reference whose source is unavailable
/// stays visible, but cannot be followed or counted as completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub key: String,
    pub task: Option<TaskRef>,
    pub label: String,
    pub workflow: Option<Workflow>,
    /// A source that is present but unreadable can still be opened for
    /// diagnosis. Its old planning status is not evidence of completion.
    pub problem: Option<String>,
    pub satisfied: bool,
}

/// A read-only index built from all available sources, not a filtered list.
/// Construction visits tasks, runs and stored relations once. Inverse
/// relations follow WorkspaceData's stable key order, and dependencies keep
/// their stored order; neither result depends on HashMap iteration order.
pub struct TaskGraph<'a> {
    tasks: HashMap<String, &'a Task>,
    latest: HashMap<TaskRef, &'a RunView>,
    metadata: HashMap<&'a str, &'a TaskMeta>,
    children: HashMap<&'a str, Vec<&'a str>>,
    dependents: HashMap<&'a str, Vec<&'a str>>,
    empty: TaskMeta,
}

impl<'a> TaskGraph<'a> {
    pub fn new(
        tasks: impl IntoIterator<Item = &'a Task>,
        runs: &'a [RunView],
        data: &'a WorkspaceData,
    ) -> Self {
        let tasks = tasks
            .into_iter()
            .map(|task| (workspace::task_key(&task.r#ref), task))
            .collect();
        let mut latest: HashMap<TaskRef, &RunView> = HashMap::new();
        for run in runs {
            // Like max_by_key in the existing task view, an equally recent
            // entry later in the run log wins.
            let entry = latest.entry(run.run.task.clone()).or_insert(run);
            if run.run.started >= entry.run.started {
                *entry = run;
            }
        }
        let mut metadata = HashMap::new();
        let mut children = HashMap::<&str, Vec<&str>>::new();
        let mut dependents = HashMap::<&str, Vec<&str>>::new();
        for (key, meta) in &data.tasks {
            metadata.insert(key.as_str(), meta);
            if let Some(parent) = &meta.parent {
                children
                    .entry(parent.as_str())
                    .or_default()
                    .push(key.as_str());
            }
            for dependency in &meta.blocked_by {
                let entries = dependents.entry(dependency.as_str()).or_default();
                // A hand-written workspace may repeat a dependency. Each
                // dependent is still one task, including an unavailable one.
                if entries.last().copied() != Some(key.as_str()) {
                    entries.push(key.as_str());
                }
            }
        }
        Self {
            tasks,
            latest,
            metadata,
            children,
            dependents,
            empty: TaskMeta::default(),
        }
    }

    pub fn task(&self, key: &str) -> Option<&'a Task> {
        self.tasks.get(key).copied()
    }

    pub fn last(&self, task: &TaskRef) -> Option<&'a RunView> {
        self.latest.get(task).copied()
    }

    pub fn workflow(&self, task: &Task) -> Workflow {
        workspace::effective_workflow(task, self.last(&task.r#ref), self.meta(&task.r#ref))
    }

    pub fn dependencies(&self, task: &TaskRef) -> Vec<Relation> {
        self.relations(self.meta(task).blocked_by.iter().map(String::as_str))
    }

    pub fn parent(&self, task: &TaskRef) -> Option<Relation> {
        self.meta(task)
            .parent
            .as_deref()
            .map(|key| self.relation(key))
    }

    /// Children include stored references whose source is currently absent.
    pub fn children(&self, task: &TaskRef) -> Vec<Relation> {
        self.relations(
            self.children
                .get(workspace::task_key(task).as_str())
                .into_iter()
                .flatten()
                .copied(),
        )
    }

    /// Tasks that depend on this one, including unavailable source tasks.
    pub fn dependents(&self, task: &TaskRef) -> Vec<Relation> {
        self.relations(
            self.dependents
                .get(workspace::task_key(task).as_str())
                .into_iter()
                .flatten()
                .copied(),
        )
    }

    pub fn blockers(&self, task: &TaskRef) -> Vec<Relation> {
        self.dependencies(task)
            .into_iter()
            .filter(|relation| !relation.satisfied)
            .collect()
    }

    /// The planning guard preserves the manual-run policy: an In review
    /// task can be retried, and a manually completed dependency counts as
    /// completed independently of its agent. Source/run validity is checked
    /// separately with runs::may_start by the caller.
    pub fn blocked_reason(&self, task: &TaskRef) -> Option<String> {
        if self.meta(task).workflow.is_some_and(Workflow::is_finished) {
            return Some(
                "完了・キャンセルしたタスクです。作業状態を変更してから実行してください".into(),
            );
        }
        let blocked = self.blockers(task);
        (!blocked.is_empty()).then(|| {
            format!(
                "先に完了するタスクがあります: {}",
                blocked
                    .iter()
                    .map(|relation| match &relation.problem {
                        Some(problem) => format!("{}（読込不可: {problem}）", relation.label),
                        None => relation.label.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join("、")
            )
        })
    }

    /// Candidates for starting the next planned work. This does not promise
    /// an installed agent or a live Noa connection and never starts work.
    pub fn is_ready(&self, task: &Task) -> bool {
        matches!(self.workflow(task), Workflow::Backlog | Workflow::Todo)
            && runs::may_start(task, self.last(&task.r#ref)).is_ok()
            && self.blockers(&task.r#ref).is_empty()
    }

    pub fn is_blocked(&self, task: &Task) -> bool {
        !self.workflow(task).is_finished() && !self.blockers(&task.r#ref).is_empty()
    }

    fn meta(&self, task: &TaskRef) -> &TaskMeta {
        self.metadata
            .get(workspace::task_key(task).as_str())
            .copied()
            .unwrap_or(&self.empty)
    }

    fn relation(&self, key: &str) -> Relation {
        match self.task(key) {
            Some(task) => {
                let workflow = task.problem.is_none().then(|| self.workflow(task));
                Relation {
                    key: key.into(),
                    task: Some(task.r#ref.clone()),
                    label: task.title.clone(),
                    workflow,
                    problem: task.problem.clone(),
                    satisfied: workflow.is_some_and(Workflow::is_finished),
                }
            }
            None => {
                let id = match serde_json::from_str::<TaskRef>(key) {
                    Ok(TaskRef::Local(id)) => id,
                    Ok(TaskRef::GitHub { repo, number }) => format!("{repo}#{number}"),
                    Ok(TaskRef::Code { path, .. }) => path,
                    Err(_) => "不明なタスク".into(),
                };
                Relation {
                    key: key.into(),
                    task: None,
                    label: format!("{id}（未取得）"),
                    workflow: None,
                    problem: None,
                    satisfied: false,
                }
            }
        }
    }

    fn relations<'b>(&self, keys: impl IntoIterator<Item = &'b str>) -> Vec<Relation> {
        let mut seen = HashSet::new();
        keys.into_iter()
            .filter(|key| seen.insert(*key))
            .map(|key| self.relation(key))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::types::{AgentState, Liveness, ResultFact, State};
    use crate::testkit::{closed, issue, local, run_view};

    fn metadata<'a>(data: &'a mut WorkspaceData, task: &TaskRef) -> &'a mut TaskMeta {
        data.tasks.entry(workspace::task_key(task)).or_default()
    }

    #[test]
    fn only_unstarted_planned_work_is_ready_and_manual_retry_stays_available() {
        let task = local("t-next", "Next task");
        let mut data = WorkspaceData::default();
        assert!(TaskGraph::new([&task], &[], &data).is_ready(&task));
        for state in Workflow::ALL {
            metadata(&mut data, &task.r#ref).workflow = Some(state);
            let graph = TaskGraph::new([&task], &[], &data);
            assert_eq!(
                graph.is_ready(&task),
                matches!(state, Workflow::Todo | Workflow::Backlog),
                "{state:?}"
            );
            assert_eq!(
                graph.blocked_reason(&task.r#ref).is_some(),
                state.is_finished()
            );
        }
        metadata(&mut data, &task.r#ref).workflow = Some(Workflow::Todo);
        let mut closed = task.clone();
        closed.state = State::Closed;
        assert!(TaskGraph::new([&closed], &[], &data).is_ready(&closed));
        metadata(&mut data, &task.r#ref).workflow = None;
        assert!(!TaskGraph::new([&closed], &[], &data).is_ready(&closed));
        let mut broken = task.clone();
        broken.problem = Some("読めません".into());
        assert!(!TaskGraph::new([&broken], &[], &data).is_ready(&broken));
    }

    #[test]
    fn dependency_states_unlock_work_and_missing_sources_never_count_as_finished() {
        let next = local("t-next", "Implement");
        let first = local("t-first", "Decide the design");
        let done = closed(issue(7, "Prepare the API"));
        let missing = local("t-missing", "Unavailable step");
        let mut data = WorkspaceData::default();
        metadata(&mut data, &next.r#ref).blocked_by = [&first, &done, &missing]
            .map(|task| workspace::task_key(&task.r#ref))
            .to_vec();
        metadata(&mut data, &missing.r#ref).workflow = Some(Workflow::Done);
        let graph = TaskGraph::new([&next, &first, &done], &[], &data);
        assert!(graph.is_blocked(&next));
        assert!(!graph.is_ready(&next));
        assert_eq!(graph.blockers(&next.r#ref).len(), 2);
        assert_eq!(
            graph.dependencies(&next.r#ref)[1].workflow,
            Some(Workflow::Done)
        );
        let missing_relation = &graph.dependencies(&next.r#ref)[2];
        assert_eq!(missing_relation.label, "t-missing（未取得）");
        assert!(missing_relation.task.is_none());
        assert!(missing_relation.workflow.is_none());
        assert!(!missing_relation.satisfied);
        assert!(
            graph
                .blocked_reason(&next.r#ref)
                .unwrap()
                .contains("Decide the design、t-missing（未取得）")
        );
        metadata(&mut data, &first.r#ref).workflow = Some(Workflow::Canceled);
        let graph = TaskGraph::new([&next, &first, &done, &missing], &[], &data);
        assert!(graph.blockers(&next.r#ref).is_empty());
        assert!(!graph.is_blocked(&next));
        assert!(graph.is_ready(&next));
        assert!(graph.blocked_reason(&next.r#ref).is_none());
    }

    #[test]
    fn unreadable_dependencies_keep_their_link_but_never_count_as_finished() {
        let next = local("t-next", "Implement");
        let mut prior = local("t-prior", "Prerequisite");
        prior.problem = Some("source cannot be read".into());
        let mut data = WorkspaceData::default();
        metadata(&mut data, &next.r#ref).blocked_by = vec![workspace::task_key(&prior.r#ref)];
        for state in [Workflow::Done, Workflow::Canceled] {
            metadata(&mut data, &prior.r#ref).workflow = Some(state);
            let graph = TaskGraph::new([&next, &prior], &[], &data);
            let relation = &graph.dependencies(&next.r#ref)[0];
            assert_eq!(relation.task.as_ref(), Some(&prior.r#ref));
            assert_eq!(relation.problem, prior.problem);
            assert_eq!(relation.workflow, None);
            assert!(!relation.satisfied);
            assert!(graph.is_blocked(&next));
            assert!(!graph.is_ready(&next));
            let reason = graph.blocked_reason(&next.r#ref).unwrap();
            assert!(reason.contains("読込不可: source cannot be read"));
            assert_eq!(
                data.tasks[&workspace::task_key(&prior.r#ref)].workflow,
                Some(state)
            );
        }
    }

    #[test]
    fn inverse_relations_keep_unavailable_children_and_dependents_in_stable_order() {
        let parent = local("t-parent", "Ship the change");
        let child = local("t-child", "Implement");
        let missing = TaskRef::GitHub {
            repo: "another/repo".into(),
            number: 12,
        };
        let mut data = WorkspaceData::default();
        for task in [&child.r#ref, &missing] {
            let meta = metadata(&mut data, task);
            meta.parent = Some(workspace::task_key(&parent.r#ref));
            meta.blocked_by = vec![workspace::task_key(&parent.r#ref); 2];
        }
        let graph = TaskGraph::new([&child, &parent], &[], &data);
        assert_eq!(graph.children(&parent.r#ref).len(), 2);
        assert_eq!(
            graph.children(&parent.r#ref),
            graph.dependents(&parent.r#ref)
        );
        assert!(
            graph
                .children(&parent.r#ref)
                .iter()
                .any(|relation| relation.label == "another/repo#12（未取得）")
        );
        assert_eq!(graph.dependencies(&child.r#ref).len(), 1);
        assert_eq!(
            graph.parent(&child.r#ref).unwrap().task,
            Some(parent.r#ref.clone())
        );
        assert!(graph.parent(&parent.r#ref).is_none());
        let reverse = TaskGraph::new([&parent, &child], &[], &data);
        assert_eq!(
            graph.children(&parent.r#ref),
            reverse.children(&parent.r#ref)
        );
        assert_eq!(
            graph.dependents(&parent.r#ref),
            reverse.dependents(&parent.r#ref)
        );
    }

    #[test]
    fn latest_run_prevents_ready_even_when_a_report_or_manual_todo_exists() {
        let task = local("t-work", "Work");
        let old = run_view(&task.r#ref, Liveness::Gone, ResultFact::Missing);
        let mut live = run_view(
            &task.r#ref,
            Liveness::Alive {
                agent: Some(AgentState::Running),
            },
            ResultFact::Written {
                bytes: 12,
                modified: 2_000,
            },
        );
        live.run.started = 2_000;
        let runs = [live, old];
        let mut data = WorkspaceData::default();
        metadata(&mut data, &task.r#ref).workflow = Some(Workflow::Todo);
        let graph = TaskGraph::new([&task], &runs, &data);
        assert_eq!(graph.last(&task.r#ref).unwrap().run.started, 2_000);
        assert!(!graph.is_ready(&task));
        assert!(graph.blocked_reason(&task.r#ref).is_none());

        let mut finished = runs[0].clone();
        finished.liveness = Liveness::Alive {
            agent: Some(AgentState::Finished),
        };
        let runs = [runs[0].clone(), finished];
        assert!(TaskGraph::new([&task], &runs, &data).is_ready(&task));
        metadata(&mut data, &task.r#ref).workflow = None;
        let graph = TaskGraph::new([&task], &runs, &data);
        assert_eq!(graph.workflow(&task), Workflow::InReview);
        assert!(!graph.is_ready(&task));
        assert!(graph.blocked_reason(&task.r#ref).is_none());
    }

    #[test]
    fn a_manual_completion_remains_independent_of_a_dependencies_agent_state() {
        let next = local("t-next", "Next");
        let dependency = local("t-before", "Before");
        let runs = [run_view(
            &dependency.r#ref,
            Liveness::Starting,
            ResultFact::Missing,
        )];
        let mut data = WorkspaceData::default();
        metadata(&mut data, &next.r#ref).blocked_by = vec![workspace::task_key(&dependency.r#ref)];
        metadata(&mut data, &dependency.r#ref).workflow = Some(Workflow::Done);
        let graph = TaskGraph::new([&next, &dependency], &runs, &data);
        assert!(graph.dependencies(&next.r#ref)[0].satisfied);
        assert!(graph.is_ready(&next));
        metadata(&mut data, &next.r#ref).workflow = Some(Workflow::Done);
        metadata(&mut data, &dependency.r#ref).workflow = None;
        let graph = TaskGraph::new([&next, &dependency], &runs, &data);
        assert!(!graph.blockers(&next.r#ref).is_empty());
        assert!(!graph.is_blocked(&next));
    }

    #[test]
    fn references_keep_repository_and_marker_path_identity_and_explain_missing_sources() {
        let task = local("t-next", "Next");
        let known = issue(12, "A known issue");
        let elsewhere = TaskRef::GitHub {
            repo: "elsewhere/project".into(),
            number: 12,
        };
        let marker = TaskRef::Code {
            path: "src/b.rs".into(),
            key: "same-hash".into(),
        };
        let mut data = WorkspaceData::default();
        metadata(&mut data, &task.r#ref).blocked_by = vec![
            workspace::task_key(&known.r#ref),
            workspace::task_key(&elsewhere),
            workspace::task_key(&marker),
            "invalid".into(),
        ];
        let graph = TaskGraph::new([&task, &known], &[], &data);
        assert_eq!(graph.task(&workspace::task_key(&known.r#ref)), Some(&known));
        assert!(graph.task(&workspace::task_key(&elsewhere)).is_none());
        let relations = graph.dependencies(&task.r#ref);
        assert_eq!(relations[0].task, Some(known.r#ref.clone()));
        assert_eq!(relations[1].label, "elsewhere/project#12（未取得）");
        assert_eq!(relations[2].label, "src/b.rs（未取得）");
        assert_eq!(relations[3].label, "不明なタスク（未取得）");
        assert!(relations[1..].iter().all(|relation| !relation.satisfied));
    }

    #[test]
    fn long_task_chains_are_indexed_without_recursion_and_keep_cross_project_dependencies() {
        let tasks: Vec<_> = (0..10_000)
            .map(|i| local(&format!("t-{i:05}"), &format!("Step {i}")))
            .collect();
        let mut data = WorkspaceData::default();
        for (index, task) in tasks.iter().enumerate() {
            let meta = metadata(&mut data, &task.r#ref);
            meta.project = format!("project-{}", index % 2);
            if index > 0 {
                meta.parent = Some(workspace::task_key(&tasks[0].r#ref));
                meta.blocked_by = vec![workspace::task_key(&tasks[index - 1].r#ref)];
            }
        }
        let graph = TaskGraph::new(&tasks, &[], &data);
        assert!(graph.is_ready(&tasks[0]));
        assert_eq!(
            tasks.iter().filter(|task| graph.is_blocked(task)).count(),
            9_999
        );
        assert_eq!(graph.children(&tasks[0].r#ref).len(), 9_999);
        assert_eq!(
            graph.dependents(&tasks[3].r#ref)[0].task,
            Some(tasks[4].r#ref.clone())
        );
    }
}
