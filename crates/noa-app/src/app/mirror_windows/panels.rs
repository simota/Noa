use super::*;
use crate::session_store::{SessionDelta, WallClock};

fn news_of(
    id: SessionCardId,
    before: Option<&HostPanel>,
    now: &HostPanel,
    at: WallClock,
) -> Vec<SessionDelta> {
    let mut news = Vec::new();
    if before.is_none_or(|before| before.process != now.process) {
        news.push(SessionDelta::Process {
            id,
            process: now.process.clone(),
        });
    }
    if before.and_then(|before| before.agent.as_ref()) != now.agent.as_ref() {
        news.push(SessionDelta::AgentStatus {
            id,
            status: now.agent.clone(),
            at,
            reports: 1,
        });
    }
    if now.attention && !before.is_some_and(|before| before.attention) {
        news.push(SessionDelta::Attention { id });
    }
    news
}

impl App {
    pub(super) fn show_host_panel(&mut self, tab: WindowId, pane: PaneId, now: &HostPanel) {
        let surface = self
            .windows
            .get_mut(&tab)
            .and_then(|state| state.surfaces.get_mut(&pane));
        let Some(Surface {
            transport: SurfaceTransport::Remote(remote),
            ..
        }) = surface
        else {
            return;
        };
        if remote.panel.as_ref() == Some(now) {
            return;
        }
        let before = remote.panel.replace(now.clone());
        self.refresh_remote_session_card(tab, pane);
        let id = Self::session_card_id(tab, pane);
        let at = crate::localtime::wall_clock_now();
        for delta in news_of(id, before.as_ref(), now, at) {
            self.apply_session_delta(delta);
        }
        if before.is_some_and(|before| before.attention) && !now.attention {
            self.acknowledge_session_card(tab, pane);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_store::SessionStore;
    use noa_grid::{AgentState, AgentStatus};

    #[test]
    fn a_card_follows_what_the_host_lists_and_only_what_changed() {
        let id = SessionCardId::new(SessionWindowId(1), PaneId::new(1));
        let at = crate::localtime::wall_clock_now();
        let mut store = SessionStore::new();
        store.apply(SessionDelta::Upsert {
            id,
            seq: 1,
            name: String::new(),
            cwd: String::new(),
            busy: false,
            updated_at: at,
            preview: None,
        });
        let waiting = AgentStatus {
            state: AgentState::Permission,
            detail: "run ls".to_owned(),
            blocked: None,
            app: Some("claude".to_owned()),
        };
        let shell = HostPanel {
            pane: 1,
            process: Some("zsh".to_owned()),
            agent: None,
            attention: false,
            busy: false,
            cwd: "~".to_owned(),
        };
        let asking = HostPanel {
            process: Some("claude".to_owned()),
            agent: Some(waiting.clone()),
            attention: true,
            ..shell.clone()
        };

        for (before, now) in [(None, &shell), (Some(&shell), &asking)] {
            for delta in news_of(id, before, now, at) {
                store.apply(delta);
            }
        }
        let card = store.get(&id).unwrap();
        assert_eq!(card.process.as_deref(), Some("claude"));
        assert_eq!(card.agent_status.as_ref(), Some(&waiting));
        assert!(card.attention);

        store.clear_bell_for_card(id);
        let moved = HostPanel {
            cwd: "~/src".to_owned(),
            ..asking.clone()
        };
        assert!(news_of(id, Some(&asking), &moved, at).is_empty());
    }
}
