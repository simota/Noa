use noa_grid::Notification;
use noa_ipc::PaneColors;

use super::*;

const ASKS: &[u8] = b"\x1b]52;c;aGk=\x07\x1b]52;c;?\x07\x1b]5522;type=read;Lg==\x07\
    \x1b]9;done\x07\x1b]777;notify;Build;ready\x07\x07";

#[derive(Clone, Default)]
struct Recorder {
    asks: Arc<Mutex<Vec<RemoteAsks>>>,
    bells: Arc<AtomicUsize>,
}

impl ConnectionNotifier for Recorder {
    fn redraw(&self) {}

    fn bell(&self) {
        self.bells.fetch_add(1, Ordering::AcqRel);
    }

    fn asks(&self, asks: RemoteAsks) {
        self.asks.lock().push(asks);
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Heard {
    clipboard: usize,
    notices: Vec<Notification>,
    bells: usize,
}

impl Recorder {
    fn heard(&self) -> Heard {
        let mut heard = Heard {
            bells: self.bells.load(Ordering::Acquire),
            ..Heard::default()
        };
        for asks in self.asks.lock().iter() {
            heard.clipboard += asks.clipboard_writes.len()
                + asks.clipboard_reads.len()
                + asks.kitty_clipboard.len();
            heard.notices.extend(asks.notifications.iter().cloned());
        }
        heard
    }
}

pub(super) fn colors(shade: u8) -> Arc<PaneColors> {
    Arc::new(PaneColors {
        background: (shade, 0, 0),
        cursor: (0, shade, 0),
        foreground: (0, 0, shade),
        palette: Box::new([(shade, shade, shade); noa_ipc::PALETTE_COLORS]),
    })
}

struct Viewer {
    shell: Arc<EchoShell>,
    link: Arc<FakeLink>,
    server: ForwardedServer,
    terminal: Arc<Mutex<Terminal>>,
    recorder: Recorder,
    handle: RemoteConnectionHandle,
}

impl Viewer {
    fn attach(
        name: &str,
        shell: EchoShell,
        pane: impl FnOnce(&Arc<FakeLink>) -> ListedPane,
    ) -> Self {
        let shell = Arc::new(shell);
        let server = ForwardedServer::start(shell.clone(), Broadcaster::new(), name, "token-a");
        let link = FakeLink::up(server.socket.to_str().unwrap(), "token-a");
        let terminal = terminal();
        terminal.lock().osc52_policy.allow_read = true;
        let recorder = Recorder::default();
        let handle = spawn_connection_manager(
            pane(&link),
            terminal.clone(),
            Arc::new(Mutex::new(RemoteAttachState::Detached)),
            IpcConnectionFactory,
            SystemClock,
            recorder.clone(),
        )
        .unwrap();
        let viewer = Self {
            shell,
            link,
            server,
            terminal,
            recorder,
            handle,
        };
        viewer.wait_for_the_attach();
        viewer
    }

    fn wait_for_the_attach(&self) {
        wait_until("the attach", || {
            self.handle.state() == RemoteAttachState::Connected
        });
    }

    fn the_program_writes(&self, bytes: &[u8]) {
        assert!(self.handle.send_input(bytes.to_vec()));
        static ENDS: AtomicUsize = AtomicUsize::new(0);
        for _ in 0..2 {
            let end = format!("<{}>", ENDS.fetch_add(1, Ordering::AcqRel));
            assert!(self.handle.send_input(end.clone().into_bytes()));
            wait_until("the end of the output", || {
                screen(&self.terminal).contains(&end)
            });
        }
    }
}

fn notices() -> Vec<Notification> {
    [(None, "done"), (Some("Build"), "ready")]
        .map(|(title, body)| Notification {
            title: title.map(str::to_owned),
            body: body.to_owned(),
        })
        .into()
}

#[test]
fn a_viewer_serves_the_clipboard_only_of_a_mirrored_pane_it_operates_and_was_given() {
    let size = GridSize::new(80, 24);
    for (case, is_mirrored, hands_asks_over, is_operated_here) in [
        ("served", true, true, true),
        ("host-operates", true, true, false),
        ("older-host", true, false, true),
        ("single", false, true, true),
    ] {
        let shell = EchoShell {
            hands_asks_over,
            ..EchoShell::default()
        };
        let viewer = Viewer::attach(case, shell, |link| {
            let (listed, pane) = mirrored(link, size);
            pane.set_colors(colors(1));
            pane.set_operated_here(is_operated_here);
            if is_mirrored {
                listed
            } else {
                target(link).into()
            }
        });
        viewer.the_program_writes(ASKS);

        let expected = Heard {
            clipboard: if case == "served" { 3 } else { 0 },
            notices: if is_mirrored { notices() } else { Vec::new() },
            bells: 1,
        };
        assert_eq!(viewer.recorder.heard(), expected, "{case}");
        let told = viewer.shell.told_colors.lock().len();
        assert_eq!(told, usize::from(is_mirrored && hands_asks_over), "{case}");
        assert_joins(viewer.handle);
    }
}

#[test]
fn what_a_seed_or_the_fetched_history_holds_triggers_nothing() {
    let shell = EchoShell {
        hands_asks_over: true,
        ..EchoShell::default()
    };
    *shell.seed.lock() = ASKS;
    let viewer = Viewer::attach("seed", shell, |link| {
        let (listed, pane) = mirrored(link, GridSize::new(80, 24));
        pane.set_colors(colors(1));
        pane.set_operated_here(true);
        listed
    });
    viewer.the_program_writes(b"live ");
    let local = screen(&viewer.terminal);
    let asks = String::from_utf8_lossy(ASKS);
    let history = RemoteScrollbackSnapshot {
        text: format!("{asks}\n{local}"),
        truncated: false,
    };
    assert!(merge_scrollback_snapshot(&viewer.terminal, &history));
    viewer.the_program_writes(b"more ");

    assert_eq!(viewer.recorder.heard(), Heard::default());
    assert_joins(viewer.handle);
}

#[test]
fn a_write_that_a_seed_holds_is_not_completed_by_live_output() {
    let shell = EchoShell {
        hands_asks_over: true,
        ..EchoShell::default()
    };
    *shell.seed.lock() =
        b"\x1b]5522;type=write\x07\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;b2xk\x07";
    let viewer = Viewer::attach("seed-write", shell, |link| {
        let (listed, pane) = mirrored(link, GridSize::new(80, 24));
        pane.set_colors(colors(1));
        pane.set_operated_here(true);
        listed
    });
    viewer.the_program_writes(b"\x1b]5522;type=wdata\x07");

    assert_eq!(viewer.recorder.heard(), Heard::default());
    assert_joins(viewer.handle);
}

#[test]
fn a_host_is_told_the_colors_at_every_attach_and_after_a_change() {
    let shell = EchoShell {
        hands_asks_over: true,
        ..EchoShell::default()
    };
    let (first, second) = (colors(1), colors(2));
    let mut pane = None;
    let viewer = Viewer::attach("colors", shell, |link| {
        let (listed, mirrored) = mirrored(link, GridSize::new(80, 24));
        mirrored.set_colors(first.clone());
        pane = Some(mirrored);
        listed
    });
    let pane = pane.unwrap();
    let told = || viewer.shell.told_colors.lock().clone();
    assert_eq!(told(), [(*first).clone()]);

    pane.set_colors(second.clone());
    wait_until("the new colors", || told().len() == 2);
    viewer.the_program_writes(b"");
    assert_eq!(told(), [(*first).clone(), (*second).clone()]);

    viewer.link.go_down();
    wait_until("the loss of the link", || {
        viewer.handle.state() != RemoteAttachState::Connected
    });
    viewer.link.come_up(&viewer.server.socket, "token-a");
    viewer.wait_for_the_attach();
    assert_eq!(told()[2..], [(*second).clone()]);
    assert_joins(viewer.handle);
}

#[test]
fn an_answer_that_does_not_fit_is_refused_without_ending_the_attach() {
    let viewer = Viewer::attach("answer", EchoShell::default(), |link| {
        mirrored(link, GridSize::new(80, 24)).0
    });
    assert!(viewer.handle.takes_answer(REMOTE_INPUT_PENDING_BYTE_CAP));
    assert!(
        !viewer
            .handle
            .takes_answer(REMOTE_INPUT_PENDING_BYTE_CAP + 1)
    );
    viewer.the_program_writes(b"");
    assert_eq!(viewer.handle.state(), RemoteAttachState::Connected);
    assert_joins(viewer.handle);
}
