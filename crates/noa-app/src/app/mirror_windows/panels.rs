use super::*;
use crate::session_store::{AgentKind, SessionDelta, WallClock};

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
            reports: u64::from(before.is_some()),
        });
    }
    if now.attention && !before.is_some_and(|before| before.attention) {
        news.push(SessionDelta::Attention { id });
    }
    news
}

fn kind_without_report(panel: &HostPanel) -> AgentKind {
    let named = panel.agent_without_report.as_deref();
    named.map_or(AgentKind::Generic, AgentKind::from_spawn)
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
        if remote.panel.as_deref() == Some(now) {
            return;
        }
        let before = remote.panel.replace(Box::new(now.clone()));
        self.refresh_remote_session_card(tab, pane);
        self.mark_overview_label_dirty(OverviewTileId::new(tab, pane));
        let id = Self::session_card_id(tab, pane);
        self.session_store.name_agent(id, kind_without_report(now));
        let at = crate::localtime::wall_clock_now();
        for delta in news_of(id, before.as_deref(), now, at) {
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
            agent_without_report: None,
            attention: false,
            busy: false,
            cwd: "~".to_owned(),
            directory: String::new(),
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
            directory: String::new(),
            ..asking.clone()
        };
        assert!(news_of(id, Some(&asking), &moved, at).is_empty());
    }

    #[test]
    fn a_silent_agent_has_its_kind_until_the_host_no_longer_names_it() {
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
        let silent = HostPanel {
            pane: 1,
            process: None,
            agent: None,
            agent_without_report: Some("codex".to_owned()),
            attention: false,
            busy: false,
            cwd: "/".to_owned(),
            directory: String::new(),
        };
        let gone = HostPanel {
            agent_without_report: None,
            ..silent.clone()
        };
        for (panel, kind) in [(silent, AgentKind::Codex), (gone, AgentKind::Generic)] {
            store.name_agent(id, kind_without_report(&panel));
            assert_eq!(store.get(&id).unwrap().agent.kind, kind);
        }
    }

    #[test]
    fn a_tile_shows_the_process_and_directory_of_the_host_after_its_title() {
        let mut panel = HostPanel {
            pane: 1,
            process: Some("cargo".to_owned()),
            agent: None,
            agent_without_report: None,
            attention: false,
            busy: true,
            cwd: "~/src".to_owned(),
            directory: String::new(),
        };
        let title = "home-mini · Build";
        assert_eq!(panel.beside(title), "home-mini · Build · cargo · ~/src");
        panel.process = None;
        assert_eq!(panel.beside(title), "home-mini · Build · ~/src");
        panel.cwd.clear();
        assert_eq!(panel.beside(title), title);
    }
}
