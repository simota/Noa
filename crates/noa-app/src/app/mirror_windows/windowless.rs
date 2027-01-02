//! The mirror windows of a viewer kept in memory instead of on a screen: the
//! viewer of `examples/remote-control.rs` (`docs/specs/remote-control.md` §9,
//! S2).

use std::sync::mpsc::{Receiver, RecvTimeoutError};

use noa_config::RemoteHub;
use noa_remote::viewer::Settings;
use serde_json::{Value, json};

use super::super::host_links::directory_on_host;
use super::super::operating_side::OperatingSide;
use super::super::remote_viewer::RemoteViewer;
use super::super::windowless_feel;
use super::changes::orders_over;
use super::*;
use crate::ipc_bridge::EventSink;

const LOOK: Duration = Duration::from_millis(20);
const GRID: GridSize = GridSize::new(100, 30);

pub fn mirror_windows(
    hub: RemoteHub,
    this_device: DeviceName,
    settings: impl Fn() -> Settings + Send + 'static,
    orders: &Receiver<String>,
    tell: impl Fn(Value) + Clone + Send + 'static,
) {
    let events: EventSink = Arc::new(|event| {
        if let UserEvent::HelperProgramFailed(problem) = event {
            eprintln!("{problem}");
        }
        true
    });
    let mut viewer = ViewerWithoutWindows {
        viewer: RemoteViewer::of(hub, settings, Arc::clone(&events)),
        this_device,
        mirrored: HashMap::new(),
        desk: DeskInMemory {
            tabs: HashMap::new(),
            newest_id: 0,
            grid: GRID,
            events,
        },
        told: HashMap::new(),
        tell,
    };
    loop {
        match orders.recv_timeout(LOOK) {
            Ok(order) => viewer.follow(&order),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        viewer.hear();
        viewer.tell_changes();
    }
    viewer.quit();
}

struct Mirrored {
    device: MirroredDevice,
    news: crossbeam_channel::Receiver<News>,
    question: Option<CloseQuestion>,
}

struct ViewerWithoutWindows<T> {
    viewer: RemoteViewer,
    this_device: DeviceName,
    mirrored: HashMap<DeviceName, Mirrored>,
    desk: DeskInMemory,
    told: HashMap<DeviceName, Value>,
    tell: T,
}

impl<T: Fn(Value) + Clone + Send + 'static> ViewerWithoutWindows<T> {
    fn follow(&mut self, order: &str) {
        if order == "wake" {
            return self.viewer.wake();
        }
        let mut words = order.splitn(4, ' ');
        let mut next = || words.next().unwrap_or_default();
        let (verb, device, pane, text) = (next(), next(), next(), next());
        if verb == "resize" {
            let cols = device.parse().expect("COLS");
            self.desk.grid = GridSize::new(cols, pane.parse().expect("ROWS"));
            let tabs: Vec<WindowId> = self.desk.tabs.keys().copied().collect();
            return self.desk.settle(&tabs);
        }
        let name: DeviceName = device.parse().expect("a device name");
        match verb {
            "open" => return self.open(&name),
            "approve" => {
                let fingerprint = pane.parse().expect("a fingerprint");
                return self.viewer.approve(name, fingerprint);
            }
            _ => {}
        }
        let Some(mirrored) = self.mirrored.get_mut(&name) else {
            panic!("no window of {name} is open");
        };
        let device = &mut mirrored.device;
        match verb {
            "agree" => {
                let question = mirrored.question.take().expect("a question is open");
                return device.close_as_agreed(question);
            }
            "screens" => {
                let screens: serde_json::Map<_, _> = self.desk.screens_of(device).collect();
                return (self.tell)(
                    json!({ "event": "screens", "device": name, "panes": screens }),
                );
            }
            _ => {}
        }
        let host_pane: HostPaneId = pane.parse().expect("a pane");
        let local = device.mirror.local_pane(host_pane);
        let tab = local.and_then(|local| Some((*device.tab_of_pane.get(&local)?, local)));
        let (tab, local) = tab.expect("the pane is shown");
        let surface = &self.desk.tabs[&tab].surfaces[&local];
        match verb {
            "new-tab" => device.order(tab, host_pane, HostOrder::NewTab),
            "new-window" => device.order(tab, host_pane, HostOrder::NewWindow),
            "split-right" => device.order(tab, host_pane, HostOrder::Split(Direction::Right)),
            "split-down" => device.order(tab, host_pane, HostOrder::Split(Direction::Down)),
            "close-pane" => device.close_pane(host_pane),
            "close-window" => device.end_display_of(&[tab], &mut self.desk),
            "web-preview" => {
                let directory = directory_on_host(Some(surface), &self.viewer);
                let opened = self.viewer.open_web_preview(&name, directory);
                opened.expect("a hub is configured");
            }
            "take-over" => {
                let connection = remote_of(surface).connection.as_ref();
                let accepted = connection.expect("the pane has a connection").take_over();
                (self.tell)(json!({ "event": "took-over", "accepted": accepted }));
            }
            _ => windowless_feel::follow(surface, (verb, text), &self.tell),
        }
    }

    fn open(&mut self, name: &DeviceName) {
        if let Some(mirrored) = self.mirrored.get_mut(name) {
            let all = WindowChoice::All;
            return mirrored.device.open_again(&all, &mut self.desk);
        }
        let lease = self.viewer.lease(name).expect("a hub is configured");
        let link: Arc<dyn DeviceLink> = lease;
        let mut device = MirroredDevice::new(
            name.clone(),
            Arc::clone(&link),
            Some(self.this_device.clone()),
            String::new(),
            WindowChoice::All,
        );
        let (events, news) = crossbeam_channel::unbounded();
        let answers = events.clone();
        let sync = MirrorSync::start(link, move |event| {
            let _ = events.send(News::Event(event));
        });
        let sync = sync.expect("the mirror starts");
        device.send_to_host = Some(orders_over(sync, move |answer| {
            let _ = answers.send(News::Answer(answer));
        }));
        let question = None;
        self.mirrored.insert(
            name.clone(),
            Mirrored {
                device,
                news,
                question,
            },
        );
    }

    fn hear(&mut self) {
        for (name, mirrored) in &mut self.mirrored {
            while let Ok(news) = mirrored.news.try_recv() {
                let device = &mut mirrored.device;
                let next = match news {
                    News::Event(event) => device.hear(event, &mut self.desk).map(AfterAClose::Tell),
                    News::Answer(answer) => device.answered(answer, &mut self.desk),
                };
                match next {
                    Some(AfterAClose::Tell(text)) => {
                        (self.tell)(json!({ "event": "notice", "device": name, "text": text }));
                    }
                    Some(AfterAClose::Ask(text, question)) => {
                        mirrored.question = Some(question);
                        (self.tell)(json!({ "event": "question", "device": name, "text": text }));
                    }
                    None => {}
                }
            }
        }
    }

    fn tell_changes(&mut self) {
        for (name, mirrored) in &self.mirrored {
            let now = json!({
                "event": "mirror",
                "device": name,
                "problem": self.viewer.problem(name),
                "tabs": self.desk.describe(&mirrored.device),
            });
            if self.told.get(name) != Some(&now) {
                (self.tell)(now.clone());
                self.told.insert(name.clone(), now);
            }
        }
        self.mirrored
            .retain(|_, mirrored| !mirrored.device.is_over());
    }

    fn quit(mut self) {
        self.mirrored.clear();
        for mut surface in self.desk.tabs.into_values().flat_map(|tab| tab.surfaces) {
            surface.1.shutdown();
        }
        self.viewer.quit().wait();
    }
}

fn remote_of(surface: &Surface) -> &RemoteSurfaceTransport {
    match &surface.transport {
        SurfaceTransport::Remote(remote) => remote,
        SurfaceTransport::Local(_) => unreachable!("a mirrored pane is remote"),
    }
}

struct TabInMemory {
    tree: SplitTree,
    floats: FloatSet,
    surfaces: HashMap<PaneId, Surface>,
    focused: PaneId,
    return_pane: PaneId,
}

struct DeskInMemory {
    tabs: HashMap<WindowId, TabInMemory>,
    newest_id: u64,
    grid: GridSize,
    events: EventSink,
}

impl DeskInMemory {
    fn describe(&self, device: &MirroredDevice) -> Value {
        let windows = device.windows.iter();
        let tabs = windows.flat_map(|(window, tabs)| tabs.iter().map(move |tab| (window, tab)));
        tabs.map(|(window, id)| {
            let tab = &self.tabs[&device.tabs[id].tab];
            let panes = visible_pane_ids(&tab.tree, None).into_iter().map(|pane| {
                let remote = remote_of(&tab.surfaces[&pane]);
                let state = match &*remote.state.lock() {
                    RemoteAttachState::Connected => "connected".to_owned(),
                    RemoteAttachState::Reconnecting { .. } => "reconnecting".to_owned(),
                    RemoteAttachState::Detached => "detached".to_owned(),
                    RemoteAttachState::Held(holder) => format!("held by {holder}"),
                };
                json!({ "pane": remote.identity.pane_id, "state": state })
            });
            json!({ "window": window, "tab": id, "panes": panes.collect::<Vec<_>>() })
        })
        .collect()
    }

    fn screens_of(&self, device: &MirroredDevice) -> impl Iterator<Item = (String, Value)> {
        let tabs = device.tabs.values().map(|here| &self.tabs[&here.tab]);
        let surfaces = tabs.flat_map(|tab| tab.surfaces.values());
        surfaces.map(|surface| {
            let text = surface.terminal.lock().scrollback_text();
            let pane = remote_of(surface).identity.pane_id;
            (pane.to_string(), text.unwrap_or_default().into())
        })
    }

    fn surface(&mut self, tab: WindowId, pane: PaneId) -> Option<&mut Surface> {
        self.tabs.get_mut(&tab)?.surfaces.get_mut(&pane)
    }
}

impl Desk for DeskInMemory {
    fn new_pane(&mut self, identity: RemotePaneIdentity, mirrored: MirroredPane) -> Surface {
        let mut terminal = Terminal::new(self.grid);
        terminal.set_reply_writes_enabled(false);
        let mut surface = Surface::new(
            Arc::new(Mutex::new(terminal)),
            SurfaceTransport::Remote(RemoteSurfaceTransport::detached(identity)),
            self.grid,
            PaneRectApp::new(0, 0, 0, 0),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        );
        surface.follow_a_host_pane(mirrored);
        surface
    }

    fn open_tab(&mut self, _: MirrorTab, _: Option<WindowId>) -> Option<WindowId> {
        self.newest_id += 1;
        let tab = WindowId::from(self.newest_id);
        let to_be_replaced = PaneId::alloc();
        self.tabs.insert(
            tab,
            TabInMemory {
                tree: SplitTree::leaf(to_be_replaced),
                floats: FloatSet::default(),
                surfaces: HashMap::new(),
                focused: to_be_replaced,
                return_pane: to_be_replaced,
            },
        );
        Some(tab)
    }

    fn place_tab(&mut self, _: WindowId, _: Beside) {}

    fn describe_tab(&mut self, _: WindowId, _: MirrorTab) {}

    fn take_pane(&mut self, tab: WindowId, pane: PaneId) -> Option<Surface> {
        self.tabs.get_mut(&tab)?.surfaces.remove(&pane)
    }

    fn set_panes(&mut self, tab: WindowId, panes: &TabPanes, arrivals: Vec<Arrival>) {
        let Some(tab) = self.tabs.get_mut(&tab) else {
            return;
        };
        let arranged = arrange(
            TabParts {
                tree: &mut tab.tree,
                floats: &mut tab.floats,
                surfaces: &mut tab.surfaces,
                focused: &mut tab.focused,
                return_pane: &mut tab.return_pane,
                zoomed: None,
            },
            panes,
            arrivals,
        );
        for mut surface in arranged.left_over {
            surface.shutdown();
        }
    }

    fn carry_view(&mut self, _: WindowId, _: WindowId) {}

    fn follow_host_size(&mut self, tab: WindowId, pane: PaneId, size: Option<GridSize>) {
        if let Some(surface) = self.surface(tab, pane) {
            surface.follow_host_size(size);
        }
    }

    fn settle(&mut self, changed: &[WindowId]) {
        for tab in changed {
            if let Some(tab) = self.tabs.get_mut(tab) {
                let places: Vec<_> = tab.surfaces.keys().map(|pane| (*pane, self.grid)).collect();
                apply_pane_grid_resize(&mut OperatingSide::default(), &mut tab.surfaces, &places);
            }
        }
    }

    fn attach_pane(&mut self, tab: WindowId, pane: PaneId, target: RemoteTarget, instance: &str) {
        let events = Arc::clone(&self.events);
        if let Some(surface) = self.surface(tab, pane) {
            connect_to_host(
                surface,
                (tab, pane),
                target,
                instance,
                Arc::default(),
                events,
            );
        }
    }

    fn close_tab(&mut self, tab: WindowId) {
        if let Some(mut closed) = self.tabs.remove(&tab) {
            closed.surfaces.values_mut().for_each(Surface::shutdown);
        }
    }

    fn bring_to_front(&mut self, _: &[WindowId]) {}

    fn follow_auto_approve(&mut self, _: WindowId, _: bool) {}

    fn describe_pane(&mut self, _: WindowId, _: PaneId, _: &HostPanel) {}

    fn focus_ordered_pane(&mut self, _: WindowId, _: PaneId) {}

    fn focus_after_float(&mut self, _: WindowId, _: PaneId, _: FloatAction) {}

    fn stop_divider_drag(&mut self, _: WindowId) {}
}
