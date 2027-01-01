use std::collections::{BTreeMap, BTreeSet};

use noa_ipc::{Client, Scope, ScopeSet, Server, ServerConfig, ServerHandle};

use super::super::ipc::{BackendSource, SharedService};
use super::*;
use crate::ipc_bridge::{EventSink, IpcActionKind, IpcActionReply, IpcShared};

const DEADLINE: Duration = Duration::from_secs(120);
const PLACE: GridSize = GridSize::new(80, 24);
const OFFICE: GridSize = GridSize::new(120, 40);
const LAPTOP: GridSize = GridSize::new(60, 20);

fn pane(id: u64) -> PaneId {
    PaneId::new(id)
}

struct Device {
    viewer: ViewerDevice,
    session: Option<Arc<()>>,
}

impl Device {
    fn named(name: &str) -> Self {
        let session = Arc::new(());
        Self {
            viewer: ViewerDevice::new(name.parse().unwrap(), &session),
            session: Some(session),
        }
    }
}

struct Tab {
    side: OperatingSide,
    grids: BTreeMap<u64, GridSize>,
    places: BTreeMap<u64, GridSize>,
    resizes: Vec<(u64, GridSize)>,
}

impl Tab {
    fn with_panes(panes: &[u64]) -> Self {
        let places: BTreeMap<_, _> = panes.iter().map(|id| (*id, PLACE)).collect();
        Self {
            side: OperatingSide::default(),
            grids: places.clone(),
            places,
            resizes: Vec::new(),
        }
    }

    fn apply(&mut self, places: &[(PaneId, GridSize)]) {
        for (pane, size) in self.side.sizes(places) {
            if self.grids.insert(pane.get(), size) != Some(size) {
                self.resizes.push((pane.get(), size));
            }
        }
    }

    fn lay_out(&mut self) {
        let places: Vec<_> = self
            .places
            .iter()
            .map(|(id, size)| (pane(*id), *size))
            .collect();
        self.apply(&places);
    }

    fn after(&mut self, needs_places: bool) {
        if needs_places {
            self.lay_out();
        } else {
            self.apply(&[]);
        }
    }

    fn act(&mut self, device: &Device, id: u64, generation: u64, act: ViewerAct) {
        let panes: Vec<_> = self.grids.keys().copied().map(pane).collect();
        let needs_places =
            self.side
                .hear(pane(id), &device.viewer, generation, act, panes.into_iter());
        self.after(needs_places);
    }

    fn leaves(&mut self, id: u64, generation: u64) {
        let needs_places = self.side.leave(pane(id), generation);
        self.after(needs_places);
    }

    fn keep_live(&mut self) {
        let grids = &self.grids;
        let needs_places = self.side.keep_live(|pane| grids.contains_key(&pane.get()));
        self.after(needs_places);
    }

    fn closes(&mut self, id: u64, places_of_the_rest: GridSize) {
        self.grids.remove(&id);
        self.places.remove(&id);
        let grids = &self.grids;
        self.side.keep_live(|pane| grids.contains_key(&pane.get()));
        self.window_becomes(places_of_the_rest);
    }

    fn remembered(&self) -> BTreeSet<u64> {
        let settled = self.side.operator.iter().flat_map(|side| &side.settled);
        let panes = self.side.holds.keys().chain(settled);
        panes.map(|pane| pane.get()).collect()
    }

    fn host_types(&mut self) {
        let took_back = self.side.take_back();
        self.after(took_back);
    }

    fn window_becomes(&mut self, size: GridSize) {
        for place in self.places.values_mut() {
            *place = size;
        }
        self.lay_out();
    }

    fn operator(&self) -> Option<String> {
        self.side.operator().map(ToString::to_string)
    }

    fn take_resizes(&mut self) -> Vec<(u64, GridSize)> {
        let mut resizes = std::mem::take(&mut self.resizes);
        resizes.sort_unstable_by_key(|(pane, _)| *pane);
        resizes
    }
}

enum Step {
    Opened(u64),
    Named(u64, GridSize),
    Typed(u64),
    TookOver(u64),
    Left(u64),
    SessionEnds,
    OtherNamed(u64, GridSize),
    OtherTyped(u64),
    OtherTookOver(u64),
    OtherLeft(u64),
    HostTypes,
    Window(GridSize),
    NewPane(u64),
}

#[test]
fn a_pane_gets_the_size_of_the_side_that_typed_last() {
    use Step::*;
    const RESIZED: GridSize = GridSize::new(100, 30);
    const WIDER: GridSize = GridSize::new(130, 40);
    type Case<'a> = (
        &'a str,
        &'a [Step],
        Option<&'a str>,
        &'a [(u64, GridSize)],
        &'a [(u64, GridSize)],
    );
    let office = Some("office");
    let cases: &[Case] = &[
        (
            "a size is only remembered while the host operates",
            &[Named(1, OFFICE)],
            None,
            &[(1, PLACE), (2, PLACE)],
            &[],
        ),
        (
            "the first input applies every remembered size of the tab",
            &[Named(1, OFFICE), Named(2, LAPTOP), Typed(1)],
            office,
            &[(1, OFFICE), (2, LAPTOP)],
            &[(1, OFFICE), (2, LAPTOP)],
        ),
        (
            "a size named while the device operates is applied at once",
            &[Named(1, OFFICE), Typed(1), Named(1, WIDER)],
            office,
            &[(1, WIDER), (2, PLACE)],
            &[(1, OFFICE), (1, WIDER)],
        ),
        (
            "a pane the device names no size for stays as it is",
            &[Named(1, OFFICE), Typed(1), Window(RESIZED)],
            office,
            &[(1, OFFICE), (2, PLACE)],
            &[(1, OFFICE)],
        ),
        (
            "the host's input applies the sizes of its present layout",
            &[Named(1, OFFICE), Typed(1), Window(RESIZED), HostTypes],
            None,
            &[(1, RESIZED), (2, RESIZED)],
            &[(1, OFFICE), (1, RESIZED), (2, RESIZED)],
        ),
        (
            "the device gets its sizes again with its next input",
            &[Named(1, OFFICE), Typed(1), HostTypes, Typed(1)],
            office,
            &[(1, OFFICE), (2, PLACE)],
            &[(1, OFFICE), (1, PLACE), (1, OFFICE)],
        ),
        (
            "a new pane gets its place once, and the device's size when named",
            &[
                Named(1, OFFICE),
                Typed(1),
                NewPane(3),
                Window(RESIZED),
                Named(3, LAPTOP),
            ],
            office,
            &[(1, OFFICE), (2, PLACE), (3, LAPTOP)],
            &[(1, OFFICE), (3, PLACE), (3, LAPTOP)],
        ),
        (
            "a closed mirror pane alone goes back to its place",
            &[
                Named(1, OFFICE),
                Named(2, OFFICE),
                Typed(1),
                Window(RESIZED),
                Left(2),
            ],
            office,
            &[(1, OFFICE), (2, RESIZED)],
            &[(1, OFFICE), (2, OFFICE), (2, RESIZED)],
        ),
        (
            "the last closed mirror pane gives the tab back",
            &[Named(1, OFFICE), Typed(1), Window(RESIZED), Left(1)],
            None,
            &[(1, RESIZED), (2, RESIZED)],
            &[(1, OFFICE), (1, RESIZED), (2, RESIZED)],
        ),
        (
            "the end of the session gives the tab back",
            &[
                Named(1, OFFICE),
                Named(2, OFFICE),
                Typed(1),
                Window(RESIZED),
                SessionEnds,
            ],
            None,
            &[(1, RESIZED), (2, RESIZED)],
            &[(1, OFFICE), (1, RESIZED), (2, OFFICE), (2, RESIZED)],
        ),
        (
            "input of another device hands the tab to it",
            &[
                Named(1, OFFICE),
                OtherNamed(2, LAPTOP),
                Typed(1),
                OtherTyped(2),
            ],
            Some("laptop"),
            &[(1, PLACE), (2, LAPTOP)],
            &[(1, OFFICE), (1, PLACE), (2, LAPTOP)],
        ),
        (
            "a takeover hands the tab over with one resize of the pane",
            &[
                Named(1, OFFICE),
                Named(2, OFFICE),
                Typed(1),
                OtherTookOver(1),
                OtherNamed(1, LAPTOP),
            ],
            Some("laptop"),
            &[(1, LAPTOP), (2, PLACE)],
            &[(1, OFFICE), (1, LAPTOP), (2, OFFICE), (2, PLACE)],
        ),
        (
            "a takeover from a device that does not operate takes the tab too",
            &[Named(1, OFFICE), OtherTookOver(1), OtherNamed(1, LAPTOP)],
            Some("laptop"),
            &[(1, LAPTOP), (2, PLACE)],
            &[(1, LAPTOP)],
        ),
        (
            "opening a pane is no input",
            &[Opened(1), Opened(2)],
            None,
            &[(1, PLACE), (2, PLACE)],
            &[],
        ),
        (
            "a takeover from a device that only opened the pane takes the tab",
            &[Opened(1), OtherTookOver(1), OtherNamed(1, LAPTOP)],
            Some("laptop"),
            &[(1, LAPTOP), (2, PLACE)],
            &[(1, LAPTOP)],
        ),
        (
            "a device operates the tab while it still has any pane open",
            &[Opened(1), Opened(2), Named(1, OFFICE), Typed(1), Left(1)],
            office,
            &[(1, PLACE), (2, PLACE)],
            &[(1, OFFICE), (1, PLACE)],
        ),
        (
            "taking over its own stale lease is no input",
            &[Named(1, OFFICE), TookOver(1)],
            None,
            &[(1, PLACE), (2, PLACE)],
            &[],
        ),
        (
            "another device that leaves changes nothing",
            &[
                Named(1, OFFICE),
                OtherNamed(2, LAPTOP),
                Typed(1),
                Window(RESIZED),
                OtherLeft(2),
            ],
            office,
            &[(1, OFFICE), (2, PLACE)],
            &[(1, OFFICE)],
        ),
    ];

    for (case, steps, operator, grids, resizes) in cases {
        let mut office = Device::named("office");
        let laptop = Device::named("laptop");
        let mut tab = Tab::with_panes(&[1, 2]);
        for (generation, step) in (1..).zip(*steps) {
            match *step {
                Opened(pane) => tab.act(&office, pane, generation, ViewerAct::Opened),
                Named(pane, size) => tab.act(&office, pane, generation, ViewerAct::Wants(size)),
                Typed(pane) => tab.act(&office, pane, generation, ViewerAct::Typed),
                TookOver(pane) => tab.act(&office, pane, generation, ViewerAct::TookOver),
                Left(pane) | OtherLeft(pane) => tab.leaves(pane, generation),
                SessionEnds => {
                    office.session = None;
                    tab.keep_live();
                }
                OtherNamed(pane, size) => {
                    tab.act(&laptop, pane, generation, ViewerAct::Wants(size));
                }
                OtherTyped(pane) => tab.act(&laptop, pane, generation, ViewerAct::Typed),
                OtherTookOver(pane) => tab.act(&laptop, pane, generation, ViewerAct::TookOver),
                HostTypes => tab.host_types(),
                Window(size) => tab.window_becomes(size),
                NewPane(id) => {
                    tab.places.insert(id, PLACE);
                    tab.lay_out();
                }
            }
        }

        assert_eq!(tab.operator().as_deref(), *operator, "{case}");
        let shown: Vec<_> = tab.grids.iter().map(|(id, size)| (*id, *size)).collect();
        assert_eq!(shown, *grids, "{case}");
        assert_eq!(tab.take_resizes(), *resizes, "{case}");
    }
}

#[test]
fn a_closed_pane_leaves_nothing_behind_and_the_rest_keep_the_rule_of_the_operating_side() {
    const ROOMY: GridSize = GridSize::new(100, 30);
    const WHOLE: GridSize = GridSize::new(160, 48);
    let [held, sized, float, split] = [1, 2, 3, 4];
    let office = Device::named("office");
    let mut tab = Tab::with_panes(&[held, sized, float, split]);
    tab.act(&office, held, 1, ViewerAct::Wants(OFFICE));
    tab.act(&office, sized, 1, ViewerAct::Wants(LAPTOP));
    tab.act(&office, held, 1, ViewerAct::Typed);
    assert_eq!(tab.take_resizes(), [(held, OFFICE), (sized, LAPTOP)]);

    for (closed, rest) in [
        (float, BTreeSet::from([held, sized, split])),
        (sized, BTreeSet::from([held, split])),
    ] {
        tab.closes(closed, ROOMY);
        assert_eq!(tab.operator().as_deref(), Some("office"));
        assert_eq!(tab.take_resizes(), []);
        assert_eq!(tab.remembered(), rest);
    }

    tab.closes(held, WHOLE);
    assert_eq!(tab.operator(), None);
    assert_eq!(tab.take_resizes(), [(split, WHOLE)]);
    assert_eq!(tab.remembered(), BTreeSet::new());
}

#[test]
fn an_older_lease_that_ends_late_leaves_the_newer_one() {
    let office = Device::named("office");
    let mut tab = Tab::with_panes(&[1]);
    tab.act(&office, 1, 5, ViewerAct::Wants(OFFICE));
    tab.act(&office, 1, 5, ViewerAct::Typed);

    tab.leaves(1, 4);
    assert_eq!(tab.operator().as_deref(), Some("office"));

    tab.leaves(1, 5);
    assert_eq!(tab.operator(), None);
}

#[test]
fn a_pane_moved_to_another_tab_takes_its_remembered_size_along() {
    let office = Device::named("office");
    let mut from = Tab::with_panes(&[1, 2]);
    let mut to = Tab::with_panes(&[3]);
    from.act(&office, 1, 1, ViewerAct::Wants(OFFICE));
    from.act(&office, 1, 1, ViewerAct::Typed);

    from.grids.remove(&1);
    from.places.remove(&1);
    let hold = from.side.give_hold(pane(1));
    to.side.take_hold(pane(1), hold);
    to.grids.insert(1, OFFICE);
    to.places.insert(1, PLACE);
    from.keep_live();
    to.lay_out();

    assert_eq!((from.operator(), to.operator()), (None, None));
    assert_eq!(to.grids[&1], PLACE);
    to.act(&office, 1, 1, ViewerAct::Typed);
    assert_eq!(to.grids[&1], OFFICE);
}

#[test]
fn the_notice_names_the_device() {
    let office = Device::named("office-mbp");
    let mut tab = Tab::with_panes(&[1]);
    assert!(tab.side.notice().is_none());

    tab.act(&office, 1, 1, ViewerAct::Typed);
    let notice = tab.side.notice().unwrap();
    assert_eq!(notice, "office-mbp is operating this tab");

    tab.host_types();
    assert!(tab.side.notice().is_none());
}

const WINDOW: u64 = 10;

pub(in crate::app) struct LivePane {
    ipc_id: u64,
    terminal: Arc<Mutex<Terminal>>,
    resizes: crossbeam_channel::Receiver<GridSize>,
    typed: crossbeam_channel::Receiver<noa_pty::BudgetedWrite<Box<[u8]>>>,
    pty: Pty,
}

impl LivePane {
    fn next_input(&self) -> Vec<u8> {
        let typed = self.typed.recv_timeout(DEADLINE).unwrap();
        typed.as_ref().to_vec()
    }

    fn grid(&self) -> GridSize {
        self.terminal.lock().size
    }

    fn expect_output(&self, expected: &str) {
        let deadline = Instant::now() + DEADLINE;
        let mut output = String::new();
        while !output.contains(expected) {
            match self.pty.event_rx().recv_deadline(deadline) {
                Ok(noa_pty::PtyEvent::Data(bytes)) => {
                    output.push_str(&String::from_utf8_lossy(bytes.as_ref()));
                }
                other => panic!("{other:?} after {output:?}, not {expected:?}"),
            }
        }
    }

    fn pty_sizes(&self) -> Vec<GridSize> {
        self.resizes.try_iter().collect()
    }
}

#[derive(Default)]
pub(in crate::app) struct HostTab {
    side: OperatingSide,
    pub(in crate::app) surfaces: HashMap<PaneId, Surface>,
    places: Vec<(PaneId, GridSize)>,
    acts: Vec<&'static str>,
}

impl HostTab {
    fn lay_out(&mut self) {
        apply_pane_grid_resize(&mut self.side, &mut self.surfaces, &self.places);
    }

    fn carry_out(
        &mut self,
        action: IpcActionKind,
        shared: &Mutex<IpcShared>,
    ) -> Result<IpcActionReply, IpcError> {
        let pane_of = |ipc_id| {
            let key = shared.lock().registry.resolve(ipc_id);
            key.map(|(_, id)| pane(id)).ok_or(IpcError::UnknownPane)
        };
        let needs_places = match action {
            IpcActionKind::ViewerAct {
                pane,
                generation,
                viewer,
                act,
            } => {
                self.acts.extend(match act {
                    ViewerAct::Opened => None,
                    ViewerAct::Typed => Some("typed"),
                    ViewerAct::TookOver => Some("took over"),
                    ViewerAct::Wants(_) => Some("wants"),
                    ViewerAct::TakesAsks(_) => Some("takes asks"),
                });
                let attach = shared.lock().resolve_attach_pane(pane)?;
                hear_viewer(
                    &mut self.side,
                    &mut self.surfaces,
                    &attach,
                    pane_of(pane)?,
                    (&viewer, generation),
                    act,
                )?
            }
            IpcActionKind::ViewerLeft { pane, generation } => {
                self.acts.push("left");
                self.side.leave(pane_of(pane)?, generation)
            }
            _ => panic!("a device asks for no other action"),
        };
        if needs_places {
            self.lay_out();
        }
        let operator = self.side.operator().cloned();
        shared.lock().operators = operator
            .map(|device| (WINDOW, device))
            .into_iter()
            .collect();
        Ok(IpcActionReply::Ok)
    }
}

struct Host {
    tab: Arc<Mutex<HostTab>>,
    panes: Vec<LivePane>,
    backends: BackendSource,
    broadcaster: noa_ipc::Broadcaster,
}

impl Host {
    fn with_panes(count: u64) -> Self {
        let (sender, heard) = crossbeam_channel::unbounded();
        let events: EventSink = Arc::new(move |event| sender.send(event).is_ok());
        let backends = BackendSource {
            shared: Arc::default(),
            pending: Arc::default(),
            next_request: Arc::default(),
            timeline: SharedService::new(None),
            widgets: SharedService::new(None),
            clients: OpenSessions::new(events.clone()),
            events,
        };
        let tab = Arc::new(Mutex::new(HostTab::default()));
        let panes = (1..=count)
            .map(|id| open_pane(pane(id), PLACE, &mut tab.lock(), &backends.shared))
            .collect();
        let host = Self {
            tab: Arc::clone(&tab),
            panes,
            backends: backends.clone(),
            broadcaster: noa_ipc::Broadcaster::new(),
        };
        std::thread::spawn(move || {
            for event in heard {
                match event {
                    UserEvent::IpcAction { request_id } => {
                        let mut tab = tab.lock();
                        let Some(asked) = backends.pending.lock().remove(&request_id) else {
                            continue;
                        };
                        let result = tab.carry_out(asked.action, &backends.shared);
                        let _ = asked.reply.send(result);
                    }
                    _ => backends.clients.snapshots.publish(|| {}),
                }
            }
        });
        host
    }

    fn serve(&self, device: &Device) -> (ServerHandle, Client) {
        let mut allowed_scopes = ScopeSet::empty();
        allowed_scopes.insert(Scope::Attach);
        let config = ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: "token".to_string(),
            allowed_scopes,
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        };
        let server = Server::start_for_client(
            device.viewer.name.to_string(),
            config,
            Arc::new(self.backends.backend_of(Some(device.viewer.clone()))),
            self.broadcaster.clone(),
        )
        .unwrap();
        let url = format!("ws://127.0.0.1:{}/", server.port());
        let client = Client::connect(&url, "token", allowed_scopes).unwrap();
        (server, client)
    }

    fn until(&self, what: &str, holds: impl Fn(&HostTab) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !holds(&self.tab.lock()) {
            assert!(Instant::now() < deadline, "{what} took over {DEADLINE:?}");
            std::thread::yield_now();
        }
    }
}

pub(in crate::app) fn open_pane(
    id: PaneId,
    size: GridSize,
    tab: &mut HostTab,
    shared: &Mutex<IpcShared>,
) -> LivePane {
    const SAYS_ITS_SIZE: &str = "while read -r _; do stty size; done";
    let config = PtyConfig {
        size,
        command: Some(["/bin/sh", "-c", SAYS_ITS_SIZE].map(str::to_string).into()),
        ..PtyConfig::default()
    };
    let deadline = Instant::now() + DEADLINE;
    let pty = loop {
        match Pty::spawn(config.clone()) {
            Err(noa_pty::PtyError::OpenPty(_)) if Instant::now() < deadline => {
                std::thread::yield_now();
            }
            opened => break opened.unwrap(),
        }
    };
    let terminal = Arc::new(Mutex::new(Terminal::new(size)));
    let (resized, resizes) = crossbeam_channel::unbounded();
    let resizer = pty.resizer();
    let (pty_input_tx, typed) = crate::io_thread::input_channel();
    let attach = IpcAttachPane::new(
        Arc::clone(&terminal),
        crate::io_thread::RawAttachTap::default(),
        pty_input_tx.clone(),
    );
    let ipc_id = {
        let mut shared = shared.lock();
        shared.attach_panes.insert((WINDOW, id.get()), attach);
        shared.registry.mint(WINDOW, id.get())
    };
    let transport = SurfaceTransport::Local(LocalSurfaceTransport {
        pty_input_tx,
        pty_writer: pty.writer(),
        input_echo_seq: Arc::default(),
        auto_approve_feedback_tx: crossbeam_channel::unbounded().0,
        resize_pty: Box::new(move |size| {
            let is_watched = resized.send(size).is_ok();
            if is_watched {
                resizer.resize(size)
            } else {
                Ok(())
            }
        }),
        io_thread: None,
        io_window_id: Arc::default(),
        auto_approve_flag: Arc::default(),
        redraw_floor: Arc::new(Mutex::new(crate::io_thread::RedrawFloor::new(
            Duration::ZERO,
        ))),
    });
    let surface = Surface::new(
        Arc::clone(&terminal),
        transport,
        size,
        PaneRectApp::new(0, 0, 0, 0),
        Arc::default(),
        Arc::default(),
        Arc::default(),
    );
    tab.surfaces.insert(id, surface);
    tab.places.push((id, size));
    LivePane {
        ipc_id,
        terminal,
        resizes,
        typed,
        pty,
    }
}

fn wants(client: &mut Client, pane: &LivePane, size: GridSize) {
    client
        .resize_pane(pane.ipc_id, size.cols, size.rows)
        .unwrap();
}

#[test]
fn every_remembered_size_reaches_the_panes_before_the_first_input() {
    let host = Host::with_panes(2);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    let _other = client.attach(host.panes[1].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    wants(&mut client, &host.panes[1], LAPTOP);
    for pane in &host.panes {
        assert_eq!((pane.grid(), pane.pty_sizes()), (PLACE, Vec::new()));
    }

    raw.send_raw(b"ls\r").unwrap();

    assert_eq!(host.panes[0].next_input(), b"ls\r");
    for (pane, size) in host.panes.iter().zip([OFFICE, LAPTOP]) {
        assert_eq!((pane.grid(), pane.pty_sizes()), (size, vec![size]));
    }

    raw.send_raw(b"pwd\r").unwrap();
    assert_eq!(host.panes[0].next_input(), b"pwd\r");
    assert_eq!(host.tab.lock().acts, ["wants", "wants", "typed"]);
}

#[test]
fn a_window_resize_leaves_an_operated_pane_as_it_is_until_the_host_takes_it_back() {
    const RESIZED: GridSize = GridSize::new(100, 30);
    let host = Host::with_panes(2);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();
    assert_eq!(host.panes[0].pty_sizes(), [OFFICE]);

    {
        let mut tab = host.tab.lock();
        for (_, place) in &mut tab.places {
            *place = RESIZED;
        }
        tab.lay_out();
    }
    for (pane, size) in host.panes.iter().zip([OFFICE, PLACE]) {
        assert_eq!((pane.grid(), pane.pty_sizes()), (size, Vec::new()));
    }

    {
        let mut tab = host.tab.lock();
        assert!(tab.side.take_back());
        tab.lay_out();
        tab.lay_out();
    }
    for pane in &host.panes {
        assert_eq!((pane.grid(), pane.pty_sizes()), (RESIZED, vec![RESIZED]));
    }
}

#[test]
fn a_focus_report_of_the_viewer_reaches_the_pane_and_takes_nothing() {
    let host = Host::with_panes(1);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);

    for report in [b"\x1b[I", b"\x1b[O"] {
        raw.send_raw(report).unwrap();
        assert_eq!(host.panes[0].next_input(), report);
    }

    assert_eq!(host.tab.lock().acts, ["wants"]);
    assert_eq!(host.panes[0].grid(), PLACE);
}

#[test]
fn a_takeover_sends_the_pane_the_new_size_only() {
    let host = Host::with_panes(1);
    let (office, laptop) = (Device::named("office"), Device::named("laptop"));
    let (_office_server, mut former) = host.serve(&office);
    let mut raw = former.attach(host.panes[0].ipc_id).unwrap();
    wants(&mut former, &host.panes[0], OFFICE);
    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();
    assert_eq!(host.panes[0].pty_sizes(), [OFFICE]);

    let (_laptop_server, mut client) = host.serve(&laptop);
    client
        .reserve_attach_takeover(host.panes[0].ipc_id)
        .unwrap();
    wants(&mut client, &host.panes[0], LAPTOP);

    assert_eq!(host.panes[0].pty_sizes(), [LAPTOP]);
    let operator = host.tab.lock().side.operator().cloned();
    assert_eq!(operator, Some(laptop.viewer.name.clone()));
}

#[test]
fn a_closed_mirror_pane_gives_its_size_back_over_the_wire() {
    let host = Host::with_panes(2);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    let _other = client.attach(host.panes[1].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    wants(&mut client, &host.panes[1], OFFICE);
    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();

    client.detach(host.panes[1].ipc_id).unwrap();
    host.until("the size of the closed pane", |tab| {
        tab.surfaces[&pane(2)].grid_size == PLACE
    });
    assert_eq!(host.panes[0].grid(), OFFICE);
    assert!(host.tab.lock().side.operator().is_some());

    drop(client);
    host.until("the return of the tab", |tab| tab.side.operator().is_none());
    assert_eq!(host.panes[0].grid(), PLACE);
}

#[test]
fn input_waits_for_the_sizes_however_long_the_ui_thread_is_silent() {
    const SILENCE: Duration = Duration::from_secs(3);
    let host = Host::with_panes(2);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    let _other = client.attach(host.panes[1].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    wants(&mut client, &host.panes[1], LAPTOP);

    let stalled = host.tab.lock();
    for input in [b"ls\r", b"id\r"] {
        raw.send_raw(input).unwrap();
    }
    let ahead = host.panes[0].typed.recv_timeout(SILENCE);
    assert!(ahead.is_err(), "input went ahead of the sizes");
    for pane in &host.panes {
        assert_eq!((pane.grid(), pane.pty_sizes()), (PLACE, Vec::new()));
    }
    drop(stalled);

    assert_eq!(host.panes[0].next_input(), b"ls\r");
    for (pane, size) in host.panes.iter().zip([OFFICE, LAPTOP]) {
        assert_eq!((pane.grid(), pane.pty_sizes()), (size, vec![size]));
    }
    assert_eq!(host.panes[0].next_input(), b"id\r");
    assert!(host.panes[0].typed.is_empty());
    assert_eq!(host.tab.lock().acts, ["wants", "wants", "typed"]);
}

#[test]
fn input_that_waits_for_a_silent_ui_thread_ends_with_its_attach() {
    let host = Host::with_panes(1);
    let (office, laptop) = (Device::named("office"), Device::named("laptop"));
    let (server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    let (_laptop_server, mut successor) = host.serve(&laptop);
    let connections = server.active_connection_count();

    let stalled = host.tab.lock();
    raw.send_raw(b"ls\r").unwrap();
    let taken = successor
        .reserve_attach_takeover(host.panes[0].ipc_id)
        .unwrap();
    let mut raw = successor
        .open_reserved_attach(host.panes[0].ipc_id, &taken)
        .unwrap();
    let deadline = Instant::now() + DEADLINE;
    while server.active_connection_count() == connections {
        assert!(Instant::now() < deadline, "the former input still waits");
        std::thread::yield_now();
    }
    drop(stalled);

    raw.send_raw(b"id\r").unwrap();
    assert_eq!(host.panes[0].next_input(), b"id\r");
    assert!(host.panes[0].typed.is_empty());
}

#[test]
fn a_program_reads_each_side_s_input_at_the_size_of_that_side() {
    let host = Host::with_panes(1);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    raw.send_raw(b"\n").unwrap();
    let from_device = host.panes[0].next_input();
    host.panes[0].pty.writer().write(&from_device).unwrap();
    host.panes[0].expect_output("40 120");

    let mut tab = host.tab.lock();
    assert!(tab.side.take_back());
    tab.lay_out();
    let SurfaceTransport::Local(local) = &tab.surfaces[&pane(1)].transport else {
        panic!("the pane is local");
    };
    local.pty_writer.write(b"\n").unwrap();
    host.panes[0].expect_output("24 80");
}

#[test]
fn a_takeover_from_a_device_that_named_no_size_hands_the_tab_over() {
    let host = Host::with_panes(1);
    let (office, laptop) = (Device::named("office"), Device::named("laptop"));
    let (_office_server, mut former) = host.serve(&office);
    let _raw = former.attach(host.panes[0].ipc_id).unwrap();

    let (_laptop_server, mut client) = host.serve(&laptop);
    client
        .reserve_attach_takeover(host.panes[0].ipc_id)
        .unwrap();
    wants(&mut client, &host.panes[0], LAPTOP);

    assert_eq!(host.panes[0].pty_sizes(), [LAPTOP]);
    let operator = host.tab.lock().side.operator().cloned();
    assert_eq!(operator, Some(laptop.viewer.name.clone()));
}

#[test]
fn an_attached_pane_without_input_or_size_keeps_the_tab_with_its_device() {
    let host = Host::with_panes(2);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    let _watched = client.attach(host.panes[1].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();

    client.detach(host.panes[0].ipc_id).unwrap();
    host.until("the size of the closed pane", |tab| {
        tab.surfaces[&pane(1)].grid_size == PLACE
    });

    let operator = host.tab.lock().side.operator().cloned();
    assert_eq!(operator, Some(office.viewer.name.clone()));
}

#[test]
fn a_pane_split_off_an_operated_one_starts_at_the_size_of_its_own_place() {
    const WIDE: PaneRectApp = PaneRectApp::new(0, 0, 1601, 480);
    let cells = |rect: PaneRectApp| GridSize::new((rect.w / 10) as u16, (rect.h / 20) as u16);
    let host = Host::with_panes(1);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();
    wants(&mut client, &host.panes[0], OFFICE);
    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();
    assert_eq!(host.panes[0].pty_sizes(), [OFFICE]);

    let whole = SplitTree::leaf(pane(1));
    let split = (pane(1), Direction::Right);
    let (tree, place) = split_ops::split_with_place(&whole, split, pane(2), WIDE).unwrap();
    assert_eq!(cells(place), GridSize::new(80, 24));

    let mut tab = host.tab.lock();
    let new = open_pane(pane(2), cells(place), &mut tab, &host.backends.shared);
    new.pty.writer().write(b"\n").unwrap();
    new.expect_output("24 80");
    tab.places = split_tree::zoom_resize_targets(&tree, None, WIDE)
        .into_iter()
        .map(|(pane, rect)| (pane, cells(rect)))
        .collect();
    tab.lay_out();

    assert_eq!((new.grid(), new.pty_sizes()), (cells(place), Vec::new()));
    let operated = &host.panes[0];
    assert_eq!(
        (operated.grid(), operated.pty_sizes()),
        (OFFICE, Vec::new())
    );
}

const ASKS: &[u8] = b"\x1b]52;c;aGk=\x07\x1b]52;c;?\x07\x1b]5522;type=read;Lg==\x07";

fn told(shade: u8) -> noa_ipc::PaneColors {
    noa_ipc::PaneColors {
        background: (shade, 0, 0),
        cursor: (0, shade, 0),
        foreground: (0, 0, shade),
        palette: Box::new([(shade, shade, shade); noa_ipc::PALETTE_COLORS]),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ServedBy {
    Host,
    Device { shade: u8 },
}

impl Host {
    fn answers_to(&self, pane: usize, questions: &[u8]) -> String {
        let mut terminal = self.panes[pane].terminal.lock();
        noa_vt::Stream::new().feed(questions, &mut *terminal);
        String::from_utf8(terminal.take_pending_writes()).unwrap()
    }

    fn who_serves(&self, index: usize) -> ServedBy {
        let all_colors = self.answers_to(
            index,
            b"\x1b]4;7;?\x07\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07",
        );
        let clipboard = {
            let mut terminal = self.panes[index].terminal.lock();
            terminal.osc52_policy.allow_read = true;
            noa_vt::Stream::new().feed(ASKS, &mut *terminal);
            terminal.take_pending_clipboard_writes().len()
                + terminal.take_pending_clipboard_reads().len()
                + terminal.take_pending_kitty_clipboard().len()
        };
        let id = pane(index as u64 + 1);
        let posts_notices = self.tab.lock().surfaces[&id].posts_notices();
        let own_colors = {
            let mut own = Terminal::new(PLACE);
            let questions = b"\x1b]4;7;?\x07\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07";
            noa_vt::Stream::new().feed(questions, &mut own);
            String::from_utf8(own.take_pending_writes()).unwrap()
        };
        if all_colors == own_colors {
            assert_eq!((clipboard, posts_notices), (3, true));
            return ServedBy::Host;
        }
        assert_eq!((clipboard, posts_notices), (0, false));
        let shade = (1..=u8::MAX).find(|shade| {
            let hex = format!("{shade:02x}{shade:02x}");
            all_colors
                == format!(
                    "\x1b]4;7;rgb:{hex}/{hex}/{hex}\x1b\\\x1b]10;rgb:0000/0000/{hex}\x1b\\\
                     \x1b]11;rgb:{hex}/0000/0000\x1b\\\x1b]12;rgb:0000/{hex}/0000\x1b\\"
                )
        });
        ServedBy::Device {
            shade: shade.expect("the colors of one device"),
        }
    }
}

#[test]
fn a_program_is_served_by_the_side_that_operates_its_tab() {
    let host = Host::with_panes(2);
    let office = Device::named("office");
    assert_eq!(host.who_serves(0), ServedBy::Host);

    let (_server, mut client) = host.serve(&office);
    let operated = host.panes[0].ipc_id;
    let mut raw = client.attach(operated).unwrap();
    assert!(client.has_capability(noa_ipc::CAPABILITY_PANE_ASKS_V1));
    client.take_asks(operated, &told(5)).unwrap();
    assert_eq!(host.who_serves(0), ServedBy::Host);

    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();
    assert_eq!(host.who_serves(0), ServedBy::Device { shade: 5 });
    assert_eq!(host.who_serves(1), ServedBy::Host);

    client.take_asks(operated, &told(9)).unwrap();
    assert_eq!(host.who_serves(0), ServedBy::Device { shade: 9 });
    let of_the_program = host.answers_to(0, b"\x1b]11;#010101\x07\x1b]11;?\x07\x1b]111\x07");
    assert_eq!(of_the_program, "\x1b]11;rgb:0101/0101/0101\x1b\\");

    {
        let mut tab = host.tab.lock();
        assert!(tab.side.take_back());
        tab.lay_out();
    }
    host.backends.shared.lock().operators.clear();
    assert_eq!(host.who_serves(0), ServedBy::Host);

    raw.send_raw(b"b").unwrap();
    host.panes[0].next_input();
    assert_eq!(host.who_serves(0), ServedBy::Device { shade: 9 });

    client.detach(operated).unwrap();
    host.until("the return of the pane", |tab| {
        tab.side.operator().is_none() && tab.surfaces[&pane(1)].posts_notices()
    });
    assert_eq!(host.who_serves(0), ServedBy::Host);
}

#[test]
fn the_color_scheme_is_that_of_the_side_that_operates_the_tab() {
    const ASK: &[u8] = b"\x1b[?996n";
    let [dark, light] = ["\x1b[?997;1n", "\x1b[?997;2n"];
    let host = Host::with_panes(1);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let id = host.panes[0].ipc_id;
    let mut raw = client.attach(id).unwrap();
    let with_background = |background| noa_ipc::PaneColors {
        background,
        ..told(1)
    };
    client
        .take_asks(id, &with_background((250, 250, 250)))
        .unwrap();
    assert_eq!(host.answers_to(0, ASK), dark);

    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();
    assert_eq!(host.answers_to(0, ASK), light);

    client.take_asks(id, &with_background((9, 9, 9))).unwrap();
    assert_eq!(host.answers_to(0, ASK), dark);

    client
        .take_asks(id, &with_background((250, 250, 250)))
        .unwrap();
    assert_eq!(host.answers_to(0, ASK), light);
    {
        let mut tab = host.tab.lock();
        assert!(tab.side.take_back());
        tab.lay_out();
    }
    assert_eq!(host.answers_to(0, ASK), dark);
}

#[test]
fn a_device_that_does_not_take_the_asks_of_its_attach_leaves_them_to_the_host() {
    let host = Host::with_panes(1);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let id = host.panes[0].ipc_id;
    let mut raw = client.attach(id).unwrap();
    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();
    assert_eq!(host.who_serves(0), ServedBy::Host);

    client.take_asks(id, &told(5)).unwrap();
    assert_eq!(host.who_serves(0), ServedBy::Device { shade: 5 });

    let (_second_server, mut single) = host.serve(&office);
    let reservation = single.reserve_attach_takeover(id).unwrap();
    let mut raw = single.open_reserved_attach(id, &reservation).unwrap();
    raw.send_raw(b"b").unwrap();
    host.panes[0].next_input();
    assert!(host.tab.lock().side.operator().is_some());
    assert_eq!(host.who_serves(0), ServedBy::Host);
}

#[test]
fn a_clipboard_answer_reaches_the_pane_and_takes_nothing() {
    let host = Host::with_panes(1);
    let office = Device::named("office");
    let (_server, mut client) = host.serve(&office);
    let mut raw = client.attach(host.panes[0].ipc_id).unwrap();

    for answer in [
        Terminal::osc52_read_reply("c", "hi"),
        b"\x1b]5522;type=write:status=DONE\x07".to_vec(),
    ] {
        raw.send_raw(&answer).unwrap();
        assert_eq!(host.panes[0].next_input(), answer);
    }
    assert!(host.tab.lock().acts.is_empty());
}

#[test]
fn a_client_that_came_by_address_takes_no_asks() {
    use noa_ipc::IpcBackend;
    let host = Host::with_panes(1);
    let by_address = host.backends.backend();
    assert!(
        !by_address
            .capabilities()
            .contains(&noa_ipc::CAPABILITY_PANE_ASKS_V1)
    );
    let refused = by_address.take_asks(host.panes[0].ipc_id, 1, told(5));
    assert!(
        matches!(refused, Err(IpcError::Unsupported(_))),
        "{refused:?}"
    );
    assert_eq!(by_address.home_dir(), None);
}

const BRIEFLY: Duration = Duration::from_millis(200);

impl Host {
    fn serve_by_address(&self) -> (ServerHandle, Client) {
        let scopes = ScopeSet::from_strings(["attach"]);
        let config = ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: "token".to_string(),
            allowed_scopes: scopes,
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
            max_connections: ServerConfig::DEFAULT_MAX_CONNECTIONS,
        };
        let backend = Arc::new(self.backends.backend());
        let server = Server::start(config, backend, self.broadcaster.clone()).unwrap();
        let url = format!("ws://127.0.0.1:{}/", server.port());
        let client = Client::connect(&url, "token", scopes).unwrap();
        (server, client)
    }

    fn answer_once_heard<T: Send>(&self, ask: impl FnOnce() -> T + Send) -> T {
        let stalled = self.tab.lock();
        std::thread::scope(|scope| {
            let (answered, answer) = crossbeam_channel::bounded(1);
            scope.spawn(move || answered.send(ask()));
            assert!(
                answer.recv_timeout(BRIEFLY).is_err(),
                "answered before the host heard of it"
            );
            drop(stalled);
            answer.recv_timeout(DEADLINE).unwrap()
        })
    }
}

#[test]
fn a_new_attach_is_answered_when_the_host_has_heard_of_it() {
    for by_address in [false, true] {
        let host = Host::with_panes(1);
        let office = Device::named("office");
        let (_server, mut former) = host.serve(&office);
        let id = host.panes[0].ipc_id;
        let mut raw = former.attach(id).unwrap();
        former.take_asks(id, &told(5)).unwrap();
        raw.send_raw(b"a").unwrap();
        host.panes[0].next_input();
        assert_eq!(host.who_serves(0), ServedBy::Device { shade: 5 });

        let (_second_server, mut successor) = if by_address {
            host.serve_by_address()
        } else {
            host.serve(&office)
        };
        let reservation = host.answer_once_heard(|| successor.reserve_attach_takeover(id).unwrap());
        assert_eq!(host.who_serves(0), ServedBy::Host);
        host.answer_once_heard(|| successor.open_reserved_attach(id, &reservation).unwrap());
    }
}

#[test]
fn input_of_a_new_attach_of_the_operating_device_waits_until_the_host_has_heard_of_it() {
    let host = Host::with_panes(1);
    let office = Device::named("office");
    let (_server, mut former) = host.serve(&office);
    let id = host.panes[0].ipc_id;
    let mut raw = former.attach(id).unwrap();
    former.take_asks(id, &told(5)).unwrap();
    raw.send_raw(b"a").unwrap();
    host.panes[0].next_input();
    let (_second_server, mut successor) = host.serve(&office);

    let stalled = host.tab.lock();
    let reservation = successor.reserve_attach_takeover(id).unwrap();
    let mut raw = successor.open_reserved_attach(id, &reservation).unwrap();
    raw.send_raw(b"b").unwrap();
    let ahead = host.panes[0].typed.recv_timeout(BRIEFLY);
    assert!(ahead.is_err(), "input went ahead of the host's side");
    drop(stalled);

    assert_eq!(host.panes[0].next_input(), b"b");
    assert_eq!(host.who_serves(0), ServedBy::Host);
}

const ASK_BACKGROUND: &[u8] = b"\x1b]11;?\x07";

impl Host {
    fn clipboard_asks(&self, pane: usize) -> usize {
        let mut terminal = self.panes[pane].terminal.lock();
        terminal.osc52_policy.allow_read = true;
        noa_vt::Stream::new().feed(ASKS, &mut *terminal);
        terminal.take_pending_clipboard_writes().len()
            + terminal.take_pending_clipboard_reads().len()
            + terminal.take_pending_kitty_clipboard().len()
    }
}

#[test]
fn a_silent_ui_thread_leaves_no_asks_of_a_former_attach_to_its_successor() {
    for (by_address, takes_over) in [(true, true), (false, true), (true, false)] {
        let host = Host::with_panes(1);
        let office = Device::named("office");
        let (_server, mut former) = host.serve(&office);
        let id = host.panes[0].ipc_id;
        let of_the_host = host.answers_to(0, ASK_BACKGROUND);
        let mut raw = former.attach(id).unwrap();
        former.take_asks(id, &told(5)).unwrap();
        raw.send_raw(b"a").unwrap();
        host.panes[0].next_input();
        assert_ne!(host.answers_to(0, ASK_BACKGROUND), of_the_host);
        let (_second_server, mut successor) = if by_address {
            host.serve_by_address()
        } else {
            host.serve(&office)
        };

        let mut stalled = host.tab.lock();
        let reservation = if takes_over {
            successor.reserve_attach_takeover(id).unwrap()
        } else {
            former.detach(id).unwrap();
            successor.reserve_attach(id).unwrap()
        };
        if takes_over {
            assert_eq!(host.answers_to(0, ASK_BACKGROUND), of_the_host);
        }
        let mut raw = successor.open_reserved_attach(id, &reservation).unwrap();
        let input: &[u8] = if by_address { b"b" } else { b"\x1b[I" };
        raw.send_raw(input).unwrap();
        assert_eq!(host.panes[0].next_input(), input);
        assert_eq!(host.answers_to(0, ASK_BACKGROUND), of_the_host);
        assert_eq!(host.clipboard_asks(0), 3);

        assert!(stalled.side.take_back());
        stalled.lay_out();
        assert!(stalled.side.hand_to(&office.viewer.name, [].into_iter()));
        stalled.lay_out();
        assert_eq!(host.answers_to(0, ASK_BACKGROUND), of_the_host);
        assert_eq!(host.clipboard_asks(0), 3);
    }
}
