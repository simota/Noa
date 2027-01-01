//! Shells in tabs that no window shows, served to viewers as the app serves
//! its own: the host of `examples/remote-control.rs`
//! (`docs/specs/remote-control.md` §9, S2).

use std::io;

use noa_pty::PtyConfig;
use noa_remote::host::Sessions;
use serde_json::{Value, json};

use super::super::ipc::{BackendSource, SharedService, add_attach_pane, end_attach_pane};
use super::super::operating_side::{OperatingSide, hear_viewer};
use super::super::remote_host::ViewerSessions;
use super::super::windowless_feel::{self, Watch};
use super::*;
use crate::events::RemoteHostEvent;
use crate::io_thread::{
    AutoApprovePublish, IoThreadTarget, IpcOutputTap, OverviewPublish, RedrawFloor, SidebarPublish,
};
use crate::ipc_bridge::{EventSink, IpcActionKind, IpcActionReply};
use crate::split_tree::{extract_pane, split_pane_in_direction};

const PLACE: GridSize = GridSize::new(80, 24);

pub fn serve_windows(
    orders: crossbeam_channel::Receiver<String>,
    tell: impl Fn(Value) + Clone + Send + 'static,
) -> io::Result<impl Sessions> {
    let (sender, heard) = crossbeam_channel::unbounded();
    let events: EventSink = Arc::new(move |event| sender.send(event).is_ok());
    let source = BackendSource {
        shared: Arc::default(),
        pending: Arc::default(),
        next_request: Arc::default(),
        timeline: SharedService::new(None),
        widgets: SharedService::new(None),
        clients: OpenSessions::new(Arc::clone(&events)),
        events,
    };
    let sessions = ViewerSessions {
        backends: source.clone(),
        broadcaster: noa_ipc::Broadcaster::new(),
        open: source.clients.clone(),
    };
    let mut host = HostWithoutWindows {
        tabs: Vec::new(),
        newest_id: 0,
        place: PLACE,
        layout: RemoteLayout::default(),
        source,
        broadcaster: sessions.broadcaster.clone(),
    };
    let group = host.next_group();
    host.open_tab(group).map_err(io::Error::other)?;
    std::thread::Builder::new()
        .name("noa-windowless-host".to_owned())
        .spawn(move || host.run(&heard, orders, &tell))?;
    Ok(sessions)
}

struct Tab {
    group: WindowGroupId,
    window: WindowId,
    tree: SplitTree,
    surfaces: HashMap<PaneId, Surface>,
    side: OperatingSide,
}

impl Tab {
    fn lay_out(&mut self, place: GridSize) {
        let places: Vec<_> = self.surfaces.keys().map(|pane| (*pane, place)).collect();
        apply_pane_grid_resize(&mut self.side, &mut self.surfaces, &places);
    }
}

impl LiveTab for &Tab {
    fn window(&self) -> WindowId {
        self.window
    }

    fn root(&self) -> &SplitTree {
        &self.tree
    }

    fn floats(&self) -> &[Float] {
        &[]
    }

    fn attachable_grid(&self, pane: PaneId) -> Option<GridSize> {
        self.surfaces.get(&pane).map(|surface| surface.grid_size)
    }

    fn auto_approves(&self) -> bool {
        false
    }

    fn operated_by(&self) -> Option<String> {
        self.side.operator().map(ToString::to_string)
    }

    fn applied_title(&self) -> &str {
        "shell"
    }

    fn title(&self) -> String {
        self.applied_title().to_owned()
    }
}

struct HostWithoutWindows {
    tabs: Vec<Tab>,
    newest_id: u64,
    place: GridSize,
    layout: RemoteLayout,
    source: BackendSource,
    broadcaster: noa_ipc::Broadcaster,
}

impl HostWithoutWindows {
    fn run(
        mut self,
        heard: &crossbeam_channel::Receiver<UserEvent>,
        mut orders: crossbeam_channel::Receiver<String>,
        tell: &(impl Fn(Value) + Clone + Send + 'static),
    ) {
        let mut told = Value::Null;
        loop {
            let due = self.publish();
            let now = self.describe();
            if now != told {
                tell(now.clone());
                told = now;
            }
            let due = due.map_or_else(crossbeam_channel::never, crossbeam_channel::at);
            crossbeam_channel::select! {
                recv(heard) -> event => match event {
                    Ok(event) => self.hear(event),
                    Err(_) => return,
                },
                recv(orders) -> order => match order {
                    Ok(order) => self.follow(&order, tell),
                    Err(_) => orders = crossbeam_channel::never(),
                },
                recv(due) -> _ => {}
            }
        }
    }

    fn follow(&mut self, order: &str, tell: &(impl Fn(Value) + Clone + Send + 'static)) {
        let mut words = order.splitn(3, ' ');
        let mut next = || words.next().unwrap_or_default();
        let (verb, pane, rest) = (next(), next(), next());
        match verb {
            "new-tab" => {
                let group = self.tabs[0].group;
                self.open_tab(group).expect("a shell starts");
                return;
            }
            "resize" => {
                let cols = pane.parse().expect("COLS");
                self.place = GridSize::new(cols, rest.parse().expect("ROWS"));
                let place = self.place;
                return self.tabs.iter_mut().for_each(|tab| tab.lay_out(place));
            }
            _ => {}
        }
        let (window, pane) = self
            .pane(pane.parse().expect("a pane"))
            .expect("the pane is open");
        let surface = &self.tab(window).expect("its tab is open").surfaces[&pane];
        if verb == "watch" {
            let (terminal, tell) = (Arc::clone(&surface.terminal), tell.clone());
            let watch = Watch::start(&terminal.lock());
            std::thread::spawn(move || tell(watch.until_still(&terminal)));
            return;
        }
        let answer = windowless_feel::answer(surface, verb, rest);
        tell(answer.unwrap_or_else(|| panic!("no order of a host: {order}")));
    }

    fn describe(&self) -> Value {
        let tabs = self.tabs.iter().map(|tab| {
            let panes = visible_pane_ids(&tab.tree, None).into_iter().map(|pane| {
                let pid = tab.surfaces[&pane].child_pid;
                json!({ "pane": self.ipc_id(tab.window, pane), "pid": pid })
            });
            json!({
                "window": tab.group.0,
                "tab": u64::from(tab.window),
                "panes": panes.collect::<Vec<_>>(),
            })
        });
        json!({ "event": "windows", "tabs": tabs.collect::<Vec<_>>() })
    }

    fn publish(&mut self) -> Option<Instant> {
        let tabs = &self.tabs;
        let shared = &self.source.shared;
        let listing = self.layout.refresh(
            tabs.iter().map(|tab| PlacedTab {
                group: tab.group,
                window: tab.window,
                place: 0,
            }),
            |window| tabs.iter().find(|tab| tab.window == window),
            |window, pane| shared.lock().registry.mint(window.into(), pane.get()),
        );
        self.layout.publish(listing, shared, &self.broadcaster)
    }

    fn hear(&mut self, event: UserEvent) {
        match event {
            UserEvent::IpcAction { request_id } => {
                let asked = self.source.pending.lock().remove(&request_id);
                if let Some(asked) = asked {
                    let result = self.carry_out(asked.action);
                    let _ = asked.reply.send(result);
                }
            }
            UserEvent::RemoteHost(RemoteHostEvent::SessionsChanged) => {
                for tab in &mut self.tabs {
                    let surfaces = &tab.surfaces;
                    if tab.side.keep_live(|pane| surfaces.contains_key(&pane)) {
                        tab.lay_out(self.place);
                    }
                }
                self.publish_operators();
                let snapshots = Arc::clone(&self.source.clients.snapshots);
                snapshots.publish(|| {
                    self.publish();
                });
            }
            UserEvent::PtyExit(_, pane, _) => {
                let holds_it = |tab: &&Tab| tab.surfaces.contains_key(&pane);
                if let Some(tab) = self.tabs.iter().find(holds_it) {
                    let closes = Closes::for_pane(tab.window, pane, false, tab.surfaces.len());
                    self.close(closes);
                }
            }
            _ => {}
        }
    }

    fn carry_out(&mut self, action: IpcActionKind) -> Result<IpcActionReply, IpcError> {
        let place = self.place;
        match action {
            IpcActionKind::ApplyLayout {
                window_group,
                expected_revision,
                change,
            } => {
                self.publish();
                let before = self.layout.check(window_group, expected_revision)?;
                let created = self.change(window_group, change)?;
                self.publish();
                Ok(IpcActionReply::LayoutApplied(LayoutApplied {
                    pane_id: created.map(|(window, pane)| self.ipc_id(window, pane).into()),
                    revision: self.layout.revision_after(window_group, None, before),
                }))
            }
            IpcActionKind::ViewerAct {
                pane,
                generation,
                viewer,
                act,
            } => {
                let (window, pane_id) = self.pane(pane)?;
                let attach = self.source.shared.lock().resolve_attach_pane(pane)?;
                let tab = self.tab(window)?;
                let needs_places = hear_viewer(
                    &mut tab.side,
                    &mut tab.surfaces,
                    &attach,
                    pane_id,
                    (&viewer, generation),
                    act,
                )?;
                if needs_places {
                    tab.lay_out(place);
                    self.publish_operators();
                }
                Ok(IpcActionReply::Ok)
            }
            IpcActionKind::ViewerLeft { pane, generation } => {
                let (window, pane) = self.pane(pane)?;
                let tab = self.tab(window)?;
                if tab.side.leave(pane, generation) {
                    tab.lay_out(place);
                    self.publish_operators();
                }
                Ok(IpcActionReply::Ok)
            }
            _ => Err(IpcError::Unsupported("action")),
        }
    }

    fn change(
        &mut self,
        group: u64,
        change: LayoutChange,
    ) -> Result<Option<(WindowId, PaneId)>, IpcError> {
        match change {
            LayoutChange::NewTab { from_pane_id } => {
                self.pane_in_group(group, from_pane_id)?;
                self.open_tab(WindowGroupId(group)).map(Some)
            }
            LayoutChange::NewWindow { from_pane_id } => {
                self.pane_in_group(group, from_pane_id)?;
                let group = self.next_group();
                self.open_tab(group).map(Some)
            }
            LayoutChange::Split { from_pane_id, side } => {
                let (window, from) = self.pane_in_group(group, from_pane_id)?;
                let created = PaneId::alloc();
                let mut tree = self.tab(window)?.tree.clone();
                if !split_pane_in_direction(&mut tree, from, created, direction_of(side)) {
                    return Err(no_room_for_a_pane());
                }
                let surface = self.start_shell(window, created)?;
                let tab = self.tab(window)?;
                tab.tree = tree;
                tab.surfaces.insert(created, surface);
                Ok(Some((window, created)))
            }
            LayoutChange::ClosePane {
                pane_id,
                confirmed,
                named,
            } => {
                let (window, pane) = self.pane_in_group(group, pane_id)?;
                let splits = self.tab(window)?.surfaces.len();
                let closes = Closes::for_pane(window, pane, false, splits);
                let confirmed = confirmed.then_some(&named[..]);
                close_from_afar(self, closes, confirmed, |host| host.close(closes))?;
                Ok(None)
            }
            LayoutChange::CloseTab {
                window_id,
                confirmed,
                named,
            } => {
                let closes = Closes::Tab(self.layout.tab(group, window_id)?);
                let confirmed = confirmed.then_some(&named[..]);
                close_from_afar(self, closes, confirmed, |host| host.close(closes))?;
                Ok(None)
            }
            _ => Err(IpcError::Unsupported("change")),
        }
    }

    fn close(&mut self, closes: Closes) {
        let place = self.place;
        match closes {
            Closes::Pane(window, pane) => {
                let Ok(tab) = self.tab(window) else {
                    return;
                };
                extract_pane(&mut tab.tree, pane);
                let surface = tab.surfaces.remove(&pane);
                let surfaces = &tab.surfaces;
                tab.side.keep_live(|pane| surfaces.contains_key(&pane));
                tab.lay_out(place);
                if let Some(surface) = surface {
                    self.end_shell(window, pane, surface);
                }
            }
            Closes::Tab(window) => {
                let is_closing = |tab: &mut Tab| tab.window == window;
                let closing: Vec<Tab> = self.tabs.extract_if(.., is_closing).collect();
                for (pane, surface) in closing.into_iter().flat_map(|tab| tab.surfaces) {
                    self.end_shell(window, pane, surface);
                }
            }
        }
        self.publish_operators();
    }

    fn next_group(&mut self) -> WindowGroupId {
        self.newest_id += 1;
        WindowGroupId(self.newest_id)
    }

    fn open_tab(&mut self, group: WindowGroupId) -> Result<(WindowId, PaneId), IpcError> {
        self.newest_id += 1;
        let window = WindowId::from(self.newest_id);
        let pane = PaneId::alloc();
        let surface = self.start_shell(window, pane)?;
        self.tabs.push(Tab {
            group,
            window,
            tree: SplitTree::leaf(pane),
            surfaces: HashMap::from([(pane, surface)]),
            side: OperatingSide::default(),
        });
        Ok((window, pane))
    }

    fn start_shell(&self, window: WindowId, pane: PaneId) -> Result<Surface, IpcError> {
        let pty = Pty::spawn(PtyConfig {
            size: PLACE,
            login: false,
            ..PtyConfig::default()
        })
        .map_err(|error| IpcError::Internal(error.to_string()))?;
        let child_pid = pty.child_pid();
        let foreground_probe = pty.foreground_probe();
        let pty_writer = pty.writer();
        let pty_resizer = pty.resizer();
        let terminal = Arc::new(Mutex::new(Terminal::new(PLACE)));
        let (pty_input_tx, pty_input_rx) =
            crate::io_thread::input_channel_with_budget(pty_writer.budget());
        let raw_attach = add_attach_pane(
            &self.source.shared,
            window,
            pane,
            Arc::clone(&terminal),
            pty_input_tx.clone(),
        );
        let key = (u64::from(window), pane.get());
        let mut shared = self.source.shared.lock();
        shared.terminals.insert(key, Arc::clone(&terminal));
        drop(shared);
        let (auto_approve_feedback_tx, auto_approve_feedback_rx) = crossbeam_channel::unbounded();
        let input_echo_seq = Arc::<AtomicU64>::default();
        let io_window_id = Arc::new(AtomicU64::new(window.into()));
        let auto_approve_flag = Arc::<Mutex<Arc<AtomicBool>>>::default();
        let auto_approve_guards = Arc::default();
        let overview_snapshot = Arc::default();
        let redraw_floor = Arc::new(Mutex::new(RedrawFloor::new(
            crate::io_thread::REDRAW_MIN_INTERVAL,
        )));
        let io_thread = crate::io_thread::spawn(
            pty,
            Arc::clone(&terminal),
            Arc::clone(&self.source.events),
            IoThreadTarget {
                window_id: Arc::clone(&io_window_id),
                pane_id: pane,
            },
            pty_input_rx,
            auto_approve_feedback_rx,
            Arc::clone(&input_echo_seq),
            OverviewPublish {
                slot: Arc::clone(&overview_snapshot),
                visible: Arc::default(),
            },
            SidebarPublish {
                visible: Arc::default(),
                preview_lines: Arc::default(),
            },
            AutoApprovePublish {
                enabled: Arc::clone(&auto_approve_flag),
                guards: Arc::clone(&auto_approve_guards),
            },
            Arc::clone(&redraw_floor),
            IpcOutputTap {
                broadcaster: self.broadcaster.clone(),
                ipc_pane_id: self.ipc_id(window, pane),
            },
            raw_attach,
        );
        let mut surface = Surface::new(
            terminal,
            SurfaceTransport::Local(LocalSurfaceTransport {
                pty_input_tx,
                pty_writer,
                input_echo_seq,
                auto_approve_feedback_tx,
                resize_pty: Box::new(move |size| pty_resizer.resize(size)),
                io_thread: Some(io_thread),
                io_window_id,
                auto_approve_flag,
                redraw_floor,
            }),
            PLACE,
            PaneRectApp::new(0, 0, 0, 0),
            auto_approve_guards,
            overview_snapshot,
            Arc::default(),
        );
        surface.child_pid = child_pid;
        surface.foreground_probe = foreground_probe;
        Ok(surface)
    }

    fn end_shell(&self, window: WindowId, pane: PaneId, mut surface: Surface) {
        end_attach_pane(&self.source.shared, window, pane);
        let key = (u64::from(window), pane.get());
        self.source.shared.lock().terminals.remove(&key);
        surface.shutdown();
    }

    fn tab(&mut self, window: WindowId) -> Result<&mut Tab, IpcError> {
        let mut tabs = self.tabs.iter_mut();
        tabs.find(|tab| tab.window == window)
            .ok_or(IpcError::UnknownPane)
    }

    fn pane(&self, pane: u64) -> Result<(WindowId, PaneId), IpcError> {
        let (window, pane) = self
            .source
            .shared
            .lock()
            .registry
            .resolve(pane)
            .ok_or(IpcError::UnknownPane)?;
        let (window, pane) = (WindowId::from(window), PaneId::new(pane));
        self.tabs
            .iter()
            .any(|tab| tab.window == window && tab.surfaces.contains_key(&pane))
            .then_some((window, pane))
            .ok_or(IpcError::PaneClosed)
    }

    fn pane_in_group(&mut self, group: u64, pane: WireId) -> Result<(WindowId, PaneId), IpcError> {
        let (window, pane) = self.pane(pane.0)?;
        (self.tab(window)?.group.0 == group)
            .then_some((window, pane))
            .ok_or(IpcError::UnknownPane)
    }

    fn ipc_id(&self, window: WindowId, pane: PaneId) -> u64 {
        let mut shared = self.source.shared.lock();
        shared.registry.mint(window.into(), pane.get())
    }

    fn publish_operators(&self) {
        let operators = self.tabs.iter().filter_map(|tab| {
            let operator = tab.side.operator()?;
            Some((u64::from(tab.window), operator.clone()))
        });
        self.source.shared.lock().operators = operators.collect();
    }
}

impl ClosingHost for HostWithoutWindows {
    fn ordinary_tab_count(&self) -> usize {
        self.tabs.len()
    }

    fn panes_ending_with(&self, closes: Closes) -> Vec<ClosingPane> {
        let (Closes::Pane(window, _) | Closes::Tab(window)) = closes;
        let ends = |pane: &PaneId| match closes {
            Closes::Pane(_, closing) => *pane == closing,
            Closes::Tab(_) => true,
        };
        let tabs = self.tabs.iter().filter(|tab| tab.window == window);
        tabs.flat_map(|tab| &tab.surfaces)
            .filter(|(pane, _)| ends(pane))
            .map(|(pane, surface)| {
                let running = surface_has_running_program(surface);
                let probe = surface.foreground_probe.as_ref().filter(|_| running);
                ClosingPane {
                    kind: ClosingPaneKind::Split,
                    pane_id: self.ipc_id(window, *pane).into(),
                    program: probe.and_then(noa_pty::ForegroundProcessProbe::poll),
                    running,
                }
            })
            .collect()
    }
}
