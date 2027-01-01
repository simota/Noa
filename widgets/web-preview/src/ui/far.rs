use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use noa_gpui_core::PointerButton;
use noa_gpui_core::widgets::{Button, Label};
use noa_gpui_scene::{Point, Rect};
use tempfile::TempDir;
use web_preview::bridge;
use web_preview::client::Link;
use web_preview::frame::encode_png;
use web_preview::model::{CssRect, FrameMeta, FrozenFrame, ImageFormat, Mark};
use web_preview::outbox::Outbox;
use web_preview::paths;
use web_preview::review::{Review, Said};
use web_preview::service::Server;
use web_preview::session::{Answer, Origin, Session};
use web_preview::wire::InputEvent;

use super::tests::plain_view;
use super::*;

const HOST: &str = "studio";
const WINDOW: Size = Size::new(1280.0, 860.0);
const LONG: Duration = Duration::from_secs(60);
const SHOT: (u32, u32) = (1280, 800);

struct FarState {
    view: SessionView,
    requests: Vec<Request>,
    watchers: Vec<Arc<Outbox>>,
    feedback: Feedback,
}

#[derive(Clone)]
struct FarSession(Arc<Mutex<FarState>>);

impl FarSession {
    fn state(&self) -> MutexGuard<'_, FarState> {
        self.0.lock().unwrap()
    }

    fn change(&self, change: impl FnOnce(&mut SessionView)) {
        let mut state = self.state();
        change(&mut state.view);
        state.view.revision += 1;
        if let Some(outbox) = state.watchers.last() {
            outbox.put_session(state.view.clone());
        }
    }

    fn show(&self, seq: u64) {
        let meta = FrameMeta {
            seq,
            format: ImageFormat::Png,
            css_width: SHOT.0.into(),
            css_height: SHOT.1.into(),
            frozen: None,
            live: 1,
        };
        let state = self.state();
        let outbox = state.watchers.last().unwrap();
        outbox.put_frame(meta, Arc::new(picture(seq as u8)));
    }

    fn inputs(&self) -> Vec<InputEvent> {
        let state = self.state();
        let inputs = state.requests.iter().filter_map(|request| match request {
            Request::Input { event, .. } => Some(event.clone()),
            _ => None,
        });
        inputs.collect()
    }

    fn was_asked(&self, asked: impl Fn(&Request) -> bool) -> bool {
        self.state().requests.iter().any(asked)
    }
}

impl Session for FarSession {
    fn submit(&self, request: Request, _origin: Origin) -> Receiver<Result<Answer>> {
        let mut state = self.state();
        let reply = match &request {
            Request::Attach => Reply::Session(Box::new(state.view.clone())),
            Request::FeedbackList => Reply::Feedback(state.feedback.clone()),
            _ => Reply::Done,
        };
        state.requests.push(request);
        let (answer, answered) = mpsc::channel();
        let blob = Vec::new();
        answer.send(Ok(Answer { reply, blob })).unwrap();
        answered
    }

    fn attach(&self, outbox: Arc<Outbox>) -> u64 {
        let mut state = self.state();
        state.watchers.push(outbox);
        state.watchers.len() as u64
    }

    fn detach(&self, _watcher: u64) {}

    fn ended(&self) -> Option<String> {
        None
    }
}

fn picture(shade: u8) -> Vec<u8> {
    let (width, height) = SHOT;
    encode_png(&Rgba {
        width,
        height,
        pixels: [shade, 90, 120, 255].repeat((width * height) as usize),
    })
    .unwrap()
}

struct Far {
    directory: TempDir,
    session: FarSession,
    lines: Arc<Mutex<Vec<UnixStream>>>,
    _server: Server,
    screen: WebPreview,
    text: TextStore,
    woken: Receiver<()>,
}

fn joined_to(service: &Path, identity: &Path, stream: UnixStream) {
    let service = UnixStream::connect(service).unwrap();
    let [input, output] = [(); 2].map(|()| OwnedFd::from(stream.try_clone().unwrap()).into());
    let identity = identity.to_owned();
    thread::spawn(move || {
        bridge::join(Ok((identity, service)), input, output);
        let _ = stream.shutdown(std::net::Shutdown::Both);
    });
}

fn waker(wake: Sender<()>) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        let _ = wake.send(());
    })
}

impl Far {
    fn open(identity: &Path, feedback: Feedback) -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let run = directory.path().canonicalize().unwrap().join("run");
        paths::private_dir(&run).unwrap();
        let (service, far) = (run.join("s.sock"), run.join("far.sock"));
        let session = FarSession(Arc::new(Mutex::new(FarState {
            view: SessionView {
                identity: identity.to_owned(),
                feedback_revision: feedback.revision,
                ..plain_view()
            },
            requests: Vec::new(),
            watchers: Vec::new(),
            feedback,
        })));
        let server = Server::start(Arc::new(session.clone()), &service).unwrap();
        let listener = UnixListener::bind(&far).unwrap();
        let lines: Arc<Mutex<Vec<UnixStream>>> = Arc::default();
        let (accepted, of) = (lines.clone(), identity.to_owned());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                accepted.lock().unwrap().push(stream.try_clone().unwrap());
                joined_to(&service, &of, stream);
            }
        });
        let (wake, woken) = mpsc::channel();
        let wake = waker(wake);
        let link = Box::new(Link::far(far, wake.clone()));
        let mut window = Self {
            directory,
            session,
            lines,
            _server: server,
            screen: WebPreview::far(HOST.into(), link, true, wake),
            text: TextStore::new(Default::default()),
            woken,
        };
        window.until(|window| window.screen.state.view.is_some());
        window
    }

    fn until(&mut self, holds: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + LONG;
        loop {
            self.screen.woken(&mut self.text);
            self.screen.prepare(WINDOW, &mut self.text);
            if holds(self) {
                return;
            }
            assert!(Instant::now() < deadline);
            let _ = self.woken.recv_timeout(Duration::from_millis(20));
        }
    }

    fn shows(&mut self, shade: u8) {
        self.session.show(shade.into());
        self.until(|window| {
            let picture = window.screen.picture();
            picture.is_some_and(|picture| picture.pixels[0] == shade)
        });
    }

    fn send(&mut self, event: Event) {
        self.screen.dispatch(event, &mut self.text);
        self.screen.prepare(WINDOW, &mut self.text);
    }

    fn press_the_page(&mut self) {
        self.press_in(self.page());
    }

    fn press(&mut self, label: &str) {
        let button = self.shown(|tree, id| {
            let button = tree.get::<Button>(id);
            button.is_some_and(|button| button.label() == label)
        });
        self.press_in(self.screen.tree.window_rect(button.unwrap()).unwrap());
    }

    fn press_in(&mut self, rect: Rect) {
        let pos = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let button = PointerButton::Primary;
        self.send(Event::PointerDown { pos, button });
        self.send(Event::PointerUp { pos, button });
    }

    fn page(&self) -> Rect {
        let tree = &self.screen.tree;
        tree.window_rect(self.screen.page_pane).unwrap()
    }

    fn cut(&self) {
        for line in self.lines.lock().unwrap().drain(..) {
            let _ = line.shutdown(std::net::Shutdown::Both);
        }
    }

    fn shown(&self, is_it: impl Fn(&UiTree, WidgetId) -> bool) -> Option<WidgetId> {
        let tree = &self.screen.tree;
        let mut left = vec![tree.root().unwrap()];
        while let Some(id) = left.pop() {
            if tree.is_hidden(id) {
                continue;
            }
            if is_it(tree, id) {
                return Some(id);
            }
            left.extend(tree.children(id));
        }
        None
    }

    fn says(&self, words: &str) -> bool {
        let says = |tree: &UiTree, id| {
            let label = tree.get::<Label>(id);
            label.is_some_and(|label| label.text().contains(words))
        };
        self.shown(says).is_some()
    }

    fn header(&self) -> &str {
        let context = self.screen.header.context;
        self.screen.tree.accessible_label(context).unwrap()
    }
}

#[test]
fn a_far_window_shows_a_frame_clicks_types_and_comes_back_after_a_cut() {
    let mut window = Far::open(Path::new("/nowhere/on/this mac"), Feedback::default());
    for shade in [10, 20] {
        window.shows(shade);
        let inputs_before = window.session.inputs().len();
        window.press_the_page();
        window.send(Event::Text("あ".into()));
        window.until(|window| {
            let inputs = &window.session.inputs()[inputs_before..];
            let has = |is_it: fn(&InputEvent) -> bool| inputs.iter().any(is_it);
            has(|event| matches!(event, InputEvent::Press { .. }))
                && has(|event| matches!(event, InputEvent::Release { .. }))
                && has(|event| matches!(event, InputEvent::Insert { text } if text == "あ"))
        });
        let attached = window.session.state().watchers.len();
        if shade == 10 {
            window.cut();
            window.until(|window| {
                window.session.state().watchers.len() > attached
                    && window.screen.state.lost.is_none()
                    && window.screen.state.view.is_some()
            });
        }
    }
    window.cut();
    window.until(|window| window.screen.state.lost.is_some());
    assert!(window.says("studio との接続が切れました"));
    window.press("再接続");
    window.until(|window| window.screen.state.view.is_some());
    window.shows(30);
}

#[test]
fn the_header_names_the_host_and_the_directory_as_the_host_wrote_it() {
    let window = Far::open(Path::new("/nowhere/../on this mac"), Feedback::default());
    assert_eq!(window.header(), "studio: /nowhere/../on this mac");
    assert_eq!(title_with(HOST), "Noa · Web Preview — studio");
}

fn told_by_the_agent(path: PathBuf) -> Feedback {
    let frame = FrozenFrame {
        appearance: Default::default(),
        id: 3,
        url: String::new(),
        title: String::new(),
        viewport: web_preview::model::Viewport::DESKTOP,
        css_width: SHOT.0.into(),
        css_height: SHOT.1.into(),
        path,
        scroll: None,
        trail: None,
    };
    Feedback {
        revision: 1,
        frames: vec![frame],
        annotations: vec![Annotation {
            id: 1,
            frame: 3,
            mark: Mark::Region(CssRect {
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0,
            }),
            comment: "狭い".into(),
            review: Review {
                progress: Progress::Reported,
                talk: vec![Said {
                    by: Speaker::Agent,
                    text: "直しました".into(),
                }],
                ..Review::default()
            },
        }],
    }
}

#[test]
fn a_picture_that_lies_at_the_same_path_on_this_mac_is_not_shown() {
    let here = tempfile::tempdir().unwrap();
    let path = here.path().join("shot.png");
    std::fs::write(&path, picture(99)).unwrap();
    let mut window = Far::open(here.path(), told_by_the_agent(path));
    window.session.change(|view| view.agent_waits = Some(false));
    window.shows(10);
    window.until(|window| !window.screen.state.feedback.annotations.is_empty());
    window.screen.show_tab(FEEDBACK_TAB);
    window.screen.perform(Action::Select(Some(1)));
    window.screen.perform(Action::Show(Some(StillSide::Before)));
    window.screen.sync(&mut window.text);
    window.screen.prepare(WINDOW, &mut window.text);
    assert_eq!(window.screen.state.still, None);
    assert_eq!(window.screen.picture().unwrap().pixels[0], 10);
    window.until(|window| window.says("撮影した画面は studio にあり"));
}

#[test]
fn files_of_this_mac_are_neither_dropped_on_the_page_nor_chosen_for_it() {
    let mut window = Far::open(Path::new("/repo"), Feedback::default());
    window.shows(10);
    let page = window.page();
    let pos = Point::new(page.x + page.width / 2.0, page.y + page.height / 2.0);
    let file = window.directory.path().join("a.png");
    let data = DragData::Files(vec![file]);
    window.send(Event::DragOver {
        pos,
        data: data.clone(),
    });
    window.send(Event::Drop { pos, data });
    assert_eq!(window.screen.notice, NO_FILES_TO_ANOTHER_MAC);
    window.screen.say(String::new());

    window.session.change(|view| {
        view.file_chooser = Some(FileChooser {
            id: 7,
            multiple: false,
            is_for_the_window: true,
        });
    });
    let dismissal = Request::DismissChooser { id: 7 };
    window.until(|window| window.session.was_asked(|request| *request == dismissal));
    assert!(window.screen.take_file_dialogs().is_empty());
    assert_eq!(window.screen.notice, NO_FILES_TO_ANOTHER_MAC);
    assert!(!window.session.was_asked(|request| matches!(
        request,
        Request::Upload { .. }
            | Request::Input {
                event: InputEvent::Drop { .. },
                ..
            }
    )));
}

#[test]
fn a_browser_of_the_other_mac_is_searched_for_without_a_path() {
    let mut window = Far::open(Path::new("/repo"), Feedback::default());
    window.session.change(|view| {
        view.phase = Phase::NoBrowser {
            searched: vec!["/Applications".into()],
        };
    });
    window.until(|window| window.says("studio のブラウザの場所は"));
    let page = window.screen.page_pane;
    let field = window.shown(|tree, id| {
        tree.get::<TextField>(id).is_some() && tree.ancestors(id).any(|above| above == page)
    });
    assert_eq!(field, None);
}
