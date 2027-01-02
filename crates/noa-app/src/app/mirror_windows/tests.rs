use std::collections::BTreeSet;

use noa_grid::SelectionPoint;
use noa_ipc::backend::{GridResult, IpcBackend, PaneRef, TextResult, WindowRef};
use noa_ipc::layout::{
    FloatLayout, LayoutApplied, LayoutChange, PaneSide, SplitOrientation as HostSplit, TabLayout,
};
use noa_ipc::{
    ApplyLayoutParams, AttachOutputSender, Broadcaster, CAPABILITY_REMOTE_WINDOWS_V1, IpcError,
    WireId,
};

use super::super::remote_layout::tests::{ServedHost, with_panes};
use super::changes::Asked;
use super::*;
use crate::mirror_sync::AwayReason;
use crate::remote_attach::device_tests::{
    FakeLink, ForwardedServer, PATIENCE, attach_over_ipc, wait_until,
};
use crate::remote_attach::{RemoteAttachState, RemoteConnectionHandle};

mod changes;

const FIRST: &str = "first start";
const SECOND: &str = "second start";

fn pane(id: HostPaneId) -> LayoutNode {
    sized(id, 90, 20)
}

fn sized(id: HostPaneId, cols: u32, rows: u32) -> LayoutNode {
    LayoutNode::Pane {
        cols,
        pane_id: id.into(),
        rows,
    }
}

fn split(first: LayoutNode, second: LayoutNode) -> LayoutNode {
    LayoutNode::Split {
        first: Box::new(first),
        orientation: HostSplit::Horizontal,
        ratio: 0.5,
        second: Box::new(second),
    }
}

fn tab(id: HostTabId, root: LayoutNode) -> TabLayout {
    TabLayout {
        auto_approve: false,
        floats: Vec::new(),
        operated_by: None,
        root: Some(root),
        title: format!("tab {id}"),
        unlisted_splits: false,
        window_id: id.into(),
    }
}

fn window(id: HostWindowId, revision: u64, tabs: Vec<TabLayout>) -> WindowLayout {
    WindowLayout {
        revision,
        tabs,
        window_group_id: id.into(),
    }
}

fn replaced(instance: &str, windows: Vec<WindowLayout>) -> MirrorEvent {
    MirrorEvent::Replaced {
        instance: instance.to_owned(),
        windows,
    }
}

fn changed(windows: Vec<WindowLayout>) -> MirrorEvent {
    MirrorEvent::Changed {
        windows,
        removed: Vec::new(),
    }
}

struct FakeTab {
    group: u64,
    title: String,
    mirror: MirrorTab,
    tree: SplitTree,
    floats: FloatSet,
    surfaces: HashMap<PaneId, Surface>,
    focused: PaneId,
    return_pane: PaneId,
    zoomed: Option<PaneId>,
}

#[derive(Default)]
struct FakeDesk {
    tabs: HashMap<WindowId, FakeTab>,
    order: Vec<WindowId>,
    ids: u64,
    attached: Vec<HostPaneId>,
    brought_to_front: Vec<Vec<WindowId>>,
    connects: bool,
    focused_as_ordered: Vec<(WindowId, PaneId)>,
    stopped_drags: Vec<WindowId>,
    auto_approves: HashMap<WindowId, bool>,
    person_is_in: Option<WindowId>,
    described: HashMap<(WindowId, PaneId), HostPanel>,
}

fn placeholder() -> Surface {
    surface_of(RemotePaneIdentity {
        endpoint: String::new(),
        pane_id: 0,
        cached_title: None,
        server_instance: None,
    })
}

fn surface_of(identity: RemotePaneIdentity) -> Surface {
    let size = GridSize::new(80, 24);
    Surface::new(
        Arc::new(Mutex::new(Terminal::new(size))),
        SurfaceTransport::Remote(RemoteSurfaceTransport::detached(identity)),
        size,
        PaneRectApp::new(0, 0, 0, 0),
        Arc::default(),
        Arc::default(),
        Arc::default(),
    )
}

fn remote_of(surface: &Surface) -> &RemoteSurfaceTransport {
    match &surface.transport {
        SurfaceTransport::Remote(remote) => remote,
        SurfaceTransport::Local(_) => panic!("a mirrored pane is remote"),
    }
}

impl Desk for FakeDesk {
    fn new_pane(&mut self, identity: RemotePaneIdentity, mirrored: MirroredPane) -> Surface {
        let mut surface = surface_of(identity);
        mirrored.set_colors(Arc::new(noa_ipc::PaneColors {
            background: (0, 0, 0),
            cursor: (0, 0, 0),
            foreground: (0, 0, 0),
            palette: Box::new([(0, 0, 0); noa_ipc::PALETTE_COLORS]),
        }));
        surface.follow_a_host_pane(mirrored);
        surface
    }

    fn open_tab(&mut self, mirror: MirrorTab, sibling: Option<WindowId>) -> Option<WindowId> {
        self.ids += 1;
        let tab = WindowId::from(self.ids);
        let first = PaneId::alloc();
        self.tabs.insert(
            tab,
            FakeTab {
                group: sibling.map_or(1000 + self.ids, |sibling| self.tabs[&sibling].group),
                title: "Noa".to_owned(),
                mirror,
                tree: SplitTree::leaf(first),
                floats: FloatSet::default(),
                surfaces: HashMap::from([(first, placeholder())]),
                focused: first,
                return_pane: first,
                zoomed: None,
            },
        );
        self.order.push(tab);
        Some(tab)
    }

    fn place_tab(&mut self, tab: WindowId, beside: Beside) {
        let group = self.tabs[&tab].group;
        let tabs: Vec<WindowId> = self.tabs_of_group(group);
        let from = tabs.iter().position(|id| *id == tab).unwrap();
        let to = from
            .checked_add_signed(steps_to(&tabs, tab, beside))
            .unwrap();
        let mut reordered = tabs;
        reordered.remove(from);
        reordered.insert(to, tab);
        reorder_group(&mut self.order, &reordered);
    }

    fn describe_tab(&mut self, tab: WindowId, now: MirrorTab) {
        let tab = self.tabs.get_mut(&tab).unwrap();
        let shown = remote_of(&tab.surfaces[&tab.focused]).shown_state();
        tab.title = now.window_title(None, &shown);
        now.tell_operator(&tab.surfaces);
        tab.mirror = now;
    }

    fn take_pane(&mut self, tab: WindowId, pane: PaneId) -> Option<Surface> {
        self.tabs.get_mut(&tab)?.surfaces.remove(&pane)
    }

    fn set_panes(&mut self, tab: WindowId, panes: &TabPanes, arrivals: Vec<Arrival>) {
        let tab = self.tabs.get_mut(&tab).unwrap();
        let arranged = arrange(
            TabParts {
                tree: &mut tab.tree,
                floats: &mut tab.floats,
                surfaces: &mut tab.surfaces,
                focused: &mut tab.focused,
                return_pane: &mut tab.return_pane,
                zoomed: tab.zoomed,
            },
            panes,
            arrivals,
        );
        tab.zoomed = arranged.zoomed;
        assert!(
            arranged
                .left_over
                .iter()
                .all(|surface| remote_of(surface).identity.endpoint.is_empty()),
            "a mirrored pane was thrown away"
        );
    }

    fn carry_view(&mut self, from: WindowId, to: WindowId) {
        let (focused, zoomed) = (self.tabs[&from].focused, self.tabs[&from].zoomed);
        let to = self.tabs.get_mut(&to).unwrap();
        (to.focused, to.zoomed) = (focused, zoomed);
    }

    fn follow_host_size(&mut self, tab: WindowId, pane: PaneId, size: Option<GridSize>) {
        let tab = self.tabs.get_mut(&tab).unwrap();
        tab.surfaces.get_mut(&pane).unwrap().follow_host_size(size);
    }

    fn settle(&mut self, changed: &[WindowId]) {
        for tab in changed {
            let tab = &self.tabs[tab];
            let mut placed: Vec<u64> = visible_pane_ids(&tab.tree, None)
                .into_iter()
                .chain(tab.floats.floats().iter().map(|float| float.id))
                .map(PaneId::get)
                .collect();
            let mut held: Vec<u64> = tab.surfaces.keys().map(|pane| pane.get()).collect();
            placed.sort_unstable();
            held.sort_unstable();
            assert_eq!(placed, held, "every placed pane has a surface");
            assert!(tab.surfaces.contains_key(&tab.focused));
        }
    }

    fn attach_pane(&mut self, tab: WindowId, pane: PaneId, target: RemoteTarget, instance: &str) {
        let RemoteTarget::Device { pane_id, .. } = &target else {
            panic!("a mirrored pane is a pane of a device");
        };
        self.attached.push(*pane_id);
        if !self.connects {
            return;
        }
        let tab = self.tabs.get_mut(&tab).unwrap();
        let surface = tab.surfaces.get_mut(&pane).unwrap();
        let SurfaceTransport::Remote(remote) = &mut surface.transport else {
            panic!("a mirrored pane is remote");
        };
        let mirrored = remote.mirrored.as_ref().unwrap();
        remote.connection = Some(attach_over_ipc(
            ListedPane {
                target,
                server_instance: Some(instance.to_owned()),
                mirrored: Some((GridSize::new(100, 30), mirrored.pane.clone())),
            },
            surface.terminal.clone(),
            remote.state.clone(),
        ));
    }

    fn close_tab(&mut self, tab: WindowId) {
        let mut closed = self.tabs.remove(&tab).unwrap();
        closed.surfaces.values_mut().for_each(Surface::shutdown);
        self.order.retain(|other| *other != tab);
    }

    fn bring_to_front(&mut self, first_tabs: &[WindowId]) {
        self.brought_to_front.push(first_tabs.to_vec());
    }

    fn follow_auto_approve(&mut self, tab: WindowId, on: bool) {
        self.auto_approves.insert(tab, on);
    }

    fn describe_pane(&mut self, tab: WindowId, pane: PaneId, now: &HostPanel) {
        assert!(self.tabs[&tab].surfaces.contains_key(&pane));
        self.described.insert((tab, pane), now.clone());
    }

    fn focus_ordered_pane(&mut self, tab: WindowId, pane: PaneId) {
        assert!(self.tabs[&tab].surfaces.contains_key(&pane));
        self.focused_as_ordered.push((tab, pane));
    }

    fn focus_after_float(&mut self, tab: WindowId, float: PaneId, action: FloatAction) {
        if self.person_is_in != Some(tab) {
            return;
        }
        let tab = self.tabs.get_mut(&tab).unwrap();
        let split_focus = if tab.floats.contains(tab.focused) {
            tab.return_pane
        } else {
            tab.focused
        };
        let next = focus_after_float(action, float, &tab.floats, tab.focused, split_focus);
        tab.focused = next.unwrap_or(tab.focused);
    }

    fn stop_divider_drag(&mut self, tab: WindowId) {
        self.stopped_drags.push(tab);
    }
}

impl FakeDesk {
    fn tabs_of_group(&self, group: u64) -> Vec<WindowId> {
        let is_in_group = |tab: &&WindowId| self.tabs[tab].group == group;
        self.order.iter().filter(is_in_group).copied().collect()
    }

    fn shown(&self) -> Vec<Vec<Vec<HostPaneId>>> {
        let mut groups: Vec<u64> = Vec::new();
        for tab in &self.order {
            let group = self.tabs[tab].group;
            if !groups.contains(&group) {
                groups.push(group);
            }
        }
        let host_pane =
            |tab: &FakeTab, pane: PaneId| remote_of(&tab.surfaces[&pane]).identity.pane_id;
        groups
            .into_iter()
            .map(|group| {
                self.tabs_of_group(group)
                    .into_iter()
                    .map(|tab| {
                        let tab = &self.tabs[&tab];
                        visible_pane_ids(&tab.tree, None)
                            .into_iter()
                            .chain(tab.floats.floats().iter().map(|float| float.id))
                            .map(|pane| host_pane(tab, pane))
                            .collect()
                    })
                    .collect()
            })
            .collect()
    }

    fn find(&self, host_pane: HostPaneId) -> (WindowId, PaneId) {
        let mut found = self.tabs.iter().flat_map(|(tab, state)| {
            state
                .surfaces
                .iter()
                .filter(|(_, surface)| remote_of(surface).identity.pane_id == host_pane)
                .map(|(pane, _)| (*tab, *pane))
        });
        let only = found.next().expect("the pane is shown");
        assert!(found.next().is_none(), "pane {host_pane} is shown twice");
        only
    }

    fn surface(&self, host_pane: HostPaneId) -> &Surface {
        let (tab, pane) = self.find(host_pane);
        &self.tabs[&tab].surfaces[&pane]
    }

    fn connection(&self, host_pane: HostPaneId) -> &RemoteConnectionHandle {
        remote_of(self.surface(host_pane))
            .connection
            .as_ref()
            .unwrap()
    }

    fn tab_of(&self, host_pane: HostPaneId) -> &FakeTab {
        &self.tabs[&self.find(host_pane).0]
    }
}

fn device(link: Arc<FakeLink>, listed_by: &str, choice: WindowChoice) -> MirroredDevice {
    MirroredDevice::new(
        "home-mini".parse().unwrap(),
        link,
        Some("office-mbp".parse().unwrap()),
        listed_by.to_owned(),
        choice,
    )
}

fn all_windows() -> (MirroredDevice, FakeDesk) {
    let device = device(FakeLink::down(), FIRST, WindowChoice::All);
    (device, FakeDesk::default())
}

#[derive(Default)]
struct Machine {
    windows: Mutex<Vec<WindowLayout>>,
    outputs: Mutex<HashMap<PaneRef, AttachOutputSender>>,
    attached: Mutex<Vec<PaneRef>>,
    sizes: Mutex<BTreeSet<(PaneRef, u16, u16)>>,
    closed: Mutex<Vec<PaneRef>>,
    on_apply: Option<OnApply>,
    clipboard_answers: Mutex<Vec<Vec<u8>>>,
    offered_answers: AtomicUsize,
}

type OnApply = Box<dyn Fn(LayoutChange) -> Result<LayoutApplied, IpcError> + Send + Sync>;

impl IpcBackend for Machine {
    fn capabilities(&self) -> Vec<&'static str> {
        vec![
            CAPABILITY_REMOTE_WINDOWS_V1,
            noa_ipc::CAPABILITY_PANE_ASKS_V1,
        ]
    }

    fn take_asks(&self, _: PaneRef, _: u64, _: noa_ipc::PaneColors) -> Result<(), IpcError> {
        Ok(())
    }

    fn list_windows(&self) -> Result<Vec<WindowLayout>, IpcError> {
        Ok(self.windows.lock().clone())
    }

    fn apply_layout(
        &self,
        _: WindowRef,
        _: Option<u64>,
        change: LayoutChange,
    ) -> Result<LayoutApplied, IpcError> {
        match &self.on_apply {
            Some(on_apply) => on_apply(change),
            None => Err(IpcError::Unsupported("apply_layout")),
        }
    }

    fn list_panels(&self) -> Arc<Vec<noa_ipc::Panel>> {
        Arc::default()
    }

    fn get_text(
        &self,
        _: PaneRef,
        _: noa_ipc::TextSource,
        _: usize,
    ) -> Result<TextResult, IpcError> {
        Err(IpcError::Unsupported("get_text"))
    }

    fn get_grid(&self, _: PaneRef, _: u64, _: u64) -> Result<GridResult, IpcError> {
        Err(IpcError::Unsupported("get_grid"))
    }

    fn send_text(&self, _: PaneRef, _: &str, _: bool, _: bool, _: bool) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("send_text"))
    }

    fn focus_pane(&self, _: PaneRef) -> Result<(), IpcError> {
        Err(IpcError::Unsupported("focus_pane"))
    }

    fn new_tab(&self, _: Option<WindowRef>) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("new_tab"))
    }

    fn split(&self, _: PaneRef, _: noa_ipc::SplitDirection) -> Result<PaneRef, IpcError> {
        Err(IpcError::Unsupported("split"))
    }

    fn close_pane(&self, pane: PaneRef) -> Result<(), IpcError> {
        self.closed.lock().push(pane);
        Ok(())
    }

    fn validate_attach(&self, _: PaneRef) -> Result<(), IpcError> {
        Ok(())
    }

    fn open_attach(
        &self,
        pane: PaneRef,
        _: u64,
        output: AttachOutputSender,
    ) -> Result<noa_ipc::AttachSeed, IpcError> {
        self.outputs.lock().insert(pane, output);
        self.attached.lock().push(pane);
        Ok(format!("\x1bcseed of {pane}\r\n").into_bytes().into())
    }

    fn write_attach(&self, pane: PaneRef, _: u64, bytes: &[u8]) -> Result<(), IpcError> {
        if crate::ipc_bridge::is_clipboard_answer(bytes) {
            let offered = self.offered_answers.fetch_add(1, Ordering::AcqRel);
            if offered % 50 == 1 {
                return Err(IpcError::NotReady("no room".to_owned()));
            }
            self.clipboard_answers.lock().push(bytes.to_vec());
            return Ok(());
        }
        let output = self.outputs.lock().get(&pane).cloned();
        output
            .ok_or(IpcError::PaneClosed)?
            .send(bytes.to_vec())
            .map_err(|_| IpcError::PaneClosed)
    }

    fn resize_pane(&self, pane: PaneRef, _: u64, cols: u16, rows: u16) -> Result<(), IpcError> {
        self.sizes.lock().insert((pane, cols, rows));
        Ok(())
    }
}

struct Session {
    device: MirroredDevice,
    desk: FakeDesk,
    news: crossbeam_channel::Receiver<News>,
    said: Vec<AfterAClose>,
    notices: Vec<String>,
}

impl Session {
    fn start(link: Arc<FakeLink>) -> Self {
        let mut device = device(
            link.clone(),
            noa_ipc::server::server_instance_id(),
            WindowChoice::All,
        );
        let (told, news) = crossbeam_channel::unbounded();
        let answers = told.clone();
        let sync = MirrorSync::start(link, move |event| {
            let _ = told.send(News::Event(event));
        });
        device.send_to_host = Some(super::changes::orders_over(sync.unwrap(), move |answer| {
            let _ = answers.send(News::Answer(answer));
        }));
        Self {
            device,
            desk: FakeDesk {
                connects: true,
                ..FakeDesk::default()
            },
            news,
            said: Vec::new(),
            notices: Vec::new(),
        }
    }

    fn hear_what_came(&mut self) {
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::Event(event) => {
                    self.notices.extend(self.device.hear(event, &mut self.desk));
                }
                News::Answer(answer) => {
                    let is_about_a_close = matches!(answer.asked, Asked::Close(_));
                    match self.device.answered(answer, &mut self.desk) {
                        Some(AfterAClose::Tell(notice)) if !is_about_a_close => {
                            self.notices.push(notice);
                        }
                        said => self.said.extend(said),
                    }
                }
            }
        }
    }

    fn next_said(&mut self) -> AfterAClose {
        wait_until("what follows a close", || {
            self.hear_what_came();
            !self.said.is_empty()
        });
        self.said.remove(0)
    }

    fn follow_host(&mut self, host: &ServedHost) {
        self.follow_until("the host is listed", |desk| !desk.tabs.is_empty());
        assert_eq!(self.trees(), host.trees());
    }

    fn tab_of(&self, host_pane: HostPaneId) -> WindowId {
        self.desk.find(host_pane).0
    }

    fn follow_until(&mut self, what: &str, holds: impl Fn(&FakeDesk) -> bool) {
        wait_until(what, || {
            self.hear_what_came();
            holds(&self.desk)
        });
    }

    fn apply(&mut self, window: HostWindowId, change: LayoutChange) -> LayoutApplied {
        let revision = {
            let mut shown = self.device.mirror.windows();
            let shown = shown.find(|shown| shown.window_group_id.0 == window);
            shown.unwrap().revision
        };
        let params = ApplyLayoutParams {
            window_group_id: window.into(),
            expected_revision: Some(revision),
            change,
        };
        self.device.send(params, Asked::Other { tab: 10 });
        loop {
            match self.news.recv_timeout(PATIENCE).unwrap() {
                News::Event(event) => assert_eq!(self.device.hear(event, &mut self.desk), None),
                News::Answer(answer) => return answer.result.unwrap(),
            }
        }
    }

    fn trees(&self) -> Vec<(HostTabId, SplitTree)> {
        let tabs = self.device.tabs.iter();
        tabs.map(|(id, here)| {
            let tab = &self.desk.tabs[&here.tab];
            let host_pane = |pane| remote_of(&tab.surfaces[&pane]).identity.pane_id;
            let tree = with_panes(&tab.tree, &|pane| PaneId::new(host_pane(pane)));
            (*id, tree)
        })
        .collect()
    }
}

fn is_connected(desk: &FakeDesk, host_pane: HostPaneId) -> bool {
    desk.connection(host_pane).state() == RemoteAttachState::Connected
}

fn screen(surface: &Surface) -> String {
    let text = surface.terminal.lock().scrollback_text();
    text.unwrap_or_default()
}

#[test]
fn a_pane_keeps_its_connection_scroll_position_and_selection_wherever_the_host_moves_it() {
    let machine = Arc::new(Machine {
        windows: Mutex::new(vec![window(1, 1, vec![tab(10, split(pane(1), pane(2)))])]),
        ..Machine::default()
    });
    let broadcaster = Broadcaster::new();
    let server = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        machine.clone(),
        broadcaster.clone(),
        "mw-move",
        "token-a",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let mut session = Session::start(link.clone());
    session.follow_until("the panes are attached", |desk| {
        !desk.tabs.is_empty() && is_connected(desk, 1) && is_connected(desk, 2)
    });
    assert_eq!(session.desk.shown(), [[[1, 2]]]);

    let surface = session.desk.surface(1);
    let (terminal, state) = (surface.terminal.clone(), remote_of(surface).state.clone());
    let lines: String = (0..60).map(|line| format!("line {line}\r\n")).collect();
    assert!(session.desk.connection(1).send_input(lines.into_bytes()));
    wait_until("the output", || {
        screen(session.desk.surface(1)).contains("line 59")
    });
    {
        let mut terminal = terminal.lock();
        terminal.set_selection(SelectionPoint::new(0, 2), SelectionPoint::new(3, 2));
        terminal.scroll_viewport_up(7);
    }
    let selected = terminal.lock().selected_text();
    assert!(selected.is_some());
    let as_before = |desk: &FakeDesk| {
        let surface = desk.surface(1);
        assert!(Arc::ptr_eq(&surface.terminal, &terminal));
        assert!(Arc::ptr_eq(&remote_of(surface).state, &state));
        assert!(is_connected(desk, 1));
        assert_eq!(terminal.lock().viewport_offset(), 7);
        assert_eq!(terminal.lock().selected_text(), selected);
    };

    let publish = |windows: Vec<WindowLayout>| {
        machine.windows.lock().clone_from(&windows);
        broadcaster.broadcast_layout(windows, Vec::new());
    };
    publish(vec![window(
        1,
        2,
        vec![tab(10, split(pane(2), pane(3))), tab(11, pane(1))],
    )]);
    session.follow_until("the pane is in another tab", |desk| {
        desk.shown() == [[vec![2, 3], vec![1]]]
    });
    as_before(&session.desk);

    publish(vec![
        window(1, 3, vec![tab(10, split(pane(2), pane(3)))]),
        window(2, 1, vec![tab(11, split(pane(4), pane(1)))]),
    ]);
    session.follow_until("the tab is in a window of its own", |desk| {
        desk.shown() == [[[2, 3]], [[4, 1]]]
    });
    as_before(&session.desk);
    session.follow_until("the later panes are attached", |desk| {
        is_connected(desk, 3) && is_connected(desk, 4)
    });
    let mut attached = machine.attached.lock().clone();
    attached.sort_unstable();
    assert_eq!(attached, [1, 2, 3, 4]);
    let sizes = machine.sizes.lock().clone();
    assert!((1..=4).all(|pane| sizes.contains(&(pane, 100, 30))));

    let shown_in = session.tab_of(4);
    session
        .device
        .end_display_of(&[shown_in], &mut session.desk);
    assert_eq!(session.desk.shown(), [[[2, 3]]]);
    assert!(machine.closed.lock().is_empty());
}

#[test]
fn a_mirror_ends_up_with_the_windows_a_host_lists_and_changes() {
    let host = ServedHost::with_two_windows();
    let server = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        host.backend(),
        host.broadcaster.clone(),
        "mw-host",
        "token-h",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-h");
    let mut session = Session::start(link);
    session.desk.connects = false;
    session.follow_until("the host is listed", |desk| {
        desk.shown() == [[[101, 102]], [[103, 104]]]
    });
    assert_eq!(session.trees(), host.trees());
    let moved = session.desk.surface(101).terminal.clone();

    let split = session.apply(
        1,
        LayoutChange::Split {
            from_pane_id: WireId(102),
            side: PaneSide::Down,
        },
    );
    let created = split.pane_id.unwrap().0;
    session.follow_until("the split is shown", |desk| {
        desk.shown() == [[vec![101, 102, created]], [vec![103, 104]]]
    });
    assert_eq!(session.trees(), host.trees());

    session.apply(
        1,
        LayoutChange::MovePane {
            pane_id: WireId(101),
            target_pane_id: WireId(104),
            edge: PaneSide::Left,
        },
    );
    session.follow_until("the pane is in the other window", |desk| {
        desk.shown() == [[vec![102, created]], [vec![103, 101, 104]]]
    });
    assert!(Arc::ptr_eq(&session.desk.surface(101).terminal, &moved));
    assert_eq!(session.trees(), host.trees());
    let mirrored: Vec<_> = session.device.mirror.windows().cloned().collect();
    assert_eq!(mirrored, host.listed());
}

#[test]
fn a_drop_in_the_middle_of_a_pane_swaps_and_leaves_the_split_and_its_ratio() {
    let host = ServedHost::with_two_windows();
    let (_server, _link, mut session) = serve(&host, "mw-swap");
    let stacked_at = |first, second| {
        let [first, second] = [first, second].map(|pane| SplitTree::leaf(PaneId::new(pane)));
        SplitTree::split(SplitOrientation::Vertical, 0.75, first, second)
    };
    assert_eq!(session.trees()[1], (20, stacked_at(103, 104)));

    let here = session.tab_of(103);
    let dropped = HostOrder::for_drop(104, PaneZone::Center);
    session.device.order(here, 103, dropped);
    session.follow_until("the panes are swapped", |desk| {
        desk.shown() == [[[101, 102]], [[104, 103]]]
    });
    assert_eq!(session.trees()[1], (20, stacked_at(104, 103)));
    assert_eq!(session.trees(), host.trees());

    let dropped = HostOrder::for_drop(104, PaneZone::Edge(Direction::Right));
    session.device.order(here, 103, dropped);
    session.follow_until("the pane is beside the other", |desk| {
        desk.shown() == [[[101, 102]], [[104, 103]]]
            && matches!(
                desk.tab_of(103).tree,
                SplitTree::Split {
                    orientation: SplitOrientation::Horizontal,
                    ..
                }
            )
    });
    let (pane_id, target_pane_id) = (WireId(103), WireId(104));
    assert_eq!(
        host.asked(),
        [
            LayoutChange::SwapPanes {
                pane_id,
                target_pane_id,
            },
            LayoutChange::MovePane {
                pane_id,
                target_pane_id,
                edge: PaneSide::Right,
            },
        ]
    );
    assert!(session.notices.is_empty(), "{:?}", session.notices);

    let source = include_str!("../pane_drag.rs");
    for (function, zone) in [
        ("fn commit_pane_swap(", "PaneZone::Center"),
        ("fn commit_pane_move(", "PaneZone::Edge(direction)"),
    ] {
        let body = &source[source.find(function).expect(function)..];
        let body = &body[..body.find("\n    }\n").expect(function)];
        assert!(body.contains(zone), "{function} {zone}");
    }
}

#[test]
fn a_split_or_a_move_that_changes_the_width_keeps_the_selection_and_the_reading_place() {
    let (mut device, mut desk) = all_windows();
    let show = |revision, tabs| changed(vec![window(1, revision, tabs)]);
    device.hear(
        replaced(FIRST, vec![window(1, 1, vec![tab(10, pane(1))])]),
        &mut desk,
    );
    let terminal = desk.surface(1).terminal.clone();
    let state = remote_of(desk.surface(1)).state.clone();
    let lines: String = (0..60)
        .map(|line| format!("line {line} {}\r\n", "word ".repeat(14)))
        .collect();
    noa_vt::Stream::new().feed(lines.as_bytes(), &mut *terminal.lock());
    terminal.lock().scroll_viewport_up(15);
    let first_line = || {
        let terminal = terminal.lock();
        let row = terminal.active().visible_row(0).unwrap();
        let text: String = row.cells.iter().take(8).map(|cell| cell.ch).collect();
        text
    };
    let top = terminal.lock().active().visible_row_base();
    terminal.lock().set_selection(
        SelectionPoint::new(5, top + 1),
        SelectionPoint::new(69, top + 2),
    );
    let (read, selected) = (first_line(), terminal.lock().selected_text());
    assert!(read.starts_with("line "));
    assert!(selected.as_ref().is_some_and(|text| text.contains('\n')));

    for (revision, tabs) in [
        (2, vec![tab(10, split(sized(1, 45, 20), sized(2, 44, 20)))]),
        (
            3,
            vec![tab(10, sized(2, 90, 20)), tab(11, sized(1, 60, 12))],
        ),
        (4, vec![tab(10, split(sized(2, 60, 20), sized(1, 29, 30)))]),
        (5, vec![tab(10, sized(1, 90, 20))]),
    ] {
        device.hear(show(revision, tabs), &mut desk);
        let surface = desk.surface(1);
        assert!(Arc::ptr_eq(&surface.terminal, &terminal));
        assert!(Arc::ptr_eq(&remote_of(surface).state, &state));
        assert_eq!(surface.grid_size, terminal.lock().size);
        assert_eq!(terminal.lock().selected_text(), selected, "{revision}");
        assert_eq!(first_line(), read, "{revision}");
    }
}

#[test]
fn a_tab_that_moves_behind_another_window_keeps_its_name() {
    let (mut device, mut desk) = all_windows();
    device.hear(
        replaced(
            FIRST,
            vec![
                window(1, 1, vec![tab(10, pane(1)), tab(11, pane(2))]),
                window(2, 1, vec![tab(20, pane(3))]),
            ],
        ),
        &mut desk,
    );
    let name = desk.tab_of(2).title.clone();
    assert!(name.starts_with("home-mini · tab 11"), "{name}");
    device.hear(
        changed(vec![
            window(1, 2, vec![tab(10, pane(1))]),
            window(2, 2, vec![tab(20, pane(3)), tab(11, pane(2))]),
        ]),
        &mut desk,
    );
    assert_eq!(desk.shown(), [vec![vec![1]], vec![vec![3], vec![2]]]);
    assert_eq!(desk.tab_of(2).title, name);
}

#[test]
fn a_device_is_let_go_when_its_last_chosen_window_closes_there() {
    let link = FakeLink::down();
    let users_without_the_mirror = Arc::strong_count(&link);
    let mut mirrors = MirrorWindows::default();
    let mut desk = FakeDesk::default();
    let mut device = device(link.clone(), FIRST, WindowChoice::One(1));
    let away = MirrorEvent::Away {
        reason: AwayReason::LinkDown,
    };
    device.hear(away.clone(), &mut desk);
    mirrors.keep_unless_over(device);
    let name: DeviceName = "home-mini".parse().unwrap();
    let mut device = mirrors.devices.remove(&name).expect("it waits for a list");

    let windows = vec![
        window(1, 1, vec![tab(10, pane(1))]),
        window(2, 1, vec![tab(20, pane(2))]),
    ];
    device.hear(replaced(FIRST, windows), &mut desk);
    device.hear(away, &mut desk);
    mirrors.keep_unless_over(device);
    let mut device = mirrors.devices.remove(&name).expect("it shows a window");

    device.hear(
        MirrorEvent::Changed {
            windows: Vec::new(),
            removed: vec![1],
        },
        &mut desk,
    );
    assert!(desk.tabs.is_empty());
    mirrors.keep_unless_over(device);
    assert!(mirrors.devices.is_empty());
    assert_eq!(Arc::strong_count(&link), users_without_the_mirror);
}

#[test]
fn a_device_that_comes_back_shows_its_last_picture_until_then_and_needs_no_action() {
    let machine = Arc::new(Machine {
        windows: Mutex::new(vec![window(1, 1, vec![tab(10, pane(1))])]),
        ..Machine::default()
    });
    let instance = noa_ipc::server::server_instance_id();
    let start = |name: &str, instance: &str| {
        ForwardedServer::start_as(
            instance,
            machine.clone(),
            Broadcaster::new(),
            name,
            "token-a",
        )
    };
    let server = start("mw-away", instance);
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let mut session = Session::start(link.clone());
    session.follow_until("the pane is attached", |desk| {
        !desk.tabs.is_empty() && is_connected(desk, 1)
    });
    assert!(session.desk.connection(1).send_input(b"typed".to_vec()));
    wait_until("the echo", || {
        screen(session.desk.surface(1)).contains("typed")
    });
    let terminal = session.desk.surface(1).terminal.clone();

    link.go_down();
    wait_until("the loss", || !is_connected(&session.desk, 1));
    session.follow_until("the news of the loss", |_| true);
    assert_eq!(session.desk.shown(), [[[1]]]);
    assert!(screen(session.desk.surface(1)).contains("typed"));
    assert!(!session.desk.connection(1).send_input(b"lost".to_vec()));

    machine
        .windows
        .lock()
        .clone_from(&vec![window(1, 2, vec![tab(10, split(pane(1), pane(2)))])]);
    link.come_up(&server.socket, "token-a");
    session.follow_until("the layout and the panes are back", |desk| {
        desk.shown() == [[[1, 2]]] && is_connected(desk, 1) && is_connected(desk, 2)
    });
    assert!(Arc::ptr_eq(&session.desk.surface(1).terminal, &terminal));

    let other_instance = "0123456789abcdef0123456789abcdef";
    let second = start("mw-again", other_instance);
    link.come_up(&second.socket, "token-a");
    session.follow_until("the windows of the new start", |desk| {
        let surface = desk.surface(1);
        !Arc::ptr_eq(&surface.terminal, &terminal) && is_connected(desk, 1)
    });
    assert_eq!(session.desk.shown(), [[[1, 2]]]);
    assert_eq!(
        remote_of(session.desk.surface(1)).identity.server_instance,
        Some(other_instance.to_owned())
    );
}

#[test]
fn only_the_choice_of_a_person_brings_windows_to_the_front() {
    let (mut device, mut desk) = all_windows();
    let two = vec![
        window(1, 1, vec![tab(10, pane(1)), tab(11, pane(2))]),
        window(2, 1, vec![tab(20, pane(3))]),
    ];
    assert_eq!(device.hear(replaced(FIRST, two), &mut desk), None);
    let first_tabs = [desk.find(1).0, desk.find(3).0];
    assert_eq!(desk.brought_to_front, [first_tabs.to_vec()]);

    let (tab_of_the_person, _) = desk.find(3);
    let pane_of_the_person = desk.tabs[&tab_of_the_person].focused;
    device.hear(
        changed(vec![
            window(
                2,
                2,
                vec![tab(20, split(pane(4), pane(3))), tab(21, pane(5))],
            ),
            window(3, 1, vec![tab(30, pane(6))]),
        ]),
        &mut desk,
    );
    assert_eq!(
        desk.shown(),
        [
            vec![vec![1], vec![2]],
            vec![vec![4, 3], vec![5]],
            vec![vec![6]]
        ]
    );
    assert_eq!(desk.brought_to_front.len(), 1);
    assert_eq!(desk.tabs[&tab_of_the_person].focused, pane_of_the_person);

    device.open_again(&WindowChoice::All, &mut desk);
    assert_eq!(desk.brought_to_front.len(), 2);
    assert_eq!(desk.brought_to_front[1].len(), 3);
    assert_eq!(desk.attached, [1, 2, 3, 4, 5, 6]);
}

#[test]
fn a_tab_or_window_of_a_host_opens_behind() {
    let source = include_str!("../lifecycle.rs");
    let body = &source[source.find("fn spawn_mirror_tab_behind(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    assert!(body.contains("TabOpening::Behind { beside }"));
    assert!(!body.contains("focus_window"));
}

#[test]
fn a_moved_tab_takes_its_focused_and_zoomed_pane_along() {
    let (mut device, mut desk) = all_windows();
    let root = || split(pane(1), split(pane(2), pane(3)));
    let layout = window(1, 1, vec![tab(10, root()), tab(11, pane(4))]);
    device.hear(replaced(FIRST, vec![layout]), &mut desk);
    let (here, third) = desk.find(3);
    let state = desk.tabs.get_mut(&here).unwrap();
    (state.focused, state.zoomed) = (third, Some(third));

    device.hear(
        changed(vec![
            window(1, 2, vec![tab(11, pane(4))]),
            window(2, 1, vec![tab(10, root())]),
        ]),
        &mut desk,
    );
    let moved = desk.tab_of(3);
    assert_eq!((moved.focused, moved.zoomed), (third, Some(third)));
    assert_eq!(desk.shown(), [[vec![4]], [vec![1, 2, 3]]]);

    device.hear(
        changed(vec![window(2, 2, vec![tab(10, split(pane(1), pane(2)))])]),
        &mut desk,
    );
    let (_, second) = desk.find(2);
    let left = desk.tab_of(2);
    assert_eq!((left.focused, left.zoomed), (second, None));
}

#[test]
fn tabs_stand_in_the_order_of_the_host() {
    let (mut device, mut desk) = all_windows();
    let tabs = |order: &[u64]| order.iter().map(|id| tab(*id, pane(*id))).collect();
    device.hear(
        replaced(FIRST, vec![window(1, 1, tabs(&[1, 2, 3]))]),
        &mut desk,
    );
    for (revision, order) in [
        (2, vec![3, 1, 2]),
        (3, vec![4, 3, 5, 2, 1]),
        (4, vec![1, 5]),
    ] {
        device.hear(changed(vec![window(1, revision, tabs(&order))]), &mut desk);
        let expected: Vec<Vec<u64>> = order.into_iter().map(|id| vec![id]).collect();
        assert_eq!(desk.shown(), [expected]);
    }
}

#[test]
fn a_float_of_the_host_lies_over_the_tab_at_the_same_fractions() {
    let (mut device, mut desk) = all_windows();
    let mut with_float = tab(10, pane(1));
    with_float.floats.push(FloatLayout {
        cols: 40,
        h: 0.5,
        pane_id: 2.into(),
        rows: 10,
        state: HostFloatState::Normal,
        w: 0.25,
        x: 0.125,
        y: 0.25,
    });
    let mut collapsed = with_float.clone();
    collapsed.floats[0].state = HostFloatState::Collapsed;
    device.hear(
        replaced(FIRST, vec![window(1, 1, vec![with_float])]),
        &mut desk,
    );
    let (here, float) = desk.find(2);
    let shown = desk.tabs[&here].floats.get(float).unwrap();
    assert_eq!((shown.origin, shown.size), ((0.125, 0.25), (0.25, 0.5)));
    assert_eq!(shown.anchor, crate::floating::FloatAnchor::Tab);
    assert_eq!(desk.surface(2).grid_size, GridSize::new(40, 10));

    device.hear(changed(vec![window(1, 2, vec![collapsed])]), &mut desk);
    let floats = &mut desk.tabs.get_mut(&here).unwrap().floats;
    assert_eq!(floats.toggle_collapse(float), None);
    assert_eq!(floats.toggle_maximize(float), None);
    assert_eq!(floats.get(float).unwrap().state, FloatState::Collapsed);
}

#[test]
fn a_person_opens_one_window_then_another_then_closes_and_opens_again() {
    let mut device = device(FakeLink::down(), FIRST, WindowChoice::One(2));
    let mut desk = FakeDesk::default();
    let all = || {
        vec![
            window(1, 1, vec![tab(10, pane(1))]),
            window(2, 1, vec![tab(20, split(pane(2), pane(3)))]),
        ]
    };
    device.hear(replaced(FIRST, all()), &mut desk);
    assert_eq!(desk.shown(), [[[2, 3]]]);
    device.hear(
        changed(vec![window(3, 1, vec![tab(30, pane(4))])]),
        &mut desk,
    );
    assert_eq!(desk.shown(), [[[2, 3]]]);

    device.open_again(&WindowChoice::One(1), &mut desk);
    assert_eq!(desk.shown(), [[vec![2, 3]], [vec![1]]]);
    assert_eq!(desk.brought_to_front.last().unwrap(), &[desk.find(1).0]);

    let of_window_2 = desk.find(2).0;
    device.end_display_of(&[of_window_2], &mut desk);
    assert_eq!(desk.shown(), [[[1]]]);
    device.hear(
        changed(vec![window(2, 2, vec![tab(20, split(pane(3), pane(2)))])]),
        &mut desk,
    );
    assert_eq!(desk.shown(), [[[1]]]);
    let of_window_1 = desk.find(1).0;
    device.end_display_of(&[of_window_1], &mut desk);
    assert!(!device.shows_a_tab());
    assert!(desk.tabs.is_empty());

    device.open_again(&WindowChoice::All, &mut desk);
    let shown: BTreeSet<Vec<Vec<u64>>> = desk.shown().into_iter().collect();
    assert_eq!(
        shown,
        BTreeSet::from([vec![vec![1]], vec![vec![3, 2]], vec![vec![4]]])
    );
}

#[test]
fn a_restarted_host_shows_all_its_windows_whatever_was_chosen_before() {
    let mut device = device(FakeLink::down(), FIRST, WindowChoice::One(1));
    let mut desk = FakeDesk::default();
    let windows = || {
        vec![
            window(1, 1, vec![tab(10, pane(1))]),
            window(2, 1, vec![tab(20, pane(2))]),
        ]
    };
    device.hear(replaced(FIRST, windows()), &mut desk);
    let before = desk.surface(1).terminal.clone();
    device.hear(replaced(SECOND, windows()), &mut desk);
    assert_eq!(desk.shown(), [[[1]], [[2]]]);
    assert!(!Arc::ptr_eq(&desk.surface(1).terminal, &before));
    assert_eq!(desk.brought_to_front.len(), 1);
}

#[test]
fn a_person_is_told_why_no_window_opens() {
    let (mut device, mut desk) = all_windows();
    let away = MirrorEvent::Away {
        reason: AwayReason::LinkDown,
    };
    assert_eq!(
        device.hear(away.clone(), &mut desk).as_deref(),
        Some("home-mini is away. Its windows open when it is back.")
    );
    assert_eq!(
        device
            .hear(replaced(FIRST, Vec::new()), &mut desk)
            .as_deref(),
        Some("home-mini has no such window open.")
    );
    assert_eq!(device.hear(away, &mut desk), None);

    let (mut device, mut desk) = all_windows();
    let twice = window(1, 1, vec![tab(10, pane(1)), tab(11, pane(1))]);
    assert_eq!(
        device
            .hear(replaced(FIRST, vec![twice]), &mut desk)
            .as_deref(),
        Some("home-mini: window 1 cannot be shown: pane 1 is in more than one place")
    );
    assert!(device.hear(MirrorEvent::Unsupported, &mut desk).is_some());
}

#[test]
fn a_pane_has_the_grid_of_the_host_until_this_device_operates_the_tab() {
    let (mut device, mut desk) = all_windows();
    let operated = |by: Option<&str>| {
        let mut tab = tab(10, pane(1));
        tab.operated_by = by.map(str::to_owned);
        changed(vec![window(1, 1, vec![tab])])
    };
    device.hear(
        replaced(FIRST, vec![window(1, 1, vec![tab(10, pane(1))])]),
        &mut desk,
    );
    let (here, id) = desk.find(1);
    let (host, viewer) = (GridSize::new(90, 20), GridSize::new(120, 40));
    let grid_when_laid_out = |desk: &mut FakeDesk| {
        let tab = desk.tabs.get_mut(&here).unwrap();
        tab.surfaces.get_mut(&id).unwrap().grid_for(viewer)
    };
    let shown = |desk: &FakeDesk| {
        let surface = desk.surface(1);
        assert_eq!(surface.terminal.lock().size, surface.grid_size);
        surface.grid_size
    };
    assert_eq!((shown(&desk), grid_when_laid_out(&mut desk)), (host, host));

    device.hear(operated(Some("studio")), &mut desk);
    assert_eq!((shown(&desk), grid_when_laid_out(&mut desk)), (host, host));
    device.hear(operated(Some("office-mbp")), &mut desk);
    assert_eq!(
        (shown(&desk), grid_when_laid_out(&mut desk)),
        (viewer, viewer)
    );
    device.hear(operated(None), &mut desk);
    assert_eq!((shown(&desk), grid_when_laid_out(&mut desk)), (host, host));
}

#[test]
fn a_mirror_serves_its_programs_exactly_while_this_device_operates_the_tab() {
    let operated = |revision, by: Option<&str>| {
        let mut tab = tab(10, pane(1));
        tab.operated_by = by.map(str::to_owned);
        vec![window(1, revision, vec![tab])]
    };
    let machine = Arc::new(Machine {
        windows: Mutex::new(operated(1, None)),
        ..Machine::default()
    });
    let broadcaster = Broadcaster::new();
    let server = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        machine,
        broadcaster.clone(),
        "mw-asks",
        "token-a",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let mut session = Session::start(link);
    session.follow_until("the pane is attached", |desk| {
        !desk.tabs.is_empty() && is_connected(desk, 1)
    });
    assert!(!session.desk.surface(1).posts_notices());

    for (revision, by) in [(2, "office-mbp"), (3, "studio"), (4, "office-mbp")] {
        broadcaster.broadcast_layout(operated(revision, Some(by)), Vec::new());
        session.follow_until("the side that serves", |desk| {
            desk.surface(1).posts_notices() == (by == "office-mbp")
        });
    }
    let single = surface_of(RemotePaneIdentity {
        endpoint: "device:home-mini".to_owned(),
        pane_id: 1,
        cached_title: None,
        server_instance: None,
    });
    assert!(single.posts_notices());
}

#[test]
fn a_clipboard_answer_above_the_cap_of_the_connection_arrives_whole_and_in_order() {
    use crate::app::input_ops::{ReplyPath, send_replies};
    use noa_grid::kitty_clipboard::KittyClipboardRequest;
    let machine = Arc::new(Machine {
        windows: Mutex::new(vec![window(1, 1, vec![tab(10, pane(1))])]),
        ..Machine::default()
    });
    let server = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        machine.clone(),
        Broadcaster::new(),
        "mw-answer",
        "token-a",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
    let mut session = Session::start(link);
    session.follow_until("the pane is attached", |desk| {
        !desk.tabs.is_empty() && is_connected(desk, 1)
    });
    let connection = session.desk.connection(1);

    let mut terminal = Terminal::new(GridSize::new(80, 24));
    let ask = b"\x1b]5522;type=read;aW1hZ2UvcG5n\x07";
    noa_vt::Stream::new().feed(ask, &mut terminal);
    let asked = terminal.take_pending_kitty_clipboard().remove(0);
    let KittyClipboardRequest::Read(read) = asked else {
        panic!("{asked:?}");
    };
    let image: Vec<u8> = (0..7 << 20).map(|at: usize| (at / 4096) as u8).collect();
    let packets = read.reply_packets(&[], &[Some(image)]);
    let whole = packets.concat();
    assert!(!connection.takes_answer(whole.len()));

    let queue = Arc::default();
    send_replies(&queue, ReplyPath::Device(connection.answers()), packets);
    send_replies(
        &queue,
        ReplyPath::Device(connection.answers()),
        vec![read.reply_status(noa_grid::kitty_clipboard::KittyClipboardStatus::Eperm)],
    );
    assert!(connection.send_input(b"typed".to_vec()));

    let last = read.reply_status(noa_grid::kitty_clipboard::KittyClipboardStatus::Eperm);
    wait_until("the last answer", || {
        machine.clipboard_answers.lock().last() == Some(&last)
    });
    let arrived = machine.clipboard_answers.lock().concat();
    assert!(arrived == [whole, last].concat(), "{}", arrived.len());
    wait_until("the end of the queue", || !queue.lock().draining);
    assert_eq!(connection.state(), RemoteAttachState::Connected);
    assert_eq!(machine.attached.lock().len(), 1);
}

#[test]
fn a_directory_of_the_host_is_not_shortened_by_the_home_of_this_device() {
    let home_here = Some("/Users/bob");
    let card = |surface: &Surface| {
        let home = surface.home_of_its_directory(home_here);
        crate::sidebar::format_cwd("/Users/bob/src", home, usize::MAX)
    };
    let mirrored = surface_of(RemotePaneIdentity {
        endpoint: "device:home-mini".to_owned(),
        pane_id: 1,
        cached_title: None,
        server_instance: None,
    });
    assert_eq!(card(&mirrored), "/Users/bob/src");
}

#[test]
fn what_the_host_lists_as_read_is_read_only_while_the_host_operates() {
    let (_, mut desk) = all_windows();
    let listed = |attention| HostPanel {
        pane: 1,
        process: None,
        agent: None,
        agent_without_report: None,
        attention,
        busy: false,
        cwd: String::new(),
        directory: String::new(),
    };
    let identity = RemotePaneIdentity {
        endpoint: "device:home-mini".to_owned(),
        pane_id: 1,
        cached_title: None,
        server_instance: None,
    };
    let mut surface = desk.new_pane(identity, MirroredPane::new(None));
    assert!(!surface.is_read_at_the_host());
    for attention in [false, true] {
        let SurfaceTransport::Remote(remote) = &mut surface.transport else {
            panic!("a mirrored pane is remote");
        };
        remote.panel = Some(Box::new(listed(attention)));
        assert_eq!(surface.is_read_at_the_host(), !attention);
    }
}

#[test]
fn only_a_grid_that_the_host_changed_is_a_new_size_for_the_attach_of_a_pane() {
    let (_, mut desk) = all_windows();
    let identity = RemotePaneIdentity {
        endpoint: "device:home-mini".to_owned(),
        pane_id: 1,
        cached_title: None,
        server_instance: None,
    };
    let mut surface = desk.new_pane(identity, MirroredPane::new(None));
    let here = surface.grid_size;
    let pane = surface.mirrored_pane().unwrap().clone();
    let larger = GridSize::new(here.cols + 20, here.rows + 6);
    for (host_size, is_new) in [
        (Some(here), false),
        (Some(larger), true),
        (Some(larger), false),
        (None, false),
    ] {
        surface.follow_host_size(host_size);
        assert_eq!(pane.takes_a_new_size(), is_new, "{host_size:?}");
    }
    assert_eq!(surface.terminal.lock().size, larger);

    assert_eq!(surface.grid_for(here), here);
    assert!(!pane.takes_a_new_size());
}

#[test]
fn a_viewer_applies_its_own_clipboard_settings_to_a_mirrored_pane() {
    use noa_config::ClipboardAccess::{Allow, Ask, Deny};
    use noa_grid::kitty_clipboard::KittyClipboardRequest;
    const TEXT: &str = "dGV4dC9wbGFpbg==";
    let startup = noa_config::StartupConfig::default();
    let mut config = AppConfig::from_startup(startup, false, Default::default());
    for (read, write, limit, reads, writes, kitty) in [
        (Allow, Allow, None, 1, 1, "write"),
        (Ask, Ask, None, 1, 1, "write"),
        (Deny, Allow, Some(1), 0, 1, "EFBIG"),
        (Ask, Deny, None, 1, 0, "EPERM"),
    ] {
        config.clipboard_read = read;
        config.clipboard_write = write;
        config.clipboard_write_limit_bytes = limit;
        let mut terminal = Terminal::new(GridSize::new(80, 24));
        terminal.set_reply_writes_enabled(false);
        lifecycle::apply_clipboard_policy(&mut terminal, &config);
        let asks = format!(
            "\x1b]52;c;aGk=\x07\x1b]52;c;?\x07\x1b]5522;type=write\x07\
             \x1b]5522;type=wdata:mime={TEXT};aGk=\x07\x1b]5522;type=wdata\x07"
        );
        noa_vt::Stream::new().feed(asks.as_bytes(), &mut terminal);

        assert_eq!(terminal.take_pending_clipboard_reads().len(), reads);
        assert_eq!(terminal.take_pending_clipboard_writes().len(), writes);
        let answered = match terminal.take_pending_kitty_clipboard().as_slice() {
            [KittyClipboardRequest::Write(_)] => "write".to_owned(),
            [KittyClipboardRequest::Reply(reply)] => String::from_utf8_lossy(reply).into_owned(),
            other => panic!("{other:?}"),
        };
        assert!(answered.contains(kitty), "{answered:?} is not {kitty}");
    }
}

#[test]
fn a_pane_is_described_by_what_the_host_lists_whichever_arrives_first() {
    let (mut device, mut desk) = all_windows();
    let listed = |pane, process: &str| HostPanel {
        pane,
        process: Some(process.to_owned()),
        agent: None,
        agent_without_report: None,
        attention: false,
        busy: false,
        cwd: "~/src".to_owned(),
        directory: String::new(),
    };
    let panels = |panels: Vec<HostPanel>, removed: Vec<u64>, are_all| MirrorEvent::Panels {
        panels,
        removed,
        are_all,
    };
    device.hear(
        replaced(FIRST, vec![window(1, 1, vec![tab(10, pane(1))])]),
        &mut desk,
    );
    let all = vec![listed(1, "zsh"), listed(2, "vim")];
    device.hear(panels(all, vec![], true), &mut desk);
    assert_eq!(desk.described, [(desk.find(1), listed(1, "zsh"))].into());

    let both = vec![tab(10, split(pane(1), pane(2)))];
    device.hear(changed(vec![window(1, 2, both)]), &mut desk);
    assert_eq!(desk.described[&desk.find(2)], listed(2, "vim"));
    device.hear(panels(vec![listed(2, "cargo")], vec![], false), &mut desk);
    assert_eq!(desk.described[&desk.find(2)], listed(2, "cargo"));
    assert_eq!(desk.described[&desk.find(1)], listed(1, "zsh"));

    desk.described.clear();
    device.hear(
        replaced(SECOND, vec![window(1, 1, vec![tab(10, pane(1))])]),
        &mut desk,
    );
    assert!(desk.described.is_empty());
}

#[test]
fn a_size_no_terminal_can_have_leaves_the_pane_as_it_is() {
    assert_eq!(host_grid(80, 24), Some(GridSize::new(80, 24)));
    assert_eq!(host_grid(4096, 256), Some(GridSize::new(4096, 256)));
    for (cols, rows) in [
        (0, 24),
        (80, 0),
        (4097, 1),
        (4096, 257),
        (u32::MAX, u32::MAX),
    ] {
        assert_eq!(host_grid(cols, rows), None);
    }
}

#[test]
fn every_mirror_tab_names_its_device_first_and_who_operates_it() {
    let (device, _) = all_windows();
    let tab = |title: &str, operated_by: Option<&str>| {
        device.describe(&TabShape {
            panes: TabPanes {
                tree: SplitTree::leaf(PaneId::new(1)),
                float_filling_the_tab: None,
                floats: Vec::new(),
            },
            title: title.to_owned(),
            operated_by: operated_by.map(str::to_owned),
        })
    };
    let connected = ShownState::from(&RemoteAttachState::Connected);
    for (title, operated_by, shown) in [
        ("build", Some("office-mbp"), "home-mini · build"),
        ("build", None, "home-mini · build · in use there"),
        (
            "build",
            Some("studio"),
            "home-mini · build · in use by studio",
        ),
        (" ", Some("office-mbp"), "home-mini"),
    ] {
        assert_eq!(
            tab(title, operated_by).window_title(None, &connected),
            shown
        );
    }
    let tab = tab("build", None);
    assert_eq!(tab.name(), "home-mini · build");
    assert_eq!(
        tab.window_title(
            Some("mine"),
            &ShownState::from(&RemoteAttachState::disconnected())
        ),
        "home-mini · mine · Reconnecting 1"
    );
    let held = RemoteAttachState::Held(Holder(Some("studio".parse().unwrap())));
    assert_eq!(
        tab.window_title(None, &ShownState::from(&held)),
        "home-mini · build · Held by studio"
    );
}

#[test]
fn a_window_never_holds_tabs_of_two_machines() {
    let home: DeviceName = "home-mini".parse().unwrap();
    let studio: DeviceName = "studio".parse().unwrap();
    let group = GroupChoice::Existing(WindowGroupId(7));
    for (group_of, tab_of, joins) in [
        (None, None, true),
        (Some(&home), Some(&home), true),
        (Some(&home), None, false),
        (None, Some(&home), false),
        (Some(&home), Some(&studio), false),
    ] {
        let expected = if joins { group } else { GroupChoice::Fresh };
        assert_eq!(group_a_tab_joins(group, group_of, tab_of), expected);
    }
}

#[test]
fn nothing_rearranges_the_tabs_or_panes_of_a_mirror_here() {
    const REFUSED: &str = "self.refuse_in_mirror(";
    let sources = [
        (
            include_str!("../split_ops.rs"),
            &[
                ("fn split_pane(", REFUSED, "self.spawn_pane_surface("),
                (
                    "fn move_pane_to_tab_at(",
                    "self.move_pane_on_host(",
                    "cross_tab_move(",
                ),
            ][..],
        ),
        (
            include_str!("../pane_drag.rs"),
            &[
                (
                    "fn commit_pane_swap(",
                    "self.move_pane_on_host(",
                    "swap_pane_with_zoom(",
                ),
                (
                    "fn commit_pane_move(",
                    "self.move_pane_on_host(",
                    "move_pane_with_zoom(",
                ),
            ],
        ),
        (
            include_str!("../lifecycle.rs"),
            &[(
                "fn detach_pane_to_new_tab(",
                REFUSED,
                "self.spawn_tab_with_initial_pane_in_group(",
            )],
        ),
        (
            include_str!("../floating.rs"),
            &[
                ("fn new_float(", "self.float_on_host(", "self.create_float("),
                ("fn create_float(", REFUSED, "self.spawn_float_surface("),
                (
                    "fn toggle_float_collapse(",
                    "self.float_on_host(",
                    ".toggle_collapse(",
                ),
                (
                    "fn toggle_float_maximize(",
                    "self.float_on_host(",
                    ".toggle_maximize(",
                ),
                (
                    "fn cycle_float_anchor(",
                    "self.float_on_host(",
                    "self.try_cycle_float_anchor(",
                ),
                ("fn reveal_float(", REFUSED, ".toggle_collapse("),
            ],
        ),
        (
            include_str!("../input_ops/pointer.rs"),
            &[(
                "fn drag_active_split(",
                "self.want_ratio_on_host(",
                "resize_split_to_drag_point(",
            )],
        ),
        (
            include_str!("../sidebar/interaction.rs"),
            &[
                (
                    "fn open_tab_from_sidebar(",
                    "self.route_in_mirror(AppCommand::NewTab)",
                    "self.spawn_tab(",
                ),
                (
                    "fn handle_sidebar_rename_key(",
                    "self.set_title_on_host(",
                    "SessionDelta::Rename",
                ),
            ],
        ),
        (
            include_str!("../input_ops/tab_title.rs"),
            &[(
                "fn handle_tab_title_prompt_key(",
                "self.set_title_on_host(",
                "state.title_override =",
            )],
        ),
        (
            include_str!("../applescript.rs"),
            &[(
                "fn script_set_name_override(",
                "self.set_title_on_host(",
                "state.title_override =",
            )],
        ),
    ];
    for (source, functions) in sources {
        for (function, asks_the_host, changes_it_here) in functions {
            let body = &source[source.find(function).expect(function)..];
            let body = &body[..body.find("\n    }\n").expect(function)];
            let at = |text: &str| {
                body.find(text)
                    .unwrap_or_else(|| panic!("{function} {text}"))
            };
            assert!(at(asks_the_host) < at(changes_it_here), "{function}");
        }
    }
}

#[test]
fn text_from_an_input_method_asks_before_it_reaches_a_held_pane() {
    let source = include_str!("../event_loop.rs");
    let body = &source[source.find("fn on_ime_event(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    let at = |text: &str| body.find(text).expect(text);
    assert!(at("self.modal_ime_target(window_id)") < at("self.ask_to_take_over("));
    let asking = &body[at("self.held_focused_pane(window_id)")..at("ime_state.handle_event(")];
    let asked = asking.find("self.ask_to_take_over(").unwrap();
    let reset = asking.find("reset_ime_for_focus_switch(").unwrap();
    assert!(asked < reset && asking[reset..].contains("return;"));
}

#[test]
fn a_pane_that_is_away_keeps_its_last_picture_dimmed() {
    let mut surface = surface_of(RemotePaneIdentity {
        endpoint: "device:home-mini".to_owned(),
        pane_id: 1,
        cached_title: None,
        server_instance: None,
    });
    let state = remote_of(&surface).state.clone();
    noa_vt::Stream::new().feed(b"last picture", &mut *surface.terminal.lock());
    let mut draw = |now: RemoteAttachState| {
        *state.lock() = now;
        let dimming = surface.update_dimming();
        let recycle = std::mem::take(&mut surface.snapshot_recycle);
        let mut snapshot =
            FrameSnapshot::from_terminal_recycle(&mut surface.terminal.lock(), recycle);
        dimming.apply_to(&mut snapshot);
        let first = snapshot.rows[0].cells[0];
        surface.snapshot_recycle = snapshot.into_recycle();
        let is_faint = first.attrs.contains(noa_core::CellAttrs::FAINT);
        (first.ch, is_faint, dimming.has_changed)
    };
    assert_eq!(draw(RemoteAttachState::Connected), ('l', false, false));
    assert_eq!(draw(RemoteAttachState::disconnected()), ('l', true, true));
    assert_eq!(draw(RemoteAttachState::disconnected()), ('l', true, false));
    assert_eq!(
        draw(RemoteAttachState::Held(Holder(None))),
        ('l', false, true)
    );
    assert_eq!(draw(RemoteAttachState::Detached), ('l', true, true));
    assert_eq!(draw(RemoteAttachState::Connected), ('l', false, true));
}

fn serve(host: &ServedHost, name: &str) -> (ForwardedServer, Arc<FakeLink>, Session) {
    let server = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        host.backend(),
        host.broadcaster.clone(),
        name,
        "token-c",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-c");
    let mut session = Session::start(link.clone());
    session.desk.connects = false;
    session.follow_host(host);
    (server, link, session)
}

fn unconfirmed(target: CloseTarget) -> LayoutChange {
    let (confirmed, named) = (false, Vec::new());
    match target {
        CloseTarget::Pane(pane) => LayoutChange::ClosePane {
            pane_id: pane.into(),
            confirmed,
            named,
        },
        CloseTarget::Tab(tab) => LayoutChange::CloseTab {
            window_id: tab.into(),
            confirmed,
            named,
        },
    }
}

#[test]
fn a_pane_or_tab_closes_on_the_host_and_goes_when_its_layout_arrives() {
    let host = ServedHost::with_two_windows();
    let (_server, _link, mut session) = serve(&host, "mw-close");

    session.device.close_pane(101);
    session.device.close_pane(101);
    assert_eq!(session.desk.shown(), [[[101, 102]], [[103, 104]]]);
    session.follow_until("the pane is gone", |desk| {
        desk.shown() == [[vec![102]], [vec![103, 104]]]
    });
    session.device.close_pane(102);
    session.follow_until("the tab is gone", |desk| desk.shown() == [[[103, 104]]]);
    assert_eq!(session.trees(), host.trees());
    assert_eq!(
        host.asked(),
        [
            unconfirmed(CloseTarget::Pane(101)),
            unconfirmed(CloseTarget::Tab(10)),
        ]
    );
    assert!(session.said.is_empty());
    wait_until("nothing is closing", || {
        session.hear_what_came();
        session.device.closing.is_empty()
    });
}

#[test]
fn a_pane_that_looks_alone_here_closes_without_the_rest_of_its_tab_there() {
    let host = ServedHost::with_panes_left_out_of_the_listing();
    let server = ForwardedServer::start_as(
        noa_ipc::server::server_instance_id(),
        host.backend(),
        host.broadcaster.clone(),
        "mw-alone",
        "token-c",
    );
    let link = FakeLink::up(server.socket.to_str().unwrap(), "token-c");
    let mut session = Session::start(link);
    session.desk.connects = false;
    session.follow_until("the host is listed", |desk| desk.tabs.len() == 2);

    session.device.close_pane(104);
    session.follow_until("the float is gone", |desk| {
        desk.shown() == [[[101]], [[105]]]
    });
    session.device.close_pane(101);
    session.follow_until("the pane is gone", |desk| desk.shown() == [[[105]]]);
    assert_eq!(
        host.asked(),
        [104, 101].map(|pane| unconfirmed(CloseTarget::Pane(pane)))
    );
    assert_eq!(host.open_panes(), [102, 103, 105]);
}

#[test]
fn a_pane_that_came_to_the_tab_since_it_was_shown_stays_open() {
    let host = ServedHost::with_one_pane_in_each_of_two_windows();
    let (_server, _link, mut session) = serve(&host, "mw-moved");
    let split = LayoutChange::Split {
        from_pane_id: WireId(101),
        side: noa_ipc::layout::PaneSide::Right,
    };
    host.backend().apply_layout(1, None, split).unwrap();
    session.device.close_pane(101);
    assert_eq!(
        session.next_said(),
        AfterAClose::Tell(
            "The windows of home-mini changed. Close again if you still want to.".to_owned()
        )
    );
    assert_eq!(host.open_panes().len(), 3);
}

#[test]
fn a_tab_closed_from_its_bar_goes_with_all_its_panes() {
    let host = ServedHost::with_two_windows();
    let (_server, _link, mut session) = serve(&host, "mw-tab");
    session.device.close_tab(session.tab_of(104));
    session.follow_until("the tab is gone", |desk| desk.shown() == [[[101, 102]]]);
    assert_eq!(host.asked(), [unconfirmed(CloseTarget::Tab(20))]);
}

#[test]
fn a_running_program_is_asked_about_here_and_closed_when_the_person_agrees() {
    let host = ServedHost::with_two_windows();
    host.run(101, "cargo");
    host.run(103, "claude");
    let (_server, _link, mut session) = serve(&host, "mw-ask");

    session.device.close_pane(101);
    let AfterAClose::Ask(text, question) = session.next_said() else {
        panic!("the person is asked");
    };
    assert_eq!(
        text,
        "home-mini: A program is still running in this pane. Close it?"
    );
    assert_eq!(question.window_id, session.tab_of(101));
    assert_eq!(session.desk.shown(), [[[101, 102]], [[103, 104]]]);
    assert!(session.device.can_still_close(&question));
    let named = question.named.clone();
    assert_eq!(named[0].program.as_deref(), Some("cargo"));
    session.device.close_as_agreed(question);
    session.follow_until("the pane is gone", |desk| {
        desk.shown() == [[vec![102]], [vec![103, 104]]]
    });
    let second_send = LayoutChange::ClosePane {
        pane_id: WireId(101),
        confirmed: true,
        named,
    };
    assert_eq!(
        host.asked(),
        [unconfirmed(CloseTarget::Pane(101)), second_send]
    );

    session.device.close_tab(session.tab_of(103));
    let AfterAClose::Ask(text, question) = session.next_said() else {
        panic!("the person is asked");
    };
    assert_eq!(
        text,
        "home-mini: Stops claude. Close tab \u{201C}tab 20\u{201D}?"
    );
    let split = LayoutChange::Split {
        from_pane_id: WireId(104),
        side: PaneSide::Down,
    };
    let created = host.backend().apply_layout(2, None, split).unwrap();
    host.run(created.pane_id.unwrap().0, "vim");
    session.device.close_as_agreed(question);
    let AfterAClose::Ask(text, question) = session.next_said() else {
        panic!("the person is asked about both");
    };
    assert!(text.contains("claude and vim") || text.contains("vim and claude"));
    session.device.close_as_agreed(question);
    session.follow_until("the tab is gone", |desk| desk.shown() == [[[102]]]);
}

#[test]
fn the_last_pane_of_the_device_stays_open_and_only_its_window_here_goes() {
    let host = ServedHost::with_one_pane_in_each_of_two_windows();
    let (_server, _link, mut session) = serve(&host, "mw-last");
    session.device.close_pane(101);
    session.follow_until("the pane is gone", |desk| desk.shown() == [[[102]]]);

    session.device.close_pane(102);
    let said = session.next_said();
    assert_eq!(
        said,
        AfterAClose::Tell(
            "The last pane of home-mini stays open there. Only its window here is closed."
                .to_owned()
        )
    );
    assert!(session.desk.tabs.is_empty());
    assert_eq!(NoticePlace::with(&session.desk.order), NoticePlace::System);
    let another = [WindowId::from(1)];
    assert_eq!(NoticePlace::with(&another), NoticePlace::Window);
    assert!(session.device.is_over());
    assert_eq!(host.trees().len(), 1);

    session
        .device
        .open_again(&WindowChoice::All, &mut session.desk);
    assert_eq!(session.desk.shown(), [[[102]]]);
}

#[test]
fn a_window_or_all_of_noa_that_closes_here_sends_nothing() {
    let host = ServedHost::with_two_windows();
    host.run(101, "cargo");
    let (_server, _link, mut session) = serve(&host, "mw-view");
    let before = host.trees();
    let shown_in = session.tab_of(101);
    session
        .device
        .end_display_of(&[shown_in], &mut session.desk);
    assert_eq!(session.desk.shown(), [[[103, 104]]]);
    let Session { device, desk, .. } = session;
    drop((device, desk));
    assert!(host.asked().is_empty());
    assert_eq!(host.trees(), before);
}

#[test]
fn a_device_that_is_away_closes_nothing_now_or_later() {
    let host = ServedHost::with_two_windows();
    let (server, link, mut session) = serve(&host, "mw-off");
    link.go_down();
    wait_until("the loss", || {
        session.device.close_pane(101);
        session.hear_what_came();
        !session.said.is_empty()
    });
    let asked_before_the_loss = host.asked().len();
    session.said.clear();
    session.device.close_tab(session.tab_of(103));
    assert_eq!(
        session.next_said(),
        AfterAClose::Tell("home-mini is away. Nothing was closed.".to_owned())
    );
    link.come_up(&server.socket, "token-c");
    wait_until("the device is back", || {
        session.notices.clear();
        let equalize = ApplyLayoutParams {
            window_group_id: WireId(2),
            expected_revision: None,
            change: LayoutChange::Equalize {
                window_id: WireId(20),
            },
        };
        session.device.send(equalize, Asked::Other { tab: 20 });
        wait_until("an answer", || {
            session.hear_what_came();
            !session.notices.is_empty()
        });
        session.notices[0] != "home-mini is away. Nothing was changed."
    });
    let asked = host.asked();
    let after: Vec<_> = asked[asked_before_the_loss..]
        .iter()
        .filter(|change| !matches!(change, LayoutChange::Equalize { .. }))
        .collect();
    assert!(after.is_empty(), "{after:?}");
}

#[test]
fn an_agreement_closes_nothing_on_a_host_that_started_again_before_its_windows_are_shown() {
    let host = ServedHost::with_two_windows();
    host.run(101, "cargo");
    let (_server, link, mut session) = serve(&host, "mw-old-answer");
    session.device.close_pane(101);
    let AfterAClose::Ask(_, question) = session.next_said() else {
        panic!("the person is asked");
    };
    let asked_before_the_restart = host.asked();
    link.go_down();

    let started_again = ServedHost::with_two_windows();
    started_again.run(101, "vim");
    let server = ForwardedServer::start_as(
        "0123456789abcdef0123456789abcdef",
        started_again.backend(),
        started_again.broadcaster.clone(),
        "mw-new-start",
        "token-n",
    );
    link.come_up(&server.socket, "token-n");
    let mut not_shown_yet = Vec::new();
    while !matches!(
        not_shown_yet.last(),
        Some(News::Event(MirrorEvent::Replaced { .. }))
    ) {
        not_shown_yet.push(session.news.recv_timeout(PATIENCE).unwrap());
    }

    assert!(session.device.can_still_close(&question));
    session.device.close_as_agreed(question);
    let Ok(News::Answer(answer)) = session.news.recv_timeout(PATIENCE) else {
        panic!("the agreement is answered");
    };
    assert_eq!(answer.result, Err(ApplyError::HostStartedAgain));
    assert_eq!(started_again.asked(), []);
    assert_eq!(started_again.open_panes(), [101, 102, 103, 104]);
    assert_eq!(host.asked(), asked_before_the_restart);

    let said = session.device.answered(answer, &mut session.desk);
    assert_eq!(
        said,
        Some(AfterAClose::Tell(
            "The windows of home-mini changed. Close again if you still want to.".to_owned()
        ))
    );
    for news in not_shown_yet {
        if let News::Event(event) = news {
            session.device.hear(event, &mut session.desk);
        }
    }
    session.device.close_pane(102);
    session.follow_until("a close of the new start is carried out", |desk| {
        desk.shown() == [[vec![101]], [vec![103, 104]]]
    });
}

#[test]
fn a_question_ends_with_its_pane_or_the_start_of_the_host_that_named_it() {
    let (mut device, mut desk) = all_windows();
    let listing = || vec![window(1, 1, vec![tab(10, split(pane(1), pane(2)))])];
    device.hear(replaced(FIRST, listing()), &mut desk);
    let running = ApplyError::ProgramsRunning { panes: Vec::new() };
    let ask = |device: &mut MirroredDevice, desk: &mut FakeDesk| {
        let target = CloseTarget::Pane(1);
        match device.hear_close_answer(target, Err(running.clone()), desk) {
            Some(AfterAClose::Ask(_, question)) => question,
            other => panic!("{other:?} is no question"),
        }
    };
    let question = ask(&mut device, &mut desk);
    assert!(device.can_still_close(&question));
    device.hear(replaced(SECOND, listing()), &mut desk);
    assert!(!device.can_still_close(&question));

    let question = ask(&mut device, &mut desk);
    assert!(device.can_still_close(&question));
    device.hear(
        changed(vec![window(1, 2, vec![tab(10, pane(2))])]),
        &mut desk,
    );
    assert!(!device.can_still_close(&question));
}

#[test]
fn a_question_about_a_device_is_a_close_question_of_the_tab_it_is_shown_in() {
    let question = CloseQuestion {
        window_id: WindowId::from(1),
        device: "home-mini".parse().unwrap(),
        instance: FIRST.to_owned(),
        target: CloseTarget::Pane(1),
        named: Vec::new(),
    };
    assert!(ConfirmAction::CloseOnDevice { question }.asks_to_close());
}

#[test]
fn native_tabs_asked_to_close_by_one_click_are_a_window() {
    let [first, second, third] = [1, 2, 3].map(WindowId::from);
    let now = Instant::now();
    let mut closes = NativeCloses::default();
    closes.add(first, now);
    closes.add(second, now + NATIVE_TABS_OF_ONE_CLICK / 2);
    assert!(
        closes
            .take_due(now + NATIVE_TABS_OF_ONE_CLICK / 2)
            .is_empty()
    );
    let due = closes.due.unwrap();
    assert_eq!(due, now + NATIVE_TABS_OF_ONE_CLICK);
    assert_eq!(closes.take_due(due), [first, second]);
    assert_eq!(closes.due, None);

    let tabs = [first, second, third];
    assert!(closes_the_whole_window(&tabs, &tabs));
    assert!(closes_the_whole_window(&[first, second], &tabs));
    assert!(closes_the_whole_window(&[first], &[first]));
    assert!(!closes_the_whole_window(&[first], &tabs));
}

#[test]
fn each_way_to_close_here_reaches_the_device_or_ends_only_the_display() {
    let lifecycle = include_str!("../lifecycle.rs");
    let ways = [
        (
            lifecycle,
            "fn request_close_tab(",
            "self.close_on_the_device(window_id, None)",
        ),
        (
            lifecycle,
            "fn request_close_pane(",
            "self.close_on_the_device(window_id, Some(pane_id))",
        ),
        (
            lifecycle,
            "fn close_group(",
            "self.end_display_of_mirror(event_loop, &tabs)",
        ),
        (lifecycle, "fn request_close_tab(", "self.close_tab("),
        (lifecycle, "fn request_close_pane(", "self.close_pane("),
        (
            lifecycle,
            "fn request_close_focused_pane_or_tab(",
            "self.request_close_pane(",
        ),
        (
            lifecycle,
            "fn request_close_focused_pane_or_tab(",
            "self.request_close_tab(",
        ),
        (
            lifecycle,
            "fn request_close_window_of(",
            "self.close_group(",
        ),
        (
            include_str!("../overview/interaction.rs"),
            "fn close_tab_from_overview(",
            "self.request_close_tab(",
        ),
        (
            include_str!("../sidebar/tabs.rs"),
            "fn press_tab_row(",
            "self.request_close_tab(",
        ),
        (
            include_str!("../sidebar/interaction.rs"),
            "fn activate_card_menu_item(",
            "self.request_close_pane(",
        ),
    ];
    for (source, function, call) in ways {
        let body = &source[source.find(function).expect(function)..];
        let body = &body[..body.find("\n    }\n").expect(function)];
        assert!(body.contains(call), "{function} {call}");
    }
    for teardown in ["pub(super) fn close_tab(", "pub(super) fn close_pane("] {
        let body = &lifecycle[lifecycle.find(teardown).expect(teardown)..];
        let body = &body[..body.find("\n    }\n").expect(teardown)];
        assert!(!body.contains("on_the_device"), "{teardown}");
    }
    for (source, call) in [
        (
            include_str!("../floating.rs"),
            "self.request_close_pane(event_loop, window_id, hit.id)",
        ),
        (
            include_str!("../applescript.rs"),
            "self.request_close_pane(event_loop, window_id, pane_id)",
        ),
        (
            include_str!("../applescript.rs"),
            "self.request_close_tab(event_loop, window_id)",
        ),
        (
            include_str!("../event_loop.rs"),
            "self.request_close_native_tab(event_loop, window_id)",
        ),
        (
            include_str!("../commands.rs"),
            "self.request_close_focused_pane_or_tab(event_loop, window_id)",
        ),
    ] {
        assert!(source.contains(call), "{call}");
    }
}
