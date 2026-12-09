//! `events`: one JSON line per change of a pane's agent state, until the
//! command is interrupted.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::time::Duration;

use noa_ipc::{Notification, Panel, WireId};

use super::{EXIT_OK, Failure, WaitSource};

/// How long one read waits before the interrupt flag is looked at again.
const POLL: Duration = Duration::from_millis(250);

/// Which panes `events` follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EventPanes {
    All,
    Ids(Vec<u64>),
    /// The workers of this pane, including ones spawned after the start.
    ChildrenOf(u64),
}

impl EventPanes {
    fn follows(&self, panel: &Panel) -> bool {
        match self {
            Self::All => true,
            Self::Ids(ids) => ids.contains(&panel.pane_id.0),
            Self::ChildrenOf(parent) => panel.parent_pane_id == Some(WireId(*parent)),
        }
    }
}

/// What a line compares against: a pane's last agent state and report count.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
struct Seen {
    state: Option<String>,
    seq: u64,
}

impl Seen {
    fn of(panel: &Panel) -> Self {
        panel
            .agent
            .as_ref()
            .map_or_else(Self::default, |agent| Self {
                state: agent.state.clone(),
                seq: agent.seq,
            })
    }
}

/// Follows `panes` from the current listing on: a pane is printed when its
/// agent state changes, or when a new report repeats a state (a second
/// permission prompt), and `removed` when it closes. Ends with [`EXIT_OK`]
/// once `source` is interrupted or `emit` says the reader is gone.
pub(crate) fn events_loop(
    source: &mut impl WaitSource,
    panes: &EventPanes,
    emit: &mut dyn FnMut(&serde_json::Value) -> bool,
) -> Result<i32, Failure> {
    let mut follow = Follow {
        panes,
        seen: source
            .list()?
            .iter()
            .filter(|panel| panes.follows(panel))
            .map(|panel| (panel.pane_id.0, Seen::of(panel)))
            .collect(),
        closed: HashSet::new(),
    };
    while !source.interrupted() {
        let Some(notification) = source.next(POLL)? else {
            continue;
        };
        let Notification::StateChanged {
            panels,
            removed_pane_ids,
            dropped,
        } = notification
        else {
            continue;
        };
        if dropped {
            let listed = source.list()?;
            let gone: Vec<u64> = follow
                .seen
                .keys()
                .copied()
                .filter(|pane| !listed.iter().any(|panel| panel.pane_id.0 == *pane))
                .collect();
            if !follow.observe(&listed, emit) || !follow.remove(&gone, emit) {
                break;
            }
        } else if !follow.observe(&panels, emit) || !follow.remove(&removed_pane_ids, emit) {
            break;
        }
    }
    Ok(EXIT_OK)
}

/// Writes one line for `events`; `false` once the reader went away (a
/// closed pipe: `events | head -1`), which ends the command.
pub(crate) fn write_line(out: &mut impl Write, value: &serde_json::Value) -> bool {
    match writeln!(out, "{value}").and_then(|()| out.flush()) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => false,
        Err(err) => panic!("failed printing to stdout: {err}"),
    }
}

/// What `events` knows of the panes it follows. A notification can be older
/// than the listing it follows (it was queued while the listing was
/// awaited), so a lower report count than the one seen, or a pane already
/// closed, is ignored: pane ids are not reused.
struct Follow<'a> {
    panes: &'a EventPanes,
    seen: HashMap<u64, Seen>,
    closed: HashSet<u64>,
}

impl Follow<'_> {
    /// `false` once `emit` found the reader gone.
    fn observe(
        &mut self,
        panels: &[Panel],
        emit: &mut dyn FnMut(&serde_json::Value) -> bool,
    ) -> bool {
        for panel in panels.iter().filter(|panel| self.panes.follows(panel)) {
            let pane = panel.pane_id.0;
            let now = Seen::of(panel);
            let before = self.seen.get(&pane).cloned().unwrap_or_default();
            let stale_report =
                now.seq == before.seq && before.state.is_none() && now.state.is_some();
            if self.closed.contains(&pane) || now.seq < before.seq || stale_report {
                continue;
            }
            self.seen.insert(pane, now.clone());
            let reported_again = now.state.is_some() && now.seq != before.seq;
            if (now.state != before.state || reported_again) && !emit(&line(panel, &before)) {
                return false;
            }
        }
        true
    }

    /// `false` once `emit` found the reader gone.
    fn remove(&mut self, gone: &[u64], emit: &mut dyn FnMut(&serde_json::Value) -> bool) -> bool {
        for pane in gone {
            self.closed.insert(*pane);
            let line = serde_json::json!({ "paneId": WireId(*pane), "removed": true });
            if self.seen.remove(pane).is_some() && !emit(&line) {
                return false;
            }
        }
        true
    }
}

fn line(panel: &Panel, before: &Seen) -> serde_json::Value {
    let agent = panel.agent.as_ref();
    let mut line = serde_json::json!({
        "paneId": panel.pane_id,
        "state": agent.and_then(|agent| agent.state.as_deref()),
        "previous": before.state,
        "seq": agent.map_or(0, |agent| agent.seq),
    });
    let mut set = |key: &str, value: Option<&str>| {
        if let Some(value) = value {
            line[key] = value.into();
        }
    };
    set("kind", agent.and_then(|agent| agent.kind.as_deref()));
    set("blocked", agent.and_then(|agent| agent.blocked.as_deref()));
    set("detail", agent.and_then(|agent| agent.detail.as_deref()));
    set("label", panel.label.as_deref());
    line
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use noa_ipc::PanelAgent;

    use super::*;

    fn panel(pane: u64, state: Option<&str>, seq: u64) -> Panel {
        Panel {
            auto_approve: None,
            window_group_id: WireId(1),
            window_id: WireId(1),
            pane_id: WireId(pane),
            name: "claude".to_string(),
            cwd: "/repo".to_string(),
            branch: None,
            process: Some("claude".to_string()),
            busy: false,
            attention: false,
            attachable: true,
            preview: Vec::new(),
            surface_id: None,
            agent: Some(PanelAgent {
                kind: Some("claude".to_string()),
                state: state.map(str::to_string),
                detail: None,
                seq,
                blocked: None,
            }),
            exit: None,
            parent_pane_id: Some(WireId(3)),
            label: None,
            spawn: None,
        }
    }

    fn changed(panels: Vec<Panel>, removed: Vec<u64>, dropped: bool) -> Notification {
        Notification::StateChanged {
            panels,
            removed_pane_ids: removed,
            dropped,
        }
    }

    /// Lists in order (the last repeats), replays `notifications`, then
    /// reports itself interrupted.
    struct Script {
        lists: Vec<Vec<Panel>>,
        list_calls: usize,
        notifications: VecDeque<Notification>,
    }

    impl WaitSource for Script {
        fn list(&mut self) -> Result<Vec<Panel>, Failure> {
            let index = self.list_calls.min(self.lists.len() - 1);
            self.list_calls += 1;
            Ok(self.lists[index].clone())
        }

        fn next(&mut self, _timeout: Duration) -> Result<Option<Notification>, Failure> {
            Ok(self.notifications.pop_front())
        }

        fn scrollback(&mut self, _pane: u64) -> Result<Option<String>, Failure> {
            Ok(None)
        }

        fn screen(&mut self, _pane: u64) -> Result<Option<String>, Failure> {
            Ok(None)
        }

        fn interrupted(&mut self) -> bool {
            self.notifications.is_empty()
        }
    }

    fn run(
        panes: EventPanes,
        lists: Vec<Vec<Panel>>,
        notifications: Vec<Notification>,
    ) -> Vec<serde_json::Value> {
        let mut source = Script {
            lists,
            list_calls: 0,
            notifications: notifications.into(),
        };
        let mut lines = Vec::new();
        let code = events_loop(&mut source, &panes, &mut |line| {
            lines.push(line.clone());
            true
        })
        .unwrap();
        assert_eq!(code, EXIT_OK);
        lines
    }

    #[test]
    fn a_state_change_prints_the_new_and_previous_state() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("running"), 1)]],
            vec![changed(
                vec![panel(8, Some("permission"), 2)],
                vec![],
                false,
            )],
        );
        assert_eq!(
            lines,
            vec![serde_json::json!({
                "paneId": "8", "state": "permission", "previous": "running",
                "seq": 2, "kind": "claude",
            })]
        );
    }

    #[test]
    fn a_panel_change_that_leaves_the_agent_report_alone_prints_nothing() {
        let mut busy = panel(8, Some("running"), 1);
        busy.busy = true;
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("running"), 1)]],
            vec![changed(vec![busy], vec![], false)],
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn a_second_report_of_the_same_state_prints_again() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("permission"), 2)]],
            vec![changed(
                vec![panel(8, Some("permission"), 3)],
                vec![],
                false,
            )],
        );
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["previous"], "permission");
        assert_eq!(lines[0]["seq"], 3);
    }

    #[test]
    fn a_clear_prints_a_null_state() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("finished"), 4)]],
            vec![changed(vec![panel(8, None, 5)], vec![], false)],
        );
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["state"], serde_json::Value::Null);
        assert_eq!(lines[0]["previous"], "finished");
    }

    #[test]
    fn a_closed_pane_prints_removed_once() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("running"), 1)]],
            vec![
                changed(vec![], vec![8], false),
                changed(vec![], vec![8], false),
            ],
        );
        assert_eq!(
            lines,
            vec![serde_json::json!({ "paneId": "8", "removed": true })]
        );
    }

    #[test]
    fn a_dropped_notification_relists_and_reports_what_changed_and_closed() {
        let lines = run(
            EventPanes::All,
            vec![
                vec![panel(8, Some("running"), 1), panel(9, Some("running"), 1)],
                vec![panel(8, Some("input"), 2)],
            ],
            vec![changed(vec![], vec![], true)],
        );
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["state"], "input");
        assert_eq!(
            lines[1],
            serde_json::json!({ "paneId": "9", "removed": true })
        );
    }

    // Review finding: notifications queued while a listing was awaited are
    // older than the listing; one must not roll a pane back to its earlier
    // state, at the start or after a dropped notification.
    #[test]
    fn a_notification_older_than_the_listing_prints_nothing() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("finished"), 3)]],
            vec![changed(
                vec![panel(8, Some("permission"), 2)],
                vec![],
                false,
            )],
        );
        assert!(lines.is_empty(), "{lines:?}");

        let lines = run(
            EventPanes::All,
            vec![
                vec![panel(8, Some("running"), 1)],
                vec![panel(8, Some("finished"), 3)],
            ],
            vec![
                changed(vec![], vec![], true),
                changed(vec![panel(8, Some("permission"), 2)], vec![], false),
            ],
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["state"], "finished");
    }

    // Review finding: an agent that exits has its state cleared without a
    // new report (`SessionDelta::Process`), so the listing and a queued
    // older notification share a report count; the older one must not bring
    // the cleared state back.
    #[test]
    fn a_queued_report_does_not_undo_a_clear_with_the_same_count() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, None, 5)]],
            vec![changed(
                vec![panel(8, Some("permission"), 5)],
                vec![],
                false,
            )],
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn a_clear_without_a_new_report_is_still_printed() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("permission"), 5)]],
            vec![changed(vec![panel(8, None, 5)], vec![], false)],
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["state"], serde_json::Value::Null);
    }

    #[test]
    fn a_notification_queued_before_a_pane_closed_does_not_bring_it_back() {
        let lines = run(
            EventPanes::All,
            vec![vec![panel(8, Some("running"), 1)], vec![]],
            vec![
                changed(vec![], vec![], true),
                changed(vec![panel(8, Some("permission"), 2)], vec![], false),
            ],
        );
        assert_eq!(
            lines,
            vec![serde_json::json!({ "paneId": "8", "removed": true })]
        );
    }

    // Review finding: `events | head -1` left `events` running with no
    // reader, holding its subscription until a signal.
    #[test]
    fn a_reader_that_went_away_ends_the_command() {
        let mut source = Script {
            lists: vec![vec![panel(8, Some("running"), 1)]],
            list_calls: 0,
            notifications: vec![
                changed(vec![panel(8, Some("input"), 2)], vec![], false),
                changed(vec![panel(8, Some("running"), 3)], vec![], false),
            ]
            .into(),
        };
        let mut printed = 0;
        let code = events_loop(&mut source, &EventPanes::All, &mut |_| {
            printed += 1;
            false
        })
        .unwrap();
        assert_eq!(code, EXIT_OK);
        assert_eq!(printed, 1);
        assert_eq!(source.notifications.len(), 1);
    }

    #[test]
    fn write_line_reports_a_closed_pipe_as_a_reader_gone() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(!write_line(&mut Closed, &serde_json::json!({})));
        assert!(write_line(&mut Vec::new(), &serde_json::json!({})));
    }

    #[test]
    fn named_panes_leave_the_others_out() {
        let lines = run(
            EventPanes::Ids(vec![9]),
            vec![vec![
                panel(8, Some("running"), 1),
                panel(9, Some("running"), 1),
            ]],
            vec![changed(
                vec![panel(8, Some("finished"), 2), panel(9, Some("finished"), 2)],
                vec![8],
                false,
            )],
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["paneId"], "9");
    }

    #[test]
    fn children_include_a_worker_spawned_after_the_start() {
        let mut other = panel(20, Some("running"), 1);
        other.parent_pane_id = Some(WireId(4));
        let lines = run(
            EventPanes::ChildrenOf(3),
            vec![vec![]],
            vec![changed(
                vec![panel(12, Some("running"), 1), other],
                vec![],
                false,
            )],
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["paneId"], "12");
        assert_eq!(lines[0]["previous"], serde_json::Value::Null);
    }
}
