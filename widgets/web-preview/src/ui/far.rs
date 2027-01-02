use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use noa_gpui_core::PointerButton;
use noa_gpui_core::widgets::{Button, Label, Pressable};
use noa_gpui_scene::{Point, Rect};
use tempfile::TempDir;
use web_preview::bridge;
use web_preview::client::Link;
use web_preview::frame::encode_png;
use web_preview::model::{
    Colors, CssRect, FrameMeta, FrozenFrame, ImageFormat, Mark, TabView, Viewport,
};
use web_preview::outbox::Outbox;
use web_preview::paths;
use web_preview::review::{Review, Said};
use web_preview::service::Server;
use web_preview::session::{Answer, Origin, Session};
use web_preview::steps::StepsGlance;
use web_preview::wire::{HistoryStep, InputEvent};

use super::tests::plain_view;
use super::*;

mod fake_host;

use fake_host::{FakeHost, panel};

const HOST: &str = "studio";
const WINDOW: Size = Size::new(1280.0, 860.0);
const PROMPT: &str = "/shots/3.png を見て直してください";
const LONG: Duration = Duration::from_secs(60);
const SHOT: (u32, u32) = (1280, 800);

struct FarState {
    view: SessionView,
    requests: Vec<Request>,
    watchers: Vec<Arc<Outbox>>,
    feedback: Feedback,
    keeps_resizes_waiting: bool,
    waiting_resizes: Vec<(Viewport, Sender<Result<Answer>>)>,
}

impl FarState {
    fn change(&mut self, change: impl FnOnce(&mut SessionView)) {
        change(&mut self.view);
        self.view.revision += 1;
        if let Some(outbox) = self.watchers.last() {
            outbox.put_session(self.view.clone());
        }
    }

    fn resize(&mut self, viewport: Viewport) -> Reply {
        self.change(|view| view.viewport = viewport);
        Reply::Session(Box::new(self.view.clone()))
    }

    fn reply(&mut self, request: &Request) -> Result<Reply> {
        Ok(match request.inside() {
            Request::Attach => Reply::Session(Box::new(self.view.clone())),
            Request::FeedbackList => Reply::Feedback(self.feedback.clone()),
            Request::FeedbackPrompt => Reply::Prompt(PromptDraft {
                revision: self.feedback.revision,
                text: PROMPT.into(),
                screenshots: Vec::new(),
                shortened: false,
            }),
            Request::SetViewport { viewport } => self.resize(*viewport),
            Request::Resize { width, height } => {
                let last = self.view.viewport;
                let (width, height) = (width.unwrap_or(last.width), height.unwrap_or(last.height));
                self.resize(Viewport::custom(width, height)?)
            }
            Request::History {
                step: HistoryStep::Stop,
            } => {
                self.change(|view| (view.live, view.load) = (view.live + 1, Load::Loaded));
                Reply::Done
            }
            Request::Input { live, .. } if *live != self.view.live => {
                return Err(Error::new(ErrorCode::Conflict, "画面が変わりました"));
            }
            _ => Reply::Done,
        })
    }
}

#[derive(Clone)]
struct FarSession(Arc<Mutex<FarState>>);

impl FarSession {
    fn state(&self) -> MutexGuard<'_, FarState> {
        self.0.lock().unwrap()
    }

    fn change(&self, change: impl FnOnce(&mut SessionView)) {
        self.state().change(change);
    }

    fn answer_the_resize(&self, is_done: bool) {
        let mut state = self.state();
        let (viewport, answer) = state.waiting_resizes.pop().unwrap();
        let reply = match is_done {
            true => Ok(state.resize(viewport)),
            false => Err(Error::new(ErrorCode::Unavailable, "変更できませんでした")),
        };
        let blob = Vec::new();
        answer
            .send(reply.map(|reply| Answer { reply, blob }))
            .unwrap();
    }

    fn show(&self, seq: u64) {
        let state = self.state();
        let meta = FrameMeta {
            seq,
            format: ImageFormat::Png,
            css_width: SHOT.0.into(),
            css_height: SHOT.1.into(),
            frozen: None,
            live: state.view.live,
        };
        let outbox = state.watchers.last().unwrap();
        outbox.put_frame(meta, Arc::new(picture(seq as u8)));
    }

    fn inputs(&self) -> Vec<InputEvent> {
        let state = self.state();
        let inputs = state
            .requests
            .iter()
            .filter_map(|request| match request.inside() {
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
        let (answer, answered) = mpsc::channel();
        state.requests.push(request.clone());
        if let Request::SetViewport { viewport } = request
            && state.keeps_resizes_waiting
        {
            state.waiting_resizes.push((viewport, answer));
            return answered;
        }
        let blob = Vec::new();
        let reply = state.reply(&request);
        answer
            .send(reply.map(|reply| Answer { reply, blob }))
            .unwrap();
        answered
    }

    fn attach(&self, outbox: Arc<Outbox>) -> u64 {
        let mut state = self.state();
        state.watchers.push(outbox);
        state.watchers.len() as u64
    }

    fn detach(&self, _watcher: u64) {}

    fn expect_a_window_to_come_back(&self) {}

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
    size: Size,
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

fn is_told_in(tree: &UiTree, row: WidgetId, words: &str) -> bool {
    tree.children(row).iter().any(|child| {
        let label = tree.get::<Label>(*child);
        label.is_some_and(|label| label.text().contains(words))
    })
}

fn waker(wake: Sender<()>) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        let _ = wake.send(());
    })
}

impl Far {
    fn open(identity: &Path, feedback: Feedback) -> Self {
        Self::of(FarHost::reached_by(HOST.into(), None), identity, feedback)
    }

    fn reaching(host: &FakeHost, feedback: Feedback) -> Self {
        let reached = FarHost::reached_by(HOST.into(), Some(host.file.clone()));
        let mut window = Self::of(reached, Path::new("/repo"), feedback);
        window.shows(10);
        window
    }

    fn of(host: FarHost, identity: &Path, feedback: Feedback) -> Self {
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
            keeps_resizes_waiting: false,
            waiting_resizes: Vec::new(),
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
            size: WINDOW,
            screen: WebPreview::far(host, link, true, wake),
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
            self.screen.prepare(self.size, &mut self.text);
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
        self.screen.prepare(self.size, &mut self.text);
    }

    fn press_the_page(&mut self) {
        self.press_in(self.page());
    }

    fn button(&self, label: &str) -> Option<WidgetId> {
        self.shown(|tree, id| {
            let button = tree.get::<Button>(id);
            button.is_some_and(|button| button.label() == label)
        })
    }

    fn press(&mut self, label: &str) {
        let button = self.button(label);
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

    fn middle_of_the_page(&self) -> Point {
        let page = self.page();
        Point::new(page.x + page.width / 2.0, page.y + page.height / 2.0)
    }

    fn drop_on_the_page(&mut self, files: Vec<PathBuf>) {
        let pos = self.middle_of_the_page();
        let data = DragData::Files(files);
        self.send(Event::DragOver {
            pos,
            data: data.clone(),
        });
        self.send(Event::Drop { pos, data });
    }

    fn point_beside_the_middle(&mut self, right: f32) {
        let middle = self.middle_of_the_page();
        let pos = Point::new(middle.x + right, middle.y);
        self.send(Event::PointerMove { pos });
        self.screen.tree.animate(1.0, &mut self.text);
        self.screen.prepare(self.size, &mut self.text);
    }

    fn file(&self, name: &str) -> PathBuf {
        let file = self.directory.path().join(name);
        std::fs::write(&file, name).unwrap();
        file
    }

    fn given(&self) -> Vec<Request> {
        let state = self.session.state();
        let given = state.requests.iter().filter(|request| {
            matches!(
                request.inside(),
                Request::Upload { .. }
                    | Request::DismissChooser { .. }
                    | Request::Restart { .. }
                    | Request::Input {
                        event: InputEvent::Drop { .. },
                        ..
                    }
            )
        });
        given.cloned().collect()
    }

    fn dropped(&self) -> Vec<PathBuf> {
        let inputs = self.session.inputs().into_iter();
        let dropped = inputs.filter_map(|input| match input {
            InputEvent::Drop { files, .. } => Some(files),
            _ => None,
        });
        dropped.flatten().collect()
    }

    fn press_from_the_keyboard(&mut self, label: &str) {
        self.press_space_on(self.button(label).unwrap());
    }

    fn press_space_on(&mut self, control: WidgetId) {
        self.press_on(control, Key::Space);
    }

    fn press_on(&mut self, control: WidgetId, key: Key) {
        self.screen.tree.set_focus(Some(control));
        let modifiers = Modifiers::default();
        self.send(Event::KeyDown { key, modifiers });
    }

    fn choose_for_the_page(&mut self, id: u64, file: PathBuf) {
        self.session.change(|view| {
            view.file_chooser = Some(FileChooser {
                id,
                multiple: false,
                is_for_the_window: true,
            });
        });
        self.until(|window| window.screen.chooser_to_show.is_some());
        assert_eq!(self.screen.take_file_dialogs().len(), 1);
        let chosen = FileDialogResult::Opened(vec![file]);
        self.screen.file_dialog_finished(chosen, &mut self.text);
    }

    fn row_of(&self, title: &str) -> Option<WidgetId> {
        self.shown(|tree, id| tree.get::<Pressable>(id).is_some() && is_told_in(tree, id, title))
    }

    fn row_says(&self, title: &str, words: &str) -> bool {
        is_told_in(&self.screen.tree, self.row_of(title).unwrap(), words)
    }

    fn looks_at(&mut self, side: Option<StillSide>) {
        self.screen.perform(Action::Show(side));
        self.screen.sync(&mut self.text);
    }

    fn shows_the_shade(&self, shade: u8) -> bool {
        let picture = self.screen.picture();
        picture.is_some_and(|picture| picture.pixels[picture.pixels.len() - 4] == shade)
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

const AWAY: &str = "studio の Noa とつながっていません";

fn reported(before: &Path, after: &str) -> Feedback {
    let mut feedback = told_by_the_agent(before.into());
    let frame = FrozenFrame {
        id: 4,
        path: after.into(),
        ..feedback.frames[0].clone()
    };
    feedback.annotations[0].review.after = Some(web_preview::review::After {
        frame,
        errors: 0,
        failed_requests: 0,
        comparison: None,
    });
    feedback
}

#[test]
fn pictures_come_from_the_host_once_and_again_after_it_was_away() {
    let here = tempfile::tempdir().unwrap();
    let before = here.path().join("before.png");
    std::fs::write(&before, picture(99)).unwrap();
    let mut host = FakeHost::connected();
    for (path, shade) in [(before.to_str().unwrap(), 30), ("/shots/after.png", 40)] {
        let mut files = host.desk.files.lock().unwrap();
        files.insert(path.into(), picture(shade));
    }
    let mut window = Far::reaching(&host, reported(&before, "/shots/after.png"));
    window.session.change(|view| view.agent_waits = Some(false));
    window.until(|window| !window.screen.state.feedback.annotations.is_empty());
    window.screen.show_tab(FEEDBACK_TAB);
    window.screen.perform(Action::Select(Some(1)));
    window.looks_at(Some(StillSide::Before));
    window.until(|window| window.shows_the_shade(30));
    assert!(!window.says("まだ表示できません"));

    host.goes_away();
    window.looks_at(Some(StillSide::After));
    window.until(|window| window.says(AWAY));
    window.looks_at(Some(StillSide::Before));
    window.until(|window| window.shows_the_shade(30));
    host.connects_anew();
    window.looks_at(Some(StillSide::After));
    window.until(|window| window.shows_the_shade(40));
    let reads = host.desk.reads.lock().unwrap().clone();
    assert_eq!(reads, [before.to_str().unwrap(), "/shots/after.png"]);
}

#[test]
fn a_picture_over_64_mib_is_not_fetched() {
    let host = FakeHost::connected();
    let mut files = host.desk.files.lock().unwrap();
    files.insert("/shots/large.png".into(), picture(30));
    drop(files);
    *host.desk.claimed_size.lock().unwrap() = Some(64 * 1024 * 1024 + 1);
    let feedback = told_by_the_agent("/shots/large.png".into());
    let mut window = Far::reaching(&host, feedback);
    window.until(|window| !window.screen.state.feedback.annotations.is_empty());
    window.screen.perform(Action::Select(Some(1)));
    window.looks_at(Some(StillSide::Before));
    window.until(|window| window.says("large.png は 64 MiB を超えています"));
}

#[test]
fn a_dropped_file_is_stored_on_the_host_before_the_page_gets_its_path() {
    let mut host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let (a, b) = (window.file("a.png"), window.file("b.png"));
    host.desk.hold();
    window.drop_on_the_page(vec![a.clone(), b]);
    assert!(window.says("a.png ほか 1 件を studio へ送っています"));
    assert!(window.given().is_empty());
    host.desk.let_go();
    window.until(|window| !window.dropped().is_empty());
    let there = ["/stored/1/a.png", "/stored/2/b.png"].map(PathBuf::from);
    assert_eq!(window.dropped(), there);
    assert!(!window.says("送っています"));
    let named = |name: &str| (name.to_owned(), name.as_bytes().to_vec());
    let stored = host.desk.stored.lock().unwrap().clone();
    assert_eq!(stored, [named("a.png"), named("b.png")]);

    let folder = window.directory.path().to_owned();
    window.drop_on_the_page(vec![a.clone(), folder]);
    window.until(|window| window.says("はファイルではありません"));
    host.goes_away();
    window.drop_on_the_page(vec![a.clone()]);
    window.until(|window| window.says(AWAY));
    assert_eq!(window.given().len(), 1);
    assert_eq!(host.desk.stored.lock().unwrap().len(), 2);

    host.connects_anew();
    window.drop_on_the_page(vec![a]);
    window.until(|window| window.given().len() == 2);
    assert_eq!(window.dropped()[2], Path::new("/stored/3/a.png"));
}

#[test]
fn a_file_dropped_during_a_composition_enters_its_text_and_ends_it_once() {
    let host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let file = window.file("a.png");
    window.press_the_page();
    window.send(Event::Composition {
        text: "にほ".into(),
        cursor: None,
    });
    let ended_before = window
        .screen
        .panels
        .preview
        .sessions_of_the_input_method_ended();
    window.drop_on_the_page(vec![file]);
    window.until(|window| !window.dropped().is_empty());
    window.send(Event::Text("。".into()));
    let entered = |window: &Far| -> Vec<String> {
        let inputs = window.session.inputs().into_iter();
        let entered = inputs.filter_map(|input| match input {
            InputEvent::Insert { text } => Some(text),
            _ => None,
        });
        entered.collect()
    };
    window.until(|window| entered(window).len() >= 2);
    assert_eq!(entered(&window), ["にほ", "。"]);
    let ended = window
        .screen
        .panels
        .preview
        .sessions_of_the_input_method_ended();
    assert_eq!(ended, ended_before + 1);
}

fn key(key: Key) -> Event {
    let modifiers = Modifiers::on_apple();
    Event::KeyDown { key, modifiers }
}

fn with_command(letter: char) -> Event {
    let modifiers = Modifiers {
        meta: true,
        command: true,
        ..Modifiers::on_apple()
    };
    Event::KeyDown {
        key: Key::Char(letter),
        modifiers,
    }
}

#[test]
fn the_page_takes_no_input_while_a_file_is_on_its_way_and_the_next_one_after_it() {
    let host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let (a, b) = (window.file("a.png"), window.file("b.png"));
    let (pos, button) = (window.middle_of_the_page(), PointerButton::Primary);
    window.send(Event::PointerDown { pos, button });
    host.desk.hold();
    window.drop_on_the_page(vec![a]);
    assert!(window.says("a.png を studio へ送っています"));

    window.send(Event::PointerUp { pos, button });
    window.point_beside_the_middle(20.0);
    window.send(Event::Wheel {
        pos,
        delta: Point::new(0.0, 40.0),
        glide: false,
    });
    window.press_the_page();
    window.send(key(Key::ArrowDown));
    window.send(Event::Text("gone ".into()));
    window.drop_on_the_page(vec![b]);
    assert!(window.says("ほかのファイルは受け取れません"));
    window.screen.tree.animate(2.0, &mut window.text);
    window.until(|_| *host.desk.parts.lock().unwrap() == 1);

    host.desk.let_go();
    window.until(|window| !window.dropped().is_empty());
    assert!(!window.says("送っています"));
    window.send(Event::Text("あ".into()));
    window.press_the_page();
    window.until(|window| window.session.inputs().len() >= 6);
    let inputs = window.session.inputs();
    let [
        InputEvent::Press { x, y, .. },
        InputEvent::Release { .. },
        InputEvent::Drop {
            x: dropped_x,
            y: dropped_y,
            files,
        },
        InputEvent::Insert { text },
        InputEvent::Press { .. },
        InputEvent::Release { .. },
    ] = &inputs[..]
    else {
        panic!("{inputs:?}");
    };
    assert_eq!((dropped_x, dropped_y), (x, y));
    assert_eq!(files, &[PathBuf::from("/stored/1/a.png")]);
    assert_eq!(text, "あ");
    assert_eq!(host.desk.stored.lock().unwrap().len(), 1);
}

fn ends_the_sending(end: impl Fn(&mut Far), why: &str) {
    let host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let three_parts = window.directory.path().join("large.bin");
    std::fs::write(&three_parts, vec![7; 150 * 1024]).unwrap();
    let small = window.file("small.png");
    host.desk.hold();
    window.drop_on_the_page(vec![three_parts, small]);
    window.until(|_| *host.desk.parts.lock().unwrap() == 1);
    end(&mut window);
    window.until(|window| window.screen.state.carried.is_none());
    let told = format!("{why}。large.bin ほか 1 件はページに渡していません");
    assert!(window.says(&told), "{}", window.screen.notice);
    assert!(!window.says("送っています"));

    host.desk.let_go();
    window.until(|_| *host.desk.connections.lock().unwrap() == 0);
    assert_eq!(*host.desk.parts.lock().unwrap(), 1);
    assert!(host.desk.stored.lock().unwrap().is_empty());
    window.shows(40);
    window.press_the_page();
    window.until(|window| window.session.inputs().len() >= 2);
    let inputs = window.session.inputs();
    assert!(
        matches!(
            inputs[..],
            [InputEvent::Press { .. }, InputEvent::Release { .. }]
        ),
        "{inputs:?}"
    );
}

fn asks(window: &mut Far, request: Request) {
    window.screen.carry_out(vec![Action::Request(request)]);
    window.screen.sync(&mut window.text);
}

#[test]
fn the_button_and_escape_end_a_sending() {
    let why = "送信をやめました";
    ends_the_sending(|window| window.press("送信をやめる"), why);
    ends_the_sending(|window| window.send(key(Key::Escape)), why);
    ends_the_sending(
        |window| {
            window.send(with_command('l'));
            window.send(key(Key::Escape));
        },
        why,
    );
    ends_the_sending(
        |window| {
            window.size = Size::new(800.0, 860.0);
            window.until(|window| window.screen.layout == Some(Layout::Only(Pane::Page)));
            window.press_on(window.screen.pane_switch, Key::ArrowRight);
            assert!(window.screen.tree.is_hidden(window.screen.page_pane));
            assert!(window.says("large.bin ほか 1 件を studio へ送っています"));
            window.send(key(Key::Escape));
            assert!(window.screen.state.carried.is_none());
            window.size = WINDOW;
        },
        why,
    );
}

#[test]
fn what_leaves_the_page_ends_a_sending() {
    let why = "ページを離れました";
    ends_the_sending(
        |window| {
            window.send(with_command('l'));
            window.send(Event::Text("localhost:4000".into()));
            window.send(key(Key::Enter));
            let is_open = |request: &Request| matches!(request, Request::Open { .. });
            window.until(|window| window.session.was_asked(is_open));
        },
        why,
    );
    ends_the_sending(|window| window.send(with_command('r')), why);
    ends_the_sending(
        |window| {
            asks(window, Request::TabSelect { tab: 9 });
            window.session.change(|view| (view.tab, view.turn) = (9, 1));
            window.until(|window| window.screen.state.view.as_ref().unwrap().tab == 9);
        },
        why,
    );
}

#[test]
fn a_page_that_was_left_by_someone_else_ends_a_sending() {
    let why = "ページが変わりました";
    ends_the_sending(
        |window| {
            window.session.change(|view| {
                let now = view.now.get_or_insert_default();
                now.documents += 1;
            });
        },
        why,
    );
    ends_the_sending(
        |window| {
            window.session.change(|view| (view.tab, view.turn) = (9, 1));
        },
        why,
    );
}

#[test]
fn stopping_the_page_to_annotate_it_ends_a_sending() {
    let host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let file = window.file("a.png");
    host.desk.hold();
    window.drop_on_the_page(vec![file]);
    window.press("注釈");
    assert!(window.says("ページが変わりました。a.png はページに渡していません"));
    host.desk.let_go();
    window.until(|window| {
        window
            .session
            .was_asked(|request| *request == Request::Freeze)
    });
    window.until(|_| *host.desk.connections.lock().unwrap() == 0);
    window.screen.woken(&mut window.text);
    assert!(window.given().is_empty());
}

#[test]
fn a_lost_connection_ends_a_sending() {
    ends_the_sending(
        |window| {
            let attached = window.session.state().watchers.len();
            window.cut();
            window.until(|window| {
                window.session.state().watchers.len() > attached
                    && window.screen.state.view.is_some()
            });
        },
        "接続が切れました",
    );
}

#[test]
fn a_change_of_what_lies_under_a_dropped_file_ends_its_sending() {
    let why = "ページが変わりました";
    let viewport = Viewport::MOBILE;
    ends_the_sending(
        |window| asks(window, Request::SetViewport { viewport }),
        why,
    );
    let (width, height) = (Some(390), None);
    ends_the_sending(
        |window| asks(window, Request::Resize { width, height }),
        why,
    );
    ends_the_sending(
        |window| {
            window.session.change(|view| view.load = Load::Loading);
            window.until(|window| window.button("中止").is_some());
            window.press("中止");
        },
        why,
    );
    let changes: [fn(&mut SessionView); 3] = [
        |view| view.appearance.colors = Colors::Dark,
        |view| {
            view.trial = Some(Trial {
                annotation: 1,
                option: 1,
                values: Vec::new(),
            });
        },
        |view| {
            view.steps = Some(StepsGlance {
                revision: 0,
                replaying: Some(Replayed { done: 1, of: 2 }),
            });
        },
    ];
    for change in changes {
        ends_the_sending(|window| window.session.change(change), why);
    }
}

#[test]
fn a_stored_file_waits_for_the_answer_to_a_resize() {
    for is_done in [true, false] {
        let host = FakeHost::connected();
        let mut window = Far::reaching(&host, Feedback::default());
        let file = window.file("a.png");
        host.desk.hold();
        window.drop_on_the_page(vec![file]);
        window.session.state().keeps_resizes_waiting = true;
        let viewport = Viewport::MOBILE;
        asks(&mut window, Request::SetViewport { viewport });
        window.until(|window| !window.session.state().waiting_resizes.is_empty());
        host.desk.let_go();
        window.until(|_| {
            let is_stored = host.desk.stored.lock().unwrap().len() == 1;
            is_stored && *host.desk.connections.lock().unwrap() == 0
        });
        window.screen.woken(&mut window.text);
        assert!(window.says("a.png を studio へ送っています"));
        assert!(window.dropped().is_empty());
        window.session.answer_the_resize(is_done);
        window.until(|window| window.screen.state.carried.is_none());
        if is_done {
            assert!(window.says("ページが変わりました。a.png はページに渡していません"));
            window.shows(40);
            window.press_the_page();
            window.until(|window| window.session.inputs().len() >= 2);
            assert!(window.dropped().is_empty());
        } else {
            window.until(|window| !window.dropped().is_empty());
        }
    }
}

#[test]
fn the_rest_of_the_window_works_while_a_file_is_on_its_way() {
    let host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let tab = |id: u64| TabView {
        id,
        opener: None,
        is_active: id == 0,
        is_frozen: false,
        is_down: false,
        url: String::new(),
        title: String::new(),
        load: Load::Loaded,
        viewport: Viewport::DESKTOP,
        connection: Default::default(),
        appearance: Default::default(),
    };
    window
        .session
        .change(|view| view.tabs = vec![tab(0), tab(9)]);
    window.until(|window| window.screen.state.view.as_ref().unwrap().tabs.len() == 2);
    let file = window.file("a.png");
    host.desk.hold();
    window.drop_on_the_page(vec![file]);
    window.screen.show_tab(FEEDBACK_TAB);
    window.send(with_command('1'));
    let is_chosen_again = |request: &Request| *request == Request::TabSelect { tab: 0 };
    window.until(|window| window.session.was_asked(is_chosen_again));
    let viewport = Viewport::DESKTOP;
    let (width, height) = (None, None);
    for request in [
        Request::SetViewport { viewport },
        Request::Resize { width, height },
        Request::TabClose { tab: 9 },
    ] {
        asks(&mut window, request.clone());
        window.until(|window| window.session.was_asked(|asked| *asked == request));
    }
    window.until(|window| !window.screen.pending.has(Waiting::Resize));
    assert!(window.says("a.png を studio へ送っています"));
    host.desk.let_go();
    window.until(|window| !window.dropped().is_empty());
}

#[test]
fn a_chosen_file_outlives_a_resize_and_a_stop() {
    let host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let file = window.file("a.png");
    host.desk.hold();
    window.choose_for_the_page(7, file);
    let step = HistoryStep::Stop;
    let (width, height) = (Some(390), None);
    for request in [Request::Resize { width, height }, Request::History { step }] {
        asks(&mut window, request.clone());
        window.until(|window| window.session.was_asked(|asked| *asked == request));
    }
    window.until(|window| window.screen.state.view.as_ref().unwrap().live == 2);
    assert!(window.says("a.png を studio へ送っています"));
    host.desk.let_go();
    window.until(|window| !window.given().is_empty());
    let upload = Request::Upload {
        to: UploadTo::Chooser(7),
        files: vec!["/stored/1/a.png".into()],
    };
    assert_eq!(window.given(), [upload]);
}

#[test]
fn the_page_takes_input_again_when_a_file_is_not_stored() {
    let mut host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let file = window.file("a.png");
    host.goes_away();
    window.drop_on_the_page(vec![file]);
    window.until(|window| window.says(AWAY));
    window.press_the_page();
    window.until(|window| window.session.inputs().len() == 2);
    assert!(window.dropped().is_empty());
}

#[test]
fn a_chooser_is_dismissed_when_its_file_is_refused_or_its_sending_ends() {
    let host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let file = window.file("a.png");
    host.desk.hold();
    for (id, before, end) in [
        (7, None, Some("送信をやめる")),
        (8, Some(window.file("b.png")), None),
    ] {
        window.session.change(|view| {
            view.file_chooser = Some(FileChooser {
                id,
                multiple: false,
                is_for_the_window: true,
            });
        });
        window.until(|window| window.screen.chooser_to_show.is_some());
        assert_eq!(window.screen.take_file_dialogs().len(), 1);
        if let Some(before) = before {
            window.drop_on_the_page(vec![before]);
        }
        let chosen = FileDialogResult::Opened(vec![file.clone()]);
        window.screen.file_dialog_finished(chosen, &mut window.text);
        window.screen.prepare(WINDOW, &mut window.text);
        if let Some(end) = end {
            window.press(end);
        }
        let dismissal = Request::DismissChooser { id };
        window.until(|window| window.given().last() == Some(&dismissal));
    }
    assert!(window.says("b.png を studio へ送っています"));
    host.desk.let_go();
    window.until(|window| !window.dropped().is_empty());
    assert_eq!(window.given().len(), 3);
}

#[test]
fn chosen_files_go_to_the_chooser_by_the_paths_of_the_host() {
    let mut host = FakeHost::connected();
    let mut window = Far::reaching(&host, Feedback::default());
    let file = window.file("a.png");
    window.choose_for_the_page(7, file.clone());
    window.until(|window| !window.given().is_empty());
    let upload = Request::Upload {
        to: UploadTo::Chooser(7),
        files: vec!["/stored/1/a.png".into()],
    };
    assert_eq!(window.given(), [upload.clone()]);

    host.goes_away();
    window.choose_for_the_page(8, file);
    window.until(|window| window.given().len() == 2);
    let dismissal = Request::DismissChooser { id: 8 };
    assert_eq!(window.given(), [upload, dismissal]);
    assert!(window.screen.notice.contains(AWAY));
}

#[test]
fn a_prompt_goes_to_a_pane_of_the_host_that_works_in_the_same_directory() {
    let mut feedback = told_by_the_agent("/shots/3.png".into());
    feedback.annotations[0].review = Review::default();
    let mut host = FakeHost::connected();
    let cwds = ["/repository", "/repo/src", "/repo"];
    let panels = (1..).zip(cwds).map(|(id, cwd)| panel(id, cwd));
    *host.desk.panels.lock().unwrap() = panels.collect();
    host.desk.has_worktrees(["/repo"]);
    let mut window = Far::reaching(&host, feedback);
    window.screen.show_tab(FEEDBACK_TAB);
    window.until(|window| window.screen.state.prompt.is_some());
    assert!(window.says("コピーしたプロンプトにある画像のパスは、studio のものです"));
    window.press_from_the_keyboard("コピー");
    let copied = window.screen.tree.clipboard().read_text();
    assert_eq!(copied.as_deref(), Some(PROMPT));

    window.press_from_the_keyboard("ペインを選ぶ");
    window.until(|window| window.says("claude #1"));
    for title in ["claude #2", "claude #3"] {
        assert!(window.row_says(title, "この worktree"), "{title}");
    }
    assert!(window.row_says("claude #1", "/repository"));
    let row = window.row_of("claude #2").unwrap();
    window.press_space_on(row);

    host.goes_away();
    window.press_from_the_keyboard("送信");
    window.until(|window| window.says(AWAY));
    assert!(host.desk.typed.lock().unwrap().is_empty());
    host.connects_anew();
    window.press_from_the_keyboard("送信");
    window.until(|window| window.says("送信しました"));
    let typed = host.desk.typed.lock().unwrap().clone();
    assert_eq!(typed, [(2, PROMPT.to_owned()), (2, "\r".to_owned())]);
}

fn panes_of_this_worktree<const N: usize>(host: &FakeHost, cwds: [&str; N]) -> [bool; N] {
    let panels = (1..).zip(cwds).map(|(id, cwd)| panel(id, cwd));
    *host.desk.panels.lock().unwrap() = panels.collect();
    let mut feedback = told_by_the_agent("/shots/3.png".into());
    feedback.annotations[0].review = Review::default();
    let mut window = Far::reaching(host, feedback);
    window.screen.show_tab(FEEDBACK_TAB);
    window.until(|window| window.screen.state.prompt.is_some());
    window.press_from_the_keyboard("ペインを選ぶ");
    window.until(|window| window.says("claude #1"));
    let mut id = 0;
    cwds.map(|cwd| {
        id += 1;
        let title = format!("claude #{id}");
        let is_here = window.row_says(&title, "この worktree");
        assert_ne!(is_here, window.row_says(&title, cwd), "{cwd}");
        is_here
    })
}

#[test]
fn a_pane_in_a_worktree_inside_this_one_is_of_another() {
    let host = FakeHost::connected();
    let cwds = ["/repo/vendor/lib", "/repo/vendor/lib/src", "/repo/src"];
    assert_eq!(panes_of_this_worktree(&host, cwds), [false, false, false]);
    host.desk.has_worktrees(["/repo", "/repo/vendor/lib"]);
    assert_eq!(panes_of_this_worktree(&host, cwds), [false, false, true]);
}

#[test]
fn a_pane_behind_a_link_is_of_the_worktree_that_the_link_leads_to() {
    let host = FakeHost::connected();
    host.desk.has_worktrees(["/repo", "/repo/sub", "/lib"]);
    let links = [("/repo/shared", "/lib/src"), ("/link", "/repo/src")];
    let links = links.map(|(link, real)| (link.to_owned(), real.to_owned()));
    host.desk.links.lock().unwrap().extend(links);
    let cwds = ["/repo/src", "/repo/sub/src", "/repo/shared", "/link"];
    assert_eq!(
        panes_of_this_worktree(&host, cwds),
        [true, false, false, true]
    );
}

#[test]
fn no_pane_of_a_host_that_tells_no_real_path_is_of_this_worktree() {
    let host = FakeHost::connected();
    host.desk.has_worktrees(["/repo"]);
    *host.desk.tells_no_real_path.lock().unwrap() = true;
    assert_eq!(
        panes_of_this_worktree(&host, ["/repo", "/repo/src"]),
        [false, false]
    );
}

#[test]
fn a_browser_is_named_by_a_path_that_the_host_has() {
    let mut host = FakeHost::connected();
    *host.desk.panels.lock().unwrap() = vec![panel(1, "/repo")];
    let mut files = host.desk.files.lock().unwrap();
    files.insert("/Applications/Chrome".into(), Vec::new());
    drop(files);
    let mut window = Far::reaching(&host, Feedback::default());
    window.session.change(|view| {
        view.phase = Phase::NoBrowser {
            searched: vec!["/Applications".into()],
        };
    });
    window.until(|window| window.says("場所は studio のパスで入力します"));
    let page = window.screen.page_pane;
    let field = window.shown(|tree, id| {
        tree.get::<TextField>(id).is_some() && tree.ancestors(id).any(|above| above == page)
    });
    window.screen.tree.set_focus(field);
    window.send(Event::Text("/Applications/Chro".into()));
    window.press_from_the_keyboard("再試行");
    window.until(|window| window.says("studio に見つかりません: /Applications/Chro"));
    window.screen.tree.set_focus(field);
    window.send(Event::Text("me".into()));
    host.goes_away();
    window.press_from_the_keyboard("再試行");
    window.until(|window| window.says(AWAY));
    assert!(window.given().is_empty());

    host.connects_anew();
    window.press_from_the_keyboard("再試行");
    window.until(|window| !window.given().is_empty());
    let browser = Some("/Applications/Chrome".into());
    assert_eq!(window.given(), [Request::Restart { browser }.at(1)]);
}
