use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::devtools::{
    ABORTED, BODY_IS_GONE, BODY_IS_ON_ITS_WAY, BodyPlace, path_in, short, shown_body,
    shown_exception, shown_title, shown_url, text_of,
};
use super::host::State;
use super::inspect::{
    self, Aim, Command, DROP_OBJECTS, HAS_TAKEN_FILES, Held, Inquiry, Landing, Looked, OpenInput,
    Point, SELECTED_TEXT, Screen, Scrolled, SessionsOfFrames, Surroundings, Taken, Turn,
    keeping_cause,
};
use super::steps::Hands;
use super::trial::{Task, Trials};
use super::{Answer, Origin};
use crate::browser::{BLANK, CallId, Cdp, CdpEvent, CdpSignal, Order, is_blank};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{
    MAX_BLOB, MAX_EVALUATION_BYTES, MAX_FRAME_SIDE, MAX_IMAGE_SIDE, MAX_NAME_CHARS,
};
use crate::model::{
    Appearance, Colors, Connection, FileChooser, FrozenFrame, Hit, ImageFormat, Level, Load, Mark,
    Motion, NetworkEntry, Outline, ResponseBody, Sight, Sought, Target, Viewport,
};
use crate::proposal::{Choice, Comparison};
use crate::review::{After, Speaker, Step as ReviewStep};
use crate::wire::{
    Button, HistoryStep, InputEvent, Mods, Reply, Request, Shot, UploadTo, replaced_by_another_open,
};
use crate::{policy, redact};

pub(super) type Answers = mpsc::Sender<Result<Answer>>;

const TIME_TO_PREPARE: Duration = Duration::from_secs(10);
const PAGE_LOOK_INTERVAL: Duration = Duration::from_millis(50);
const JPEG_QUALITY: u32 = 80;
const MAX_CLICKS: u32 = 3;
const MAX_JOBS: usize = 256;
const MAX_LOADERS: usize = 4096;
const OVERTAKEN: &str =
    "先に開いた別のページに置き換わったため、このアドレスを表示できませんでした";
const STARTS_TAKE_AT_MOST: Duration = Duration::from_millis(100);
const CLOSE_AGAIN_AFTER: Duration = Duration::from_millis(50);
const CAST_AGAIN_AFTER: Duration = Duration::from_millis(100);
const CAPTURE_AGAIN_AFTER: Duration = Duration::from_millis(50);
const CHOOSER_OBJECTS: &str = "noa-file-chooser";
const DRAG_COPY_LINK_OR_MOVE: u32 = 1 | 2 | 16;
const SELECT_MENUS: &str = include_str!("select.js");
const SELECT_WORLD: &str = "noa-select-menus";
const STEP_BINDING: &str = "noaStep";

#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    pub answer: Duration,
    pub freeze: Duration,
    pub frame: Duration,
    pub commit: Duration,
    pub picture: Duration,
    pub title: Duration,
}

impl Limits {
    pub const OF_A_SESSION: Self = Self {
        answer: Duration::from_secs(10),
        freeze: Duration::from_secs(10),
        frame: Duration::from_secs(2),
        commit: Duration::from_secs(5),
        picture: Duration::from_secs(10),
        title: Duration::from_secs(1),
    };
    #[cfg(test)]
    const WITHOUT_ASKING_FOR_THE_TITLE_AGAIN: Self = Self {
        title: Duration::MAX,
        ..Self::OF_A_SESSION
    };
}

#[cfg(test)]
impl Default for Limits {
    fn default() -> Self {
        Self::WITHOUT_ASKING_FOR_THE_TITLE_AGAIN
    }
}

pub(super) fn reply(answer: Answers, result: Result<Answer>) {
    let _ = answer.send(result);
}

fn refuse(state: &mut State, answer: Option<Answers>, error: Error) {
    match answer {
        Some(answer) => reply(answer, Err(error)),
        None => state.recorder.note(Level::Error, &error.message),
    }
}

pub(super) fn plain(reply: Reply) -> Answer {
    Answer {
        reply,
        blob: Vec::new(),
    }
}

fn unavailable(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::Unavailable, message)
}

pub(super) fn held_for_annotating() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "注釈のためにページを固定しています。注釈モードを終えてからもう一度実行してください",
    )
}

pub(super) fn held_with_a_relative() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "このタブとつながっているページが注釈のために固定されていて、このページも止まっています。注釈モードを終えてからもう一度実行してください",
    )
}

fn is_input_of(stretch: u64, request: &Request) -> bool {
    matches!(request, Request::Input { live, .. } if *live == stretch)
}

fn ends_the_stretch_when_refused(stretch: u64, request: &Request) -> bool {
    let stops = matches!(
        request,
        Request::History {
            step: HistoryStep::Stop
        }
    );
    stops || is_input_of(stretch, request)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cast {
    Off,
    Starting,
    Running,
    Stopping,
    Refused { again: Instant },
}

impl Cast {
    fn refused() -> Self {
        Cast::Refused {
            again: Instant::now() + CAST_AGAIN_AFTER,
        }
    }

    fn is_on(self) -> bool {
        matches!(self, Cast::Starting | Cast::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WhenLate {
    NotStarted,
    Unknown,
    Timeout,
    ShowSession,
}

pub(super) struct Place;

pub(super) struct Abandoned {
    pub begun: Error,
    pub other: Error,
}

impl From<Error> for Abandoned {
    fn from(error: Error) -> Self {
        Self {
            begun: error.clone(),
            other: error,
        }
    }
}

pub(super) struct Job {
    pub(super) answer: Option<Answers>,
    window: Option<u64>,
    outcome: Reply,
    confirm_to_accept: Option<String>,
    has_pressed: bool,
    changes_page: bool,
    may_move_focus: bool,
    unanswered: usize,
    until: Instant,
    when_late: WhenLate,
}

pub(super) enum Then {
    Nothing,
    Guarded(String),
    PopupGuarded(String),
    PopupClosed(String),
    PopupRan(String),
    Released {
        parent: Option<String>,
        session: String,
    },
    ShowHistory(Option<u64>),
    Navigated(u64),
    Walk(HistoryStep),
    Evaluated,
    SelectionRead {
        copying: InputEvent,
        live: u64,
        elsewhere: Vec<String>,
    },
    GoesOnAfter(u64),
    HearsOfLeaving,
    Click {
        node: i64,
        spot: Option<Point>,
        button: Button,
        count: u32,
    },
    ClickAt {
        point: Point,
        button: Button,
        count: u32,
    },
    Insert {
        text: String,
        submit: bool,
        clear: bool,
    },
    Submit,
    Ask,
    Try,
    Uploaded {
        chooser: Option<u64>,
    },
    UploadPlace(Giving),
    DropPlace,
    Dropped {
        landed_in: String,
        taker: Option<Taker>,
    },
    Taken(Taker),
    BoxSeen {
        look: u64,
        node: i64,
    },
    Width,
    CaptureAll,
    Captured {
        full_page: bool,
    },
    FindingScrolledTo(Box<Finding>),
    FindingCaptured {
        finding: Box<Finding>,
        scroll: Option<(f64, f64)>,
    },
    Stopped {
        begun: u64,
        child: Option<String>,
    },
    Hold(u64),
    LetGo,
    Look,
    Search,
    Resized(Viewport),
    Connected(Connection),
    Appeared(Appearance),
    BodyRead(Box<BodyRead>),
    CastStarted(u64),
    CastStopped,
}

pub(super) struct BodyRead {
    entry: NetworkEntry,
    place: BodyPlace,
    /// Whether this is what has arrived of a body that its page has not read to the end.
    is_so_far: bool,
}

struct Step {
    job: Option<u64>,
    then: Then,
}

struct Sent {
    session: Option<String>,
    step: Step,
}

struct AwaitedPicture {
    due: Instant,
    silent_since: Instant,
    refused_start: Option<Error>,
    refused_stop: Option<Error>,
}

impl AwaitedPicture {
    fn from(now: Instant, limit: Duration) -> Self {
        Self {
            due: now + limit,
            silent_since: now,
            refused_start: None,
            refused_stop: None,
        }
    }

    fn forget_the_refusals(&mut self) {
        (self.refused_start, self.refused_stop) = (None, None);
    }

    fn reason(&self) -> String {
        match self.refused_stop.as_ref().or(self.refused_start.as_ref()) {
            Some(error) => {
                let failed = "ページの画像を受け取れませんでした";
                keeping_cause(error.clone(), ErrorCode::Unavailable, failed).message
            }
            None => "ページが応答しないため、画像を受け取れませんでした".to_owned(),
        }
    }
}

struct Freezing {
    answer: Answers,
    until: Instant,
    job: u64,
    has_begun: bool,
    is_taking: bool,
}

pub(super) enum Purpose {
    Description,
    Annotation {
        frame: u64,
        comment: String,
    },
    Note {
        text: String,
        selector: String,
    },
    /// `trials` tells whether a proposal was on the page while the picture was taken.
    Raise {
        comment: String,
        trials: u64,
    },
}

pub(super) struct Finding {
    pub id: u64,
    pub text: String,
    pub frame: FrozenFrame,
    pub comparison: Option<Comparison>,
}

pub(super) struct Giving {
    session: String,
    node: Value,
    chooser: Option<u64>,
    files: Vec<PathBuf>,
}

pub(super) struct Taker {
    chooser: u64,
    session: String,
    names: Vec<String>,
    watch: Value,
}

struct Dropping {
    job: u64,
    live: u64,
    event: InputEvent,
    changed_frames: HashSet<String>,
    watches: Option<(String, i64)>,
    inquiry: Inquiry<Landing>,
}

enum Act {
    Press(u32),
    Release(u32),
    Other,
}

struct ChooserInput {
    gesture: u64,
    frame: String,
    session: String,
    node: i64,
}

enum Search {
    Node(Inquiry<i64>, NodeFor),
    Aim(Inquiry<Aim>, Button, u32),
}

enum NodeFor {
    Click {
        spot: Option<Point>,
        button: Button,
        count: u32,
    },
    Typing {
        text: String,
        submit: bool,
        clear: bool,
    },
    Upload {
        files: Vec<PathBuf>,
    },
}

enum Asking {
    Sight(Inquiry<Sight>),
    Outline(Inquiry<Outline>),
    Field {
        course: Inquiry<bool>,
        text: String,
        submit: bool,
    },
}

struct Searching {
    job: u64,
    search: Search,
}

struct Look {
    job: u64,
    target: Target,
    purpose: Purpose,
}

struct Looking {
    job: u64,
    inquiry: Inquiry<Looked>,
    purpose: Purpose,
}

struct Hold {
    begun: u64,
    number: u64,
    children: Vec<String>,
    not_stopped: HashSet<String>,
    held: Held,
    course: Inquiry<Taken>,
    awaited_child: Option<(String, Instant)>,
}

struct InPicture {
    scrolled: Scrolled,
    sessions: SessionsOfFrames,
}

struct Child {
    parent: Option<String>,
    target: String,
    progress: Progress,
}

#[derive(PartialEq, Eq)]
enum Progress {
    Guarding { unconfirmed: usize, until: Instant },
    Guarded,
    Running,
}

struct Withheld {
    session: Option<String>,
    request: Value,
}

struct Arriving {
    session: Option<String>,
    loader: Option<String>,
    until: Instant,
}

struct Leaving {
    since: Instant,
    is_asked: bool,
}

#[derive(Default)]
struct HistoryView {
    asked: bool,
    asked_at: Option<Instant>,
    stale: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    Shown,
    Failed,
}

#[derive(Default)]
struct Awaited {
    loader: Option<String>,
    ending: Option<Ending>,
    committed: VecDeque<String>,
    newest: Option<Value>,
}

enum Arrival {
    Page(Value),
    Overtaken,
}

struct Navigation {
    request: u64,
    unanswered: BTreeMap<u64, String>,
    replaced: HashSet<String>,
    given_up: VecDeque<String>,
    awaited: Option<Awaited>,
    loading: u64,
    is_loaded: bool,
    has_document_loaded: bool,
}

fn loader_in(commit: &Value) -> &str {
    text_of(&commit["frame"], "loaderId")
}

fn keep_newest(loaders: &mut VecDeque<String>, loader: &str) {
    if loaders.len() == MAX_LOADERS {
        loaders.pop_front();
    }
    loaders.push_back(loader.to_owned());
}

fn is_restored(commit: &Value) -> bool {
    commit["type"] == "BackForwardCacheRestore"
}

impl Navigation {
    fn of_a_loaded_page() -> Self {
        Self {
            request: 0,
            unanswered: BTreeMap::new(),
            replaced: HashSet::new(),
            given_up: VecDeque::new(),
            awaited: None,
            loading: 0,
            is_loaded: true,
            has_document_loaded: true,
        }
    }

    fn can_tell_one_more_apart(&self) -> bool {
        self.replaced.len() + self.unanswered.len() < MAX_LOADERS
    }

    fn ask(&mut self, url: &str) -> u64 {
        self.request += 1;
        self.unanswered.insert(self.request, url.to_owned());
        let mut before = self.awaited.take().unwrap_or_default();
        self.replaced.extend(before.loader.take());
        self.awaited = Some(Awaited {
            ending: None,
            ..before
        });
        self.request
    }

    fn is_unanswered(&self) -> bool {
        self.awaited
            .as_ref()
            .is_some_and(|awaited| awaited.loader.is_none() && awaited.ending.is_none())
    }

    fn is_shown(&self) -> bool {
        self.awaited.is_none()
    }

    fn has_failed(&self) -> bool {
        self.awaited
            .as_ref()
            .is_some_and(|awaited| awaited.ending == Some(Ending::Failed))
    }

    fn on_start(&mut self) {
        self.loading += 1;
        self.is_loaded = false;
    }

    fn on_commit(&mut self, commit: Value, is_refused: bool) -> Option<Arrival> {
        self.on_start();
        self.is_loaded = is_restored(&commit);
        self.has_document_loaded = self.is_loaded;
        let awaited = self.awaited.get_or_insert_with(|| Awaited {
            ending: Some(Ending::Shown),
            ..Default::default()
        });
        keep_newest(&mut awaited.committed, loader_in(&commit));
        if is_refused {
            awaited.newest = None;
            return Some(Arrival::Page(commit));
        }
        awaited.newest = Some(commit);
        self.arrived()
    }

    fn same_address_under_way(&self) -> Option<u64> {
        let url = self.unanswered.get(&self.request)?;
        let (&older, under_way) = self.unanswered.range(..self.request).next_back()?;
        (under_way == url).then_some(older)
    }

    fn on_answer(
        &mut self,
        request: u64,
        loader: Option<&str>,
        is_given_up: bool,
    ) -> Option<Arrival> {
        self.unanswered.remove(&request);
        match (loader, &mut self.awaited) {
            (Some(loader), _) if is_given_up => keep_newest(&mut self.given_up, loader),
            (Some(loader), _) if request != self.request => {
                self.replaced.insert(loader.to_owned());
            }
            (Some(loader), Some(awaited)) => awaited.loader = Some(loader.to_owned()),
            _ => {}
        }
        self.arrived()
    }

    fn arrived(&mut self) -> Option<Arrival> {
        let is_older = |loader: &str| {
            self.replaced.contains(loader) || self.given_up.iter().any(|known| known == loader)
        };
        let awaited = self.awaited.as_mut()?;
        let commit = awaited.newest.as_ref()?;
        let newest = loader_in(commit);
        let own = awaited.loader.as_ref();
        if awaited.ending.is_none() && !own.is_some_and(|own| awaited.committed.contains(own)) {
            return None;
        }
        let has_failed = awaited.ending == Some(Ending::Failed);
        let is_own = own.is_some_and(|own| own == newest);
        if !is_own && !is_restored(commit) && is_older(newest) {
            if has_failed {
                return None;
            }
            awaited.ending = Some(Ending::Failed);
            awaited.newest = None;
            return Some(Arrival::Overtaken);
        }
        let is_of_the_page = is_restored(commit) || self.unanswered.is_empty();
        let is_ignored = has_failed && is_blank(&committed_url(commit));
        if !is_own && (is_ignored || !is_of_the_page) {
            return None;
        }
        self.stop_waiting().map(Arrival::Page)
    }

    fn stop_waiting(&mut self) -> Option<Value> {
        self.awaited.take()?.newest
    }

    fn on_failure(&mut self) {
        if let Some(awaited) = &mut self.awaited {
            awaited.ending = Some(Ending::Failed);
            awaited.newest = None;
        }
    }

    fn on_address(&mut self, url: &str) -> bool {
        let has_failed = self.has_failed();
        let Some(awaited) = &mut self.awaited else {
            return true;
        };
        if has_failed && self.unanswered.is_empty() && self.has_document_loaded {
            self.awaited = None;
            return true;
        }
        if let Some(commit) = &mut awaited.newest {
            commit["frame"]["url"] = json!(url);
            commit["frame"]["urlFragment"] = Value::Null;
        }
        false
    }

    fn on_load(&mut self) {
        self.is_loaded = true;
        self.has_document_loaded = true;
    }

    fn loaded(&self) -> Option<u64> {
        (self.is_loaded && self.is_shown()).then_some(self.loading)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Run {
    WithTheEnd,
    Due,
    Asked,
    Over,
}

struct ClosingPopup {
    target: String,
    unconfirmed: usize,
    run: Run,
    until: Instant,
    close_at: Option<Instant>,
    is_closed: bool,
}

pub(super) struct Page {
    cdp: Box<dyn Cdp>,
    limits: Limits,
    pub(super) session: String,
    target: String,
    pub(super) main_frame: String,
    children: HashMap<String, Child>,
    steps: HashMap<CallId, Sent>,
    unsent: Vec<(Step, Error)>,
    pub(super) jobs: HashMap<u64, Job>,
    waiting: VecDeque<(u64, Request)>,
    typing: Option<u64>,
    acts_for_window: Option<u64>,
    presses: u32,
    gesture: u64,
    chooser_input: Option<ChooserInput>,
    dropping: Option<Dropping>,
    last_number: u64,
    looks: VecDeque<Look>,
    looking: Option<Looking>,
    searching: Option<Searching>,
    asking: HashMap<u64, Asking>,
    pub(super) trials: Trials,
    in_picture: Option<InPicture>,
    navigation: Navigation,
    leaving: Option<Leaving>,
    left_for_blank: bool,
    refused_page: Option<String>,
    main_request: Option<String>,
    documents_under_way: VecDeque<String>,
    refusal: Option<String>,
    failure: Option<String>,
    popup_url: Option<String>,
    other_pages: HashSet<String>,
    closing_popups: HashMap<String, ClosingPopup>,
    held_buttons: Vec<(Button, Point)>,
    releases_due: Vec<InputEvent>,
    title_seen: String,
    history: HistoryView,
    freezing: Option<Freezing>,
    hold: Option<Hold>,
    withheld: Vec<Withheld>,
    arriving: HashMap<String, Arriving>,
    cast: Cast,
    cast_bounds: (u32, u32),
    newest_cast: u64,
    awaited_picture: Option<AwaitedPicture>,
    clicked: Vec<Point>,
    missed_captures: Vec<MissedCapture>,
    hands: Hands,
    unanswered_resizes: BTreeMap<u64, Viewport>,
    newest_taken_resize: (u64, Viewport),
    /// What was asked for last: a frame that comes gets it too.
    connection: Connection,
    appearance: Appearance,
}

/// A screenshot that was asked of the browser between two documents. Its job
/// still counts it as unanswered, so that it lasts until it is taken or late.
struct MissedCapture {
    job: u64,
    full_page: bool,
    again: Instant,
}

/// What the browser answers while one document has left the tab and the next
/// has not taken its place. It can come before the news of the next document.
fn is_between_two_documents(error: &Error) -> bool {
    error.message.ends_with("Not attached to an active page")
}

fn guards() -> [(&'static str, Value); 2] {
    [
        (
            "Fetch.enable",
            json!({"patterns": [
                {"urlPattern": "file://*"},
                {"urlPattern": "*", "resourceType": "Document", "requestStage": "Response"},
            ]}),
        ),
        ("Target.setAutoAttach", auto_attach()),
    ]
}

fn auto_attach() -> Value {
    json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true})
}

fn events() -> [(&'static str, Value); 10] {
    [
        ("Page.enable", json!({})),
        (
            "Runtime.addBinding",
            json!({"name": STEP_BINDING, "executionContextName": SELECT_WORLD}),
        ),
        (
            "Page.addScriptToEvaluateOnNewDocument",
            json!({
                "source": format!("{}\n{SELECT_MENUS}", inspect::STEPS),
                "worldName": SELECT_WORLD,
                "runImmediately": true,
            }),
        ),
        ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
        (
            "Page.setInterceptFileChooserDialog",
            json!({"enabled": true}),
        ),
        ("Runtime.enable", json!({})),
        ("Network.enable", json!({})),
        ("DOM.enable", json!({})),
        ("CSS.enable", json!({})),
        ("Log.enable", json!({})),
    ]
}

fn metrics_of(viewport: Viewport) -> Value {
    json!({
        "width": viewport.width,
        "height": viewport.height,
        "deviceScaleFactor": Viewport::SCALE,
        "mobile": viewport.mobile,
    })
}

pub(super) struct Unprepared {
    pub cdp: Box<dyn Cdp>,
    pub error: Error,
}

struct Prepared {
    session: String,
    target: String,
}

/// What Chrome answers once the page of a request is left.
const KNOW_NO_BODY: [&str; 2] = [
    "No resource with given identifier",
    "Request with the provided ID does not exist",
];
const IMITATES: &str = "Network.emulateNetworkConditions";

/// The figures of the presets in Chrome's DevTools: in ms, and in bytes a second.
/// https://chromium.googlesource.com/devtools/devtools-frontend/+/main/front_end/core/sdk/NetworkManager.ts
fn conditions_of(connection: Connection) -> Value {
    let (latency, download, upload) = match connection {
        Connection::Online | Connection::Offline => (0.0, -1.0, -1.0),
        Connection::Slow4g => (562.5, 180_000.0, 84_375.0),
        Connection::Slow3g => (2_000.0, 50_000.0, 50_000.0),
    };
    json!({
        "offline": connection == Connection::Offline,
        "latency": latency,
        "downloadThroughput": download,
        "uploadThroughput": upload,
    })
}

const PRETENDS: &str = "Emulation.setEmulatedMedia";

/// Names every feature each time: the browser forgets those that a later call leaves
/// out. An empty value gives a feature back to it.
fn features_of(appearance: Appearance) -> Value {
    let colors = match appearance.colors {
        Colors::Auto => "",
        Colors::Light => "light",
        Colors::Dark => "dark",
    };
    let motion = match appearance.motion {
        Motion::Auto => "",
        Motion::Full => "no-preference",
        Motion::Reduced => "reduce",
    };
    json!({"features": [
        {"name": "prefers-color-scheme", "value": colors},
        {"name": "prefers-reduced-motion", "value": motion},
    ]})
}

fn prepare(
    cdp: &mut dyn Cdp,
    viewport: Viewport,
    connection: Connection,
    appearance: Appearance,
) -> Result<Prepared> {
    let until = Instant::now() + TIME_TO_PREPARE;
    let mut call = |session: Option<&str>, method: &str, params: Value| {
        let left = until.saturating_duration_since(Instant::now());
        cdp.call(session, method, params, left)
    };
    let target = loop {
        let targets = call(None, "Target.getTargets", json!({}))?;
        let page = targets["targetInfos"]
            .as_array()
            .and_then(|all| all.iter().find(|target| target["type"] == "page"))
            .map(|page| text_of(page, "targetId").to_owned());
        match page {
            Some(target) => break target,
            None if Instant::now() < until => std::thread::sleep(PAGE_LOOK_INTERVAL),
            None => {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    "ブラウザがページを開きませんでした",
                ));
            }
        }
    };
    let attached = call(
        None,
        "Target.attachToTarget",
        json!({"targetId": target, "flatten": true}),
    )?;
    let session = attached["sessionId"]
        .as_str()
        .ok_or_else(|| unavailable("ブラウザのページに接続できません"))?
        .to_owned();
    call(
        None,
        "Browser.setDownloadBehavior",
        json!({"behavior": "deny", "eventsEnabled": true}),
    )?;
    for (method, params) in guards() {
        call(Some(&session), method, params)?;
    }
    call(None, "Target.setAutoAttach", auto_attach())?;
    call(None, "Target.setDiscoverTargets", json!({"discover": true}))?;
    let mut calls = events().to_vec();
    calls.push(("Emulation.setDeviceMetricsOverride", metrics_of(viewport)));
    calls.push((
        "Emulation.setFocusEmulationEnabled",
        json!({"enabled": true}),
    ));
    if connection != Connection::Online {
        calls.push((IMITATES, conditions_of(connection)));
    }
    if appearance != Appearance::default() {
        calls.push((PRETENDS, features_of(appearance)));
    }
    let left = until.saturating_duration_since(Instant::now());
    cdp.call_all(Some(&session), calls, left)?;
    Ok(Prepared { session, target })
}

impl Page {
    pub(super) fn attach(
        mut cdp: Box<dyn Cdp>,
        viewport: Viewport,
        connection: Connection,
        appearance: Appearance,
        limits: Limits,
    ) -> std::result::Result<Page, Unprepared> {
        match prepare(cdp.as_mut(), viewport, connection, appearance) {
            Ok(Prepared { session, target }) => Ok(Page {
                cdp,
                limits,
                session,
                main_frame: target.clone(),
                target,
                children: HashMap::new(),
                steps: HashMap::new(),
                unsent: Vec::new(),
                jobs: HashMap::new(),
                waiting: VecDeque::new(),
                typing: None,
                acts_for_window: None,
                presses: 0,
                gesture: 0,
                chooser_input: None,
                dropping: None,
                last_number: 0,
                looks: VecDeque::new(),
                looking: None,
                searching: None,
                asking: HashMap::new(),
                trials: Trials::default(),
                in_picture: None,
                navigation: Navigation::of_a_loaded_page(),
                leaving: None,
                left_for_blank: false,
                refused_page: None,
                main_request: None,
                documents_under_way: VecDeque::new(),
                refusal: None,
                failure: None,
                popup_url: None,
                other_pages: HashSet::new(),
                closing_popups: HashMap::new(),
                held_buttons: Vec::new(),
                releases_due: Vec::new(),
                title_seen: String::new(),
                history: HistoryView::default(),
                freezing: None,
                hold: None,
                withheld: Vec::new(),
                arriving: HashMap::new(),
                cast: Cast::Off,
                cast_bounds: (0, 0),
                newest_cast: 0,
                awaited_picture: None,
                clicked: Vec::new(),
                missed_captures: Vec::new(),
                hands: Hands::default(),
                unanswered_resizes: BTreeMap::new(),
                newest_taken_resize: (0, viewport),
                connection,
                appearance,
            }),
            Err(error) => Err(Unprepared { cdp, error }),
        }
    }

    pub(super) fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
        self.cdp.next(wait)
    }

    pub(super) fn is_held(&self, state: &State) -> bool {
        state.frozen.is_some() || self.freezing.is_some()
    }

    pub(super) fn abandon(mut self, state: &mut State, abandoned: &Abandoned) -> Box<dyn Cdp> {
        let Abandoned {
            begun,
            other: error,
        } = abandoned;
        for (_, job) in self.jobs.drain() {
            if let Some(answer) = job.answer {
                let may_have_happened =
                    matches!(job.when_late, WhenLate::Unknown | WhenLate::ShowSession);
                let error = if may_have_happened { begun } else { error };
                reply(answer, Err(error.clone()));
            }
        }
        if let Some(freezing) = self.freezing.take() {
            reply(freezing.answer, Err(error.clone()));
        }
        state.forget_page(&error.message);
        self.cdp
    }

    fn number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    fn send_to(&mut self, session: Option<&str>, method: &str, params: Value, step: Step) {
        if let Some(job) = step.job.and_then(|job| self.jobs.get_mut(&job)) {
            job.unanswered += 1;
        }
        match self.cdp.send(session, method, params) {
            Ok(id) => {
                let session = session.map(str::to_owned);
                self.steps.insert(id, Sent { session, step });
            }
            Err(error) => {
                if let Some(job) = step.job {
                    self.finish(job, Err(error.clone()));
                }
                self.unsent.push((step, error));
            }
        }
    }

    pub(super) fn send(&mut self, method: &str, params: Value, job: Option<u64>, then: Then) {
        let session = self.session.clone();
        self.send_to(Some(&session), method, params, Step { job, then });
    }

    /// Asks what an inquiry wants to know, in the frame it asks about.
    pub(super) fn inquire(&mut self, command: Command, job: Option<u64>, then: Then) {
        let Command {
            session,
            method,
            params,
        } = command;
        let session = session.unwrap_or_else(|| self.session.clone());
        self.send_to(Some(&session), method, params, Step { job, then });
    }

    pub(super) fn tell(&mut self, session: Option<&str>, method: &str, params: Value) {
        let step = Step {
            job: None,
            then: Then::Nothing,
        };
        self.send_to(session, method, params, step);
    }

    pub(super) fn reserve<const JOBS: usize>(&self) -> Result<[Place; JOBS]> {
        if self.jobs.len() + JOBS > MAX_JOBS {
            return Err(unavailable("ページが前の操作にまだ応答していません"));
        }
        Ok([const { Place }; JOBS])
    }

    pub(super) fn begin(
        &mut self,
        _place: Place,
        answer: Option<Answers>,
        changes_page: bool,
        when_late: WhenLate,
    ) -> u64 {
        let job = self.number();
        let wait = match when_late {
            WhenLate::ShowSession => self.limits.commit,
            WhenLate::NotStarted | WhenLate::Unknown | WhenLate::Timeout => self.limits.answer,
        };
        self.jobs.insert(
            job,
            Job {
                answer,
                window: None,
                outcome: Reply::Done,
                confirm_to_accept: None,
                has_pressed: false,
                changes_page,
                may_move_focus: false,
                unanswered: 0,
                until: Instant::now() + wait,
                when_late,
            },
        );
        job
    }

    pub(super) fn finish(&mut self, job: u64, result: Result<Answer>) {
        if let Some(answer) = self.jobs.get_mut(&job).and_then(|job| job.answer.take()) {
            reply(answer, result);
        }
    }

    fn is_evaluating(&self, job: u64) -> bool {
        self.steps
            .values()
            .any(|Sent { step, .. }| step.job == Some(job) && matches!(step.then, Then::Evaluated))
    }

    pub(super) fn forget(&mut self, job: u64) {
        self.steps.retain(|_, sent| sent.step.job != Some(job));
        self.jobs.remove(&job);
    }

    pub(super) fn gets_more_time(&mut self, job: u64) {
        if let Some(job) = self.jobs.get_mut(&job) {
            job.until = Instant::now() + self.limits.answer;
        }
    }

    pub(super) fn is_wanted(&self, job: u64) -> bool {
        self.jobs.get(&job).is_some_and(|job| job.answer.is_some())
    }

    pub(super) fn settle(&mut self, job: u64) {
        if self.jobs.get(&job).is_some_and(|job| job.unanswered == 0)
            && let Some(done) = self.jobs.remove(&job)
            && let Some(answer) = done.answer
        {
            reply(answer, Ok(plain(done.outcome)));
        }
    }

    pub(super) fn request(
        &mut self,
        state: &mut State,
        request: Request,
        origin: Origin,
        answer: Answers,
    ) {
        match request {
            Request::Unfreeze => {
                self.release(state, "注釈モードを終了しました");
                return reply(answer, Ok(plain(Reply::Done)));
            }
            Request::History {
                step: HistoryStep::Reload,
            } if self.left_for_blank => {
                let last_address = state.url.clone();
                return self.open(state, last_address, None, Some(answer));
            }
            Request::Inspect { target } => {
                return self.look(state, target, Purpose::Description, answer);
            }
            Request::PageWidth if state.frozen.is_some() => {
                let width = state.frozen.as_ref().map(|frame| frame.css_width);
                return reply(answer, Ok(plain(Reply::Value(json!(width)))));
            }
            Request::Probe {
                sought: Sought::UrlPath(path),
            } => {
                let sight = match path_in(&state.url) == path {
                    true => Sight::Visible,
                    false => Sight::Absent,
                };
                return reply(answer, Ok(plain(Reply::Sight(sight))));
            }
            Request::DismissChooser { id } => {
                self.close_file_chooser_numbered(state, id);
                return reply(answer, Ok(plain(Reply::Done)));
            }
            _ => {}
        }
        if matches!(request, Request::Screenshot { full_page: false })
            && let Some(png) = state.frozen_picture()
        {
            let shot = measured(png.to_vec()).and_then(|picture| shot_of(state, picture));
            return reply(answer, shot);
        }
        let place = match self.reserve() {
            Ok([place]) => place,
            Err(error) => {
                if ends_the_stretch_when_refused(state.live, &request) {
                    self.begin_the_next_live_stretch(state);
                }
                return reply(answer, Err(error));
            }
        };
        let job = match request {
            Request::Input { .. }
            | Request::Click { .. }
            | Request::Type { .. }
            | Request::Press { .. }
            | Request::Upload { .. }
            | Request::Evaluate { .. } => {
                let request = match for_the_chooser_open_now(request, state.file_chooser) {
                    Ok(request) => request,
                    Err(error) => return reply(answer, Err(error)),
                };
                let job = self.begin(place, Some(answer), true, WhenLate::NotStarted);
                if let Some(job) = self.jobs.get_mut(&job) {
                    match origin {
                        Origin::Widget(window) => job.window = Some(window),
                        Origin::Cli => job.outcome = state.acted(),
                    }
                }
                self.waiting.push_back((job, request));
                return self.start_waiting(state);
            }
            Request::History { step } => {
                let outcome = match (origin, step) {
                    (Origin::Cli, HistoryStep::Reload) => state.acted(),
                    _ => Reply::Done,
                };
                state.begin_the_step();
                let job = self.walk(state, place, step, answer);
                if let Some(job) = self.jobs.get_mut(&job) {
                    job.outcome = outcome;
                }
                job
            }
            Request::Probe {
                sought: Sought::Selector(selector),
            } => {
                let sight = inspect::sight_of(selector, self.main_frame.clone());
                self.ask_the_page(place, Asking::Sight(sight), answer)
            }
            Request::Outline { within, limit } => {
                let outline = inspect::outline_of(within, limit, self.main_frame.clone());
                self.ask_the_page(place, Asking::Outline(outline), answer)
            }
            Request::ResponseBody { seq } => {
                let (entry, kept) = match state.recorder.body_of(seq) {
                    Ok(found) => found,
                    Err(error) => return reply(answer, Err(error)),
                };
                let job = self.begin(place, Some(answer), false, WhenLate::Timeout);
                let read = BodyRead {
                    entry,
                    place: kept,
                    is_so_far: false,
                };
                self.read_a_body(job, read);
                job
            }
            Request::Screenshot { full_page } => self.screenshot(place, full_page, answer),
            Request::PageWidth => {
                let job = self.begin(place, Some(answer), false, WhenLate::Timeout);
                self.send("Page.getLayoutMetrics", json!({}), Some(job), Then::Width);
                job
            }
            Request::Freeze => return self.freeze(place, state, answer),
            other => {
                return reply(
                    answer,
                    Err(Error::new(
                        ErrorCode::InvalidRequest,
                        format!("ページでは扱えない要求です: {other:?}"),
                    )),
                );
            }
        };
        self.settle(job);
    }

    fn must_wait(&self, request: &Request) -> bool {
        let is_typing = self.typing.is_some_and(|job| self.jobs.contains_key(&job));
        let may_lose_focus = || {
            self.jobs
                .values()
                .any(|job| job.may_move_focus && job.answer.is_some())
        };
        let looks_up_an_element = matches!(
            request,
            Request::Click {
                target: Target::Selector(_) | Target::Spot { .. },
                ..
            } | Request::Type {
                target: Some(_),
                ..
            } | Request::Upload {
                to: UploadTo::Element(_),
                ..
            }
        );
        let is_giving_files = || {
            let gives = |sent: &Sent| {
                matches!(
                    sent.step.then,
                    Then::UploadPlace(_)
                        | Then::Uploaded { .. }
                        | Then::Dropped { .. }
                        | Then::Taken(_)
                )
            };
            self.steps.values().any(gives)
        };
        let is_copying = || {
            self.steps.values().any(|Sent { step, .. }| {
                matches!(step.then, Then::SelectionRead { .. })
                    && step.job.is_some_and(|job| self.is_wanted(job))
            })
        };
        let drops = matches!(
            request,
            Request::Input {
                event: InputEvent::Drop { .. },
                ..
            }
        );
        let gives_files = drops || matches!(request, Request::Upload { .. });
        is_typing
            || self.searching.is_some()
            || is_copying()
            || self.dropping.is_some()
            || drops && self.is_using_nodes()
            || gives_files && is_giving_files()
            || matches!(request, Request::Type { .. } | Request::Press { .. }) && may_lose_focus()
            || looks_up_an_element && self.is_using_nodes()
    }

    fn is_using_nodes(&self) -> bool {
        let is_clicking = |Sent { step, .. }: &Sent| {
            matches!(step.then, Then::Click { .. } | Then::UploadPlace(_))
                && step.job.is_some_and(|j| self.is_wanted(j))
        };
        let is_holding = self.freezing.as_ref().is_some_and(|f| f.is_taking);
        self.looking.is_some()
            || self.searching.is_some()
            || self.dropping.is_some()
            || is_holding
            || self.steps.values().any(is_clicking)
    }

    fn start_waiting(&mut self, state: &mut State) {
        let started = Instant::now();
        while started.elapsed() < STARTS_TAKE_AT_MOST
            && let Some((job, request)) = self.waiting.pop_front()
        {
            if !self.is_wanted(job) {
                self.settle(job);
                continue;
            }
            if self.must_wait(&request) {
                self.waiting.push_front((job, request));
                return;
            }
            if let Some(job) = self.jobs.get_mut(&job) {
                job.may_move_focus = true;
                job.until = Instant::now() + self.limits.answer;
                job.when_late = WhenLate::Unknown;
                if let Reply::Acted(acted) = &mut job.outcome {
                    acted.since = state.moment();
                }
            }
            self.start(state, job, request);
            self.settle(job);
        }
    }

    fn start(&mut self, state: &mut State, job: u64, request: Request) {
        match request {
            Request::Input { live, .. } if live != state.live => {
                self.finish(job, Err(screen_changed()));
            }
            Request::Input { live, event } if copies(&event) => {
                let elsewhere = self.running_frames().into_values().collect();
                self.read_the_selection(job, None, event, live, elsewhere);
            }
            Request::Input { live, event } => {
                if let InputEvent::Drop { x, y, files } = &event {
                    if let Err(error) = check_files(files) {
                        return self.finish(job, Err(error));
                    }
                    if let Some(job) = self.jobs.get_mut(&job) {
                        job.when_late = WhenLate::Timeout;
                    }
                    let open = self.chooser_input.as_ref();
                    let watches = open.map(|open| (open.session.clone(), open.node));
                    let inquiry = inspect::landing_at((*x, *y), self.surroundings());
                    let dropping = Dropping {
                        job,
                        live,
                        event,
                        changed_frames: HashSet::new(),
                        watches,
                        inquiry,
                    };
                    return self.go_on_dropping(state, dropping, None);
                }
                if !self.hand_over(job, &event) {
                    self.begin_the_next_live_stretch(state);
                }
            }
            Request::Click {
                target,
                button,
                count,
                accept_dialog,
            } => {
                if let Some(job) = self.jobs.get_mut(&job) {
                    job.confirm_to_accept = accept_dialog;
                }
                self.click(job, target, button, count);
            }
            Request::Type {
                text,
                target,
                submit,
                clear,
            } => {
                self.typing = Some(job);
                self.type_text(job, text, target, submit, clear);
            }
            Request::Press { key } => {
                self.hand_over(job, &key.into());
            }
            Request::Upload { to, files } => {
                if let Err(error) = self.upload(state, job, to, files) {
                    self.finish(job, Err(error));
                }
            }
            Request::Evaluate { expression } => self.evaluate(job, &expression),
            _ => {}
        }
    }

    fn read_the_selection(
        &mut self,
        job: u64,
        session: Option<String>,
        copying: InputEvent,
        live: u64,
        elsewhere: Vec<String>,
    ) {
        self.only_asks(job);
        let session = session.unwrap_or_else(|| self.session.clone());
        let step = Step {
            job: Some(job),
            then: Then::SelectionRead {
                copying,
                live,
                elsewhere,
            },
        };
        let selection = json!({"expression": SELECTED_TEXT, "returnByValue": true});
        self.send_to(Some(&session), "Runtime.evaluate", selection, step);
    }

    fn on_selection(
        &mut self,
        state: &mut State,
        job: u64,
        copying: InputEvent,
        live: u64,
        mut elsewhere: Vec<String>,
        answer: Result<Value>,
    ) {
        if !self.is_wanted(job) {
            return;
        }
        if live != state.live {
            return self.finish(job, Err(screen_changed()));
        }
        let selected = answer
            .ok()
            .and_then(|answer| Some(answer["result"]["value"].as_str()?.to_owned()));
        if selected.is_none()
            && let Some(frame) = elsewhere.pop()
        {
            return self.read_the_selection(job, Some(frame), copying, live, elsewhere);
        }
        if let (Some(text), Some(job)) = (selected, self.jobs.get_mut(&job)) {
            job.outcome = Reply::Copied(text);
        }
        self.may_act(job);
        if !self.hand_over(job, &copying) {
            self.begin_the_next_live_stretch(state);
        }
    }

    fn has_acted(&mut self, job: u64, act: Act) {
        if self.is_wanted(job) {
            let presses = match act {
                Act::Press(count) | Act::Release(count) => count,
                Act::Other => 1,
            };
            self.gesture += u64::from(matches!(act, Act::Press(1) | Act::Other));
            self.acts_for_window = self.jobs.get(&job).and_then(|job| job.window);
            self.presses = presses;
        }
    }

    fn is_in_the_hands_of(&mut self, job: u64) {
        if let Some(job) = self.jobs.get(&job) {
            let by_a_person = job.window.is_some();
            self.hands.by = Some(match by_a_person {
                true => Speaker::Person,
                false => Speaker::Agent,
            });
            self.hands.accept_dialog.clone_from(&job.confirm_to_accept);
        }
    }

    fn hand_over(&mut self, job: u64, event: &InputEvent) -> bool {
        if !matches!(event, InputEvent::Move { .. } | InputEvent::Wheel { .. }) {
            self.is_in_the_hands_of(job);
        }
        if let InputEvent::Drop { files, .. } = event {
            self.hands.files.clone_from(files);
        }
        let is_sent = input_calls(event).into_iter().all(|(method, params)| {
            self.send(method, params, Some(job), Then::Nothing);
            self.is_wanted(job)
        });
        match event {
            InputEvent::Press { x, y, button, .. } if is_sent => {
                self.clicked.push((*x, *y));
                self.held_buttons.retain(|(held, _)| held != button);
                self.held_buttons.push((*button, (*x, *y)));
            }
            InputEvent::Release { button, .. } if is_sent => {
                self.held_buttons.retain(|(held, _)| held != button);
            }
            InputEvent::Move { x, y, .. } => {
                for (_, at) in &mut self.held_buttons {
                    *at = (*x, *y);
                }
            }
            _ => {}
        }
        if let Some(act) = act_that_may_open_a_file_chooser(event) {
            self.has_acted(job, act);
        }
        is_sent
    }

    fn begin_the_next_live_stretch(&mut self, state: &mut State) {
        state.begin_the_next_live_stretch();
        self.cast(false, self.cast_bounds);
        self.follow_watchers(state);
    }

    pub(super) fn stand_still_with_a_relative(&mut self, state: &mut State) {
        if self.jobs.is_empty() || !state.stands_still_with_a_relative() {
            return;
        }
        let waiting = std::mem::take(&mut self.waiting).into_iter();
        let (acts, evaluations): (VecDeque<_>, VecDeque<_>) =
            waiting.partition(|(_, request)| request.rules().needs_a_running_page());
        self.waiting = acts;
        self.stop_acting(state, "つながっているページが注釈のために固定されたため");
        self.waiting = evaluations;
        let only_asks = |sent: &Sent| {
            let then = &sent.step.then;
            let asks = matches!(
                then,
                Then::Walk(_)
                    | Then::SelectionRead { .. }
                    | Then::Click { .. }
                    | Then::ClickAt { .. }
                    | Then::UploadPlace(_)
            );
            sent.step.job.filter(|_| asks)
        };
        let asking: Vec<u64> = self.steps.values().filter_map(only_asks).collect();
        for job in asking {
            self.finish(job, Err(held_with_a_relative()));
        }
        if let Some(dropping) = self.dropping.take() {
            self.finish(dropping.job, Err(held_with_a_relative()));
            self.give_the_drop_up(dropping);
        }
        self.start_waiting(state);
    }

    fn stop_acting(&mut self, state: &mut State, cause: &str) {
        let not_done = || {
            Error::new(
                ErrorCode::Conflict,
                format!("{cause}、この操作は実行しませんでした"),
            )
        };
        let waiting = std::mem::take(&mut self.waiting);
        let is_given_up = |(job, request): &(u64, Request)| {
            self.is_wanted(*job) && is_input_of(state.live, request)
        };
        if waiting.iter().any(is_given_up) {
            self.begin_the_next_live_stretch(state);
        }
        for (job, _) in waiting {
            self.finish(job, Err(not_done()));
            self.settle(job);
        }
        if let Some(Searching { job, .. }) = self.searching.take() {
            self.finish(job, Err(not_done()));
        }
        let Some(typing) = self.typing else {
            return;
        };
        let next = self.steps.values().find_map(|Sent { step, .. }| match step.then {
            _ if step.job != Some(typing) => None,
            Then::Insert { .. } | Then::Ask => Some(Error::new(
                ErrorCode::Conflict,
                format!("{cause}、入力を中止しました"),
            )),
            Then::Submit => Some(Error::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "{cause}、入力を中止しました。文字は入力された可能性がありますが、Enter は送っていません"
                ),
            )),
            _ => None,
        });
        if let Some(error) = next {
            self.finish(typing, Err(error));
        }
    }

    pub(super) fn look(
        &mut self,
        state: &mut State,
        target: Target,
        purpose: Purpose,
        answer: Answers,
    ) {
        let place = match self.reserve() {
            Ok([place]) => place,
            Err(error) => return reply(answer, Err(error)),
        };
        let job = self.begin(place, Some(answer), false, WhenLate::NotStarted);
        self.looks.push_back(Look {
            job,
            target,
            purpose,
        });
        self.start_looking(state);
    }

    /// Annotates what an agent points at, on a picture of the page as it runs.
    pub(super) fn raise(
        &mut self,
        state: &mut State,
        target: Target,
        comment: String,
        answer: Answers,
    ) {
        let may_look = is_loaded(state, RAISED_NOTHING).and_then(|()| self.reserve());
        let [place] = match may_look {
            Ok(places) => places,
            Err(error) => return reply(answer, Err(error)),
        };
        let job = self.begin(place, Some(answer), true, WhenLate::NotStarted);
        let trials = self.trials.begun();
        self.looks.push_back(Look {
            job,
            target,
            purpose: Purpose::Raise { comment, trials },
        });
        self.start_looking(state);
    }

    fn raise_what_was_found(
        &self,
        state: &mut State,
        comment: String,
        trials: u64,
        Looked { element, taken, .. }: Looked,
    ) -> Result<Reply> {
        if state.trial.is_some() || self.trials.begun() != trials {
            let reason = "人がこのページで案を試しています".to_owned();
            return Err(elsewhere(reason, RAISED_NOTHING));
        }
        let taken = taken.ok_or_else(unreadable)?;
        let picture = picture_in(&taken.picture)?;
        let frame = frame_of(state, &picture, &taken.metrics)?;
        state.raise(frame, &picture.png, element, comment)
    }

    pub(super) fn open_lookups_for_marks(&self) -> Vec<u64> {
        let waiting = self.looks.iter().map(|look| (look.job, &look.purpose));
        let begun = self.looking.iter().map(|look| (look.job, &look.purpose));
        let is_for_a_mark = |purpose: &Purpose| matches!(purpose, Purpose::Annotation { .. });
        waiting
            .chain(begun)
            .filter(|&(job, purpose)| is_for_a_mark(purpose) && self.is_wanted(job))
            .map(|(job, _)| job)
            .collect()
    }

    fn start_looking(&mut self, state: &mut State) {
        while !self.is_using_nodes()
            && let Some(look) = self.looks.pop_front()
        {
            let Look {
                job,
                target,
                purpose,
            } = look;
            if self.is_wanted(job)
                && let Some(started) = self.jobs.get_mut(&job)
            {
                started.until = Instant::now() + self.limits.answer;
                started.when_late = WhenLate::Timeout;
                let (scrolled, sessions) = match &self.in_picture {
                    Some(shown) => (Some(shown.scrolled), shown.sessions.clone()),
                    None => (None, self.running_frames()),
                };
                let inquiry = match purpose {
                    Purpose::Note { .. } => inspect::inquire_with_the_scroll(target, sessions),
                    Purpose::Raise { .. } => {
                        inspect::point_out(target, self.main_frame.clone(), sessions)
                    }
                    _ => inspect::inquire(target, scrolled, sessions),
                };
                self.go_on_looking(
                    state,
                    Looking {
                        job,
                        inquiry,
                        purpose,
                    },
                    None,
                );
            }
            self.settle(job);
        }
    }

    fn go_on_looking(
        &mut self,
        state: &mut State,
        mut looking: Looking,
        answer: Option<Result<Value>>,
    ) {
        let job = looking.job;
        let looked = match looking.inquiry.go_on(answer) {
            Turn::Asks(command) => {
                if matches!(looking.purpose, Purpose::Raise { .. }) {
                    self.gets_more_time(job);
                }
                self.looking = Some(looking);
                return self.inquire(command, Some(job), Then::Look);
            }
            Turn::Ends(looked) => looked,
        };
        let done = looked.and_then(|looked| match looking.purpose {
            Purpose::Description => Ok(Reply::Element(Box::new(looked.element))),
            Purpose::Annotation { frame, comment } => {
                state.annotate(frame, Mark::Element(Box::new(looked.element)), comment)
            }
            Purpose::Note { text, selector } => state.add_note(text, Some(selector), looked.place),
            Purpose::Raise { comment, trials } => {
                self.raise_what_was_found(state, comment, trials, looked)
            }
        });
        self.finish(job, done.map(plain));
    }

    fn on_look(&mut self, state: &mut State, job: u64, answer: Result<Value>) {
        if let Some(looking) = self.looking.take_if(|looking| looking.job == job)
            && self.is_wanted(job)
        {
            self.go_on_looking(state, looking, Some(answer));
        }
    }

    fn drop_late_look(&mut self) {
        let is_wanted = |job| self.is_wanted(job);
        if self.looking.as_ref().is_some_and(|l| !is_wanted(l.job)) {
            self.looking = None;
        }
    }

    fn stop_looking(&mut self, message: &str) {
        let begun = self.looking.take().map(|looking| looking.job);
        let waiting = std::mem::take(&mut self.looks);
        for job in begun.into_iter().chain(waiting.iter().map(|look| look.job)) {
            self.finish(job, Err(Error::new(ErrorCode::Conflict, message)));
            self.settle(job);
        }
    }

    pub(super) fn open(
        &mut self,
        state: &mut State,
        url: String,
        viewport: Option<Viewport>,
        answer: Option<Answers>,
    ) {
        if !self.navigation.can_tell_one_more_apart() {
            let full = "前に開いたページの読み込みがたまっているため、開けません。ブラウザを再起動してください";
            return refuse(state, answer, unavailable(full));
        }
        let place = match viewport.filter(|&wanted| !self.surely_has(wanted)) {
            Some(viewport) => self.reserve().map(|[for_size, for_page]| {
                self.resize(state, for_size, viewport, None);
                for_page
            }),
            None => self.reserve().map(|[for_page]| for_page),
        };
        let place = match place {
            Ok(place) => place,
            Err(error) => return refuse(state, answer, error),
        };
        self.stop_acting(state, LEAVES);
        self.left_for_blank = false;
        self.await_a_picture_anew(state);
        state.begin_the_step();
        state.begin_a_load();
        state.load = Load::Loading;
        state.url.clone_from(&url);
        state.replace_the_target();
        let job = self.begin(place, answer, true, WhenLate::ShowSession);
        self.navigate(state, &url, Some(job));
        self.settle(job);
        self.leaving.get_or_insert(Leaving {
            since: Instant::now(),
            is_asked: false,
        });
    }

    pub(super) fn cannot_be_left(&self, now: Instant) -> bool {
        self.leaving.as_ref().is_some_and(|leaving| {
            leaving.is_asked && now.duration_since(leaving.since) >= self.limits.commit
        })
    }

    fn ask_whether_the_page_answers(&mut self, now: Instant) {
        let patience = self.limits.commit / 2;
        let is_due = |leaving: &&mut Leaving| {
            !leaving.is_asked && now.duration_since(leaving.since) >= patience
        };
        if let Some(leaving) = self.leaving.as_mut().filter(is_due) {
            leaving.is_asked = true;
            let method = "Runtime.getHeapUsage";
            self.send(method, json!({}), None, Then::HearsOfLeaving);
        }
    }

    fn follow_the_title(&mut self, state: &State, now: Instant) {
        let is_old = |asked: Instant| now.duration_since(asked) >= self.limits.title;
        if state.shown_load() == Load::Loaded
            && !self.is_held(state)
            && !self.history.asked
            && self.history.asked_at.is_none_or(is_old)
        {
            self.show_history();
        }
    }

    fn navigate(&mut self, state: &State, url: &str, job: Option<u64>) {
        self.answer_replaced_opens(state, job);
        self.main_request = None;
        self.refusal = None;
        self.failure = None;
        let request = self.navigation.ask(url);
        self.send(
            "Page.navigate",
            json!({"url": url}),
            job,
            Then::Navigated(request),
        );
    }

    fn answer_replaced_opens(&mut self, state: &State, newest: Option<u64>) {
        let error = match &state.load {
            Load::Failed { reason } => Error::new(ErrorCode::LoadFailed, reason),
            _ => replaced_by_another_open(),
        };
        for (&number, job) in &mut self.jobs {
            if job.when_late == WhenLate::ShowSession
                && Some(number) != newest
                && let Some(answer) = job.answer.take()
            {
                reply(answer, Err(error.clone()));
            }
        }
    }

    pub(super) fn asked_viewport(&self) -> Viewport {
        let newest_unanswered = self.unanswered_resizes.last_key_value();
        let newest_unanswered = newest_unanswered.map(|(&job, &viewport)| (job, viewport));
        let (_, viewport) = newest_unanswered
            .filter(|&(job, _)| job > self.newest_taken_resize.0)
            .unwrap_or(self.newest_taken_resize);
        viewport
    }

    fn surely_has(&self, viewport: Viewport) -> bool {
        self.unanswered_resizes.is_empty() && self.newest_taken_resize.1 == viewport
    }

    pub(super) fn take_the_screen_back(&mut self) {
        let session = self.session.clone();
        let metrics = metrics_of(self.asked_viewport());
        self.tell(
            Some(&session),
            "Emulation.setDeviceMetricsOverride",
            metrics,
        );
    }

    pub(super) fn set_viewport(
        &mut self,
        state: &mut State,
        viewport: Viewport,
        answer: Option<Answers>,
    ) {
        if answer.is_none() && self.surely_has(viewport) {
            return;
        }
        match self.reserve() {
            Ok([place]) => self.resize(state, place, viewport, answer),
            Err(error) => refuse(state, answer, error),
        }
    }

    fn resize(&mut self, state: &State, place: Place, viewport: Viewport, answer: Option<Answers>) {
        let job = self.begin(place, answer, true, WhenLate::Unknown);
        self.unanswered_resizes.insert(job, viewport);
        self.follow_watchers(state);
        self.send(
            "Emulation.setDeviceMetricsOverride",
            metrics_of(viewport),
            Some(job),
            Then::Resized(viewport),
        );
        self.settle(job);
    }

    pub(super) fn set_connection(
        &mut self,
        state: &mut State,
        connection: Connection,
        answer: Option<Answers>,
    ) {
        let place = match self.reserve() {
            Ok([place]) => place,
            Err(error) => return refuse(state, answer, error),
        };
        let job = self.begin(place, answer, true, WhenLate::Unknown);
        self.connection = connection;
        let conditions = conditions_of(connection);
        self.tell_the_frames(IMITATES, &conditions);
        self.send(IMITATES, conditions, Some(job), Then::Connected(connection));
        self.settle(job);
    }

    fn read_a_body(&mut self, job: u64, read: BodyRead) {
        let method = match read.is_so_far {
            false => "Network.getResponseBody",
            true => "Network.streamResourceContent",
        };
        let BodyPlace { session, request } = read.place.clone();
        let step = Step {
            job: Some(job),
            then: Then::BodyRead(Box::new(read)),
        };
        let params = json!({"requestId": request});
        self.send_to(session.as_deref(), method, params, step);
    }

    /// The browser imitates for one process, so that a frame of another site needs to be told too.
    fn tell_the_frames(&mut self, method: &str, params: &Value) {
        let frames: Vec<String> = self.children.keys().cloned().collect();
        for frame in frames {
            self.tell(Some(&frame), method, params.clone());
        }
    }

    pub(super) fn keep_connection(&mut self, state: &mut State) {
        if state.connection != self.connection {
            let wanted = std::mem::replace(&mut state.connection, self.connection);
            self.set_connection(state, wanted, None);
        }
    }

    fn on_connected(
        &mut self,
        state: &mut State,
        job: u64,
        connection: Connection,
        answer: Result<Value>,
    ) {
        match answer {
            Ok(_) => {
                state.connection = connection;
                let view = Box::new(state.view());
                self.finish(job, Ok(plain(Reply::Session(view))));
            }
            Err(error) => {
                if self.connection == connection {
                    self.connection = state.connection;
                    self.tell_the_frames(IMITATES, &conditions_of(state.connection));
                }
                let failed = "回線を切り替えられませんでした";
                let error = keeping_cause(error, ErrorCode::Unavailable, failed);
                match self.is_wanted(job) {
                    true => self.finish(job, Err(error)),
                    false => state.recorder.note(Level::Error, &error.message),
                }
            }
        }
    }

    pub(super) fn asked_appearance(&self) -> Appearance {
        self.appearance
    }

    pub(super) fn set_appearance(
        &mut self,
        state: &mut State,
        appearance: Appearance,
        answer: Option<Answers>,
    ) {
        let place = match self.reserve() {
            Ok([place]) => place,
            Err(error) => return refuse(state, answer, error),
        };
        let job = self.begin(place, answer, true, WhenLate::Unknown);
        self.appearance = appearance;
        let features = features_of(appearance);
        self.tell_the_frames(PRETENDS, &features);
        self.send(PRETENDS, features, Some(job), Then::Appeared(appearance));
        self.settle(job);
    }

    pub(super) fn keep_appearance(&mut self, state: &mut State) {
        if state.appearance != self.appearance {
            let wanted = std::mem::replace(&mut state.appearance, self.appearance);
            self.set_appearance(state, wanted, None);
        }
    }

    fn on_appeared(
        &mut self,
        state: &mut State,
        job: u64,
        appearance: Appearance,
        answer: Result<Value>,
    ) {
        match answer {
            Ok(_) => {
                state.appearance = appearance;
                let view = Box::new(state.view());
                self.finish(job, Ok(plain(Reply::Session(view))));
            }
            Err(error) => {
                if self.appearance == appearance {
                    self.appearance = state.appearance;
                    self.tell_the_frames(PRETENDS, &features_of(state.appearance));
                }
                let failed = "表示条件を切り替えられませんでした";
                let error = keeping_cause(error, ErrorCode::Unavailable, failed);
                match self.is_wanted(job) {
                    true => self.finish(job, Err(error)),
                    false => state.recorder.note(Level::Error, &error.message),
                }
            }
        }
    }

    pub(super) fn keep_viewport(&mut self, state: &mut State) {
        let wanted = std::mem::replace(&mut state.viewport, self.asked_viewport());
        self.set_viewport(state, wanted, None);
    }

    fn on_resized(
        &mut self,
        state: &mut State,
        job: u64,
        viewport: Viewport,
        answer: Result<Value>,
    ) {
        self.unanswered_resizes.remove(&job);
        if answer.is_ok() && job > self.newest_taken_resize.0 {
            self.newest_taken_resize = (job, viewport);
            state.show_at(viewport);
        }
        self.follow_watchers(state);
        let Err(error) = answer else {
            let view = Box::new(state.view());
            return self.finish(job, Ok(plain(Reply::Session(view))));
        };
        let error = keeping_cause(
            error,
            ErrorCode::Unavailable,
            "表示サイズを変更できませんでした",
        );
        if self.is_wanted(job) {
            self.finish(job, Err(error));
        } else {
            state.recorder.note(Level::Error, &error.message);
        }
    }

    fn walk(&mut self, state: &mut State, place: Place, step: HistoryStep, answer: Answers) -> u64 {
        if step == HistoryStep::Stop {
            self.begin_the_next_live_stretch(state);
        } else {
            self.stop_acting(state, LEAVES);
        }
        let when_late = match step {
            HistoryStep::Back | HistoryStep::Forward => WhenLate::Timeout,
            HistoryStep::Reload | HistoryStep::Stop => WhenLate::Unknown,
        };
        let job = self.begin(place, Some(answer), true, when_late);
        match step {
            HistoryStep::Back | HistoryStep::Forward => self.send(
                "Page.getNavigationHistory",
                json!({}),
                Some(job),
                Then::Walk(step),
            ),
            HistoryStep::Reload => self.send("Page.reload", json!({}), Some(job), Then::Nothing),
            HistoryStep::Stop => {
                self.send("Page.stopLoading", json!({}), Some(job), Then::Nothing);
            }
        }
        job
    }

    fn click(&mut self, job: u64, target: Target, button: Button, count: u32) {
        if !(1..=MAX_CLICKS).contains(&count) {
            return self.finish(
                job,
                Err(Error::new(
                    ErrorCode::InvalidRequest,
                    format!("クリック回数は 1〜{MAX_CLICKS} で指定してください"),
                )),
            );
        }
        let spot = match &target {
            Target::Spot { x, y, .. } => Some((*x, *y)),
            _ => None,
        };
        match target {
            Target::Point { x, y } => {
                self.only_asks(job);
                self.send(
                    "Page.getLayoutMetrics",
                    json!({}),
                    Some(job),
                    Then::ClickAt {
                        point: (x, y),
                        button,
                        count,
                    },
                );
            }
            Target::Selector(_) | Target::Spot { .. } => {
                let purpose = NodeFor::Click {
                    spot,
                    button,
                    count,
                };
                self.search(job, Search::Node(inspect::node_of(target), purpose));
            }
        }
    }

    fn search(&mut self, job: u64, search: Search) {
        self.only_asks(job);
        self.go_on_searching(Searching { job, search }, None);
    }

    fn go_on_searching(
        &mut self,
        Searching { job, search }: Searching,
        answer: Option<Result<Value>>,
    ) {
        let (command, search) = match search {
            Search::Node(mut inquiry, purpose) => match inquiry.go_on(answer) {
                Turn::Asks(command) => (command, Search::Node(inquiry, purpose)),
                Turn::Ends(Ok(node)) => return self.use_the_node(job, node, purpose),
                Turn::Ends(Err(error)) => return self.finish(job, Err(error)),
            },
            Search::Aim(mut inquiry, button, count) => match inquiry.go_on(answer) {
                Turn::Asks(command) => (command, Search::Aim(inquiry, button, count)),
                Turn::Ends(aim) => {
                    self.may_act(job);
                    return match aim {
                        Ok(Aim::At(place, hit)) => {
                            self.tell_what_is_hit(job, hit);
                            self.click_at(job, place, button, count);
                        }
                        Ok(Aim::Covered(cover)) => {
                            self.finish(job, Ok(plain(Reply::Covered(cover))));
                        }
                        Ok(Aim::NotShown) => self.finish(job, Err(not_shown())),
                        Err(error) => self.finish(job, Err(error)),
                    };
                }
            },
        };
        self.searching = Some(Searching { job, search });
        self.inquire(command, Some(job), Then::Search);
    }

    fn only_asks(&mut self, job: u64) {
        if let Some(job) = self.jobs.get_mut(&job) {
            job.when_late = WhenLate::Timeout;
        }
    }

    fn may_act(&mut self, job: u64) {
        if let Some(job) = self.jobs.get_mut(&job) {
            job.when_late = WhenLate::Unknown;
        }
    }

    fn use_the_node(&mut self, job: u64, node: i64, purpose: NodeFor) {
        match purpose {
            NodeFor::Click {
                spot,
                button,
                count,
            } => self.send(
                "DOM.scrollIntoViewIfNeeded",
                json!({"nodeId": node}),
                Some(job),
                Then::Click {
                    node,
                    spot,
                    button,
                    count,
                },
            ),
            NodeFor::Typing {
                text,
                submit,
                clear,
            } => {
                self.may_act(job);
                self.send(
                    "DOM.focus",
                    json!({"nodeId": node}),
                    Some(job),
                    Then::Insert {
                        text,
                        submit,
                        clear,
                    },
                );
                self.has_acted(job, Act::Other);
            }
            NodeFor::Upload { files } => {
                let session = self.session.clone();
                self.look_at_the_input(job, session, json!({"nodeId": node}), None, files);
            }
        }
    }

    fn tell_what_is_hit(&mut self, job: u64, hit: Hit) {
        let outcome = self.jobs.get_mut(&job).map(|job| &mut job.outcome);
        if let Some(Reply::Acted(acted)) = outcome {
            acted.hit = Some(hit);
        }
    }

    fn ask_the_page(&mut self, place: Place, asking: Asking, answer: Answers) -> u64 {
        let job = self.begin(place, Some(answer), false, WhenLate::Timeout);
        self.go_on_asking(job, asking, None);
        job
    }

    fn go_on_asking(&mut self, job: u64, mut asking: Asking, answer: Option<Result<Value>>) {
        let ended = match &mut asking {
            Asking::Sight(course) => match course.go_on(answer) {
                Turn::Asks(command) => Err(command),
                Turn::Ends(sight) => Ok(sight.map(Reply::Sight)),
            },
            Asking::Outline(course) => match course.go_on(answer) {
                Turn::Asks(command) => Err(command),
                Turn::Ends(outline) => Ok(outline.map(Reply::Outline)),
            },
            Asking::Field {
                course,
                text,
                submit,
            } => match course.go_on(answer) {
                Turn::Asks(command) => Err(command),
                Turn::Ends(Ok(true)) => {
                    let (text, submit) = (std::mem::take(text), *submit);
                    return self.replace_what_is_selected(job, text, submit);
                }
                Turn::Ends(Ok(false)) => Ok(Err(no_field_to_clear())),
                Turn::Ends(Err(error)) => Ok(Err(error)),
            },
        };
        match ended {
            Ok(result) => self.finish(job, result.map(plain)),
            Err(command) => {
                self.asking.insert(job, asking);
                self.inquire(command, Some(job), Then::Ask);
            }
        }
    }

    fn on_search(&mut self, state: &mut State, job: u64, answer: Result<Value>) {
        if let Some(searching) = self.searching.take_if(|searching| searching.job == job)
            && self.is_wanted(job)
        {
            self.go_on_searching(searching, Some(answer));
            self.start_waiting(state);
        }
    }

    pub(super) fn take_clicks(&mut self) -> Vec<Point> {
        std::mem::take(&mut self.clicked)
    }

    fn click_at(&mut self, job: u64, (x, y): Point, button: Button, count: u32) {
        let mods = Mods::default();
        let mut events = vec![InputEvent::Move {
            x,
            y,
            held: Vec::new(),
            mods,
        }];
        for count in 1..=count {
            events.push(InputEvent::Press {
                x,
                y,
                button,
                count,
                held: Vec::new(),
                mods,
            });
            events.push(InputEvent::Release {
                x,
                y,
                button,
                count,
                held: Vec::new(),
                mods,
            });
        }
        if let Some(job) = self.jobs.get_mut(&job) {
            job.has_pressed = true;
        }
        for event in &events {
            if !self.hand_over(job, event) {
                return;
            }
        }
    }

    fn type_text(
        &mut self,
        job: u64,
        text: String,
        target: Option<Target>,
        submit: bool,
        clear: bool,
    ) {
        match target {
            Some(target) => {
                let purpose = NodeFor::Typing {
                    text,
                    submit,
                    clear,
                };
                self.search(job, Search::Node(inspect::node_of(target), purpose));
            }
            None if clear => self.replace(job, text, submit),
            None => self.insert(job, text, submit),
        }
    }

    fn replace(&mut self, job: u64, text: String, submit: bool) {
        let course = inspect::field_to_replace(self.main_frame.clone());
        let asking = Asking::Field {
            course,
            text,
            submit,
        };
        self.go_on_asking(job, asking, None);
    }

    fn replace_what_is_selected(&mut self, job: u64, text: String, submit: bool) {
        if text.is_empty() {
            let delete = InputEvent::Key {
                key: "Backspace".into(),
                code: "Backspace".into(),
                key_code: 8,
                text: None,
                command: Some("deleteBackward".into()),
                mods: Mods::default(),
            };
            if !self.hand_over(job, &delete) {
                return;
            }
        }
        self.insert(job, text, submit);
    }

    fn insert(&mut self, job: u64, text: String, submit: bool) {
        if text.is_empty() {
            if submit {
                self.press_enter(job);
            }
            return;
        }
        self.is_in_the_hands_of(job);
        for (method, params) in input_calls(&InputEvent::Insert { text }) {
            let then = if submit { Then::Submit } else { Then::Nothing };
            self.send(method, params, Some(job), then);
        }
        self.has_acted(job, Act::Other);
    }

    fn press_enter(&mut self, job: u64) {
        let enter = InputEvent::Key {
            key: "Enter".into(),
            code: "Enter".into(),
            key_code: 13,
            text: None,
            command: None,
            mods: Mods::default(),
        };
        self.hand_over(job, &enter);
    }

    fn upload(&mut self, state: &State, job: u64, to: UploadTo, files: Vec<PathBuf>) -> Result<()> {
        check_files(&files)?;
        match to {
            UploadTo::Element(selector) => {
                let node = inspect::node_of(Target::Selector(selector));
                self.search(job, Search::Node(node, NodeFor::Upload { files }));
            }
            UploadTo::OpenChooser => return Err(no_open_chooser()),
            UploadTo::Chooser(id) => {
                let chooser = state.file_chooser.filter(|chooser| chooser.id == id);
                let (Some(chooser), Some(input)) = (chooser, &self.chooser_input) else {
                    return Err(no_open_chooser());
                };
                let node = json!({"backendNodeId": input.node});
                let session = input.session.clone();
                self.look_at_the_input(job, session, node, Some(chooser.id), files);
            }
        }
        Ok(())
    }

    fn look_at_the_input(
        &mut self,
        job: u64,
        session: String,
        node: Value,
        chooser: Option<u64>,
        files: Vec<PathBuf>,
    ) {
        if let Some(job) = self.jobs.get_mut(&job) {
            job.when_late = WhenLate::Timeout;
        }
        let giving = Giving {
            session: session.clone(),
            node: node.clone(),
            chooser,
            files,
        };
        let step = Step {
            job: Some(job),
            then: Then::UploadPlace(giving),
        };
        self.send_to(Some(&session), "DOM.describeNode", node, step);
    }

    fn give(
        &mut self,
        state: &State,
        job: u64,
        Giving {
            session,
            node: mut params,
            chooser,
            files,
        }: Giving,
        node: &Value,
    ) -> Result<()> {
        let is_replaced = |id| state.file_chooser.is_none_or(|chooser| chooser.id != id);
        if chooser.is_some_and(is_replaced) {
            return Err(no_open_chooser());
        }
        check_count(&files, has_attribute(&node["attributes"], "multiple"))?;
        let backend = node["backendNodeId"].as_i64();
        let chooser = chooser.or(self.open_chooser_at(state, &session, backend));
        params["files"] = json!(files);
        self.is_in_the_hands_of(job);
        self.hands.files = files;
        if let Some(job) = self.jobs.get_mut(&job) {
            job.when_late = WhenLate::Unknown;
        }
        let step = Step {
            job: Some(job),
            then: Then::Uploaded { chooser },
        };
        self.send_to(Some(&session), "DOM.setFileInputFiles", params, step);
        self.has_acted(job, Act::Other);
        Ok(())
    }

    fn open_chooser_at(&self, state: &State, session: &str, backend: Option<i64>) -> Option<u64> {
        let input = self.chooser_input.as_ref()?;
        let is_there = input.session == session && Some(input.node) == backend;
        state
            .file_chooser
            .filter(|_| is_there)
            .map(|chooser| chooser.id)
    }

    fn go_on_dropping(
        &mut self,
        state: &mut State,
        mut dropping: Dropping,
        answer: Option<Result<Value>>,
    ) {
        let job = dropping.job;
        if dropping.live != state.live {
            return self.give_the_drop_up(dropping);
        }
        match dropping.inquiry.go_on(answer) {
            Turn::Asks(command) => {
                self.dropping = Some(dropping);
                self.inquire(command, Some(job), Then::DropPlace);
            }
            Turn::Ends(landing) => {
                let watches_in = dropping
                    .watches
                    .as_ref()
                    .map(|(session, _)| session.clone());
                let watch = landing
                    .as_ref()
                    .ok()
                    .and_then(|landing| landing.watch.clone());
                let goes_on_watching = self.drop_on(state, dropping, landing);
                if !matches!(goes_on_watching, Ok(true)) {
                    self.end_watch(watches_in, watch);
                }
                if let Err(error) = goes_on_watching {
                    self.finish(job, Err(error));
                }
            }
        }
    }

    fn give_the_drop_up(&mut self, dropping: Dropping) {
        self.end_watch(dropping.watches.map(|(session, _)| session), None);
        self.finish(dropping.job, Err(screen_changed()));
    }

    fn end_watch(&mut self, session: Option<String>, watch: Option<Value>) {
        if let Some(session) = session {
            if let Some(watch) = watch {
                let unheard = json!({
                    "objectId": watch,
                    "functionDeclaration": HAS_TAKEN_FILES,
                    "arguments": [{"value": []}],
                });
                self.tell(Some(&session), "Runtime.callFunctionOn", unheard);
            }
            let kept = json!({"objectGroup": DROP_OBJECTS});
            self.tell(Some(&session), "Runtime.releaseObjectGroup", kept);
        }
    }

    fn drop_on(
        &mut self,
        state: &mut State,
        Dropping {
            job,
            event,
            changed_frames,
            watches,
            ..
        }: Dropping,
        landing: Result<Landing>,
    ) -> Result<bool> {
        let Landing {
            session,
            node,
            frames,
            watch,
        } = match landing {
            Err(_) if !changed_frames.is_empty() => return Err(screen_changed()),
            landing => landing.map_err(|error| {
                let unknown = "落とした場所を調べられないため、ファイルを渡しませんでした";
                keeping_cause(error, ErrorCode::Unavailable, unknown)
            })?,
        };
        if frames.iter().any(|frame| changed_frames.contains(frame)) {
            return Err(screen_changed());
        }
        if let InputEvent::Drop { files, .. } = &event
            && is_a_file_input(&node)
        {
            check_count(files, has_attribute(&node["attributes"], "multiple"))?;
        }
        let session = session.unwrap_or_else(|| self.session.clone());
        let watched =
            watches.and_then(|(session, node)| self.open_chooser_at(state, &session, Some(node)));
        let files = match &event {
            InputEvent::Drop { files, .. } => files.as_slice(),
            _ => &[],
        };
        let name_of = |file: &PathBuf| Some(file.file_name()?.to_string_lossy().into_owned());
        let names = files.iter().filter_map(name_of).collect();
        let mut taker = watched.zip(watch).map(|(chooser, watch)| Taker {
            chooser,
            session: session.clone(),
            names,
            watch,
        });
        let is_watching = taker.is_some();
        if let Some(job) = self.jobs.get_mut(&job) {
            job.when_late = WhenLate::Unknown;
        }
        for (method, params) in input_calls(&event) {
            let then = match text_of(&params, "type") {
                "drop" => Then::Dropped {
                    landed_in: session.clone(),
                    taker: taker.take(),
                },
                _ => Then::Nothing,
            };
            self.send(method, params, Some(job), then);
            if !self.is_wanted(job) {
                self.begin_the_next_live_stretch(state);
                break;
            }
        }
        Ok(is_watching && taker.is_none())
    }

    fn ask_what_was_taken(&mut self, job: u64, taker: Taker) {
        let session = taker.session.clone();
        let params = json!({
            "objectId": taker.watch,
            "functionDeclaration": HAS_TAKEN_FILES,
            "arguments": [{"value": taker.names}],
            "returnByValue": true,
        });
        let step = Step {
            job: Some(job),
            then: Then::Taken(taker),
        };
        self.send_to(Some(&session), "Runtime.callFunctionOn", params, step);
    }

    fn give_up_what_gone_documents_owe(&mut self, state: &mut State, moved: Option<&str>) {
        let is_gone =
            |session: &String| *session != self.session && !self.children.contains_key(session);
        let owed_by_the_gone = |_: &CallId, sent: &mut Sent| match &sent.step.then {
            Then::Dropped { landed_in, .. } => {
                is_gone(landed_in) || Some(landed_in.as_str()) == moved
            }
            Then::UploadPlace(_)
            | Then::Uploaded { .. }
            | Then::DropPlace
            | Then::Taken(_)
            | Then::SelectionRead { .. } => sent.session.as_ref().is_some_and(is_gone),
            _ => false,
        };
        let owed: Vec<Step> = self
            .steps
            .extract_if(owed_by_the_gone)
            .map(|(_, sent)| sent.step)
            .collect();
        for step in owed {
            let error = match step.then {
                Then::Uploaded { .. } | Then::Dropped { .. } => Error::new(
                    ErrorCode::OutcomeUnknown,
                    "ファイルを渡している間にフレームが消えたか移動したため、結果を確認できません",
                ),
                _ => screen_changed(),
            };
            if let Some(job) = step.job
                && !matches!(step.then, Then::Taken(_))
            {
                self.finish(job, Err(error.clone()));
            }
            self.on_step(state, step, Err(error));
        }
    }

    fn on_file_chooser(&mut self, state: &mut State, session: Option<&str>, params: &Value) {
        let open = self.chooser_input.as_ref();
        if self.presses > 1 && open.is_some_and(|open| open.gesture == self.gesture) {
            return;
        }
        self.close_file_chooser(state);
        let (Some(session), Some(node)) = (session, params["backendNodeId"].as_i64()) else {
            return state.recorder.note(
                Level::Warning,
                "ページが showOpenFilePicker で開いたファイル選択には対応していません",
            );
        };
        let keep = json!({"backendNodeId": node, "objectGroup": CHOOSER_OBJECTS});
        self.tell(Some(session), "DOM.resolveNode", keep);
        self.chooser_input = Some(ChooserInput {
            gesture: self.gesture,
            frame: text_of(params, "frameId").to_owned(),
            session: session.to_owned(),
            node,
        });
        let is_multiple = text_of(params, "mode") == "selectMultiple";
        state.open_file_chooser(is_multiple, self.acts_for_window);
        if self.acts_for_window.is_none() {
            state.recorder.note(
                Level::Info,
                "ページがファイル選択を開きました。web-preview-control upload でファイルを渡せます",
            );
        }
    }

    fn close_file_chooser(&mut self, state: &mut State) {
        state.file_chooser = None;
        if let Some(ChooserInput { session, .. }) = self.chooser_input.take() {
            let kept = json!({"objectGroup": CHOOSER_OBJECTS});
            self.tell(Some(&session), "Runtime.releaseObjectGroup", kept);
        }
    }

    fn close_file_chooser_numbered(&mut self, state: &mut State, id: u64) {
        if state.file_chooser.is_some_and(|chooser| chooser.id == id) {
            self.close_file_chooser(state);
        }
    }

    fn on_lost_frame(&mut self, state: &mut State, frame: &str) {
        if let Some(dropping) = self.dropping.take() {
            self.give_the_drop_up(dropping);
        }
        self.on_lost_document(state, frame);
    }

    fn on_lost_document(&mut self, state: &mut State, frame: &str) {
        if let Some(dropping) = &mut self.dropping {
            dropping.changed_frames.insert(frame.to_owned());
        }
        let is_there = |input: &ChooserInput| input.frame == frame;
        if self.chooser_input.as_ref().is_some_and(is_there) {
            self.close_file_chooser(state);
        }
    }

    fn forget_file_chooser_of_a_gone_frame(&mut self, state: &mut State) {
        let is_there = |input: &ChooserInput| {
            input.session == self.session || self.children.contains_key(&input.session)
        };
        if self
            .chooser_input
            .as_ref()
            .is_some_and(|input| !is_there(input))
        {
            self.chooser_input = None;
            state.file_chooser = None;
        }
    }

    fn evaluate(&mut self, job: u64, expression: &str) {
        self.send(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true,
            }),
            Some(job),
            Then::Evaluated,
        );
        self.has_acted(job, Act::Other);
    }

    fn screenshot(&mut self, place: Place, full_page: bool, answer: Answers) -> u64 {
        let job = self.begin(place, Some(answer), full_page, WhenLate::Timeout);
        self.photograph(job, full_page);
        job
    }

    pub(super) fn photograph_a_finding(
        &mut self,
        state: &mut State,
        finding: Finding,
        choice: Option<Choice>,
        answer: Answers,
    ) {
        if let Err(error) = may_report(state, &finding.frame) {
            return reply(answer, Err(error));
        }
        if choice.is_some() || state.trial.is_some() {
            let finding = Box::new(finding);
            return self.try_on(state, Task::Compare { finding, choice }, answer);
        }
        let place = match self.reserve() {
            Ok([place]) => place,
            Err(error) => return reply(answer, Err(error)),
        };
        let job = self.begin(place, Some(answer), true, WhenLate::Timeout);
        self.photograph_what_was_found(job, finding);
    }

    pub(super) fn photograph_what_was_found(&mut self, job: u64, finding: Finding) {
        let (x, y) = finding.frame.scroll.unwrap_or_default();
        let then = Then::FindingScrolledTo(Box::new(finding));
        self.send("Runtime.evaluate", scroll_to(x, y), Some(job), then);
    }

    fn give_up_the_findings_of_the_last_document(&mut self) {
        let is_of_a_finding = |Sent { step, .. }: &Sent| match step.then {
            Then::FindingScrolledTo(_) | Then::FindingCaptured { .. } => step.job,
            _ => None,
        };
        let lost: Vec<u64> = self.steps.values().filter_map(is_of_a_finding).collect();
        for job in lost {
            let moved = "撮影中にページが移動しました。報告していません。読み込みが終わってからもう一度実行してください";
            self.finish(job, Err(Error::new(ErrorCode::Conflict, moved)));
            self.forget(job);
        }
    }

    fn photograph(&mut self, job: u64, full_page: bool) {
        if full_page {
            self.send(
                "Page.getLayoutMetrics",
                json!({}),
                Some(job),
                Then::CaptureAll,
            );
        } else {
            let then = Then::Captured { full_page };
            self.capture(json!({"format": "png"}), Some(job), then);
        }
    }

    fn capture_what_was_missed(&mut self, now: Instant) {
        let missed = std::mem::take(&mut self.missed_captures).into_iter();
        let (due, later): (Vec<_>, Vec<_>) =
            missed.partition(|missed| now >= missed.again || !self.is_wanted(missed.job));
        self.missed_captures = later;
        for MissedCapture { job, full_page, .. } in due {
            if let Some(job) = self.jobs.get_mut(&job) {
                job.unanswered -= 1;
            }
            if self.is_wanted(job) {
                self.photograph(job, full_page);
            }
            self.settle(job);
        }
    }

    fn photograph_the_new_document(&mut self) {
        let photographs = |Sent { step, .. }: &Sent| {
            let full_page = match step.then {
                Then::Captured { full_page } => full_page,
                Then::CaptureAll => true,
                _ => return None,
            };
            Some((step.job.filter(|job| self.is_wanted(*job))?, full_page))
        };
        let lost: Vec<(u64, bool)> = self.steps.values().filter_map(photographs).collect();
        for (number, full_page) in lost {
            self.steps.retain(|_, sent| sent.step.job != Some(number));
            if let Some(job) = self.jobs.get_mut(&number) {
                job.unanswered = 0;
            }
            self.photograph(number, full_page);
        }
    }

    fn capture(&mut self, params: Value, job: Option<u64>, then: Then) {
        self.send("Page.captureScreenshot", params, job, then);
    }

    fn freeze(&mut self, place: Place, state: &mut State, answer: Answers) {
        self.freezing = Some(Freezing {
            answer,
            until: Instant::now() + self.limits.freeze,
            job: self.begin(place, None, false, WhenLate::Timeout),
            has_begun: false,
            is_taking: false,
        });
        self.advance_freeze(state);
    }

    fn advance_freeze(&mut self, state: &mut State) {
        let is_changing = self.navigation.is_unanswered()
            || self.awaits_a_document()
            || self.is_using_nodes()
            || self.jobs.values().any(|job| job.changes_page);
        let Some(freezing) = self
            .freezing
            .as_mut()
            .filter(|freezing| !freezing.is_taking && !is_changing)
        else {
            return;
        };
        if !freezing.has_begun {
            freezing.until = Instant::now() + self.limits.answer;
        }
        freezing.has_begun = true;
        freezing.is_taking = true;
        if state.trial.is_some() {
            self.take_the_trial_off(state);
        }
        self.follow_watchers(state);
        self.hold_still(state);
    }

    fn surroundings(&self) -> Surroundings {
        let open_input = self.chooser_input.as_ref().map(|input| {
            let session = Some(&input.session).filter(|session| **session != self.session);
            OpenInput {
                session: session.cloned(),
                frame: input.frame.clone(),
                node: input.node,
            }
        });
        Surroundings {
            sessions: self.running_frames(),
            open_input,
        }
    }

    fn running_frames(&self) -> SessionsOfFrames {
        self.children
            .iter()
            .filter(|(_, child)| child.progress == Progress::Running)
            .map(|(session, child)| (child.target.clone(), session.clone()))
            .collect()
    }

    fn is_still(&self, state: &State) -> bool {
        state.frozen.is_some() || self.freezing.as_ref().is_some_and(|f| f.is_taking)
    }

    fn hold_still(&mut self, state: &mut State) {
        let mut shown = self.running_frames();
        shown.retain(|frame, _| !self.arriving.contains_key(frame));
        let children: Vec<String> = shown.into_values().collect();
        let number = self.number();
        for child in std::iter::once(None).chain(children.iter().cloned().map(Some)) {
            let session = child.clone().unwrap_or_else(|| self.session.clone());
            let step = Step {
                job: None,
                then: Then::Stopped {
                    begun: number,
                    child,
                },
            };
            self.send_to(Some(&session), "Page.waitForDebugger", json!({}), step);
        }
        let held = Held::default();
        self.hold = Some(Hold {
            begun: number,
            number,
            course: inspect::hold_and_take_a_picture(held.clone(), children.clone()),
            children,
            not_stopped: HashSet::new(),
            held,
            awaited_child: None,
        });
        self.go_on_holding(state, number, None);
    }

    fn on_not_stopped(
        &mut self,
        state: &mut State,
        begun: u64,
        child: Option<String>,
        error: Error,
    ) {
        let Some(hold) = self.hold.as_mut().filter(|hold| hold.begun == begun) else {
            return;
        };
        if let Some(child) = child {
            if let Some(shown) = &mut self.in_picture {
                shown.sessions.retain(|_, session| *session != child);
            }
            hold.not_stopped.insert(child);
            return;
        }
        let error = not_held(error);
        if self.freezing.is_some() {
            self.fail_freeze(state, error);
        } else {
            self.lift(state, &error.message);
        }
    }

    fn go_on_holding(&mut self, state: &mut State, number: u64, answer: Option<Result<Value>>) {
        let Some(hold) = self.hold.as_mut().filter(|hold| hold.number == number) else {
            return;
        };
        let awaited = hold.awaited_child.take();
        match hold.course.go_on(answer) {
            Turn::Asks(command) => {
                hold.awaited_child = command.session.clone().map(|child| match awaited {
                    Some((before, until)) if before == child => (child, until),
                    _ => (child, Instant::now() + self.limits.frame),
                });
                let job = self.freezing.as_ref().map(|freezing| freezing.job);
                self.inquire(command, job, Then::Hold(number));
            }
            Turn::Ends(Ok(taken)) => self.show_picture(state, &taken),
            Turn::Ends(Err(error)) => {
                self.fail_freeze(state, not_held(error));
            }
        }
    }

    fn stop_waiting_for_a_frame(&mut self, state: &mut State, now: Instant) {
        let number = self.number();
        let is_late = |hold: &&mut Hold| {
            let awaited = hold.awaited_child.as_ref();
            awaited.is_some_and(|&(_, until)| now >= until)
        };
        if let Some(hold) = self.hold.as_mut().filter(is_late) {
            hold.number = number;
            self.go_on_holding(state, number, Some(Err(inspect::too_slow())));
        }
    }

    fn start_what_was_held(&mut self) {
        let Some(Hold { held, children, .. }) = self.hold.take() else {
            return;
        };
        for child in std::iter::once(None).chain(children.into_iter().map(Some)) {
            let commands = held.let_go(child.as_deref());
            let then = match child {
                Some(_) => Then::Nothing,
                None => Then::LetGo,
            };
            let session = child.unwrap_or_else(|| self.session.clone());
            for Command { method, params, .. } in commands {
                self.tell(Some(&session), method, params);
            }
            let goes_on = "Runtime.runIfWaitingForDebugger";
            let step = Step { job: None, then };
            self.send_to(Some(&session), goes_on, json!({}), step);
        }
    }

    fn let_go(&mut self, state: &State) {
        for Withheld { session, request } in std::mem::take(&mut self.withheld) {
            let params = json!({"requestId": request});
            self.tell(session.as_deref(), "Fetch.continueRequest", params);
        }
        self.start_what_was_held();
        self.start_guarded_children();
        self.follow_watchers(state);
    }

    fn start_guarded_children(&mut self) {
        let mut ready = Vec::new();
        for (session, child) in &mut self.children {
            if child.progress == Progress::Guarded {
                child.progress = Progress::Running;
                ready.push(session.clone());
            }
        }
        for session in ready {
            self.tell(Some(&session), "Runtime.runIfWaitingForDebugger", json!({}));
        }
    }

    fn on_frame_change(&mut self, state: &mut State) {
        if state.frozen.is_some() {
            let reason = "フレームの中のページが変わったため、ページの固定を解除しました。もう一度固定してください";
            self.lift(state, reason);
        } else {
            self.start_over();
        }
    }

    fn start_over(&mut self) {
        if let Some(freezing) = self.freezing.as_mut().filter(|f| f.is_taking) {
            freezing.is_taking = false;
            self.start_what_was_held();
            self.start_guarded_children();
        }
    }

    fn lift(&mut self, state: &mut State, reason: &str) {
        self.release(state, reason);
        state.recorder.note(Level::Warning, reason);
    }

    fn expect_arrival(&mut self, frame: &str, session: Option<&str>, loader: Option<&str>) {
        let arriving = Arriving {
            session: session.map(str::to_owned),
            loader: loader.map(str::to_owned),
            until: Instant::now() + self.limits.frame,
        };
        self.arriving.insert(frame.to_owned(), arriving);
    }

    fn awaits_a_document(&self) -> bool {
        let now = Instant::now();
        let is_awaited = |(frame, arriving): (&String, &Arriving)| {
            *frame == self.main_frame || now < arriving.until
        };
        self.arriving.iter().any(is_awaited)
    }

    fn on_arrival(&mut self, state: &State, frame: &str, session: Option<&str>) {
        let is_here = |arriving: &Arriving| arriving.session.as_deref() == session;
        if self.arriving.get(frame).is_some_and(is_here) {
            self.arriving.remove(frame);
            if frame == self.main_frame {
                self.follow_watchers(state);
            }
        }
    }

    fn on_lifecycle(&mut self, state: &State, session: Option<&str>, params: &Value) {
        let frame = text_of(params, "frameId");
        let is_its_own = |arriving: &Arriving| {
            let loader = arriving.loader.as_deref();
            loader.is_none_or(|loader| params["loaderId"] == loader)
        };
        let is_shown = matches!(text_of(params, "name"), "firstPaint" | "load");
        if is_shown && self.arriving.get(frame).is_some_and(is_its_own) {
            self.on_arrival(state, frame, session);
        }
    }

    fn show_picture(&mut self, state: &mut State, taken: &Taken) {
        let scrolled = Scrolled::in_metrics(&taken.metrics);
        let stored = picture_in(&taken.picture)
            .and_then(|picture| store_frozen(state, picture, &taken.metrics));
        if let Err(error) = stored {
            return self.fail_freeze(state, error);
        }
        let mut sessions = self.running_frames();
        sessions.retain(|_, session| {
            let runs_on = |hold: &Hold| hold.not_stopped.contains(session);
            taken.held_sessions.contains(session) && !self.hold.as_ref().is_some_and(runs_on)
        });
        self.in_picture = Some(InPicture { scrolled, sessions });
        if let Some(freezing) = self.freezing.take() {
            let frozen = Box::new(state.view());
            reply(freezing.answer, Ok(plain(Reply::Session(frozen))));
        }
    }

    fn fail_freeze(&mut self, state: &mut State, error: Error) {
        let Some(freezing) = self.freezing.take() else {
            return;
        };
        state.begin_the_next_live_stretch();
        self.cast(false, self.cast_bounds);
        self.let_go(state);
        self.settle(freezing.job);
        reply(freezing.answer, Err(error));
    }

    pub(super) fn release(&mut self, state: &mut State, reason: &str) {
        self.fail_freeze(state, Error::new(ErrorCode::Conflict, reason));
        if state.thaw() {
            self.in_picture = None;
            self.stop_looking("画面が変わりました。今の画面でもう一度選んでください");
            self.let_go(state);
        }
    }

    fn is_watched_live(&self, state: &State) -> bool {
        let shows_the_document = !self.arriving.contains_key(&self.main_frame);
        let is_being_frozen = self.freezing.as_ref().is_some_and(|f| f.has_begun);
        let is_live = state.frozen.is_none() && !is_being_frozen;
        is_live && state.is_watched() && shows_the_document
    }

    pub(super) fn follow_watchers(&mut self, state: &State) {
        let is_watched_live = self.is_watched_live(state);
        if !is_watched_live {
            self.awaited_picture = None;
        }
        let is_wanted = is_watched_live && self.unanswered_resizes.is_empty();
        let most = if state.is_filmed() {
            MAX_IMAGE_SIDE
        } else {
            MAX_FRAME_SIDE
        };
        let Viewport { width, height, .. } = state.viewport;
        let bounds = (width.min(most), height.min(most));
        if self.cast.is_on() && bounds != self.cast_bounds {
            self.stop_the_cast();
        } else {
            self.cast(is_wanted, bounds);
        }
    }

    fn cast(&mut self, wanted: bool, bounds: (u32, u32)) {
        if wanted && self.cast == Cast::Off {
            self.cast = Cast::Starting;
            self.cast_bounds = bounds;
            self.newest_cast = self.number();
            let params = json!({
                "format": "jpeg",
                "quality": JPEG_QUALITY,
                "maxWidth": bounds.0,
                "maxHeight": bounds.1,
            });
            let started = Then::CastStarted(self.newest_cast);
            self.send("Page.startScreencast", params, None, started);
        } else if !wanted && self.cast.is_on() {
            self.stop_the_cast();
        }
    }

    fn stop_the_cast(&mut self) {
        self.cast = Cast::Stopping;
        self.send("Page.stopScreencast", json!({}), None, Then::CastStopped);
    }

    fn on_cast_started(&mut self, state: &mut State, cast: u64, answer: Result<Value>) {
        if cast != self.newest_cast || !self.cast.is_on() {
            return;
        }
        let Err(error) = answer else {
            return self.on_running_cast(state);
        };
        self.cast = Cast::refused();
        if let Some(awaited) = &mut self.awaited_picture {
            awaited.refused_start = Some(error);
        }
    }

    fn on_running_cast(&mut self, state: &mut State) {
        self.cast = Cast::Running;
        self.awaited_picture = None;
        state.has_a_picture_again();
    }

    fn on_cast_stopped(&mut self, state: &State, answer: Result<Value>) {
        self.cast = match answer {
            Ok(_) => Cast::Off,
            Err(_) => Cast::refused(),
        };
        if let Some(awaited) = &mut self.awaited_picture {
            awaited.refused_stop = answer.err();
        }
        self.follow_watchers(state);
    }

    fn await_a_picture_anew(&mut self, state: &mut State) {
        self.awaited_picture = None;
        state.no_picture = None;
    }

    fn follow_the_cast(&mut self, state: &mut State, now: Instant) {
        let is_refused = matches!(self.cast, Cast::Refused { .. });
        if matches!(self.cast, Cast::Refused { again } if now >= again) {
            self.stop_the_cast();
        }
        if self.cast == Cast::Running || !self.is_watched_live(state) {
            return self.await_a_picture_anew(state);
        }
        let limit = self.limits.picture;
        let awaited = self
            .awaited_picture
            .get_or_insert_with(|| AwaitedPicture::from(now, limit));
        if is_refused {
            awaited.silent_since = now;
        } else if now >= awaited.silent_since + limit / 2 {
            awaited.forget_the_refusals();
        }
        state.no_picture = (now >= awaited.due).then(|| awaited.reason());
    }

    fn look_at_the_boxes(&mut self, state: &mut State, now: Instant) {
        let number = self.last_number + 1;
        let nodes = state.begin_a_look_at_the_boxes(number, now, now + self.limits.answer);
        if nodes.is_empty() {
            return;
        }
        self.last_number = number;
        for node in nodes {
            let then = Then::BoxSeen { look: number, node };
            let params = json!({"backendNodeId": node});
            self.send("DOM.getBoxModel", params, None, then);
        }
    }

    pub(super) fn tick(&mut self, state: &mut State, now: Instant) {
        self.look_at_the_boxes(state, now);
        for (step, error) in std::mem::take(&mut self.unsent) {
            self.on_step(state, step, Err(error));
        }
        self.close_the_popups_that_are_due(now);
        self.send_the_releases_that_are_due();
        self.follow_the_cast(state, now);
        self.follow_the_title(state, now);
        self.ask_whether_the_page_answers(now);
        let is_late = |child: &Child| matches!(child.progress, Progress::Guarding { until, .. } if now >= until);
        if self.children.values().any(is_late) {
            self.leave_unguarded(state);
        }
        let late: Vec<u64> = self
            .jobs
            .iter()
            .filter(|(_, job)| job.answer.is_some() && now >= job.until)
            .map(|(&number, _)| number)
            .collect();
        let is_given_up = |(job, request): &(u64, Request)| {
            late.contains(job) && is_input_of(state.live, request)
        };
        if self.waiting.iter().any(is_given_up) {
            self.begin_the_next_live_stretch(state);
        }
        for number in late {
            let result = match self.jobs[&number].when_late {
                WhenLate::NotStarted => Err(Error::new(
                    ErrorCode::Conflict,
                    "前の操作が終わらないため、この操作は実行しませんでした",
                )),
                WhenLate::ShowSession => Ok(plain(Reply::Session(Box::new(state.view())))),
                WhenLate::Timeout => Err(Error::new(
                    ErrorCode::Timeout,
                    "ページが時間内に応答しませんでした",
                )),
                WhenLate::Unknown => Err(Error::new(
                    ErrorCode::OutcomeUnknown,
                    "ページが時間内に応答しませんでした。操作は実行された可能性があります",
                )),
            };
            self.finish(number, result);
            if self.is_evaluating(number) {
                let nothing = json!({"expression": "0"});
                let then = Then::GoesOnAfter(number);
                self.send("Runtime.evaluate", nothing, None, then);
            }
        }
        if let Some(freezing) = self.freezing.as_ref().filter(|f| now >= f.until) {
            let error = if self.awaits_a_document() {
                Error::new(
                    ErrorCode::Timeout,
                    "ページの読み込みが続いているため、固定できませんでした。読み込みが終わってからもう一度固定してください",
                )
            } else if freezing.has_begun {
                Error::new(
                    ErrorCode::Timeout,
                    "ページの画像を時間内に取得できませんでした",
                )
            } else {
                Error::new(
                    ErrorCode::Conflict,
                    "前の操作が終わらないため、ページを固定できませんでした",
                )
            };
            self.fail_freeze(state, error);
        }
        self.capture_what_was_missed(now);
        self.stop_waiting_for_a_frame(state, now);
        let is_wanted = |job| self.is_wanted(job);
        let is_late = self.dropping.as_ref().is_some_and(|d| !is_wanted(d.job));
        if let Some(late) = self.dropping.take_if(|_| is_late) {
            self.end_watch(late.watches.map(|(session, _)| session), None);
        }
        self.start_waiting(state);
        self.drop_late_look();
        self.drop_a_late_trial(state);
        let is_wanted = |job| self.is_wanted(job);
        if self.searching.as_ref().is_some_and(|s| !is_wanted(s.job)) {
            self.searching = None;
        }
        self.start_looking(state);
        self.advance_freeze(state);
    }

    pub(super) fn on_answer(&mut self, state: &mut State, id: CallId, answer: Result<Value>) {
        if let Some(Sent { step, .. }) = self.steps.remove(&id) {
            self.on_step(state, step, answer);
        }
    }

    fn on_step(&mut self, state: &mut State, Step { job, then }: Step, answer: Result<Value>) {
        if let Some(job) = job.and_then(|job| self.jobs.get_mut(&job)) {
            job.unanswered -= 1;
        }
        if let Then::Uploaded { chooser: Some(id) } = then
            && answer.is_ok()
        {
            self.close_file_chooser_numbered(state, id);
        }
        match (then, job) {
            (Then::Guarded(child), _) => self.on_guarded(state, &child, &answer),
            (Then::PopupGuarded(popup), _) => self.on_guarded_popup(&popup, answer.is_ok()),
            (Then::PopupClosed(popup), _) => self.on_closed_popup(&popup, answer.is_ok()),
            (Then::PopupRan(popup), _) => self.on_popup_that_ran(&popup, answer.is_ok()),
            (Then::Released { parent, session }, _) => {
                let params = json!({"sessionId": session});
                self.tell(parent.as_deref(), "Target.detachFromTarget", params);
            }
            (Then::ShowHistory(loaded), _) => self.on_history(state, loaded, answer),
            (Then::CastStarted(cast), _) => self.on_cast_started(state, cast, answer),
            (Then::CastStopped, _) => self.on_cast_stopped(state, answer),
            (Then::BoxSeen { look, node }, _) => {
                let rect = answer.ok().and_then(|model| inspect::border_in(&model));
                state.see_the_box(look, node, rect);
            }
            (Then::Stopped { begun, child }, _) => {
                if let Err(error) = answer {
                    self.on_not_stopped(state, begun, child, error);
                }
            }
            (Then::Hold(number), _) => self.go_on_holding(state, number, Some(answer)),
            (Then::LetGo, _) => {
                if let Err(error) = answer {
                    let failed = "ページの固定を解除できませんでした。ブラウザを再起動してください";
                    let error = keeping_cause(error, ErrorCode::Unavailable, failed);
                    state.recorder.note(Level::Error, &error.message);
                }
            }
            (
                Then::SelectionRead {
                    copying,
                    live,
                    elsewhere,
                },
                Some(job),
            ) => self.on_selection(state, job, copying, live, elsewhere, answer),
            (Then::GoesOnAfter(evaluation), _) => {
                if answer.is_ok() {
                    self.forget(evaluation);
                }
            }
            (Then::HearsOfLeaving, _) => self.leaving = None,
            (Then::Look, Some(job)) => self.on_look(state, job, answer),
            (Then::Search, Some(job)) => self.on_search(state, job, answer),
            (Then::Try, Some(job)) => self.on_trial(state, job, answer),
            (Then::Ask, Some(job)) => {
                if let Some(asking) = self.asking.remove(&job)
                    && self.is_wanted(job)
                {
                    self.go_on_asking(job, asking, Some(answer));
                }
            }
            (
                Then::Dropped {
                    taker: Some(taker), ..
                },
                Some(job),
            ) => match answer {
                Ok(_) => self.ask_what_was_taken(job, taker),
                Err(error) => {
                    self.end_watch(Some(taker.session), Some(taker.watch));
                    self.finish(job, Err(refusal(&Then::Nothing, error)));
                }
            },
            (
                Then::Taken(Taker {
                    chooser, session, ..
                }),
                _,
            ) => {
                if answer.is_ok_and(|answer| answer["result"]["value"] == true) {
                    self.close_file_chooser_numbered(state, chooser);
                }
                self.end_watch(Some(session), None);
            }
            (Then::DropPlace, Some(job)) => {
                if let Some(dropping) = self.dropping.take_if(|dropping| dropping.job == job)
                    && self.is_wanted(job)
                {
                    self.go_on_dropping(state, dropping, Some(answer));
                }
            }
            (Then::Navigated(request), job) => self.on_navigated(state, job, request, answer),
            (Then::Resized(viewport), Some(job)) => self.on_resized(state, job, viewport, answer),
            (Then::Connected(connection), Some(job)) => {
                self.on_connected(state, job, connection, answer);
            }
            (Then::Appeared(appearance), Some(job)) => {
                self.on_appeared(state, job, appearance, answer);
            }
            (then @ (Then::CaptureAll | Then::Captured { .. }), Some(job))
                if answer.as_ref().is_err_and(is_between_two_documents) && self.is_wanted(job) =>
            {
                if let Some(job) = self.jobs.get_mut(&job) {
                    job.unanswered += 1;
                }
                self.missed_captures.push(MissedCapture {
                    job,
                    full_page: !matches!(then, Then::Captured { full_page: false }),
                    again: Instant::now() + CAPTURE_AGAIN_AFTER,
                });
            }
            (Then::BodyRead(read), Some(job))
                if answer.is_err()
                    && !read.is_so_far
                    && !read.entry.is_finished()
                    && self.is_wanted(job) =>
            {
                let read = BodyRead {
                    is_so_far: true,
                    ..*read
                };
                self.read_a_body(job, read);
            }
            (then, Some(job)) => match answer {
                Ok(answer) if self.is_wanted(job) => self.go_on(state, job, then, &answer),
                Ok(_) => {}
                Err(error) => {
                    let error = refusal(&then, error);
                    self.finish(job, Err(error));
                }
            },
            (_, None) => {}
        }
        if let Some(job) = job {
            self.settle(job);
        }
        self.start_looking(state);
        self.advance_freeze(state);
    }

    fn go_on(&mut self, state: &mut State, job: u64, then: Then, answer: &Value) {
        match then {
            Then::Evaluated => self.finish(job, evaluated(answer)),
            Then::Walk(step) => self.walk_to(state, job, step, answer),
            Then::Click {
                node,
                spot,
                button,
                count,
            } => self.search(
                job,
                Search::Aim(
                    inspect::aim_at(node, spot, self.main_frame.clone()),
                    button,
                    count,
                ),
            ),
            Then::ClickAt {
                point,
                button,
                count,
            } => {
                let screen = Screen::in_metrics(answer);
                if screen.shows(point) {
                    self.may_act(job);
                    self.click_at(job, point, button, count);
                } else {
                    self.finish(job, Err(outside(screen)));
                }
            }
            Then::Insert {
                text,
                submit,
                clear: true,
            } => self.replace(job, text, submit),
            Then::Insert { text, submit, .. } => self.insert(job, text, submit),
            Then::UploadPlace(giving) => {
                if let Err(error) = self.give(state, job, giving, &answer["node"]) {
                    self.finish(job, Err(error));
                }
            }
            Then::Submit => self.press_enter(job),
            Then::Width => {
                let width = Screen::in_metrics(answer).width;
                self.finish(job, Ok(plain(Reply::Value(json!(width)))));
            }
            Then::CaptureAll => {
                let size = &answer["cssContentSize"];
                let width = positive(&size["width"]).unwrap_or(state.viewport.width.into());
                let height = positive(&size["height"]).unwrap_or(state.viewport.height.into());
                let pixels = width.max(height) * f64::from(Viewport::SCALE);
                let params = json!({
                    "format": "png",
                    "captureBeyondViewport": true,
                    "clip": {
                        "x": 0,
                        "y": 0,
                        "width": width,
                        "height": height,
                        "scale": (f64::from(MAX_IMAGE_SIDE) / pixels).min(1.0),
                    },
                });
                self.capture(params, Some(job), Then::Captured { full_page: true });
            }
            Then::BodyRead(read) => self.finish(job, body_in(answer, *read)),
            Then::Captured { .. } => {
                let shot = picture_in(answer).and_then(|picture| shot_of(state, picture));
                self.finish(job, shot);
            }
            Then::FindingScrolledTo(finding) => {
                let scroll = &answer["result"]["value"];
                let scroll = scroll[0].as_f64().zip(scroll[1].as_f64());
                let then = Then::FindingCaptured { finding, scroll };
                self.capture(json!({"format": "png"}), Some(job), then);
            }
            Then::FindingCaptured { finding, scroll } => {
                let reported =
                    picture_in(answer).and_then(|picture| report(state, picture, *finding, scroll));
                self.finish(job, reported);
            }
            Then::Nothing
            | Then::Uploaded { .. }
            | Then::DropPlace
            | Then::Dropped { .. }
            | Then::Taken(_)
            | Then::Guarded(_)
            | Then::PopupGuarded(_)
            | Then::PopupClosed(_)
            | Then::PopupRan(_)
            | Then::Released { .. }
            | Then::ShowHistory(_)
            | Then::Navigated(_)
            | Then::SelectionRead { .. }
            | Then::GoesOnAfter(_)
            | Then::HearsOfLeaving
            | Then::Stopped { .. }
            | Then::Hold(_)
            | Then::LetGo
            | Then::Look
            | Then::Search
            | Then::Ask
            | Then::Try
            | Then::Resized(_)
            | Then::Connected(_)
            | Then::Appeared(_)
            | Then::CastStarted(_)
            | Then::BoxSeen { .. }
            | Then::CastStopped => {}
        }
    }

    fn walk_to(&mut self, state: &State, job: u64, step: HistoryStep, history: &Value) {
        let open = |entry: &Value| {
            policy::check(text_of(entry, "url"), state.file_root.as_deref()).is_ok()
        };
        let (before, after) = around_current(history);
        let entry = match step {
            HistoryStep::Back => before.iter().rev().find(|entry| open(entry)),
            _ => after.iter().find(|entry| open(entry)),
        };
        match entry {
            Some(entry) => {
                self.left_for_blank = false;
                self.may_act(job);
                self.send(
                    "Page.navigateToHistoryEntry",
                    json!({"entryId": entry["id"]}),
                    Some(job),
                    Then::Nothing,
                );
            }
            None => self.finish(
                job,
                Err(Error::new(
                    ErrorCode::NotFound,
                    if step == HistoryStep::Back {
                        "戻れるページがありません"
                    } else {
                        "進めるページがありません"
                    },
                )),
            ),
        }
    }

    fn goes_on_with_the_load_under_way(
        &mut self,
        job: Option<u64>,
        request: u64,
        answer: &Result<Value>,
    ) -> bool {
        let is_ignored = |answer: &Value| {
            answer["errorText"] == ABORTED
                && answer["loaderId"].is_null()
                && answer["isDownload"] != true
        };
        if request != self.navigation.request || !answer.as_ref().is_ok_and(is_ignored) {
            return false;
        }
        let Some(older) = self.navigation.same_address_under_way() else {
            return false;
        };
        let is_older = |step: &&mut Step| matches!(step.then, Then::Navigated(n) if n == older);
        let Some(step) = self
            .steps
            .values_mut()
            .map(|sent| &mut sent.step)
            .find(is_older)
        else {
            return false;
        };
        step.then = Then::Navigated(request);
        let older_job = std::mem::replace(&mut step.job, job);
        self.navigation.unanswered.remove(&older);
        if let Some(job) = job.and_then(|job| self.jobs.get_mut(&job)) {
            job.unanswered += 1;
        }
        if let Some(older_job) = older_job {
            if let Some(job) = self.jobs.get_mut(&older_job) {
                job.unanswered -= 1;
            }
            self.settle(older_job);
        }
        true
    }

    fn on_navigated(
        &mut self,
        state: &mut State,
        job: Option<u64>,
        request: u64,
        answer: Result<Value>,
    ) {
        if self.goes_on_with_the_load_under_way(job, request, &answer) {
            return state.replace_the_target();
        }
        let is_download = |answer: &Value| answer["isDownload"] == true;
        let (loader, is_given_up) = match &answer {
            Ok(answer) => (
                answer["loaderId"].as_str(),
                is_download(answer) || answer["errorText"] == ABORTED,
            ),
            Err(_) => (None, false),
        };
        let arrival = self.navigation.on_answer(request, loader, is_given_up);
        self.show_arrival(state, arrival);
        if request != self.navigation.request {
            return;
        }
        let answered = |page: &mut Self, result| {
            if let Some(job) = job {
                page.finish(job, result);
            }
        };
        let told_failure = match answer {
            Ok(answer) if is_download(&answer) => {
                Some("ダウンロードは許可していないため、開けませんでした".to_owned())
            }
            Ok(answer) => match text_of(&answer, "errorText") {
                "" => None,
                text => Some(explained(text)),
            },
            Err(error) => Some(error.message),
        };
        let is_told_of_a_failure = told_failure.is_some();
        let is_overtaken = self.navigation.has_failed();
        let failed = told_failure.or_else(|| is_overtaken.then(|| OVERTAKEN.to_owned()));
        let Some(failed) = failed else {
            if self.navigation.is_unanswered() {
                self.leaving = None;
                self.stay_in_document(state);
            }
            let view = plain(Reply::Session(Box::new(state.view())));
            return answered(self, Ok(view));
        };
        self.leaving = None;
        let reason = match (&self.refusal, &state.load) {
            (Some(refusal), _) => refusal.clone(),
            (None, Load::Failed { reason }) => reason.clone(),
            (None, _) => failed,
        };
        state.load = Load::Failed {
            reason: reason.clone(),
        };
        if is_told_of_a_failure {
            state.replace_the_target();
        }
        answered(self, Err(Error::new(ErrorCode::LoadFailed, reason)));
        self.navigation.on_failure();
        if let Some(reason) = self.refused_page.clone().filter(|_| !self.left_for_blank) {
            state.load = Load::Failed { reason };
            self.go_to_blank(state);
        }
    }

    fn stay_in_document(&mut self, state: &mut State) {
        let url = state.url.clone();
        if let Some(commit) = self.navigation.stop_waiting() {
            self.show_commit(state, &commit);
            state.url = url;
        }
        self.show_history();
    }

    fn show_history(&mut self) {
        if self.history.asked {
            self.history.stale = true;
            return;
        }
        self.history.asked = true;
        self.history.asked_at = Some(Instant::now());
        self.send(
            "Page.getNavigationHistory",
            json!({}),
            None,
            Then::ShowHistory(self.navigation.loaded()),
        );
    }

    fn on_history(&mut self, state: &mut State, loaded: Option<u64>, answer: Result<Value>) {
        self.history.asked = false;
        if let Ok(history) = answer {
            let open = |entry: &Value| {
                policy::check(text_of(entry, "url"), state.file_root.as_deref()).is_ok()
            };
            let (before, after) = around_current(&history);
            state.can_go_back = before.iter().any(open);
            state.can_go_forward = after.iter().any(open);
            let current = history["entries"].get(before.len());
            if self.navigation.is_shown()
                && let Some(current) =
                    current.filter(|entry| state.shows_a_blank_popup() || open(entry))
            {
                state.title = shown_title(text_of(current, "title"));
            }
        }
        let is_loaded = loaded.is_some() && loaded == self.navigation.loaded();
        if is_loaded && state.load == Load::Loading {
            state.load = Load::Loaded;
        }
        if std::mem::take(&mut self.history.stale) {
            self.show_history();
        }
    }

    pub(super) fn on_event(&mut self, state: &mut State, event: &CdpEvent) -> Option<String> {
        let params = &event.params;
        let from = event.session.as_deref();
        let from_page = from == Some(self.session.as_str());
        match event.method.as_str() {
            "Page.screencastFrame" => {
                self.tell(
                    from,
                    "Page.screencastFrameAck",
                    json!({"sessionId": params["sessionId"]}),
                );
                if from_page && self.cast.is_on() {
                    self.on_running_cast(state);
                    show_frame(state, params);
                    self.look_at_the_boxes(state, Instant::now());
                }
                return None;
            }
            "Runtime.bindingCalled" => {
                if params["name"] == STEP_BINDING
                    && let Ok(heard) = serde_json::from_str(text_of(params, "payload"))
                {
                    state.hear_a_step(heard, &self.hands);
                }
                return None;
            }
            "Fetch.requestPaused" => self.on_paused(state, from, params),
            "Target.attachedToTarget" => self.on_attached(state, from, params),
            "Target.detachedFromTarget" => {
                let gone = text_of(params, "sessionId");
                if gone == self.session {
                    return Some("ページが閉じられました".into());
                }
                let is_held = |hold: &Hold| hold.children.iter().any(|child| child == gone);
                let was_held = self.hold.as_ref().is_some_and(is_held);
                if let Some(frame) = self.children.get(gone).map(|child| child.target.clone()) {
                    self.on_lost_document(state, &frame);
                }
                self.forget_child(gone);
                self.forget_file_chooser_of_a_gone_frame(state);
                self.give_up_what_gone_documents_owe(state, None);
                if was_held {
                    self.on_frame_change(state);
                }
            }
            "Page.frameNavigated" if !from_page || !params["frame"]["parentId"].is_null() => {
                let frame = &params["frame"];
                self.on_lost_document(state, text_of(frame, "id"));
                let is_its_root = |session: &&str| {
                    let child = self.children.get(*session);
                    child.is_some_and(|child| frame["id"] == child.target.as_str())
                };
                if let Some(moved) = from.filter(is_its_root) {
                    self.give_up_what_gone_documents_owe(state, Some(moved));
                }
                self.expect_arrival(text_of(frame, "id"), from, frame["loaderId"].as_str());
                self.on_frame_change(state);
            }
            "Page.lifecycleEvent" => self.on_lifecycle(state, from, params),
            "Page.frameStoppedLoading" | "Page.frameDetached" => {
                if event.method == "Page.frameDetached" {
                    let frame = text_of(params, "frameId");
                    if params["reason"] == "swap" {
                        self.on_lost_document(state, frame);
                    } else {
                        self.on_lost_frame(state, frame);
                    }
                }
                self.on_arrival(state, text_of(params, "frameId"), from);
                if from_page {
                    self.on_page_event(state, &event.method, params);
                }
            }
            "Target.targetCrashed" if text_of(params, "targetId") == self.target => {
                return Some("ページがクラッシュしました".into());
            }
            "Inspector.targetCrashed" if from_page => {
                return Some("ページがクラッシュしました".into());
            }
            "Target.targetInfoChanged" => {
                let info = &params["targetInfo"];
                let title = text_of(info, "title");
                if text_of(info, "targetId") == self.target && title != self.title_seen {
                    self.title_seen = title.to_owned();
                    self.show_history();
                }
            }
            "Page.javascriptDialogOpening" => {
                let kind = text_of(params, "type");
                let message = text_of(params, "message");
                let accept = kind == "beforeunload"
                    || kind == "confirm" && from_page && self.takes_the_one_to_accept(message);
                let how = json!({"accept": accept});
                self.tell(from, "Page.handleJavaScriptDialog", how);
                state.recorder.on_dialog(kind, message, accept);
            }
            "Target.targetCreated" => {
                let info = &params["targetInfo"];
                let target = text_of(info, "targetId");
                if info["type"] == "page" && target != self.target {
                    self.other_pages.insert(target.to_owned());
                }
            }
            "Target.targetDestroyed" => {
                let gone = text_of(params, "targetId");
                self.closing_popups.retain(|_, popup| popup.target != gone);
                if self.other_pages.remove(text_of(params, "targetId")) {
                    self.take_the_screen_back();
                }
            }
            "Browser.downloadWillBegin" => state.recorder.note(
                Level::Warning,
                &format!(
                    "ダウンロードは許可していないため、止めました: {}",
                    shown_url(text_of(params, "url"))
                ),
            ),
            "Page.fileChooserOpened" => self.on_file_chooser(state, from, params),
            "Page.windowOpen" => self.popup_url = Some(text_of(params, "url").to_owned()),
            method if from_page => self.on_page_event(state, method, params),
            _ => {}
        }
        state.recorder.on_event(event);
        None
    }

    fn takes_the_one_to_accept(&mut self, message: &str) -> bool {
        let mut pressing = self
            .jobs
            .values_mut()
            .filter(|job| job.has_pressed && job.answer.is_some());
        pressing.any(|job| {
            let is_it = |wanted: &mut String| wanted == message;
            job.confirm_to_accept.take_if(is_it).is_some()
        })
    }

    fn on_page_event(&mut self, state: &mut State, method: &str, params: &Value) {
        let of_main_frame = params["frameId"] == self.main_frame.as_str();
        match method {
            "Page.frameNavigated" => self.on_commit(state, params),
            "Page.navigatedWithinDocument" if of_main_frame => {
                let url = text_of(params, "url");
                let has_failed = self.navigation.has_failed() && !self.left_for_blank;
                if policy::check(url, state.file_root.as_deref()).is_ok()
                    && self.navigation.on_address(url)
                {
                    state.url = url.to_owned();
                    if has_failed {
                        state.load = Load::Loading;
                        state.replace_the_target();
                    }
                }
                self.show_history();
            }
            "Page.frameStartedLoading" if of_main_frame && !self.left_for_blank => {
                self.navigation.on_start();
                if self.navigation.is_shown() {
                    state.load = Load::Loading;
                }
            }
            "Page.loadEventFired" => self.on_loaded(state),
            "Page.frameStoppedLoading" if of_main_frame => self.on_loaded(state),
            "Network.requestWillBeSent" if of_main_frame && params["type"] == "Document" => {
                let request = text_of(params, "requestId").to_owned();
                if !self.documents_under_way.contains(&request) {
                    keep_newest(&mut self.documents_under_way, &request);
                }
                self.main_request = Some(request);
                self.failure = None;
            }
            "Network.loadingFailed" => {
                let request = text_of(params, "requestId");
                if self.main_request.take_if(|main| main == request).is_some() {
                    self.failure = Some(explained(text_of(params, "errorText")));
                }
                if self.no_longer_awaits(request) {
                    state.replace_the_target();
                }
            }
            _ => {}
        }
    }

    fn no_longer_awaits(&mut self, document: &str) -> bool {
        let under_way = &mut self.documents_under_way;
        let place = under_way.iter().position(|known| known == document);
        place.and_then(|place| under_way.remove(place)).is_some()
    }

    fn on_loaded(&mut self, state: &mut State) {
        self.arriving.remove(&self.main_frame);
        self.follow_watchers(state);
        self.navigation.on_load();
        if state.load == Load::Loading && self.navigation.loaded().is_some() {
            self.show_history();
        }
    }

    fn on_commit(&mut self, state: &mut State, params: &Value) {
        state.begin_another_document();
        text_of(&params["frame"], "id").clone_into(&mut self.main_frame);
        self.arriving.clear();
        self.leaving = None;
        self.main_request
            .take_if(|request| request == loader_in(params));
        self.no_longer_awaits(loader_in(params));
        if !is_restored(params) {
            let frame = self.main_frame.clone();
            let session = self.session.clone();
            self.expect_arrival(&frame, Some(&session), Some(loader_in(params)));
        }
        self.await_a_picture_anew(state);
        self.stop_acting(state, LEAVES);
        self.close_file_chooser(state);
        if let Some(dropping) = self.dropping.take() {
            self.give_the_drop_up(dropping);
        }
        self.typing = None;
        self.release(state, "ページが別のアドレスへ移動しました");
        self.stop_looking("ページが別のアドレスへ移動したため、要素を調べられませんでした");
        self.refused_page = None;
        let is_refused = is_refused(state, params);
        let arrival = self.navigation.on_commit(params.clone(), is_refused);
        if arrival.is_some() {
            self.show_arrival(state, arrival);
        } else if self.navigation.has_failed() {
            self.show_history();
        } else if state.load == Load::Loaded {
            state.load = Load::Loading;
        }
        self.begin_the_next_live_stretch(state);
        self.photograph_the_new_document();
        self.trials_end_with_their_document(state);
        self.give_up_the_findings_of_the_last_document();
    }

    fn show_arrival(&mut self, state: &mut State, arrival: Option<Arrival>) {
        match arrival {
            Some(Arrival::Page(commit)) => self.show_commit(state, &commit),
            Some(Arrival::Overtaken) => {
                if !matches!(state.load, Load::Failed { .. }) {
                    state.load = Load::Failed {
                        reason: OVERTAKEN.to_owned(),
                    };
                }
                self.show_history();
            }
            None => {}
        }
    }

    fn show_commit(&mut self, state: &mut State, params: &Value) {
        let frame = &params["frame"];
        let url = committed_url(params);
        let unreachable = text_of(frame, "unreachableUrl");
        let failure = self.refusal.take().or(self.failure.take());
        if !unreachable.is_empty() {
            self.left_for_blank = false;
            if policy::check(unreachable, state.file_root.as_deref()).is_ok() {
                state.url = unreachable.to_owned();
            }
            match failure {
                Some(reason) => state.load = Load::Failed { reason },
                None if matches!(state.load, Load::Failed { .. }) => {}
                None => {
                    state.load = Load::Failed {
                        reason: explained(""),
                    };
                }
            }
        } else if is_blank(&url) {
            if state.load == Load::Loading {
                state.load = Load::Blank;
            }
        } else {
            match policy::check(&url, state.file_root.as_deref()) {
                Ok(()) => {
                    self.left_for_blank = false;
                    state.url = url;
                    state.title.clear();
                    state.load = Load::Loading;
                }
                Err(refusal) => {
                    let scheme = url.split(':').next().unwrap_or_default();
                    let reason = if scheme == "file" {
                        refusal.message
                    } else {
                        format!(
                            "ページが表示できない種類のアドレスへ移動しました（{}:）",
                            super::devtools::short(scheme, 32)
                        )
                    };
                    self.leave(state, &reason);
                    self.refused_page = Some(reason);
                }
            }
        }
        self.show_history();
    }

    fn leave(&mut self, state: &mut State, reason: &str) {
        self.release(state, reason);
        state.load = Load::Failed {
            reason: reason.to_owned(),
        };
        state.recorder.note(Level::Error, reason);
        if !self.left_for_blank || !self.navigation.is_unanswered() {
            self.go_to_blank(state);
        }
    }

    fn go_to_blank(&mut self, state: &State) {
        self.left_for_blank = true;
        self.navigate(state, BLANK, None);
    }

    fn has_session(&self, params: &Value) -> bool {
        let frame = text_of(params, "frameId");
        frame == self.main_frame || self.children.values().any(|child| child.target == frame)
    }

    fn on_paused(&mut self, state: &mut State, from: Option<&str>, params: &Value) {
        let url = text_of(&params["request"], "url");
        let id = &params["requestId"];
        let Err(refusal) = policy::check(url, state.file_root.as_deref()) else {
            let is_answered = ["responseStatusCode", "responseErrorReason"]
                .iter()
                .any(|answer| !params[answer].is_null());
            let holds_back_commands = state.frozen.is_none() && self.has_session(params);
            if is_answered && self.is_still(state) && !holds_back_commands {
                return self.withheld.push(Withheld {
                    session: from.map(str::to_owned),
                    request: id.clone(),
                });
            }
            return self.tell(from, "Fetch.continueRequest", json!({"requestId": id}));
        };
        self.tell(
            from,
            "Fetch.failRequest",
            json!({"requestId": id, "errorReason": "AccessDenied"}),
        );
        let is_page = from == Some(self.session.as_str())
            && params["resourceType"] == "Document"
            && params["frameId"] == self.main_frame.as_str();
        if is_page {
            self.refusal = Some(refusal.message.clone());
        }
        state.recorder.note(
            Level::Error,
            &format!(
                "ファイルの読み込みを止めました: {}（{}）",
                shown_url(url),
                refusal.message
            ),
        );
    }

    fn on_guarded(&mut self, state: &mut State, session: &str, answer: &Result<Value>) {
        let Some(child) = self.children.get_mut(session) else {
            return;
        };
        let Progress::Guarding { unconfirmed, .. } = &mut child.progress else {
            return;
        };
        if answer.is_err() {
            return self.leave_unguarded(state);
        }
        *unconfirmed -= 1;
        if *unconfirmed == 0 {
            child.progress = Progress::Guarded;
            if !self.is_still(state) {
                self.start_guarded_children();
            }
        }
    }

    fn on_guarded_popup(&mut self, session: &str, is_confirmed: bool) {
        let Some(popup) = self.closing_popups.get_mut(session) else {
            return;
        };
        if popup.unconfirmed == 0 {
            return;
        }
        popup.unconfirmed -= 1;
        if !is_confirmed {
            popup.run = Run::Over;
        }
        if popup.unconfirmed == 0 {
            self.close_the_popup(session);
        }
    }

    fn close_the_popup(&mut self, session: &str) {
        let Some(popup) = self.closing_popups.get_mut(session) else {
            return;
        };
        popup.close_at = None;
        let close = json!({"targetId": popup.target});
        if popup.run == Run::WithTheEnd {
            return self.close_and_run_the_popup(session, close);
        }
        let step = Step {
            job: None,
            then: Then::PopupClosed(session.to_owned()),
        };
        self.send_to(None, "Target.closeTarget", close, step);
    }

    fn close_and_run_the_popup(&mut self, session: &str, close: Value) {
        let close = Order {
            session: None,
            method: "Target.closeTarget",
            params: close,
        };
        let run = Order {
            session: Some(session),
            method: "Runtime.runIfWaitingForDebugger",
            params: json!({}),
        };
        let sent = self.cdp.send_both(close, run);
        let Some(popup) = self.closing_popups.get_mut(session) else {
            return;
        };
        let Ok([closed, ran]) = sent else {
            popup.close_at = Some(Instant::now() + CLOSE_AGAIN_AFTER);
            return;
        };
        popup.run = Run::Asked;
        for (id, session_of_the_order, then) in [
            (closed, None, Then::PopupClosed(session.to_owned())),
            (
                ran,
                Some(session.to_owned()),
                Then::PopupRan(session.to_owned()),
            ),
        ] {
            let step = Step { job: None, then };
            let session = session_of_the_order;
            self.steps.insert(id, Sent { session, step });
        }
    }

    fn on_closed_popup(&mut self, session: &str, is_closed: bool) {
        let Some(popup) = self.closing_popups.get_mut(session) else {
            return;
        };
        popup.is_closed = is_closed;
        if !is_closed {
            popup.close_at = Some(Instant::now() + CLOSE_AGAIN_AFTER);
        }
        self.forget_a_popup_that_is_over(session);
    }

    fn run_the_popup(&mut self, session: &str) {
        if let Some(popup) = self.closing_popups.get_mut(session) {
            popup.run = Run::Asked;
        }
        let step = Step {
            job: None,
            then: Then::PopupRan(session.to_owned()),
        };
        let goes_on = "Runtime.runIfWaitingForDebugger";
        self.send_to(Some(session), goes_on, json!({}), step);
    }

    fn on_popup_that_ran(&mut self, session: &str, has_run: bool) {
        if let Some(popup) = self.closing_popups.get_mut(session) {
            let is_over = has_run || Instant::now() >= popup.until;
            popup.run = if is_over { Run::Over } else { Run::Due };
        }
        self.forget_a_popup_that_is_over(session);
    }

    fn forget_a_popup_that_is_over(&mut self, session: &str) {
        let is_over = |popup: &ClosingPopup| popup.is_closed && popup.run == Run::Over;
        if self.closing_popups.get(session).is_some_and(is_over) {
            self.closing_popups.remove(session);
        }
    }

    fn close_the_popups_that_are_due(&mut self, now: Instant) {
        let mut due = Vec::new();
        for (session, popup) in &mut self.closing_popups {
            if popup.unconfirmed > 0 && now >= popup.until {
                popup.unconfirmed = 0;
                popup.run = Run::Over;
                due.push(session.clone());
            } else if popup.close_at.is_some_and(|at| now >= at) {
                due.push(session.clone());
            }
        }
        for session in due {
            self.close_the_popup(&session);
        }
        let waits = |(_, popup): &(&String, &ClosingPopup)| popup.run == Run::Due;
        let waiting = self.closing_popups.iter().filter(waits);
        for session in waiting.map(|(id, _)| id.clone()).collect::<Vec<_>>() {
            self.run_the_popup(&session);
        }
    }

    fn send_the_releases_that_are_due(&mut self) {
        for release in std::mem::take(&mut self.releases_due) {
            let refused_before = self.unsent.len();
            for (method, params) in input_calls(&release) {
                self.send(method, params, None, Then::Nothing);
            }
            if self.unsent.len() > refused_before {
                self.releases_due.push(release);
            }
        }
    }

    pub(super) fn give_the_place_to_another_tab(&mut self, state: &mut State) {
        while let Some((button, (x, y))) = self.held_buttons.pop() {
            let release = InputEvent::Release {
                x,
                y,
                button,
                count: 1,
                held: self.held_buttons.iter().map(|(held, _)| *held).collect(),
                mods: Mods::default(),
            };
            self.releases_due.push(release);
        }
        self.send_the_releases_that_are_due();
        state.begin_the_next_live_stretch();
    }

    fn leave_unguarded(&mut self, state: &mut State) {
        self.children
            .retain(|_, child| !matches!(child.progress, Progress::Guarding { .. }));
        self.leave(
            state,
            "フレームのファイルアクセスを制限できないため、ページを閉じました",
        );
    }

    fn forget_child(&mut self, session: &str) {
        self.children.remove(session);
        self.withheld
            .retain(|withheld| withheld.session.as_deref() != Some(session));
        self.arriving
            .retain(|_, arriving| arriving.session.as_deref() != Some(session));
        if let Some(hold) = &mut self.hold {
            hold.children.retain(|child| child != session);
        }
        let inside: Vec<String> = self
            .children
            .iter()
            .filter(|(_, child)| child.parent.as_deref() == Some(session))
            .map(|(inner, _)| inner.clone())
            .collect();
        for inner in inside {
            self.forget_child(&inner);
        }
    }

    fn on_attached(&mut self, state: &mut State, from: Option<&str>, params: &Value) {
        let info = &params["targetInfo"];
        let (session, target) = (text_of(params, "sessionId"), text_of(info, "targetId"));
        if session == self.session {
            return;
        }
        let detach = json!({"sessionId": session});
        if target == self.target || self.children.values().any(|known| known.target == target) {
            return self.tell(from, "Target.detachFromTarget", detach);
        }
        match text_of(info, "type") {
            "iframe" => {
                let guards = guards();
                let progress = Progress::Guarding {
                    unconfirmed: guards.len(),
                    until: Instant::now() + self.limits.answer,
                };
                let child = Child {
                    parent: from.map(str::to_owned),
                    target: target.to_owned(),
                    progress,
                };
                self.children.insert(session.to_owned(), child);
                self.expect_arrival(target, Some(session), None);
                if state.frozen.is_none() {
                    self.start_over();
                }
                for (method, params) in guards {
                    let step = Step {
                        job: None,
                        then: Then::Guarded(session.to_owned()),
                    };
                    self.send_to(Some(session), method, params, step);
                }
                for (method, params) in events() {
                    self.tell(Some(session), method, params);
                }
                if self.connection != Connection::Online {
                    let conditions = conditions_of(self.connection);
                    self.tell(Some(session), IMITATES, conditions);
                }
                if self.appearance != Appearance::default() {
                    let features = features_of(self.appearance);
                    self.tell(Some(session), PRETENDS, features);
                }
            }
            "page" => {
                let guards = guards();
                let popup = ClosingPopup {
                    target: target.to_owned(),
                    unconfirmed: guards.len(),
                    run: Run::WithTheEnd,
                    until: Instant::now() + self.limits.answer,
                    close_at: None,
                    is_closed: false,
                };
                self.closing_popups.insert(session.to_owned(), popup);
                for (method, params) in guards {
                    let step = Step {
                        job: None,
                        then: Then::PopupGuarded(session.to_owned()),
                    };
                    self.send_to(Some(session), method, params, step);
                }
                self.other_pages.insert(target.to_owned());
                let opened = self.popup_url.take();
                if info["subtype"].is_null() {
                    let url = match text_of(info, "url") {
                        "" | BLANK => opened.unwrap_or_else(|| BLANK.to_owned()),
                        url => url.to_owned(),
                    };
                    state.recorder.note(
                        Level::Warning,
                        &format!("ポップアップを閉じました: {}", shown_url(&url)),
                    );
                }
            }
            _ => {
                let step = Step {
                    job: None,
                    then: Then::Released {
                        parent: from.map(str::to_owned),
                        session: session.to_owned(),
                    },
                };
                let goes_on = "Runtime.runIfWaitingForDebugger";
                self.send_to(Some(session), goes_on, json!({}), step);
            }
        }
    }
}

fn is_refused(state: &State, commit: &Value) -> bool {
    let (frame, url) = (&commit["frame"], committed_url(commit));
    text_of(frame, "unreachableUrl").is_empty()
        && !is_blank(&url)
        && policy::check(&url, state.file_root.as_deref()).is_err()
}

fn committed_url(commit: &Value) -> String {
    let frame = &commit["frame"];
    format!("{}{}", text_of(frame, "url"), text_of(frame, "urlFragment"))
}

fn shot_of(state: &mut State, picture: Picture) -> Result<Answer> {
    let id = state.shots.next_id()?;
    let path = state.store_shot(id, "page", &picture.png)?;
    Ok(Answer {
        reply: Reply::Shot(Shot {
            path,
            width: picture.width,
            height: picture.height,
            trial: state.trial.clone(),
        }),
        blob: picture.png,
    })
}

const RAISED_NOTHING: &str = "注釈を付けていません。あとでもう一度実行してください";

fn scroll_to(x: f64, y: f64) -> Value {
    let expression = format!(
        "(() => {{
            const isThere = Math.abs(scrollX - {x}) < 1 && Math.abs(scrollY - {y}) < 1;
            if (!isThere) scrollTo({{ left: {x}, top: {y}, behavior: 'instant' }});
            return [scrollX, scrollY];
        }})()"
    );
    json!({ "expression": expression, "returnByValue": true })
}

fn elsewhere(reason: String, outcome: &str) -> Error {
    Error::new(ErrorCode::Conflict, format!("{reason}。{outcome}"))
}

pub(super) fn may_report(state: &State, frame: &FrozenFrame) -> Result<()> {
    let outcome =
        "報告していません。合わせてからもう一度実行するか、--no-picture で言葉だけを伝えてください";
    shows_the_same(state, frame, Speaker::Agent, outcome)
}

pub(super) fn shows_the_same(
    state: &State,
    frame: &FrozenFrame,
    by: Speaker,
    outcome: &str,
) -> Result<()> {
    is_loaded(state, outcome)?;
    if state.viewport != frame.viewport {
        let wanted = frame.viewport.name();
        let way = match by {
            Speaker::Agent => format!("（viewport {wanted} で合わせられます）"),
            Speaker::Person => String::new(),
        };
        let reason = format!(
            "注釈は画面サイズ {wanted} に付いていますが、このタブは {} です{way}",
            state.viewport.name(),
        );
        return Err(elsewhere(reason, outcome));
    }
    if state.appearance != frame.appearance {
        let told = |appearance: Appearance| match appearance.told().join("、") {
            told if told.is_empty() => "ブラウザの設定のまま".into(),
            told => told,
        };
        let way = match by {
            Speaker::Agent => format!("（{} で合わせられます）", frame.appearance.command()),
            Speaker::Person => String::new(),
        };
        let reason = format!(
            "注釈の画面の表示条件は「{}」ですが、このタブは「{}」です{way}",
            told(frame.appearance),
            told(state.appearance),
        );
        return Err(elsewhere(reason, outcome));
    }
    shows_the_page(state, frame, by, outcome)
}

fn is_loaded(state: &State, outcome: &str) -> Result<()> {
    if state.shown_load() == Load::Loaded {
        return Ok(());
    }
    let reason = "このタブのページは読み込みを終えていません".into();
    Err(elsewhere(reason, outcome))
}

pub(super) fn shows_the_page(
    state: &State,
    frame: &FrozenFrame,
    by: Speaker,
    outcome: &str,
) -> Result<()> {
    is_loaded(state, outcome)?;
    let (annotated, shown) = (path_in(&frame.url).to_owned(), state.shown_address());
    if annotated != path_in(&shown) {
        let way = match by {
            Speaker::Agent => "（open で開くか、--tab で選べます）",
            Speaker::Person => "",
        };
        let reason = format!(
            "注釈は {} に付いていますが、このタブは {} です{way}",
            short(&annotated, MAX_NAME_CHARS),
            short(path_in(&shown), MAX_NAME_CHARS),
        );
        return Err(elsewhere(reason, outcome));
    }
    Ok(())
}

fn report(
    state: &mut State,
    picture: Picture,
    finding: Finding,
    scroll: Option<(f64, f64)>,
) -> Result<Answer> {
    let Finding {
        id,
        text,
        comparison,
        ..
    } = finding;
    let shot = state.shots.next_id()?;
    let path = state.store_shot(shot, "after", &picture.png)?;
    let scale = f64::from(Viewport::SCALE);
    let observed = state.observed_since_the_load();
    let after = After {
        frame: FrozenFrame {
            id: shot,
            url: state.shown_address(),
            title: state.title.clone(),
            viewport: state.viewport,
            appearance: state.appearance,
            css_width: f64::from(picture.width) / scale,
            css_height: f64::from(picture.height) / scale,
            path,
            scroll,
            trail: None,
        },
        errors: observed.errors,
        failed_requests: observed.failed_requests,
        comparison,
    };
    let step = ReviewStep::Report(text, Some(Box::new(after)));
    let annotation = state.take_a_step(id, step)?;
    Ok(plain(Reply::Annotation(Box::new(annotation))))
}

/// The screen that a picture shows, before the picture has its file and the screen its steps.
fn frame_of(state: &State, picture: &Picture, metrics: &Value) -> Result<FrozenFrame> {
    let css_scale = f64::from(Viewport::SCALE) * page_scale_in(metrics);
    let scrolled = Scrolled::in_metrics(metrics);
    Ok(FrozenFrame {
        id: state.shots.next_id()?,
        url: state.shown_address(),
        title: state.title.clone(),
        viewport: state.viewport,
        appearance: state.appearance,
        css_width: f64::from(picture.width) / css_scale,
        css_height: f64::from(picture.height) / css_scale,
        path: PathBuf::new(),
        scroll: Some((scrolled.x, scrolled.y)),
        trail: None,
    })
}

fn store_frozen(state: &mut State, picture: Picture, metrics: &Value) -> Result<()> {
    let frame = frame_of(state, &picture, metrics)?;
    let frame = FrozenFrame {
        path: state.store_shot(frame.id, "frozen", &picture.png)?,
        trail: state.trail(),
        ..frame
    };
    state.freeze(frame, Arc::new(picture.png));
    Ok(())
}

fn page_scale_in(metrics: &Value) -> f64 {
    positive(&metrics["cssVisualViewport"]["scale"]).unwrap_or(1.0)
}

fn positive(value: &Value) -> Option<f64> {
    value.as_f64().filter(|&number| number > 0.0)
}

fn around_current(history: &Value) -> (&[Value], &[Value]) {
    let entries = history["entries"].as_array().map_or(&[][..], Vec::as_slice);
    let current = history["currentIndex"].as_u64().unwrap_or_default() as usize;
    let current = current.min(entries.len());
    let after = entries.get(current + 1..).unwrap_or_default();
    (&entries[..current], after)
}

fn show_frame(state: &mut State, params: &Value) {
    let metadata = &params["metadata"];
    let scale = positive(&metadata["pageScaleFactor"]).unwrap_or(1.0);
    let sides = (
        positive(&metadata["deviceWidth"]),
        positive(&metadata["deviceHeight"]),
    );
    if let (Some(width), Some(height)) = sides
        && let Ok(bytes) = STANDARD.decode(text_of(params, "data"))
        && bytes.len() <= MAX_BLOB
    {
        let scrolled = |name: &str| metadata[name].as_f64().unwrap_or(0.0);
        state.scroll = (scrolled("scrollOffsetX"), scrolled("scrollOffsetY"));
        state.show_frame(
            ImageFormat::Jpeg,
            width / scale,
            height / scale,
            Arc::new(bytes),
        );
    }
}

fn evaluated(answer: &Value) -> Result<Answer> {
    if answer["exceptionDetails"].is_object() {
        return Err(Error::new(
            ErrorCode::EvaluationFailed,
            shown_exception(&answer["exceptionDetails"]),
        ));
    }
    let result = &answer["result"];
    let value = match (result.get("value"), result["unserializableValue"].as_str()) {
        (Some(value), _) => value.clone(),
        (None, Some(text)) => json!(text),
        (None, None) => Value::Null,
    };
    let bytes = value.to_string().len();
    if bytes > MAX_EVALUATION_BYTES {
        return Err(Error::new(
            ErrorCode::TooLarge,
            format!(
                "評価は終わりましたが、結果が大きすぎます（{bytes} バイト、上限 {MAX_EVALUATION_BYTES} バイト）"
            ),
        ));
    }
    Ok(plain(Reply::Value(value)))
}

fn is_text(text: &str) -> bool {
    let is_binary =
        |c: char| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{c}' | '\u{1b}');
    !text.contains(is_binary)
}

/// The browser sends what it does not take for text in Base64, also JSON without a content type.
fn body_in(answer: &Value, read: BodyRead) -> Result<Answer> {
    let BodyRead {
        entry, is_so_far, ..
    } = read;
    let sent = text_of(answer, if is_so_far { "bufferedData" } else { "body" });
    if is_so_far && sent.is_empty() {
        return Err(Error::new(ErrorCode::Conflict, BODY_IS_ON_ITS_WAY));
    }
    let (text, bytes) = if is_so_far || answer["base64Encoded"] == true {
        let failed = "ブラウザから応答の本文を受け取れませんでした";
        let mut body = STANDARD.decode(sent).map_err(|_| unavailable(failed))?;
        let bytes = body.len();
        if is_so_far
            && let Err(error) = std::str::from_utf8(&body)
            && error.error_len().is_none()
        {
            body.truncate(error.valid_up_to());
        }
        (String::from_utf8(body).ok(), bytes)
    } else {
        (Some(sent.to_owned()), sent.len())
    };
    let mime = entry.mime.as_deref().unwrap_or_default();
    let shown = text
        .filter(|text| is_text(text))
        .map(|text| shown_body(&text, mime));
    let (text, is_cut, is_redacted) = match shown {
        Some((text, is_cut, is_redacted)) => (Some(text), is_cut, is_redacted),
        None => (None, false, false),
    };
    Ok(plain(Reply::ResponseBody(Box::new(ResponseBody {
        seq: entry.seq,
        method: entry.method,
        url: entry.url,
        status: entry.status,
        mime: entry.mime,
        text,
        bytes: bytes as u64,
        is_finished: !is_so_far,
        is_cut,
        is_redacted,
    }))))
}

fn not_held(error: Error) -> Error {
    let failed = "ページを固定できませんでした";
    keeping_cause(error, ErrorCode::Unavailable, failed)
}

fn no_field_to_clear() -> Error {
    Error::new(
        ErrorCode::NotFound,
        "消去できる入力欄にフォーカスがないため、入力しませんでした",
    )
}

fn not_shown() -> Error {
    Error::new(
        ErrorCode::NotFound,
        "要素が表示されていないため、操作できません",
    )
}

fn outside(Screen { width, height }: Screen) -> Error {
    Error::new(
        ErrorCode::NotFound,
        format!(
            "この位置は画面の外にあるため、クリックしませんでした。画面は {width}x{height} です（CSS ピクセル）"
        ),
    )
}

const LEAVES: &str = "ページが別のアドレスへ移動するため";

fn screen_changed() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "画面が変わったため、この操作は実行しませんでした。今の画面でもう一度操作してください",
    )
}

fn check_files(files: &[PathBuf]) -> Result<()> {
    let refused = |reason: String| Err(Error::new(ErrorCode::InvalidRequest, reason));
    if files.is_empty() {
        return refused("渡すファイルを指定してください".into());
    }
    match files
        .iter()
        .find(|file| !file.is_absolute() || !file.is_file())
    {
        Some(file) => refused(format!(
            "ファイルではないか、見つかりません: {}",
            file.display()
        )),
        None => Ok(()),
    }
}

fn copies(event: &InputEvent) -> bool {
    matches!(event, InputEvent::Key { command: Some(command), .. } if command == "copy" || command == "cut")
}

fn act_that_may_open_a_file_chooser(event: &InputEvent) -> Option<Act> {
    match event {
        InputEvent::Press { count, .. } => Some(Act::Press(*count)),
        InputEvent::Release { count, .. } => Some(Act::Release(*count)),
        InputEvent::Key { .. } => Some(Act::Other),
        _ => None,
    }
}

fn check_count(files: &[PathBuf], takes_several: bool) -> Result<()> {
    if files.len() > 1 && !takes_several {
        return Err(Error::new(
            ErrorCode::InvalidRequest,
            format!(
                "このファイル選択が受け取るのは 1 件だけです（{} 件が指定されました）",
                files.len()
            ),
        ));
    }
    Ok(())
}

fn has_attribute(names_and_values: &Value, wanted: &str) -> bool {
    let all = names_and_values.as_array();
    all.is_some_and(|all| all.iter().step_by(2).any(|name| name == wanted))
}

fn is_a_file_input(node: &Value) -> bool {
    let attributes = node["attributes"].as_array().map_or(&[][..], Vec::as_slice);
    let is_file = |pair: &[Value]| {
        pair[0] == "type"
            && pair[1]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("file"))
    };
    text_of(node, "nodeName").eq_ignore_ascii_case("input")
        && attributes.chunks_exact(2).any(is_file)
}

fn no_open_chooser() -> Error {
    Error::new(
        ErrorCode::NotFound,
        "ページのファイル選択は開いていません。もう一度開いてください",
    )
}

fn for_the_chooser_open_now(request: Request, chooser: Option<FileChooser>) -> Result<Request> {
    let Request::Upload {
        to: UploadTo::OpenChooser,
        files,
    } = request
    else {
        return Ok(request);
    };
    let to = UploadTo::Chooser(chooser.ok_or_else(no_open_chooser)?.id);
    Ok(Request::Upload { to, files })
}

fn refusal(then: &Then, error: Error) -> Error {
    let (code, message) = match then {
        Then::Evaluated => (ErrorCode::EvaluationFailed, "式を評価できませんでした"),
        Then::Click { .. } => (
            ErrorCode::NotFound,
            "要素が表示されていないため、操作できません",
        ),
        Then::Insert { .. } => (ErrorCode::NotFound, "要素にフォーカスできません"),
        Then::BodyRead(read)
            if !read.entry.is_finished()
                && !KNOW_NO_BODY.iter().any(|told| error.message.contains(told)) =>
        {
            (ErrorCode::Conflict, BODY_IS_ON_ITS_WAY)
        }
        Then::BodyRead(_) => (ErrorCode::NotFound, BODY_IS_GONE),
        Then::Submit => (
            ErrorCode::Unavailable,
            "文字を入力できませんでした。Enter は送っていません",
        ),
        Then::UploadPlace(_) | Then::Uploaded { .. } => (
            ErrorCode::InvalidRequest,
            "ファイルを渡せませんでした。ファイル選択の input 要素を指定してください",
        ),
        Then::CaptureAll
        | Then::Captured { .. }
        | Then::FindingScrolledTo(_)
        | Then::FindingCaptured { .. } => (ErrorCode::Unavailable, "画面を撮影できませんでした"),
        _ => (
            ErrorCode::Unavailable,
            "ブラウザが操作を受け付けませんでした",
        ),
    };
    keeping_cause(error, code, message)
}

#[derive(Debug)]
pub(super) struct Picture {
    pub(super) png: Vec<u8>,
    pub(super) width: u32,
    pub(super) height: u32,
}

fn unreadable() -> Error {
    unavailable("ブラウザから画像を受け取れませんでした")
}

pub(super) fn picture_in(answer: &Value) -> Result<Picture> {
    let png = STANDARD.decode(text_of(answer, "data"));
    measured(png.map_err(|_| unreadable())?)
}

fn measured(png: Vec<u8>) -> Result<Picture> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if png.len() > MAX_BLOB {
        return Err(Error::new(
            ErrorCode::TooLarge,
            format!(
                "画像が大きすぎます（{} バイト、上限 {MAX_BLOB} バイト）",
                png.len()
            ),
        ));
    }
    let side = |at: usize| {
        png.get(at..at + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
            .filter(|&side| side > 0)
    };
    match (png.starts_with(SIGNATURE), side(16), side(20)) {
        (true, Some(width), Some(height)) => Ok(Picture { png, width, height }),
        _ => Err(unreadable()),
    }
}

fn explained(error_text: &str) -> String {
    let error_text = redact::clip(error_text, 128).0;
    let meaning = match error_text.strip_prefix("net::ERR_").unwrap_or_default() {
        "CONNECTION_REFUSED" => {
            "サーバーに接続を拒否されました。サーバーが起動しているか確認してください"
        }
        "NAME_NOT_RESOLVED" => "ホスト名が見つかりません",
        "CONNECTION_TIMED_OUT" | "TIMED_OUT" => "サーバーが時間内に応答しませんでした",
        "INTERNET_DISCONNECTED" | "ADDRESS_UNREACHABLE" | "NETWORK_CHANGED" => {
            "ネットワークに接続できません"
        }
        "CONNECTION_RESET" | "CONNECTION_CLOSED" | "EMPTY_RESPONSE" => {
            "サーバーが応答の途中で接続を閉じました"
        }
        "HTTP_RESPONSE_CODE_FAILURE" => "サーバーがエラーを返しました",
        "FILE_NOT_FOUND" => "ファイルが見つかりません",
        "ACCESS_DENIED" => "アクセスが許可されていません",
        "TOO_MANY_REDIRECTS" => "リダイレクトが多すぎます",
        "UNSAFE_REDIRECT" => "許可されていないアドレスへのリダイレクトです",
        "UNSAFE_PORT" => "ブラウザが接続を禁止しているポートです",
        "ABORTED" => "読み込みが中止されました",
        code if code.starts_with("CERT_") || code.starts_with("SSL_") => {
            "安全な接続を確立できません"
        }
        _ => "ページを読み込めませんでした",
    };
    if error_text.is_empty() {
        meaning.to_owned()
    } else {
        format!("{meaning}（{error_text}）")
    }
}

fn button_name(button: Button) -> &'static str {
    match button {
        Button::Left => "left",
        Button::Middle => "middle",
        Button::Right => "right",
    }
}

fn button_bit(button: Button) -> u32 {
    match button {
        Button::Left => 1,
        Button::Right => 2,
        Button::Middle => 4,
    }
}

fn button_bits(held: &[Button]) -> u32 {
    held.iter()
        .fold(0, |bits, button| bits | button_bit(*button))
}

fn modifier_bits(mods: Mods) -> u32 {
    u32::from(mods.alt)
        | u32::from(mods.ctrl) << 1
        | u32::from(mods.meta) << 2
        | u32::from(mods.shift) << 3
}

fn input_calls(event: &InputEvent) -> Vec<(&'static str, Value)> {
    const MOUSE: &str = "Input.dispatchMouseEvent";
    const KEY: &str = "Input.dispatchKeyEvent";
    match event {
        InputEvent::Move { x, y, held, mods } => vec![(
            MOUSE,
            json!({
                "type": "mouseMoved",
                "x": x,
                "y": y,
                "button": held.last().map_or("none", |button| button_name(*button)),
                "buttons": button_bits(held),
                "modifiers": modifier_bits(*mods),
            }),
        )],
        InputEvent::Press {
            x,
            y,
            button,
            count,
            held,
            mods,
        } => vec![(
            MOUSE,
            json!({
                "type": "mousePressed",
                "x": x,
                "y": y,
                "button": button_name(*button),
                "buttons": button_bits(held) | button_bit(*button),
                "clickCount": count,
                "modifiers": modifier_bits(*mods),
            }),
        )],
        InputEvent::Release {
            x,
            y,
            button,
            count,
            held,
            mods,
        } => vec![(
            MOUSE,
            json!({
                "type": "mouseReleased",
                "x": x,
                "y": y,
                "button": button_name(*button),
                "buttons": button_bits(held),
                "clickCount": count,
                "modifiers": modifier_bits(*mods),
            }),
        )],
        InputEvent::Wheel {
            x,
            y,
            dx,
            dy,
            held,
            mods,
        } => vec![(
            MOUSE,
            json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "deltaX": dx,
                "deltaY": dy,
                "buttons": button_bits(held),
                "modifiers": modifier_bits(*mods),
            }),
        )],
        InputEvent::Key {
            key,
            code,
            key_code,
            text,
            command,
            mods,
        } => {
            let up = json!({
                "type": "keyUp",
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": key_code,
                "modifiers": modifier_bits(*mods),
            });
            let mut down = up.clone();
            let enters = key == "Enter" && !mods.ctrl && !mods.meta && !mods.alt;
            match text.as_deref().or(enters.then_some("\r")) {
                Some(text) => {
                    down["type"] = json!("keyDown");
                    down["text"] = json!(text);
                }
                None => down["type"] = json!("rawKeyDown"),
            }
            if let Some(command) = command {
                down["commands"] = json!([command]);
            }
            let take_focus_from_the_browser_window =
                (key == "Tab").then(|| ("Page.bringToFront", json!({})));
            take_focus_from_the_browser_window
                .into_iter()
                .chain([(KEY, down), (KEY, up)])
                .collect()
        }
        InputEvent::Insert { text } => vec![("Input.insertText", json!({"text": text}))],
        InputEvent::Drop { x, y, files } => ["dragEnter", "dragOver", "drop"]
            .map(|kind| {
                let data = json!({"items": [], "files": files, "dragOperationsMask": DRAG_COPY_LINK_OR_MOVE});
                let params = json!({"type": kind, "x": x, "y": y, "data": data});
                ("Input.dispatchDragEvent", params)
            })
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::host::MOST_ADDRESSES_OF_A_TARGET;
    use super::super::host::stage::*;
    use super::super::inspect::tests::show_a_frame_of_another_process;
    use super::*;
    use crate::browser::{Launched, Launcher};
    use crate::limits::MAX_ANNOTATIONS;
    use crate::model::{CssRect, Phase, SessionView};
    use crate::outbox::{Outbox, Outgoing};
    use crate::session::{Origin, Session as _};
    use crate::testkit::{Call, FakeBrowser, FakeCdp, scratch};
    use crate::wire::MarkRequest;
    use std::path::Path;
    use std::sync::mpsc::Receiver;

    fn code(reply: Result<Reply>) -> ErrorCode {
        reply.unwrap_err().code
    }

    fn open(url: &str) -> Request {
        Request::Open {
            url: url.into(),
            viewport: None,
        }
    }

    fn evaluate(expression: &str) -> Request {
        Request::Evaluate {
            expression: expression.into(),
        }
    }

    fn selector(selector: &str) -> Target {
        Target::Selector(selector.into())
    }

    fn click(target: Target, count: u32) -> Request {
        Request::Click {
            accept_dialog: None,
            target,
            button: Button::Left,
            count,
        }
    }

    fn frame(number: u64, scale: f64) -> Value {
        json!({"data": STANDARD.encode([number as u8]), "sessionId": number,
            "metadata": {"deviceWidth": 390.0, "deviceHeight": 844.0, "pageScaleFactor": scale}})
    }

    fn child(session: &str, target: &str) -> Value {
        json!({"sessionId": session, "waitingForDebugger": true,
            "targetInfo": {"targetId": target, "type": "iframe", "url": "http://127.0.0.1/"}})
    }

    fn with_a_file() -> (Stage, tempfile::TempDir, String) {
        let root = scratch();
        let path = root.path().canonicalize().unwrap();
        std::fs::write(path.join("index.html"), "<p>page</p>").unwrap();
        let url = format!("file://{}/index.html", path.display());
        let stage = Stage::set(Setting {
            file_root: Some(path),
            ..Default::default()
        });
        (stage, root, url)
    }

    fn pause(stage: &Stage, session: &str, id: &str, kind: &str, url: &str) {
        stage.emit(
            Some(session),
            "Fetch.requestPaused",
            json!({"requestId": id, "resourceType": kind, "frameId": "main", "request": {"url": url}}),
        );
    }

    fn on(session: &str, calls: &[Call]) -> Vec<String> {
        calls
            .iter()
            .filter(|call| call.session.as_deref() == Some(session))
            .map(|call| call.method.clone())
            .collect()
    }

    #[test]
    fn every_frame_is_acknowledged_once_and_at_once_also_without_a_widget() {
        let stage = Stage::opened();
        for number in 1..=3 {
            stage.emit(PAGE, "Page.screencastFrame", frame(number, 1.0));
        }
        stage.wait_for_calls("Page.screencastFrameAck", 3);
        let outbox = Outbox::new();
        stage.host.attach(outbox.clone());
        stage.wait_for_calls("Page.startScreencast", 1);
        for number in 4..=6 {
            stage.emit(PAGE, "Page.screencastFrame", frame(number, 1.0));
        }
        stage.settle();
        let acknowledged: Vec<u64> = stage
            .browser
            .cdp
            .calls_of("Page.screencastFrameAck")
            .iter()
            .map(|call| call.params["sessionId"].as_u64().unwrap())
            .collect();
        assert_eq!(acknowledged, [1, 2, 3, 4, 5, 6]);
        let frames: Vec<Vec<u8>> = std::iter::from_fn(|| outbox.next(Duration::ZERO))
            .filter_map(|outgoing| match outgoing {
                Outgoing::Frame(_, bytes) => Some(bytes.to_vec()),
                _ => None,
            })
            .collect();
        assert_eq!(frames.len(), 1, "one frame waits until it is taken");
    }

    #[test]
    fn a_frame_measures_the_page_in_css_pixels() {
        let stage = Stage::opened();
        let outbox = Outbox::new();
        stage.host.attach(outbox.clone());
        stage.wait_for_calls("Page.startScreencast", 1);
        stage.emit(PAGE, "Page.screencastFrame", frame(1, 0.325));
        let until = Instant::now() + SOON;
        let meta = loop {
            match outbox.next(SOON) {
                Some(Outgoing::Frame(meta, _)) => break meta,
                _ => assert!(Instant::now() < until),
            }
        };
        assert!((meta.css_width - 1200.0).abs() < 1e-6, "{meta:?}");
        assert!((meta.css_height - 844.0 / 0.325).abs() < 1e-6);
        assert_eq!((meta.format, meta.frozen), (ImageFormat::Jpeg, None));
    }

    #[test]
    fn the_screencast_runs_only_while_a_widget_watches() {
        let stage = Stage::opened();
        stage.ask_from_shell(Request::Status).unwrap();
        assert!(
            stage
                .browser
                .cdp
                .calls_of("Page.startScreencast")
                .is_empty()
        );
        let first = stage.host.attach(Outbox::new());
        let second = stage.host.attach(Outbox::new());
        let started = stage.wait_for_calls("Page.startScreencast", 1);
        assert_eq!(started[0].params["maxWidth"], 1280);
        assert_eq!(started[0].params["quality"], 80);
        stage.host.detach(first);
        stage.settle();
        assert!(stage.browser.cdp.calls_of("Page.stopScreencast").is_empty());
        stage.host.detach(second);
        stage.wait_for_calls("Page.stopScreencast", 1);
        stage.settle();
        assert_eq!(stage.browser.cdp.calls_of("Page.startScreencast").len(), 1);
    }

    const NEXT: &str = "http://localhost:3000/next";

    fn stop() -> Request {
        let step = HistoryStep::Stop;
        Request::History { step }
    }

    fn mouse_press(button: Button) -> InputEvent {
        InputEvent::Press {
            x: 1.0,
            y: 2.0,
            button,
            count: 1,
            held: Vec::new(),
            mods: Mods::default(),
        }
    }

    fn mouse_drag(button: Button) -> InputEvent {
        InputEvent::Move {
            x: 3.0,
            y: 4.0,
            held: vec![button],
            mods: Mods::default(),
        }
    }

    fn mouse_release(button: Button) -> InputEvent {
        InputEvent::Release {
            x: 3.0,
            y: 4.0,
            button,
            count: 1,
            held: Vec::new(),
            mods: Mods::default(),
        }
    }

    fn restore(stage: &Stage) {
        let frame = json!({"id": "main", "loaderId": loader_of(HOME), "url": HOME});
        let restored = json!({"type": "BackForwardCacheRestore", "frame": frame});
        stage.emit(PAGE, "Page.frameNavigated", restored);
    }

    fn paint(stage: &Stage, url: &str) {
        let painted = json!({"frameId": "main", "loaderId": loader_of(url), "name": "firstPaint"});
        stage.emit(PAGE, "Page.lifecycleEvent", painted);
    }

    fn with_short_limits() -> Stage {
        let limits = Limits {
            freeze: Duration::from_millis(80),
            ..Default::default()
        };
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        stage
    }

    fn fail_a_freeze(stage: &Stage) {
        stage.browser.cdp.hold("Runtime.evaluate");
        drop(stage.later(evaluate("forever()")));
        assert_eq!(code(stage.ask(Request::Freeze)), ErrorCode::Conflict);
    }

    fn give_an_input_up(stage: &Stage) {
        stage.browser.cdp.hold("Page.getNavigationHistory");
        let step = HistoryStep::Back;
        let asked: Vec<_> = (0..MAX_JOBS)
            .map(|_| stage.later(Request::History { step }))
            .collect();
        let press = stage.input(mouse_press(Button::Left));
        assert_eq!(code(stage.ask(press)), ErrorCode::Unavailable);
        drop(asked);
    }

    fn crash_and_restart(stage: &Stage) {
        let next = stage.launcher.add();
        show_a_page(&next);
        stage.emit(PAGE, "Inspector.targetCrashed", json!({}));
        stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
        stage.ask(Request::Restart { browser: None }).unwrap();
        stage.until(|view| view.phase == Phase::Ready);
    }

    #[test]
    fn every_end_of_a_live_stretch_raises_its_number_and_nothing_else_does() {
        let launched = Stage::set(Setting {
            now_ms: 1_000,
            ..Default::default()
        });
        assert_eq!(launched.view().live, 1_001);
        let freeze_and_go_on = |stage: &Stage| {
            let before = stage.view().live;
            stage.freeze();
            assert_eq!(stage.view().live, before);
            stage.ask(Request::Unfreeze).unwrap();
        };
        let commit = |stage: &Stage| stage.commit(NEXT);
        let stop_loading = |stage: &Stage| assert_eq!(stage.ask(stop()), Ok(Reply::Done));
        let several_inputs = |stage: &Stage| {
            stage.browser.cdp.hold("Input.insertText");
            drop(stage.later(typed("A", "#a", false)));
            stage.wait_for_calls("Input.insertText", 1);
            let press = stage.input(mouse_press(Button::Left));
            let waiting: Vec<_> = (0..3).map(|_| stage.later(press.clone())).collect();
            drop(stage.later(open(NEXT)));
            for refused in waiting {
                assert_eq!(wait_for(&refused).unwrap_err().code, ErrorCode::Conflict);
            }
            assert_eq!(code(stage.ask(press)), ErrorCode::Conflict);
        };
        let within_the_document = |stage: &Stage| {
            let moved = json!({"frameId": "main", "url": format!("{HOME}#a")});
            stage.emit(PAGE, "Page.navigatedWithinDocument", moved);
            stage.until(|view| view.url.ends_with("#a"));
        };
        let an_input_of_an_older_stretch = |stage: &Stage| {
            let live = stage.view().live - 1;
            let event = mouse_press(Button::Left);
            let refused = stage.ask(Request::Input { live, event });
            assert_eq!(code(refused), ErrorCode::Conflict);
        };
        let an_input_that_the_browser_refuses = |stage: &Stage| {
            let refused = Err(unavailable("not supported"));
            let method = "Input.dispatchMouseEvent";
            stage.browser.cdp.answer_once(method, refused);
            let press = stage.input(mouse_press(Button::Left));
            assert_eq!(code(stage.ask(press)), ErrorCode::Unavailable);
        };
        let a_stop_that_the_host_refuses = |stage: &Stage| {
            stage.browser.cdp.hold("Runtime.evaluate");
            for _ in 0..MAX_JOBS {
                drop(stage.later(evaluate("slow()")));
            }
            assert_eq!(code(stage.ask(stop())), ErrorCode::Unavailable);
        };
        let ends: [(&str, &dyn Fn(&Stage), u64); 12] = [
            ("refused stop", &a_stop_that_the_host_refuses, 1),
            ("freeze", &freeze_and_go_on, 1),
            ("failed freeze", &fail_a_freeze, 1),
            ("stop", &stop_loading, 1),
            ("commit", &commit, 1),
            ("restored page", &restore, 1),
            ("input given up", &give_an_input_up, 1),
            ("inputs given up", &several_inputs, 1),
            ("launch", &crash_and_restart, 1),
            ("same document", &within_the_document, 0),
            ("older input", &an_input_of_an_older_stretch, 0),
            (
                "refused by the browser",
                &an_input_that_the_browser_refuses,
                0,
            ),
        ];
        for (name, act, by) in ends {
            let stage = with_short_limits();
            let before = stage.view().live;
            act(&stage);
            stage.settle();
            assert_eq!(stage.view().live, before + by, "{name}");
        }
    }

    const REPLACED: &str = "その間にページが別のものに替わったため、この操作は実行しませんでした。今のページでもう一度操作してください";
    const RELOAD: Request = Request::History {
        step: HistoryStep::Reload,
    };
    const RESTART: Request = Request::Restart { browser: None };

    fn refuse_downloads(stage: &Stage) {
        stage.browser.cdp.answer(
            "Page.navigate",
            Ok(json!({"frameId": "main", "errorText": ABORTED, "isDownload": true})),
        );
    }

    fn request_for_a_document(frame: &str, loader: &str, url: &str) -> Value {
        json!({"requestId": loader, "loaderId": loader, "frameId": frame, "type": "Document",
            "request": {"url": url}})
    }

    fn failure_of(loader: &str) -> Value {
        json!({"requestId": loader, "errorText": ABORTED})
    }

    fn set_out_as(stage: &Stage, loader: &str, url: &str) {
        let request = request_for_a_document("main", loader, url);
        stage.emit(PAGE, "Network.requestWillBeSent", request);
        stage.emit(PAGE, "Page.frameStartedLoading", json!({"frameId": "main"}));
    }

    fn set_out(stage: &Stage, url: &str) {
        set_out_as(stage, &loader_of(url), url);
    }

    fn end_the_request(stage: &Stage, url: &str) {
        stage.emit(PAGE, "Network.loadingFailed", failure_of(&loader_of(url)));
        stage.emit(PAGE, "Page.frameStoppedLoading", json!({"frameId": "main"}));
    }

    fn move_within(stage: &Stage, url: &str) {
        let moved = json!({"frameId": "main", "url": url});
        stage.emit(PAGE, "Page.navigatedWithinDocument", moved);
    }

    fn show_within(stage: &Stage, url: &str) -> SessionView {
        move_within(stage, url);
        stage.until(|view| view.url == shown_url(url))
    }

    type Happens<'a> = &'a dyn Fn(&Stage);

    #[test]
    fn whatever_replaces_what_a_window_shows_raises_its_target_and_nothing_else_does() {
        let opened = |stage: &Stage| drop(stage.ask(open(NEXT)).unwrap());
        let refused_as_a_download = |stage: &Stage| {
            refuse_downloads(stage);
            assert_eq!(code(stage.ask(open(NEXT))), ErrorCode::LoadFailed);
        };
        let document_that_was_on_its_way = |stage: &Stage| {
            set_out(stage, NEXT);
            stage.commit(NEXT);
        };
        let download_of_the_page = |stage: &Stage| {
            set_out(stage, NEXT);
            end_the_request(stage, NEXT);
        };
        let end_of_a_replaced_load = |stage: &Stage| {
            stage.ask(open(FIRST)).unwrap();
            set_out(stage, FIRST);
            stage.ask(open(SECOND)).unwrap();
            set_out(stage, SECOND);
            end_the_request(stage, FIRST);
        };
        let end_of_each_load_of_the_page = |stage: &Stage| {
            set_out(stage, FIRST);
            set_out(stage, SECOND);
            end_the_request(stage, FIRST);
            end_the_request(stage, SECOND);
        };
        let opened_and_committed_before_the_answer = |stage: &Stage| {
            stage.browser.cdp.hold("Page.navigate");
            let opening = stage.later(open(NEXT));
            set_out(stage, NEXT);
            stage.commit(NEXT);
            stage.browser.cdp.release("Page.navigate");
            wait_for(&opening).unwrap();
            end_the_request(stage, NEXT);
        };
        let redirected = |stage: &Stage| {
            set_out_as(stage, &loader_of(NEXT), FIRST);
            set_out(stage, NEXT);
            stage.commit(NEXT);
            end_the_request(stage, NEXT);
        };
        let document_behind_a_failure = |stage: &Stage| {
            refused_as_a_download(stage);
            move_within(stage, &format!("{HOME}#a"));
        };
        let freeze = |stage: &Stage| drop(stage.freeze());
        let freeze_and_go_on = |stage: &Stage| {
            stage.freeze();
            stage.ask(Request::Unfreeze).unwrap();
        };
        let stop_loading = |stage: &Stage| assert_eq!(stage.ask(stop()), Ok(Reply::Done));
        let open_without_a_browser = |stage: &Stage| {
            stage.browser.process.exit("signal 9");
            stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
            stage.launcher.add_failure(unavailable("no start"));
            assert_eq!(code(stage.ask(open(NEXT))), ErrorCode::Unavailable);
        };

        let within_the_document = |stage: &Stage| {
            for part in ["#a", "?page=2"] {
                move_within(stage, &format!("{HOME}{part}"));
                stage.until(|view| view.url.ends_with(part));
            }
        };
        let title = |stage: &Stage| {
            let entry = json!({"id": 1, "url": HOME, "title": "題"});
            let history = json!({"currentIndex": 0, "entries": [entry]});
            let method = "Page.getNavigationHistory";
            stage.browser.cdp.answer(method, Ok(history));
            let info = json!({"targetId": "main", "type": "page", "title": "題"});
            let changed = json!({"targetInfo": info});
            stage.emit(None, "Target.targetInfoChanged", changed);
            stage.until(|view| view.title == "題");
        };
        let size = |stage: &Stage| {
            stage.ask(resize(Viewport::MOBILE)).unwrap();
            assert_eq!(stage.view().viewport, Viewport::MOBILE);
        };
        let load_state = |stage: &Stage| {
            stage.emit(PAGE, "Page.frameStartedLoading", json!({"frameId": "main"}));
            stage.until(|view| view.load == Load::Loading);
            stage.emit(PAGE, "Page.frameStoppedLoading", json!({"frameId": "main"}));
            stage.until(|view| view.load == Load::Loaded);
        };
        let broken_body = |stage: &Stage| end_the_request(stage, HOME);
        let refused_address = |stage: &Stage| {
            let refused = stage.ask(open("file:///etc/hosts"));
            assert_eq!(code(refused), ErrorCode::NavigationRefused);
        };
        let crash = |stage: &Stage| {
            stage.emit(PAGE, "Inspector.targetCrashed", json!({}));
            stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
        };
        let frame = |stage: &Stage| {
            let inner = json!({"id": "inner", "parentId": "main", "loaderId": "new"});
            stage.emit(PAGE, "Page.frameNavigated", json!({"frame": inner}));
        };
        let failed_frame = |stage: &Stage| {
            let request = request_for_a_document("inner", "inner loader", NEXT);
            stage.emit(PAGE, "Network.requestWillBeSent", request);
            stage.emit(PAGE, "Network.loadingFailed", failure_of("inner loader"));
        };

        let happens: [(&str, Happens, u64); 26] = [
            ("open", &opened, 1),
            ("refused as a download", &refused_as_a_download, 2),
            ("end of a replaced load", &end_of_a_replaced_load, 3),
            ("each load of the page", &end_of_each_load_of_the_page, 2),
            (
                "commit before the answer",
                &opened_and_committed_before_the_answer,
                2,
            ),
            ("redirected load", &redirected, 1),
            ("open without a browser", &open_without_a_browser, 1),
            ("commit", &document_that_was_on_its_way, 1),
            ("restored page", &restore, 1),
            ("download of the page", &download_of_the_page, 1),
            ("document behind a failure", &document_behind_a_failure, 3),
            ("freeze", &freeze, 1),
            ("freeze and go on", &freeze_and_go_on, 2),
            ("failed freeze", &fail_a_freeze, 1),
            ("stop", &stop_loading, 1),
            ("input given up", &give_an_input_up, 1),
            ("launch", &crash_and_restart, 2),
            ("same document", &within_the_document, 0),
            ("title", &title, 0),
            ("size", &size, 0),
            ("load state", &load_state, 0),
            ("broken body", &broken_body, 0),
            ("refused address", &refused_address, 0),
            ("crash", &crash, 0),
            ("frame", &frame, 0),
            ("failed frame", &failed_frame, 0),
        ];
        for (name, happens, by) in happens {
            let stage = with_short_limits();
            set_out(&stage, HOME);
            stage.commit(HOME);
            stage.emit(PAGE, "Page.loadEventFired", json!({}));
            stage.until(|view| view.load == Load::Loaded);
            stage.settle();
            let before = stage.view().target;
            happens(&stage);
            stage.settle();
            assert_eq!(stage.view().target, before + by, "{name}");
        }
    }

    #[test]
    fn a_picture_that_does_not_come_is_a_new_reason_and_no_new_target() {
        let stage = Stage::set(Setting {
            limits: impatient_for_a_picture(),
            ..Default::default()
        });
        stage.open(HOME);
        stage.browser.cdp.hold(START);
        let target = stage.view().target;
        stage.host.attach(Outbox::new());
        let failed = stage.until(|view| has_no_picture(view).is_some());
        assert_eq!(failed.target, target);
        stage.browser.cdp.release(START);
        let back = stage.until(|view| view.load == Load::Loaded);
        assert_eq!(back.target, target);
    }

    #[test]
    fn a_request_that_was_aimed_at_what_has_been_replaced_reaches_no_browser() {
        let go_on = |stage: &Stage| drop(stage.ask(Request::Unfreeze).unwrap());
        let open_elsewhere = |stage: &Stage| {
            go_on(stage);
            stage.open(NEXT);
        };
        let refused_as_a_download = |stage: &Stage| {
            go_on(stage);
            refuse_downloads(stage);
            stage.ask(open(NEXT)).unwrap_err();
        };
        let download_of_the_page = |stage: &Stage| {
            go_on(stage);
            set_out(stage, NEXT);
            end_the_request(stage, NEXT);
        };
        let reload = |stage: &Stage| {
            go_on(stage);
            stage.ask(RELOAD).unwrap();
            stage.commit(HOME);
        };
        let freeze = |stage: &Stage| {
            go_on(stage);
            stage.freeze();
        };
        let end_of_a_freeze_and_a_new_one = |stage: &Stage| {
            if stage.view().frozen.is_none() {
                stage.freeze();
            }
            go_on(stage);
            stage.freeze();
        };
        let restart = |stage: &Stage| {
            show_a_page(&stage.launcher.add());
            stage.ask(RESTART).unwrap();
        };
        let replacements: [(&str, Happens); 8] = [
            ("another address", &open_elsewhere),
            ("refused as a download", &refused_as_a_download),
            ("download of the page", &download_of_the_page),
            ("reload", &reload),
            ("freeze", &freeze),
            ("another freeze", &end_of_a_freeze_and_a_new_one),
            ("restart", &restart),
            ("crash and new launch", &crash_and_restart),
        ];
        for (name, replace) in replacements {
            for is_frozen in [false, true] {
                let stage = Stage::opened();
                if is_frozen {
                    stage.freeze();
                }
                let seen = stage.view();
                replace(&stage);
                stage.settle();
                let newest = stage.view();
                assert!(newest.target > seen.target, "{name}");
                let launches = stage.launcher.asked();
                for request in [RELOAD, open(&seen.url), RESTART, Request::Unfreeze] {
                    let story = format!("{name}, {is_frozen}, {request:?}");
                    let calls = stage.calls_during(|| {
                        let late = stage.ask(request.clone().at(seen.target));
                        let refused = Error::new(ErrorCode::Conflict, REPLACED);
                        assert_eq!(late, Err(refused), "{story}");
                    });
                    assert_eq!(calls, [], "{story}");
                    assert_eq!(stage.view(), newest, "{story}");
                }
                assert_eq!(stage.launcher.asked(), launches, "{name}");
            }
        }
    }

    fn failures_of(loader: &str) -> [Result<Value>; 5] {
        [
            Ok(
                json!({"frameId": "main", "loaderId": loader, "isDownload": true,
                "errorText": ABORTED}),
            ),
            Ok(json!({"frameId": "main", "loaderId": loader, "isDownload": true})),
            Ok(json!({"frameId": "main", "isDownload": true})),
            Ok(json!({"frameId": "main", "loaderId": loader,
                "errorText": "net::ERR_CONNECTION_REFUSED"})),
            Err(unavailable("Cannot navigate to invalid URL")),
        ]
    }

    const OLDER_NAVIGATION: &str = "Page.navigate of the older open";

    struct AnswersTheOlderOpenApart {
        cdp: FakeCdp,
        navigations: usize,
    }

    impl Cdp for AnswersTheOlderOpenApart {
        fn share(&self) -> Box<dyn Cdp> {
            self.cdp.share()
        }

        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
            self.navigations += usize::from(method == "Page.navigate");
            let is_older = method == "Page.navigate" && self.navigations == 2;
            let method = if is_older { OLDER_NAVIGATION } else { method };
            self.cdp.send(session, method, params)
        }

        fn call(
            &mut self,
            session: Option<&str>,
            method: &str,
            params: Value,
            timeout: Duration,
        ) -> Result<Value> {
            self.cdp.call(session, method, params, timeout)
        }

        fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
            self.cdp.next(wait)
        }

        fn heard(&self) -> u64 {
            self.cdp.heard()
        }
    }

    struct LaunchedWithAnOlderOpen(FakeBrowser);

    impl Launcher for LaunchedWithAnOlderOpen {
        fn launch(&mut self, _browser: Option<&Path>) -> Result<Launched> {
            Ok(Launched {
                cdp: Box::new(AnswersTheOlderOpenApart {
                    cdp: self.0.cdp.clone(),
                    navigations: 0,
                }),
                process: Box::new(self.0.process.clone()),
                product: "FakeChrome/1.0".into(),
            })
        }
    }

    fn opened_with_an_older_open(url: &str) -> (Stage, Receiver<Result<Answer>>) {
        let browser = FakeBrowser::default();
        show_a_page(&browser);
        let launcher = Box::new(LaunchedWithAnOlderOpen(browser.clone()));
        let stage = Stage::raise_with(launcher, browser, Setting::default());
        stage.until(|view| view.phase == Phase::Ready);
        stage.open(HOME);
        stage.browser.cdp.hold(OLDER_NAVIGATION);
        let older = stage.later(open(url));
        stage.wait_for_calls(OLDER_NAVIGATION, 1);
        (stage, older)
    }

    #[test]
    fn an_address_opened_again_while_it_loads_goes_on_with_that_load() {
        let refused = json!({"loaderId": loader_of(NEXT),
            "errorText": "net::ERR_CONNECTION_REFUSED"});
        for (outcome, is_loaded) in [
            (json!({"loaderId": loader_of(NEXT)}), true),
            (refused, false),
        ] {
            let (stage, older) = opened_with_an_older_open(NEXT);
            let ignored = Ok(json!({"frameId": "main", "errorText": ABORTED}));
            stage.browser.cdp.answer("Page.navigate", ignored);
            stage.browser.cdp.hold("Page.navigate");
            let newer = stage.later(open(NEXT));
            assert_eq!(
                wait_for(&older).unwrap_err(),
                replaced_by_another_open(),
                "{outcome}"
            );
            stage.wait_for_calls("Page.navigate", 2);
            let accepted = stage.view();
            stage.browser.cdp.release("Page.navigate");
            let opened = stage.until(|view| view.target > accepted.target);
            assert_eq!((opened.url.as_str(), &opened.load), (NEXT, &Load::Loading));
            let calls = stage.calls_during(|| {
                for request in [RELOAD, open(NEXT), RESTART, Request::Unfreeze] {
                    let late = stage.ask(request.at(accepted.target));
                    assert_eq!(late, Err(Error::new(ErrorCode::Conflict, REPLACED)));
                }
            });
            assert_eq!(calls, []);
            assert!(newer.try_recv().is_err());

            stage.browser.cdp.answer(OLDER_NAVIGATION, Ok(outcome));
            stage.browser.cdp.release(OLDER_NAVIGATION);
            let answered = wait_for(&newer);
            if is_loaded {
                assert!(matches!(answered.unwrap().reply, Reply::Session(_)));
                stage.commit(NEXT);
                stage.emit(PAGE, "Page.loadEventFired", json!({}));
                stage.until(|view| view.load == Load::Loaded && view.url == NEXT);
                stage
                    .ask(Request::Evaluate {
                        expression: "1".into(),
                    })
                    .unwrap();
            } else {
                assert_eq!(answered.unwrap_err().code, ErrorCode::LoadFailed);
                assert!(matches!(stage.view().load, Load::Failed { .. }));
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Report {
        Answer,
        Network,
        OtherLoad,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum OtherLoad {
        Absent,
        OfThePage,
        OfAnOlderOpen,
    }

    struct Loads<'a> {
        opened: &'a str,
        sent: &'a str,
        other: (OtherLoad, &'a str),
    }

    fn a_failed_load_voids_what_was_aimed_before_each_report(
        loads: Loads<'_>,
        answer: &Result<Value>,
        reports: &[Report],
    ) {
        let (other, other_url) = loads.other;
        let story = format!(
            "{}, {other:?} {other_url}, {answer:?}, {reports:?}",
            loads.opened
        );
        let (stage, _older) = if other == OtherLoad::OfAnOlderOpen {
            let (stage, older) = opened_with_an_older_open(other_url);
            set_out_as(&stage, "other", other_url);
            (stage, Some(older))
        } else {
            (Stage::opened(), None)
        };
        let cdp = &stage.browser.cdp;
        cdp.answer("Page.navigate", answer.clone());
        cdp.hold("Page.navigate");
        let opening = stage.later(open(loads.opened));
        stage.wait_for_calls("Page.navigate", 2);
        set_out_as(&stage, "own", loads.sent);
        if other == OtherLoad::OfThePage {
            set_out_as(&stage, "other", other_url);
        }

        let mut newest = stage.view();
        assert_eq!(newest.load, Load::Loading, "{story}");
        for report in reports {
            match report {
                Report::Answer => cdp.release("Page.navigate"),
                Report::Network => stage.emit(PAGE, "Network.loadingFailed", failure_of("own")),
                Report::OtherLoad => {
                    stage.emit(PAGE, "Network.loadingFailed", failure_of("other"));
                }
            }
            let seen = newest;
            newest = stage.until(|view| view.target > seen.target);
            let calls = cdp.calls().len();
            for request in [RELOAD, open(&seen.url), RESTART, Request::Unfreeze] {
                let late = stage.ask(request.at(seen.target));
                let refused = Error::new(ErrorCode::Conflict, REPLACED);
                assert_eq!(late, Err(refused), "{report:?} of {story}");
            }
            assert_eq!(cdp.calls().len(), calls, "{report:?} of {story}");
        }

        let refused = wait_for(&opening).unwrap_err();
        assert_eq!(refused.code, ErrorCode::LoadFailed, "{story}");
        let reason = refused.message;
        assert_eq!(newest.load, Load::Failed { reason }, "{story}");
        let calls = stage.calls_during(|| {
            let reloaded = stage.ask(RELOAD.at(newest.target));
            assert_eq!(reloaded, Ok(Reply::Done), "{story}");
            let retried = stage.ask(open(&newest.url).at(newest.target));
            assert_eq!(code(retried), ErrorCode::LoadFailed, "{story}");
        });
        assert_eq!(methods(&calls), ["Page.reload", "Page.navigate"], "{story}");
        assert_eq!(calls[1].params["url"], loads.opened, "{story}");
    }

    #[test]
    fn a_failed_load_voids_what_was_aimed_at_it_in_every_order_of_its_reports() {
        use Report::{Answer, Network};
        for answer in failures_of("own") {
            for reports in [&[Answer][..], &[Answer, Network], &[Network, Answer]] {
                let loads = Loads {
                    opened: NEXT,
                    sent: NEXT,
                    other: (OtherLoad::Absent, ""),
                };
                a_failed_load_voids_what_was_aimed_before_each_report(loads, &answer, reports);
            }
        }
    }

    fn fails_beside(other: OtherLoad) {
        use Report::{Answer, Network, OtherLoad};
        for answer in failures_of("own") {
            for reports in [
                &[Answer, OtherLoad][..],
                &[OtherLoad, Answer],
                &[Answer, Network, OtherLoad],
                &[Answer, OtherLoad, Network],
                &[Network, Answer, OtherLoad],
                &[Network, OtherLoad, Answer],
                &[OtherLoad, Answer, Network],
                &[OtherLoad, Network, Answer],
            ] {
                let loads = Loads {
                    opened: FIRST,
                    sent: FIRST,
                    other: (other, SECOND),
                };
                a_failed_load_voids_what_was_aimed_before_each_report(loads, &answer, reports);
            }
        }
    }

    #[test]
    fn a_failed_load_voids_what_was_aimed_at_it_while_the_page_starts_another() {
        fails_beside(OtherLoad::OfThePage);
    }

    #[test]
    fn a_failed_load_voids_what_was_aimed_at_it_while_an_older_open_is_unanswered() {
        fails_beside(OtherLoad::OfAnOlderOpen);
    }

    #[test]
    fn a_failed_load_voids_what_was_aimed_at_it_however_alike_another_address_reads() {
        let [named, _, unnamed, ..] = failures_of("own");
        let root = "http://localhost:3000/?q=1";
        for (opened, sent, other_url) in [
            (
                "http://127.1:3000/next",
                "http://127.0.0.1:3000/next",
                "http://localhost:3000/next",
            ),
            (
                "http://日本.example/next",
                "http://xn--wgv71a.example/next",
                "http://localhost/next",
            ),
            (
                "http://localhost:3000/it's",
                "http://localhost:3000/it's",
                "http://localhost:3000/it%27s",
            ),
            (
                "http://localhost:3000/next?q=|",
                "http://localhost:3000/next?q=|",
                "http://localhost:3000/next?q=%7C",
            ),
            (FIRST, FIRST, "http://localhost:3000/FIRST"),
            (FIRST, FIRST, "http://localhost:3000/first/"),
            ("http://localhost:3000?q=1", root, root),
            (root, root, "http://localhost:3000?q=1"),
            (FIRST, FIRST, FIRST),
        ] {
            for other in [OtherLoad::OfThePage, OtherLoad::OfAnOlderOpen] {
                for (answer, reports) in [
                    (&named, &[Report::Network, Report::Answer][..]),
                    (&unnamed, &[Report::OtherLoad, Report::Answer]),
                ] {
                    let loads = Loads {
                        opened,
                        sent,
                        other: (other, other_url),
                    };
                    a_failed_load_voids_what_was_aimed_before_each_report(loads, answer, reports);
                }
            }
        }
    }

    #[test]
    fn a_freeze_refuses_an_aimed_request_as_the_one_inside() {
        for (request, is_answered) in [
            (RELOAD, false),
            (open(HOME), false),
            (RESTART, true),
            (Request::Unfreeze, true),
        ] {
            for request in [request.clone(), request.at(3)] {
                let answered = request.rules().is_answered_while_held();
                assert_eq!(answered, is_answered, "{request:?}");
            }
        }
    }

    fn refuses_as_replaced(stage: &Stage, request: Request) {
        stage.settle();
        let seen = stage.view();
        let calls = stage.calls_during(|| {
            let refused = Error::new(ErrorCode::Conflict, REPLACED);
            assert_eq!(stage.ask(request.clone()), Err(refused), "{request:?}");
        });
        assert_eq!(calls, [], "{request:?}");
        assert_eq!(stage.view(), seen, "{request:?}");
    }

    fn frozen_as(answer: Result<Reply>) -> SessionView {
        match answer {
            Ok(Reply::Session(view)) => *view,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_answer_to_a_freeze_names_it_and_only_that_number_ends_it() {
        let (waits, is_taken) = ("Runtime.evaluate", "Page.captureScreenshot");
        for held in [waits, is_taken] {
            let stage = Stage::opened();
            stage.browser.cdp.hold(held);
            if held == waits {
                drop(stage.later(evaluate("slow()")));
            }
            let freeze = stage.later(Request::Freeze);
            stage.wait_for_calls(held, 1);
            stage.settle();
            let late = stage.ask(Request::Freeze);
            assert_eq!(late, Err(held_for_annotating()));
            let before = stage.view();
            refuses_as_replaced(&stage, Request::Unfreeze.at(before.target));

            stage.browser.cdp.release(held);
            let own = frozen_as(wait_for(&freeze).map(|answer| answer.reply));
            stage.settle();
            assert_eq!(own.target, before.target + 1, "{held}");
            assert_eq!(own, stage.view(), "{held}");
            assert!(own.frozen.is_some(), "{held}");
            refuses_as_replaced(&stage, Request::Unfreeze.at(before.target));
            assert_eq!(stage.ask(Request::Unfreeze.at(own.target)), Ok(Reply::Done));
            assert_eq!(stage.view().frozen, None, "{held}");
        }
    }

    #[test]
    fn a_freeze_that_was_given_up_too_late_ends_none_that_came_since() {
        let resume = |stage: &Stage| {
            let shown = stage.view().target;
            assert_eq!(stage.ask(Request::Unfreeze.at(shown)), Ok(Reply::Done));
        };
        let resumed = |stage: &Stage| resume(stage);
        let of_another_window = |stage: &Stage| {
            resume(stage);
            stage.freeze();
        };
        let under_way = |stage: &Stage| {
            resume(stage);
            stage.browser.cdp.hold("Page.captureScreenshot");
            drop(stage.later(Request::Freeze));
            stage.wait_for_calls("Page.captureScreenshot", 2);
        };
        let restarted = |stage: &Stage| {
            show_a_page(&stage.launcher.add());
            stage.ask(RESTART).unwrap();
            stage.commit(HOME);
            stage.freeze();
        };
        let crashed = |stage: &Stage| {
            stage.emit(PAGE, "Inspector.targetCrashed", json!({}));
            stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
        };
        let stories: [Happens; 5] = [
            &resumed,
            &of_another_window,
            &under_way,
            &restarted,
            &crashed,
        ];
        for happens in stories {
            let stage = Stage::opened();
            let own = frozen_as(stage.ask(Request::Freeze));
            happens(&stage);
            stage.settle();
            refuses_as_replaced(&stage, Request::Unfreeze.at(own.target));
        }
    }

    #[test]
    fn a_request_with_the_present_number_is_carried_out_as_the_one_inside() {
        let last_call = |stage: &Stage, method: &str| stage.browser.cdp.calls_of(method).pop();
        let stage = Stage::opened();
        let aim = |request: Request| request.at(stage.view().target);
        assert_eq!(stage.ask(aim(RELOAD)), Ok(Reply::Done));
        assert!(last_call(&stage, "Page.reload").is_some());
        stage.ask(aim(open(HOME))).unwrap();
        let navigated = last_call(&stage, "Page.navigate").unwrap();
        assert_eq!(navigated.params["url"], HOME);
        stage.commit(HOME);
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();

        stage.freeze();
        for refused in [RELOAD, open(HOME)] {
            let held = held_for_annotating();
            assert_eq!(stage.ask(aim(refused)), Err(held));
        }
        assert_eq!(stage.ask(aim(Request::Unfreeze)), Ok(Reply::Done));
        assert_eq!(stage.view().frozen, None);

        show_a_page(&stage.launcher.add());
        stage.ask(aim(RESTART)).unwrap();
        assert_eq!(stage.launcher.asked().len(), 2);
    }

    #[test]
    fn a_retry_reaches_the_address_it_was_aimed_at_also_when_another_reads_the_same() {
        for (first, second) in [
            (
                "http://localhost:3000/export?token=dummy-1",
                "http://localhost:3000/export?token=dummy-2",
            ),
            (
                "http://dummy:1@localhost:3000/export",
                "http://dummy:2@localhost:3000/export",
            ),
        ] {
            for is_refused in [false, true] {
                let stage = Stage::new();
                if is_refused {
                    refuse_downloads(&stage);
                }
                let show = |url: &str| {
                    let opened = stage.ask(open(url));
                    assert_eq!(opened.is_err(), is_refused);
                    if !is_refused {
                        stage.commit(url);
                    }
                    stage.settle();
                    stage.view()
                };
                let (seen, newest) = (show(first), show(second));
                assert_eq!(seen.url, newest.url);
                for view in [&seen, &newest] {
                    let sent = serde_json::to_string(view).unwrap();
                    assert!(!sent.contains("dummy"), "{sent}");
                }
                let navigations = || stage.browser.cdp.calls_of("Page.navigate");
                let before = navigations();
                let late = stage.ask(open(&seen.url).at(seen.target));
                assert_eq!(late, Err(Error::new(ErrorCode::Conflict, REPLACED)));
                assert_eq!(navigations(), before);
                assert_eq!(stage.view(), newest);

                let again = stage.ask(open(&newest.url).at(newest.target));
                assert_eq!(again.is_err(), is_refused);
                assert_eq!(navigations().len(), before.len() + 1);
                assert_eq!(navigations().last().unwrap().params["url"], second);
            }
        }
    }

    #[test]
    fn an_address_that_the_document_has_left_since_is_not_opened_in_its_place() {
        let stage = Stage::opened();
        move_within(&stage, &format!("{HOME}?token=dummy-1"));
        let seen = stage.until(|view| view.url.contains("token"));
        move_within(&stage, &format!("{HOME}next?token=dummy-2"));
        let newest = stage.until(|view| view.url.contains("next"));
        assert_eq!(newest.target, seen.target);
        let calls = stage.calls_during(|| {
            let late = stage.ask(open(&seen.url).at(seen.target));
            assert_eq!(late, Err(Error::new(ErrorCode::Conflict, REPLACED)));
        });
        assert_eq!(calls, []);
        stage.ask(open(&newest.url).at(newest.target)).unwrap();
        let navigated = stage.browser.cdp.calls_of("Page.navigate").pop().unwrap();
        assert_eq!(navigated.params["url"], format!("{HOME}next?token=dummy-2"));
    }

    const HIDES_1: &str = "http://localhost:3000/export?token=dummy-1";
    const HIDES_2: &str = "http://localhost:3000/export?token=dummy-2";

    fn navigated_to(stage: &Stage) -> Vec<Value> {
        let navigations = stage.browser.cdp.calls_of("Page.navigate");
        let urls = navigations.iter().map(|call| call.params["url"].clone());
        urls.collect()
    }

    #[test]
    fn a_change_of_a_hidden_value_within_the_document_voids_what_was_aimed_before() {
        for between in [&[][..], &[NEXT], &[NEXT, FIRST]] {
            for aimed in [None, Some(RELOAD), Some(RESTART)] {
                let stage = Stage::opened();
                let show = |url: &str| show_within(&stage, url);
                let seen = show(HIDES_1);
                for url in between {
                    assert_eq!(show(url).target, seen.target);
                }
                move_within(&stage, HIDES_2);
                let newest = stage.until(|view| view.target != seen.target);
                assert_eq!(newest.url, seen.url);
                assert_eq!(newest.target, seen.target + 1);

                let request = aimed.unwrap_or_else(|| open(&seen.url));
                refuses_as_replaced(&stage, request.at(seen.target));
                stage.ask(open(&newest.url).at(newest.target)).unwrap();
                assert_eq!(navigated_to(&stage).last().unwrap(), HIDES_2);
            }
        }
    }

    #[test]
    fn an_address_that_comes_back_within_the_document_leaves_the_target() {
        let stage = Stage::opened();
        let show = |url: &str| show_within(&stage, url);
        let seen = show(HIDES_1);
        show(NEXT);
        let back = show(HIDES_1);
        assert_eq!((back.target, &back.url), (seen.target, &seen.url));
        stage.ask(open(&seen.url).at(seen.target)).unwrap();
        assert_eq!(navigated_to(&stage).last().unwrap(), HIDES_1);
    }

    #[test]
    fn a_hidden_change_that_no_view_has_told_yet_counts_for_an_aimed_request() {
        for _ in 0..20 {
            let stage = Stage::opened();
            let seen = show_within(&stage, HIDES_1);
            let before = navigated_to(&stage).len();
            move_within(&stage, HIDES_2);
            drop(stage.ask(open(&seen.url).at(seen.target)));
            let since = navigated_to(&stage).split_off(before);
            assert!(since.iter().all(|url| url == HIDES_1), "{since:?}");
        }
    }

    #[test]
    fn a_redirect_that_changes_a_hidden_value_voids_what_was_aimed_before() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Page.navigate");
        let navigations = navigated_to(&stage).len();
        let opening = stage.later(open(HIDES_1));
        stage.wait_for_calls("Page.navigate", navigations + 1);
        let loader = loader_of(HIDES_1);
        set_out_as(&stage, &loader, HIDES_2);
        let frame = json!({"id": "main", "loaderId": loader, "url": HIDES_2});
        stage.emit(PAGE, "Page.frameNavigated", json!({"frame": frame}));
        stage.settle();
        let seen = stage.view();
        stage.browser.cdp.release("Page.navigate");
        wait_for(&opening).unwrap();
        stage.settle();
        let newest = stage.view();
        assert_eq!(newest.url, seen.url);
        refuses_as_replaced(&stage, open(&seen.url).at(seen.target));
        stage.ask(open(&newest.url).at(newest.target)).unwrap();
        assert_eq!(navigated_to(&stage).last().unwrap(), HIDES_2);
    }

    #[test]
    fn a_hidden_change_under_a_frozen_picture_leaves_the_number_of_the_freeze() {
        let stage = Stage::opened();
        let seen = show_within(&stage, HIDES_1);
        let own = frozen_as(stage.ask(Request::Freeze));
        move_within(&stage, HIDES_2);
        stage.emit(
            PAGE,
            "Page.javascriptDialogOpening",
            json!({"type": "alert", "message": "after the move"}),
        );
        let moved = stage.until(|view| view.console_seq > own.console_seq);
        assert_eq!(moved.target, own.target);
        assert_eq!(stage.ask(Request::Unfreeze.at(own.target)), Ok(Reply::Done));
        for late in [&seen, &own] {
            refuses_as_replaced(&stage, open(&late.url).at(late.target));
        }
        let newest = stage.view();
        stage.ask(open(&newest.url).at(newest.target)).unwrap();
        assert_eq!(navigated_to(&stage).last().unwrap(), HIDES_2);
    }

    #[test]
    fn a_target_names_a_bounded_number_of_addresses() {
        let stage = Stage::opened();
        let show = |url: &str| show_within(&stage, url);
        let seen = show(HIDES_1);
        let most = MOST_ADDRESSES_OF_A_TARGET;
        for number in 0..most {
            show(&format!("{HOME}{number}"));
        }
        assert_eq!(stage.view().target, seen.target + 1);
        show(HIDES_2);
        refuses_as_replaced(&stage, open(&seen.url).at(seen.target));
    }

    #[test]
    fn a_typed_address_that_only_resembles_a_hidden_value_is_opened() {
        for typed in [
            "http://localhost:3000/[非表示項目]/index.html",
            "http://localhost:3000/?q=[非表示項目]",
        ] {
            let stage = Stage::new();
            let secret = "http://localhost:3000/?token=dummy";
            stage.ask(open(secret)).unwrap();
            stage.commit(secret);
            assert_eq!(stage.view().url, "http://localhost:3000/?token=[非表示]");
            stage.ask(open(typed)).unwrap();
            let navigated = stage.browser.cdp.calls_of("Page.navigate").pop().unwrap();
            let expected = policy::normalize(typed, None).unwrap();
            assert_eq!(navigated.params["url"], expected);
        }
    }

    #[test]
    fn a_typed_address_is_opened_as_entered_also_when_it_reads_like_the_one_on_show() {
        for (typed, of_another_window) in [
            (
                "http://localhost:3000/export",
                "http://dummy:1@localhost:3000/export",
            ),
            (
                "http://localhost:3000/export?token=[非表示]",
                "http://localhost:3000/export?token=dummy",
            ),
        ] {
            let stage = Stage::opened();
            let opened = |request: Request| {
                let before = stage.browser.cdp.calls_of("Page.navigate").len();
                stage.ask(request).unwrap();
                let navigations = stage.browser.cdp.calls_of("Page.navigate");
                assert_eq!(navigations.len(), before + 1);
                navigations[before].params["url"].clone()
            };
            assert_eq!(opened(open(of_another_window)), of_another_window);
            stage.commit(of_another_window);
            stage.settle();
            let seen = stage.view();
            assert_eq!(seen.url, typed);

            let again = open(&seen.url).at(seen.target);
            assert_eq!(opened(again), of_another_window);
            assert_eq!(opened(open(typed)), typed);
        }
    }

    fn next_frame(outbox: &Outbox) -> Option<crate::model::FrameMeta> {
        let mut waiting = std::iter::from_fn(|| outbox.next(Duration::ZERO));
        waiting.find_map(|outgoing| match outgoing {
            Outgoing::Frame(meta, _) => Some(meta),
            _ => None,
        })
    }

    #[test]
    fn each_live_stretch_begins_with_a_cast_of_its_own() {
        let commit = |stage: &Stage| stage.commit(NEXT);
        let paint_the_next = |stage: &Stage| paint(stage, NEXT);
        let is_shown_already = |_: &Stage| {};
        let stop_loading = |stage: &Stage| drop(stage.later(stop()));
        type Act<'a> = &'a dyn Fn(&Stage);
        let rises: [(&str, Act, Act); 5] = [
            ("commit", &commit, &paint_the_next),
            ("restored page", &restore, &is_shown_already),
            ("stop", &stop_loading, &is_shown_already),
            ("failed freeze", &fail_a_freeze, &is_shown_already),
            ("input given up", &give_an_input_up, &is_shown_already),
        ];
        for (name, rise, show) in rises {
            let stage = with_short_limits();
            let outbox = Outbox::new();
            stage.host.attach(outbox.clone());
            stage.wait_for_calls(START, 1);
            stage.browser.cdp.hold(STOP);
            let before = stage.view().live;
            rise(&stage);
            stage.wait_for_calls(STOP, 1);
            show(&stage);
            stage.emit(PAGE, "Page.screencastFrame", frame(1, 1.0));
            stage.settle();
            assert_eq!(next_frame(&outbox), None, "{name}");
            assert_eq!(stage.browser.cdp.calls_of(START).len(), 1, "{name}");

            stage.browser.cdp.release(STOP);
            stage.wait_for_calls(START, 2);
            stage.emit(PAGE, "Page.screencastFrame", frame(2, 1.0));
            stage.wait_for_calls("Page.screencastFrameAck", 2);
            stage.settle();
            let shown = next_frame(&outbox).unwrap();
            assert_eq!((shown.live, shown.seq), (before + 1, 1), "{name}");
            assert_eq!(stage.view().live, before + 1, "{name}");
            stage.settle();
            assert_eq!(stage.browser.cdp.calls_of(STOP).len(), 1, "{name}");
            assert_eq!(stage.browser.cdp.calls_of(START).len(), 2, "{name}");
        }
    }

    #[test]
    fn a_new_document_is_cast_only_once_it_is_shown() {
        let loaded = |stage: &Stage| stage.emit(PAGE, "Page.loadEventFired", json!({}));
        let stopped = |stage: &Stage| {
            let of_the_page = json!({"frameId": "main"});
            stage.emit(PAGE, "Page.frameStoppedLoading", of_the_page);
        };
        let painted = |stage: &Stage| paint(stage, NEXT);
        let ways: [&dyn Fn(&Stage); 3] = [&painted, &loaded, &stopped];
        for (place, show) in ways.into_iter().enumerate() {
            for stops_meanwhile in [false, true] {
                let stage = Stage::opened();
                stage.host.attach(Outbox::new());
                stage.wait_for_calls("Page.startScreencast", 1);
                let calls = stage.calls_during(|| {
                    stage.commit(NEXT);
                    paint(&stage, HOME);
                    if stops_meanwhile {
                        assert_eq!(stage.ask(stop()), Ok(Reply::Done));
                    }
                });
                let casts = |calls: &[Call]| {
                    let mut casts = methods(calls).join(" ");
                    casts = casts.replace("Page.getNavigationHistory", "");
                    casts.replace("Page.stopLoading", "").trim().to_owned()
                };
                assert_eq!(casts(&calls), "Page.stopScreencast", "{place}");
                let calls = stage.calls_during(|| show(&stage));
                assert_eq!(casts(&calls), "Page.startScreencast", "{place}");
            }
        }
    }

    #[test]
    fn a_stretch_that_begins_during_a_resize_is_cast_at_the_new_size() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        let resizes = "Emulation.setDeviceMetricsOverride";
        stage.browser.cdp.hold(resizes);
        let calls = stage.calls_during(|| {
            drop(stage.later(resize(Viewport::MOBILE)));
            stage.ask(stop()).unwrap();
        });
        let expected = ["Page.stopScreencast", resizes, "Page.stopLoading"];
        assert_eq!(methods(&calls), expected);
        let calls = stage.calls_during(|| stage.browser.cdp.release(resizes));
        assert_eq!(methods(&calls), ["Page.startScreencast"]);
        assert_eq!(bounds(&calls[0]), (390, 844));
    }

    fn newest_view(outbox: &Outbox) -> SessionView {
        let waiting = std::iter::from_fn(|| outbox.next(Duration::ZERO));
        let views = waiting.filter_map(|outgoing| match outgoing {
            Outgoing::Session(view) => Some(*view),
            _ => None,
        });
        views.last().expect("a view since the last look")
    }

    #[test]
    fn nothing_follows_a_press_that_the_host_refused() {
        type Refuse = fn(&Stage, Request) -> ErrorCode;
        fn while_a_freeze_waits(stage: &Stage, press: Request, ends_well: bool) -> ErrorCode {
            stage.browser.cdp.hold("Runtime.evaluate");
            let evaluation = stage.later(evaluate("slow()"));
            let freeze = stage.later(Request::Freeze);
            let refused = code(stage.ask(press));
            if ends_well {
                stage.browser.cdp.release("Runtime.evaluate");
                wait_for(&evaluation).unwrap();
                wait_for(&freeze).unwrap();
                stage.ask(Request::Unfreeze).unwrap();
            } else {
                assert_eq!(wait_for(&freeze).unwrap_err().code, ErrorCode::Conflict);
            }
            refused
        }
        fn behind_a_type(stage: &Stage, press: Request) -> Receiver<Result<Answer>> {
            stage.browser.cdp.hold("Input.insertText");
            drop(stage.later(typed("A", "#a", false)));
            stage.wait_for_calls("Input.insertText", 1);
            let waiting = stage.later(press);
            stage.settle();
            assert!(waiting.try_recv().is_err());
            waiting
        }
        let freeze_fails: Refuse = |stage, press| while_a_freeze_waits(stage, press, false);
        let freeze_ends: Refuse = |stage, press| while_a_freeze_waits(stage, press, true);
        let too_many: Refuse = |stage, press| {
            stage.browser.cdp.hold("Runtime.evaluate");
            for _ in 0..MAX_JOBS {
                drop(stage.later(evaluate("slow()")));
            }
            code(stage.ask(press))
        };
        let too_late: Refuse =
            |stage, press| wait_for(&behind_a_type(stage, press)).unwrap_err().code;
        let page_leaves: Refuse = |stage, press| {
            let waiting = behind_a_type(stage, press);
            drop(stage.later(open(NEXT)));
            wait_for(&waiting).unwrap_err().code
        };
        let short = Limits {
            freeze: Duration::from_secs(2),
            ..Default::default()
        };
        let impatient = Limits {
            answer: Duration::from_secs(2),
            ..Default::default()
        };
        for (name, limits, refuse, expected) in [
            ("freeze fails", short, freeze_fails, ErrorCode::Conflict),
            (
                "freeze ends",
                Limits::default(),
                freeze_ends,
                ErrorCode::Conflict,
            ),
            (
                "too many",
                Limits::default(),
                too_many,
                ErrorCode::Unavailable,
            ),
            ("too late", impatient, too_late, ErrorCode::Conflict),
            (
                "page leaves",
                Limits::default(),
                page_leaves,
                ErrorCode::Conflict,
            ),
        ] {
            let stage = Stage::set(Setting {
                limits,
                ..Default::default()
            });
            stage.open(HOME);
            let (first, second) = (Outbox::new(), Outbox::new());
            stage.host.attach(first);
            stage.host.attach(second.clone());
            stage.settle();
            let live = newest_view(&second).live;
            let of_the_old_stretch = |event| Request::Input { live, event };
            let press = of_the_old_stretch(mouse_press(Button::Left));
            assert_eq!(refuse(&stage, press), expected, "{name}");
            for held_back in ["Runtime.evaluate", "Input.insertText"] {
                stage.browser.cdp.release(held_back);
            }
            stage.settle();
            for event in [mouse_drag(Button::Left), mouse_release(Button::Left)] {
                let refused = stage.ask(of_the_old_stretch(event));
                assert_eq!(code(refused), ErrorCode::Conflict, "{name}");
            }
            let of_the_mouse = "Input.dispatchMouseEvent";
            assert_eq!(stage.browser.cdp.calls_of(of_the_mouse), [], "{name}");

            let live = newest_view(&second).live;
            for event in [mouse_press, mouse_drag, mouse_release] {
                let event = event(Button::Right);
                let sent = stage.ask(Request::Input { live, event });
                assert_eq!(sent, Ok(Reply::Done), "{name}");
            }
            let told = buttons_told(&stage.browser.cdp.calls());
            let expected = [
                ("mousePressed", "right", 2),
                ("mouseMoved", "right", 2),
                ("mouseReleased", "right", 0),
            ];
            let expected = expected.map(|(kind, name, bits)| (kind.into(), name.into(), bits));
            assert_eq!(told, expected, "{name}");
        }
    }

    const MOUSE: &str = "Input.dispatchMouseEvent";
    const STOP: &str = "Page.stopScreencast";
    const START: &str = "Page.startScreencast";
    const RESIZE: &str = "Emulation.setDeviceMetricsOverride";

    #[derive(Clone, Default)]
    struct Queue(Arc<std::sync::Mutex<VecDeque<(&'static str, bool)>>>);

    impl Queue {
        fn is_full_for(&self, methods: &[&'static str]) {
            let refused = methods.iter().map(|method| (*method, false));
            self.0.lock().unwrap().extend(refused);
        }

        fn takes_one_and_is_full_for(&self, method: &'static str) {
            self.0
                .lock()
                .unwrap()
                .extend([(method, true), (method, false)]);
        }

        fn takes(&self, method: &str) -> bool {
            let mut expected = self.0.lock().unwrap();
            let next = expected.iter().position(|(name, _)| *name == method);
            next.and_then(|next| expected.remove(next))
                .is_none_or(|(_, is_taken)| is_taken)
        }
    }

    struct Queued(FakeCdp, Queue);

    impl Cdp for Queued {
        fn share(&self) -> Box<dyn Cdp> {
            self.0.share()
        }

        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
            if !self.1.takes(method) {
                return Err(unavailable("not sent"));
            }
            self.0.send(session, method, params)
        }

        fn send_both(&mut self, first: Order<'_>, second: Order<'_>) -> Result<[CallId; 2]> {
            if !self.1.takes(first.method) || !self.1.takes(second.method) {
                return Err(unavailable("not sent"));
            }
            self.0.send_both(first, second)
        }

        fn call(
            &mut self,
            session: Option<&str>,
            method: &str,
            params: Value,
            timeout: Duration,
        ) -> Result<Value> {
            self.0.call(session, method, params, timeout)
        }

        fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
            self.0.next(wait)
        }

        fn heard(&self) -> u64 {
            self.0.heard()
        }
    }

    struct LaunchedBehindAQueue(FakeBrowser, Queue);

    impl Launcher for LaunchedBehindAQueue {
        fn launch(&mut self, _browser: Option<&Path>) -> Result<Launched> {
            Ok(Launched {
                cdp: Box::new(Queued(self.0.cdp.clone(), self.1.clone())),
                process: Box::new(self.0.process.clone()),
                product: "FakeChrome/1.0".into(),
            })
        }
    }

    fn opened_behind_a_queue(limits: Limits) -> (Stage, Queue) {
        let (browser, queue) = (FakeBrowser::default(), Queue::default());
        show_a_page(&browser);
        let launcher = LaunchedBehindAQueue(browser.clone(), queue.clone());
        let setting = Setting {
            limits,
            ..Default::default()
        };
        let stage = Stage::raise_with(Box::new(launcher), browser, setting);
        stage.until(|view| view.phase == Phase::Ready);
        stage.open(HOME);
        (stage, queue)
    }

    fn picture_after(stage: &Stage, outbox: &Outbox, casts: usize) -> crate::model::FrameMeta {
        stage.wait_for_calls(START, casts);
        let before = stage.browser.cdp.calls_of("Page.screencastFrameAck").len();
        stage.emit(PAGE, "Page.screencastFrame", frame(9, 1.0));
        stage.wait_for_calls("Page.screencastFrameAck", before + 1);
        stage.settle();
        next_frame(outbox).expect("a picture of the new cast")
    }

    #[test]
    fn nothing_follows_an_input_that_was_not_sent() {
        let full: [&[&str]; 3] = [&[MOUSE], &[MOUSE, STOP], &[MOUSE, STOP, STOP, START]];
        for refused in full {
            let (stage, queue) = opened_behind_a_queue(Limits::default());
            let outbox = Outbox::new();
            stage.host.attach(outbox.clone());
            stage.wait_for_calls(START, 1);
            let live = stage.view().live;
            queue.is_full_for(refused);
            let left = [mouse_press, mouse_drag, mouse_release].map(|event| event(Button::Left));
            let answers = left.map(|event| stage.later(Request::Input { live, event }));
            let codes = answers.map(|answer| wait_for(&answer).unwrap_err().code);
            let late = ErrorCode::Conflict;
            assert_eq!(codes, [ErrorCode::Unavailable, late, late], "{refused:?}");
            assert_eq!(stage.browser.cdp.calls_of(MOUSE), [], "{refused:?}");
            assert_eq!(stage.view().live, live + 1, "{refused:?}");

            let shown = picture_after(&stage, &outbox, 2);
            assert_eq!(shown.live, live + 1, "{refused:?}");
            for event in [mouse_press, mouse_drag, mouse_release] {
                let sent = stage.ask(stage.input(event(Button::Right)));
                assert_eq!(sent, Ok(Reply::Done), "{refused:?}");
            }
            assert_eq!(stage.browser.cdp.calls_of(MOUSE).len(), 3, "{refused:?}");
        }
    }

    #[test]
    fn an_input_of_which_only_a_part_was_sent_ends_the_stretch_too() {
        let (stage, queue) = opened_behind_a_queue(Limits::default());
        let key = InputEvent::Key {
            key: "a".into(),
            code: "KeyA".into(),
            key_code: 65,
            text: Some("a".into()),
            command: None,
            mods: Mods::default(),
        };
        let live = stage.view().live;
        queue.takes_one_and_is_full_for("Input.dispatchKeyEvent");
        assert_eq!(code(stage.ask(stage.input(key))), ErrorCode::Unavailable);
        assert_eq!(stage.view().live, live + 1);
    }

    #[test]
    fn a_click_of_the_command_line_ends_where_it_could_not_be_sent() {
        let (stage, queue) = opened_behind_a_queue(Limits::default());
        queue.takes_one_and_is_full_for(MOUSE);
        let refused = stage.ask_from_shell(click(Target::Point { x: 1.0, y: 2.0 }, 2));
        assert_eq!(code(refused), ErrorCode::Unavailable);
        stage.settle();
        let kinds = stage.browser.cdp.calls_of(MOUSE);
        let kinds: Vec<_> = kinds.iter().map(|call| &call.params["type"]).collect();
        assert_eq!(kinds, ["mouseMoved"]);
    }

    #[test]
    fn a_drag_ends_with_a_stop_that_the_host_refuses() {
        let stage = Stage::opened();
        let live = stage.view().live;
        let of_the_drag = |event| Request::Input { live, event };
        let press = of_the_drag(mouse_press(Button::Left));
        assert_eq!(stage.ask(press), Ok(Reply::Done));
        stage.browser.cdp.hold("Runtime.evaluate");
        for _ in 0..MAX_JOBS {
            drop(stage.later(evaluate("slow()")));
        }
        assert_eq!(code(stage.ask(stop())), ErrorCode::Unavailable);
        stage.browser.cdp.release("Runtime.evaluate");
        stage.settle();
        for event in [mouse_drag(Button::Left), mouse_release(Button::Left)] {
            let refused = stage.ask(of_the_drag(event));
            assert_eq!(code(refused), ErrorCode::Conflict);
        }
        assert_eq!(stage.browser.cdp.calls_of(MOUSE).len(), 1);
    }

    #[test]
    fn no_frame_counts_before_the_browser_has_stopped_the_last_cast() {
        for refusals in 1..=2 {
            let stage = Stage::opened();
            let outbox = Outbox::new();
            stage.host.attach(outbox.clone());
            stage.wait_for_calls(START, 1);
            for _ in 0..refusals {
                let refused = Err(unavailable("not stopped"));
                stage.browser.cdp.answer_once(STOP, refused);
            }
            stage.commit(NEXT);
            stage.wait_for_calls(STOP, 1);
            paint(&stage, NEXT);
            for stops in 1..=refusals {
                stage.wait_for_calls(STOP, stops);
                stage.emit(PAGE, "Page.screencastFrame", frame(1, 1.0));
                stage.wait_for_calls("Page.screencastFrameAck", stops);
            }
            assert_eq!(next_frame(&outbox), None, "{refusals}");
            assert_eq!(stage.browser.cdp.calls_of(START).len(), 1, "{refusals}");

            let live = stage.view().live;
            assert_eq!(picture_after(&stage, &outbox, 2).live, live);
            let stops = stage.browser.cdp.calls_of(STOP).len();
            assert_eq!(stops, refusals + 1);
        }
    }

    fn impatient_for_a_picture() -> Limits {
        Limits {
            picture: Duration::from_millis(60),
            ..Default::default()
        }
    }

    fn has_no_picture(view: &SessionView) -> Option<&str> {
        match &view.load {
            Load::Failed { reason } => Some(reason),
            _ => None,
        }
    }

    #[test]
    fn a_cast_that_is_refused_once_is_begun_again_without_a_request() {
        let stage = Stage::opened();
        let outbox = Outbox::new();
        stage.host.attach(outbox.clone());
        stage.wait_for_calls(START, 1);
        let refused = Err(unavailable("not started"));
        stage.browser.cdp.answer_once(START, refused);
        assert_eq!(stage.ask(stop()), Ok(Reply::Done));
        let shown = picture_after(&stage, &outbox, 3);
        assert_eq!(shown.live, stage.view().live);
        assert_eq!(stage.view().load, Load::Loaded);
    }

    #[test]
    fn a_page_without_a_new_picture_says_why_until_one_comes() {
        let refuse = |stage: &Stage, method: &str| {
            let refused = Err(unavailable("out of order"));
            stage.browser.cdp.answer(method, refused);
        };
        type Act<'a> = &'a dyn Fn(&Stage);
        let ends: [(&str, Act, Act, &str); 5] = [
            (
                "stop unanswered",
                &|stage| stage.browser.cdp.hold(STOP),
                &|stage| stage.browser.cdp.release(STOP),
                "応答しない",
            ),
            (
                "start unanswered",
                &|stage| stage.browser.cdp.hold(START),
                &|stage| stage.browser.cdp.release(START),
                "応答しない",
            ),
            (
                "resize unanswered",
                &|stage| {
                    stage.browser.cdp.hold(RESIZE);
                    drop(stage.later(resize(Viewport::MOBILE)));
                },
                &|stage| stage.browser.cdp.release(RESIZE),
                "応答しない",
            ),
            (
                "stop refused",
                &|stage| refuse(stage, STOP),
                &|stage| stage.browser.cdp.answer(STOP, Ok(json!({}))),
                "out of order",
            ),
            (
                "start refused",
                &|stage| refuse(stage, START),
                &|stage| stage.browser.cdp.answer(START, Ok(json!({}))),
                "out of order",
            ),
        ];
        for (name, fail, recover, cause) in ends {
            let stage = Stage::set(Setting {
                limits: impatient_for_a_picture(),
                ..Default::default()
            });
            stage.open(HOME);
            let outbox = Outbox::new();
            stage.host.attach(outbox.clone());
            stage.wait_for_calls(START, 1);
            fail(&stage);
            drop(stage.later(stop()));
            let view = stage.until(|view| has_no_picture(view).is_some());
            assert_eq!(view.phase, Phase::Ready, "{name}");
            let reason = has_no_picture(&view).unwrap();
            assert!(reason.contains(cause), "{name}: {reason}");

            recover(&stage);
            stage.until(|view| view.load == Load::Loaded);
            while next_frame(&outbox).is_some() {}
            let casts = stage.browser.cdp.calls_of(START).len();
            assert_eq!(
                picture_after(&stage, &outbox, casts).live,
                stage.view().live
            );
            std::thread::sleep(2 * impatient_for_a_picture().picture);
            assert_eq!(stage.view().load, Load::Loaded, "{name}");
        }
    }

    #[test]
    fn an_answer_to_the_start_of_an_earlier_cast_says_nothing_about_the_present_one() {
        let answers: [Option<fn() -> Result<Value>>; 3] = [
            None,
            Some(|| Ok(json!({}))),
            Some(|| Err(unavailable("not started"))),
        ];
        for answer in answers {
            for comes_before_the_stop in [false, true] {
                let browser = FakeBrowser::default();
                show_a_page(&browser);
                let cdp = Box::new(browser.cdp.clone());
                let limits = Limits::default();
                let Ok(mut page) = Page::attach(
                    cdp,
                    Viewport::DESKTOP,
                    Connection::Online,
                    Appearance::default(),
                    limits,
                ) else {
                    panic!("the page is not attached")
                };
                let mut state = state_of("/repo");
                state.load = Load::Loaded;
                state.watchers.push((1, Outbox::new()));
                browser.cdp.hold(START);
                browser.cdp.hold(STOP);
                page.follow_watchers(&state);
                let first = browser.cdp.calls_of(START)[0].id;
                page.begin_the_next_live_stretch(&mut state);
                let stop = browser.cdp.calls_of(STOP)[0].id;
                let hear_of_the_first = |page: &mut Page, state: &mut State| {
                    if let Some(answer) = answer {
                        page.on_answer(state, first, answer());
                    }
                };
                if comes_before_the_stop {
                    hear_of_the_first(&mut page, &mut state);
                }
                page.on_answer(&mut state, stop, Ok(json!({})));
                let second = browser.cdp.calls_of(START)[1].id;
                let now = Instant::now();
                page.tick(&mut state, now);
                if !comes_before_the_stop {
                    hear_of_the_first(&mut page, &mut state);
                }
                page.tick(&mut state, now + limits.picture + Duration::from_secs(1));
                let reason = "ページが応答しないため、画像を受け取れませんでした";
                assert_eq!(has_no_picture(&state.view()), Some(reason));
                assert_eq!(browser.cdp.calls_of(STOP).len(), 1);

                page.on_answer(&mut state, second, Ok(json!({})));
                page.tick(&mut state, now + 2 * limits.picture);
                assert_eq!(state.view().load, Load::Loaded);
                assert_eq!(browser.cdp.calls_of(START).len(), 2);
            }
        }
    }

    #[test]
    fn the_first_picture_after_a_failure_follows_the_view_that_takes_the_failure_back() {
        let browser = FakeBrowser::default();
        show_a_page(&browser);
        let cdp = Box::new(browser.cdp.clone());
        let Ok(mut page) = Page::attach(
            cdp,
            Viewport::DESKTOP,
            Connection::Online,
            Appearance::default(),
            Limits::default(),
        ) else {
            panic!("the page is not attached")
        };
        let mut state = state_of("/repo");
        state.load = Load::Loaded;
        let outbox = Outbox::new();
        state.watchers.push((1, outbox.clone()));
        page.follow_watchers(&state);
        state.no_picture = Some("no picture".into());
        assert_eq!(has_no_picture(&state.view()), Some("no picture"));
        assert!(outbox.next(Duration::ZERO).is_some());

        let shown = CdpEvent {
            session: PAGE.map(str::to_owned),
            method: "Page.screencastFrame".into(),
            params: frame(1, 1.0),
        };
        assert_eq!(page.on_event(&mut state, &shown), None);
        let told = [(); 2].map(|()| outbox.next(Duration::ZERO).unwrap());
        let [Outgoing::Session(view), Outgoing::Frame(..)] = told else {
            panic!("{told:?}")
        };
        assert_eq!(view.load, Load::Loaded);
    }

    struct CastBench {
        browser: FakeBrowser,
        page: Page,
        state: State,
        now: Instant,
    }

    impl CastBench {
        fn starting() -> Self {
            let browser = FakeBrowser::default();
            show_a_page(&browser);
            let cdp = Box::new(browser.cdp.clone());
            let limits = Limits::default();
            let Ok(mut page) = Page::attach(
                cdp,
                Viewport::DESKTOP,
                Connection::Online,
                Appearance::default(),
                limits,
            ) else {
                panic!("the page is not attached")
            };
            for method in [START, STOP, RESIZE, "Page.captureScreenshot"] {
                browser.cdp.hold(method);
            }
            let mut state = state_of("/repo");
            state.load = Load::Loaded;
            state.watchers.push((1, Outbox::new()));
            page.follow_watchers(&state);
            let now = Instant::now();
            page.tick(&mut state, now);
            Self {
                browser,
                page,
                state,
                now,
            }
        }

        fn tick_after(&mut self, wait: Duration) {
            self.now += wait;
            self.page.tick(&mut self.state, self.now);
        }

        fn times(&self, method: &str) -> usize {
            self.browser.cdp.calls_of(method).len()
        }

        fn hear(&mut self, method: &str, answer: Result<Value>) {
            if let Some(asked) = self.browser.cdp.calls_of(method).pop() {
                self.page.on_answer(&mut self.state, asked.id, answer);
            }
        }

        fn confirm(&mut self, method: &str) {
            self.hear(method, Ok(json!({})));
        }

        fn refuse(&mut self, method: &str) {
            self.hear(method, Err(unavailable(method)));
        }

        fn on(&mut self, method: &str, params: Value) {
            let event = CdpEvent {
                session: PAGE.map(str::to_owned),
                method: method.into(),
                params,
            };
            assert_eq!(self.page.on_event(&mut self.state, &event), None);
        }

        fn receive_a_picture(&mut self) {
            self.on("Page.screencastFrame", frame(1, 1.0));
        }

        fn commit(&mut self) {
            let next = json!({"id": "main", "loaderId": loader_of(NEXT), "url": NEXT});
            self.on("Page.frameNavigated", json!({"frame": next}));
        }

        fn paint(&mut self) {
            let shown = json!({"frameId": "main", "loaderId": loader_of(NEXT)});
            let painted = json!({"name": "firstPaint"});
            let both = [shown, painted].map(|part| part.as_object().unwrap().clone());
            self.on(
                "Page.lifecycleEvent",
                Value::Object(both.into_iter().flatten().collect()),
            );
        }

        fn ask(&mut self, request: Request) {
            let (answer, _) = mpsc::channel();
            self.page
                .request(&mut self.state, request, Origin::Widget(1), answer);
            while let Some(CdpSignal::Answer { id, result }) = self.page.next(Duration::ZERO) {
                self.page.on_answer(&mut self.state, id, result);
            }
        }

        fn reason(&mut self) -> Option<String> {
            has_no_picture(&self.state.view()).map(str::to_owned)
        }

        fn resize(&mut self, viewport: Viewport) {
            let (answer, _) = mpsc::channel();
            self.page
                .set_viewport(&mut self.state, viewport, Some(answer));
        }

        fn attach(&mut self) {
            self.state.watchers.push((2, Outbox::new()));
            self.page.follow_watchers(&self.state);
        }

        fn detach(&mut self) {
            self.state.watchers.clear();
            self.page.follow_watchers(&self.state);
        }

        fn show_a_frozen_picture(&mut self) {
            let (css_width, css_height) = (1280.0, 800.0);
            let shown = FrozenFrame {
                appearance: Default::default(),
                id: 7,
                url: HOME.into(),
                title: String::new(),
                viewport: Viewport::DESKTOP,
                css_width,
                css_height,
                path: "/shots/7.png".into(),
                scroll: None,
                trail: None,
            };
            self.state.freeze(shown, Arc::default());
            self.page.follow_watchers(&self.state);
        }

        fn show_another_document_in_a_frame(&mut self) {
            let inner = json!({"id": "inner", "parentId": "main", "loaderId": "new"});
            self.on("Page.frameNavigated", json!({"frame": inner}));
        }

        fn cast_and_wait(&mut self) -> String {
            let cast = match self.page.cast {
                Cast::Refused { .. } => "Refused".to_owned(),
                cast => format!("{cast:?}"),
            };
            self.tick_after(Duration::ZERO);
            self.tick_after(SHORTLY);
            let wait = match self.reason() {
                Some(reason) if reason == SILENCE => "kept",
                Some(reason) if reason.contains(START) => "kept, start",
                Some(reason) if reason.contains(STOP) => "kept, stop",
                Some(reason) => panic!("{reason}"),
                None => {
                    self.tick_after(Limits::default().picture);
                    self.reason().map_or("none", |_| "anew")
                }
            };
            format!("{cast} {wait}")
        }
    }

    const EACH_EVENT_IN_EACH_STATE_OF_THE_CAST: &str = "
                        resizing            starting            running             stopping            start refused       stop refused        live
start succeeds          Off kept            Running none        Running none        Stopping kept       Refused kept, start Refused kept, stop  +0
start is refused        Off kept            Refused kept, start Refused anew        Stopping kept       Refused kept, start Refused kept, stop  +0
stop succeeds           Off kept            Starting kept       Running none        Starting kept       Refused kept, start Refused kept, stop  +0
stop is refused         Off kept            Starting kept       Running none        Refused kept, stop  Refused kept, start Refused kept, stop  +0
picture                 Off kept            Running none        Running none        Stopping kept       Refused kept, start Refused kept, stop  +0
stop of the load        Off kept            Stopping kept       Stopping anew       Stopping kept       Refused kept, start Refused kept, stop  +1
commit                  Off none            Stopping none       Stopping none       Stopping none       Refused none        Refused none        +1
commit and paint        Off anew            Stopping anew       Stopping anew       Stopping anew       Refused anew        Refused anew        +1
restored page           Off anew            Stopping anew       Stopping anew       Stopping anew       Refused anew        Refused anew        +1
open                    Off anew            Starting anew       Running none        Stopping anew       Refused anew        Refused anew        +0
freeze begins           Off kept            Stopping none       Stopping none       Stopping none       Refused none        Refused none        +0
freeze fails            Off kept            Stopping anew       Stopping anew       Stopping anew       Refused anew        Refused anew        +1
freeze starts over      Off kept            Stopping none       Stopping none       Stopping none       Refused none        Refused none        +0
frozen page goes on     Off anew            Stopping anew       Stopping anew       Stopping anew       Refused anew        Refused anew        +1
resize                  Off kept            Stopping kept       Stopping anew       Stopping kept       Refused kept, start Refused kept, stop  +0
resize succeeds         Starting kept       Starting kept       Running none        Stopping kept       Refused kept, start Refused kept, stop  +0
widget comes            Off kept            Starting kept       Running none        Stopping kept       Refused kept, start Refused kept, stop  +0
last widget goes        Off none            Stopping none       Stopping none       Stopping none       Refused none        Refused none        +0
widget goes, next comes Off anew            Stopping anew       Stopping anew       Stopping anew       Refused anew        Refused anew        +0
";

    const SILENCE: &str = "ページが応答しないため、画像を受け取れませんでした";
    const SHORTLY: Duration = Duration::from_millis(50);

    #[test]
    fn a_picture_and_an_answered_start_give_the_stop_that_follows_its_whole_time() {
        let ends: [fn(&mut CastBench); 2] = [CastBench::receive_a_picture, |bench| {
            bench.confirm(START);
        }];
        for (number, end) in ends.into_iter().enumerate() {
            let mut bench = CastBench::starting();
            let limit = Limits::default().picture;
            bench.tick_after(limit - SHORTLY);
            end(&mut bench);
            bench.ask(stop());
            assert_eq!(bench.times(STOP), 1, "{number}");
            bench.tick_after(Duration::ZERO);
            bench.tick_after(limit - SHORTLY);
            assert_eq!(bench.reason(), None, "{number}");
            bench.tick_after(SHORTLY);
            assert_eq!(bench.reason().as_deref(), Some(SILENCE), "{number}");
        }
    }

    #[test]
    fn a_failure_ends_with_the_answer_to_the_start_a_picture_and_the_next_document() {
        let ends: [fn(&mut CastBench); 4] = [
            |bench| bench.confirm(START),
            CastBench::receive_a_picture,
            CastBench::commit,
            CastBench::show_a_frozen_picture,
        ];
        for (number, end) in ends.into_iter().enumerate() {
            let mut bench = CastBench::starting();
            bench.tick_after(Limits::default().picture);
            assert_eq!(bench.reason().as_deref(), Some(SILENCE), "{number}");
            end(&mut bench);
            assert_eq!(bench.reason(), None, "{number}");
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Said {
        Refuses(&'static str),
        Confirms(&'static str),
        Repeats,
        Commits,
        Paints,
        IsResized,
    }

    impl Said {
        fn to(self, bench: &mut CastBench) {
            match self {
                Said::Refuses(method) => return bench.refuse(method),
                Said::Confirms(method) => bench.confirm(method),
                Said::Repeats => {
                    let stops = bench.times(STOP);
                    bench.tick_after(2 * CAST_AGAIN_AFTER);
                    assert_eq!(bench.times(STOP), stops + 1);
                }
                Said::Commits => bench.commit(),
                Said::Paints => bench.paint(),
                Said::IsResized => bench.resize(Viewport::MOBILE),
            }
            bench.tick_after(Duration::ZERO);
        }
    }

    #[test]
    fn a_silent_browser_is_not_said_to_refuse_because_it_did_so_before() {
        let start_refused_once = [Said::Refuses(START), Said::Repeats, Said::Confirms(STOP)];
        let stop_refused_once = [
            Said::Commits,
            Said::Refuses(STOP),
            Said::Repeats,
            Said::Confirms(STOP),
            Said::Paints,
        ];
        let nothing_but_the_repetition_is_open = [Said::Refuses(START), Said::Repeats];
        let refused_before_the_commit = [
            Said::Refuses(START),
            Said::Commits,
            Said::Paints,
            Said::Repeats,
            Said::Confirms(STOP),
        ];
        let refused_before_a_resize = [
            Said::Refuses(START),
            Said::Repeats,
            Said::IsResized,
            Said::Confirms(STOP),
        ];
        let stories: [&[Said]; 5] = [
            &start_refused_once,
            &stop_refused_once,
            &nothing_but_the_repetition_is_open,
            &refused_before_the_commit,
            &refused_before_a_resize,
        ];
        for story in stories {
            let mut bench = CastBench::starting();
            for said in story {
                said.to(&mut bench);
            }
            bench.tick_after(Limits::default().picture);
            assert_eq!(bench.reason().as_deref(), Some(SILENCE), "{story:?}");
        }
    }

    #[test]
    fn a_stop_that_succeeds_at_last_leaves_no_refusal_to_a_start_without_an_answer() {
        let mut bench = CastBench::starting();
        let limit = Limits::default().picture;
        bench.tick_after(limit - 4 * CAST_AGAIN_AFTER);
        bench.ask(stop());
        for said in [Said::Refuses(STOP), Said::Repeats, Said::Confirms(STOP)] {
            said.to(&mut bench);
        }
        assert_eq!(bench.times(START), 2);
        bench.tick_after(2 * CAST_AGAIN_AFTER);
        assert_eq!(bench.reason().as_deref(), Some(SILENCE));
    }

    #[test]
    fn a_start_that_goes_on_being_refused_shows_its_reason_at_every_moment() {
        let mut bench = CastBench::starting();
        let round = [
            Said::Refuses(START),
            Said::Repeats,
            Said::Refuses(STOP),
            Said::Repeats,
            Said::Confirms(STOP),
        ];
        let mut shown = Vec::new();
        for _ in 0..30 {
            for said in round {
                said.to(&mut bench);
                shown.extend(bench.reason());
            }
        }
        let is_of = |method: &str| {
            let mut reasons = shown.iter();
            let whole = format!("ページの画像を受け取れませんでした（{method}）");
            reasons.any(|reason| *reason == whole)
        };
        assert!(is_of(START) && is_of(STOP), "{shown:?}");
        assert!(!shown.iter().any(|reason| reason == SILENCE), "{shown:?}");
        assert_eq!(bench.reason(), shown.last().cloned());
        assert!(shown.last().unwrap().contains(START), "{shown:?}");
    }

    #[test]
    fn each_event_does_to_the_wait_for_a_picture_what_the_table_says_in_each_state_of_the_cast() {
        type Act = fn(&mut CastBench);
        let states: [(&str, Act); 6] = [
            ("resizing", |bench| {
                bench.resize(Viewport::MOBILE);
                bench.confirm(STOP);
                bench.tick_after(Limits::default().picture - SHORTLY);
            }),
            ("starting", |bench| {
                bench.tick_after(Limits::default().picture - SHORTLY);
            }),
            ("running", |bench| {
                bench.receive_a_picture();
                bench.tick_after(Limits::default().picture - SHORTLY);
            }),
            ("stopping", |bench| {
                bench.ask(stop());
                bench.tick_after(Limits::default().picture - SHORTLY);
            }),
            ("start refused", |bench| {
                bench.tick_after(Limits::default().picture - SHORTLY);
                bench.refuse(START);
            }),
            ("stop refused", |bench| {
                bench.ask(stop());
                bench.tick_after(Limits::default().picture - SHORTLY);
                bench.refuse(STOP);
            }),
        ];
        let events: [(&str, Act); 19] = [
            ("start succeeds", |bench| bench.confirm(START)),
            ("start is refused", |bench| bench.refuse(START)),
            ("stop succeeds", |bench| bench.confirm(STOP)),
            ("stop is refused", |bench| bench.refuse(STOP)),
            ("picture", CastBench::receive_a_picture),
            ("stop of the load", |bench| bench.ask(stop())),
            ("commit", CastBench::commit),
            ("commit and paint", |bench| {
                bench.commit();
                bench.paint();
            }),
            ("restored page", |bench| {
                let frame = json!({"id": "main", "loaderId": loader_of(HOME), "url": HOME});
                let restored = json!({"type": "BackForwardCacheRestore", "frame": frame});
                bench.on("Page.frameNavigated", restored);
            }),
            ("open", |bench| {
                let answer = None;
                bench.page.open(&mut bench.state, NEXT.into(), None, answer);
            }),
            ("freeze begins", |bench| bench.ask(Request::Freeze)),
            ("freeze fails", |bench| {
                bench.ask(Request::Freeze);
                bench.ask(Request::Unfreeze);
            }),
            ("freeze starts over", |bench| {
                bench.ask(Request::Freeze);
                bench.show_another_document_in_a_frame();
            }),
            ("frozen page goes on", |bench| {
                bench.show_a_frozen_picture();
                bench.ask(Request::Unfreeze);
            }),
            ("resize", |bench| bench.resize(Viewport::TABLET)),
            ("resize succeeds", |bench| bench.confirm(RESIZE)),
            ("widget comes", CastBench::attach),
            ("last widget goes", CastBench::detach),
            ("widget goes, next comes", |bench| {
                bench.detach();
                bench.attach();
            }),
        ];
        let line = |name: &str, cells: &[String]| {
            let cells: Vec<_> = cells.iter().map(|cell| format!("{cell:<20}")).collect();
            format!("{name:<24}{}", cells.concat())
                .trim_end()
                .to_owned()
        };
        let names = states.map(|(name, _)| name.to_owned());
        let mut table = vec![line("", &[&names[..], &["live".into()]].concat())];
        for (name, happen) in events {
            let mut cells = Vec::new();
            let mut rises = HashSet::new();
            for (_, reach) in states {
                let mut bench = CastBench::starting();
                reach(&mut bench);
                let live = bench.state.live;
                happen(&mut bench);
                rises.insert(bench.state.live - live);
                cells.push(bench.cast_and_wait());
            }
            assert_eq!(rises.len(), 1, "{name}: {rises:?}");
            cells.extend(rises.into_iter().map(|by| format!("+{by}")));
            table.push(line(name, &cells));
        }
        let table = table.join("\n");
        println!("{table}");
        assert_eq!(
            table,
            EACH_EVENT_IN_EACH_STATE_OF_THE_CAST.trim_matches('\n')
        );
    }

    #[test]
    fn a_missing_picture_is_no_failure_while_no_live_one_is_due() {
        let stage = Stage::set(Setting {
            limits: impatient_for_a_picture(),
            ..Default::default()
        });
        stage.open(HOME);
        let wait = || std::thread::sleep(3 * impatient_for_a_picture().picture);
        wait();
        assert_eq!(stage.view().load, Load::Loaded, "without a window");
        stage.host.attach(Outbox::new());
        stage.wait_for_calls(START, 1);
        stage.browser.cdp.hold(STOP);
        stage.freeze();
        wait();
        assert_eq!(stage.view().load, Load::Loaded, "while frozen");
        stage.ask(Request::Unfreeze).unwrap();
        stage.until(|view| has_no_picture(view).is_some());
        stage.freeze();
        assert_eq!(stage.view().load, Load::Loaded, "frozen after a failure");
    }

    #[test]
    fn opening_an_address_replaces_a_browser_that_gives_no_picture() {
        for url in [HOME, NEXT] {
            let stage = Stage::set(Setting {
                limits: impatient_for_a_picture(),
                ..Default::default()
            });
            stage.open(HOME);
            stage.host.attach(Outbox::new());
            stage.wait_for_calls(START, 1);
            stage.browser.cdp.hold(STOP);
            let live = stage.view().live;
            drop(stage.later(stop()));
            stage.until(|view| has_no_picture(view).is_some());

            let next = stage.launcher.add();
            show_a_page(&next);
            stage.ask(open(url)).unwrap();
            let navigated = next.cdp.wait_for_calls("Page.navigate", 1, SOON);
            assert_eq!(navigated[0].params["url"], url);
            next.cdp.wait_for_calls(START, 1, SOON);
            assert_eq!(stage.browser.process.stops(), 1);
            let view = stage.until(|view| view.load == Load::Loading);
            assert_eq!(view.phase, Phase::Ready);
            assert!(view.live > live + 1);
        }
    }

    struct Chance(u64);

    impl Chance {
        fn below(&mut self, sides: u64) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = self.0;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (mixed ^ (mixed >> 31)) % sides
        }
    }

    struct WatchingWindow {
        outbox: Arc<Outbox>,
        view: SessionView,
        picture: Option<u64>,
        period: Option<u64>,
        held: Option<u32>,
        presses: u32,
    }

    impl WatchingWindow {
        fn attach(stage: &Stage) -> Self {
            let outbox = Outbox::new();
            stage.host.attach(outbox.clone());
            Self {
                outbox,
                view: stage.view(),
                picture: None,
                period: None,
                held: None,
                presses: 0,
            }
        }

        fn hear_one(&mut self) {
            match self.outbox.next(Duration::ZERO) {
                Some(Outgoing::Session(view)) => self.view = *view,
                Some(Outgoing::Frame(meta, _)) => {
                    self.outbox.frame_taken(meta.seq);
                    self.picture = meta.frozen.is_none().then_some(meta.live);
                }
                _ => {}
            }
            let live = Some(self.view.live).filter(|_| self.view.frozen.is_none());
            let period = live.filter(|_| self.picture == live);
            if std::mem::replace(&mut self.period, period) != period {
                self.held = None;
            }
        }

        fn at(&self, event: InputEvent, number: u32) -> Option<Request> {
            let mut event = event;
            if let InputEvent::Press { x, .. }
            | InputEvent::Move { x, .. }
            | InputEvent::Release { x, .. } = &mut event
            {
                *x = number.into();
            }
            let live = self.period?;
            Some(Request::Input { live, event })
        }

        fn press(&mut self) -> Option<Request> {
            self.presses += 1;
            self.held = self.period.map(|_| self.presses);
            self.at(mouse_press(Button::Left), self.presses)
        }

        fn drag(&self) -> Option<Request> {
            self.at(mouse_drag(Button::Left), self.held?)
        }

        fn let_go(&mut self) -> Option<Request> {
            let held = self.held.take()?;
            self.at(mouse_release(Button::Left), held)
        }
    }

    fn follows_its_press(calls: &[Call]) -> bool {
        let mut pressed = HashSet::new();
        let of_the_mouse = calls
            .iter()
            .filter(|call| call.method == "Input.dispatchMouseEvent");
        let mut numbered = of_the_mouse.map(|call| {
            let number = call.params["x"].as_f64().unwrap() as u32;
            (call.params["type"] == "mousePressed", number)
        });
        numbered.all(|(is_a_press, number)| {
            if is_a_press {
                pressed.insert(number)
            } else {
                pressed.contains(&number)
            }
        })
    }

    fn some_orders_never_part_a_drag_from_its_press(seeds: std::ops::Range<u64>) {
        let slow = [
            "Runtime.evaluate",
            "Input.insertText",
            "Page.stopScreencast",
        ];
        let mut inputs = 0;
        let enough = (seeds.end - seeds.start) as usize;
        for seed in seeds {
            let mut chance = Chance(seed);
            let (stage, queue) = opened_behind_a_queue(Limits {
                answer: Duration::from_millis(40),
                freeze: Duration::from_millis(40),
                ..Default::default()
            });
            let mut window = WatchingWindow::attach(&stage);
            let mut frames = 0;
            let mut steps = Vec::new();
            let mut show_a_frame = |stage: &Stage| {
                frames += 1;
                stage.emit(PAGE, "Page.screencastFrame", frame(frames, 1.0));
            };
            for _ in 0..60 {
                let step = chance.below(36);
                steps.push(step);
                let asked = match step {
                    0..3 => window.press(),
                    3..7 => window.drag(),
                    7..9 => window.let_go(),
                    9..14 => {
                        window.hear_one();
                        None
                    }
                    14..17 => {
                        show_a_frame(&stage);
                        None
                    }
                    17 => Some(Request::Freeze),
                    18 | 32..36 => Some(Request::Unfreeze),
                    19 => Some(stop()),
                    20 => Some(evaluate("slow()")),
                    21 => Some(typed("A", "#a", false)),
                    22 => Some(open(NEXT)),
                    23 => {
                        stage.commit(NEXT);
                        paint(&stage, NEXT);
                        None
                    }
                    24 => {
                        let method = slow[chance.below(3) as usize];
                        stage.browser.cdp.hold(method);
                        None
                    }
                    25 => {
                        let method = [STOP, START][chance.below(2) as usize];
                        let refused = Err(unavailable("out of order"));
                        stage.browser.cdp.answer_once(method, refused);
                        None
                    }
                    26..28 => {
                        queue.is_full_for(&[[MOUSE, STOP, START][chance.below(3) as usize]]);
                        None
                    }
                    _ => {
                        for method in slow {
                            stage.browser.cdp.release(method);
                        }
                        None
                    }
                };
                if let Some(request) = asked {
                    drop(stage.later(request));
                }
                if chance.below(3) > 0 {
                    stage.view();
                }
                if chance.below(2) == 0 {
                    show_a_frame(&stage);
                    stage.view();
                    window.hear_one();
                    window.hear_one();
                }
            }
            let gets_input = |call: &Call| call.method == MOUSE;
            inputs += stage
                .browser
                .cdp
                .calls()
                .iter()
                .filter(|c| gets_input(c))
                .count();
            for method in slow {
                stage.browser.cdp.release(method);
            }
            queue.0.lock().unwrap().clear();
            drop(stage.ask(Request::Unfreeze));
            stage.emit(PAGE, "Page.loadEventFired", json!({}));
            let until = Instant::now() + SOON;
            loop {
                stage.settle();
                show_a_frame(&stage);
                stage.settle();
                for _ in 0..3 {
                    window.hear_one();
                }
                let newest = stage.view();
                if window.period == Some(newest.live) && newest.frozen.is_none() {
                    break;
                }
                assert!(Instant::now() < until, "seed {seed} after {steps:?}");
            }
            let requests = [window.press(), window.drag(), window.let_go()];
            for request in requests {
                let sent = stage.ask(request.unwrap());
                assert_eq!(sent, Ok(Reply::Done), "seed {seed} after {steps:?}");
            }
            let calls = stage.browser.cdp.calls();
            assert!(follows_its_press(&calls), "seed {seed} after {steps:?}");
        }
        assert!(
            inputs > enough,
            "the orders gave the page only {inputs} inputs"
        );
    }

    struct StandsStillAfterInput(FakeCdp, Duration);

    impl Cdp for StandsStillAfterInput {
        fn share(&self) -> Box<dyn Cdp> {
            self.0.share()
        }

        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
            let sent = self.0.send(session, method, params);
            if method == MOUSE {
                std::thread::sleep(self.1);
            }
            sent
        }

        fn call(
            &mut self,
            session: Option<&str>,
            method: &str,
            params: Value,
            timeout: Duration,
        ) -> Result<Value> {
            self.0.call(session, method, params, timeout)
        }

        fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
            self.0.next(wait)
        }

        fn heard(&self) -> u64 {
            self.0.heard()
        }
    }

    struct LaunchedStandingStill(FakeBrowser, Duration);

    impl Launcher for LaunchedStandingStill {
        fn launch(&mut self, _browser: Option<&Path>) -> Result<Launched> {
            Ok(Launched {
                cdp: Box::new(StandsStillAfterInput(self.0.cdp.clone(), self.1)),
                process: Box::new(self.0.process.clone()),
                product: "FakeChrome/1.0".into(),
            })
        }
    }

    #[test]
    fn an_answer_that_came_in_time_is_not_late_because_the_host_stood_still() {
        let limits = Limits {
            answer: Duration::from_millis(200),
            ..Default::default()
        };
        let browser = FakeBrowser::default();
        show_a_page(&browser);
        let launcher = LaunchedStandingStill(browser.clone(), 2 * limits.answer);
        let setting = Setting {
            limits,
            ..Default::default()
        };
        let stage = Stage::raise_with(Box::new(launcher), browser, setting);
        stage.until(|view| view.phase == Phase::Ready);
        stage.open(HOME);
        let press = stage.input(mouse_press(Button::Left));
        assert_eq!(stage.ask(press), Ok(Reply::Done));
    }

    #[test]
    fn in_a_first_series_of_orders_the_page_gets_no_drag_and_no_release_without_its_press() {
        some_orders_never_part_a_drag_from_its_press(0..30);
    }

    #[test]
    fn in_a_second_series_of_orders_the_page_gets_no_drag_and_no_release_without_its_press() {
        some_orders_never_part_a_drag_from_its_press(30..60);
    }

    #[test]
    fn in_a_third_series_of_orders_the_page_gets_no_drag_and_no_release_without_its_press() {
        some_orders_never_part_a_drag_from_its_press(60..90);
    }

    #[test]
    fn in_a_fourth_series_of_orders_the_page_gets_no_drag_and_no_release_without_its_press() {
        some_orders_never_part_a_drag_from_its_press(90..120);
    }

    fn bounds(started: &Call) -> (u64, u64) {
        let side = |name: &str| started.params[name].as_u64().unwrap();
        (side("maxWidth"), side("maxHeight"))
    }

    const CAST_AND_SIZE: [&str; 3] = [
        "Page.stopScreencast",
        "Emulation.setDeviceMetricsOverride",
        "Page.startScreencast",
    ];

    #[test]
    fn a_cast_is_bounded_by_the_viewport_and_by_the_largest_frame() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        let started = stage.wait_for_calls("Page.startScreencast", 1);
        assert_eq!(bounds(&started[0]), (1280, 800));
        let largest = Viewport::custom(3840, 2160).unwrap();
        for (viewport, bounded) in [(Viewport::MOBILE, (390, 844)), (largest, (2560, 2160))] {
            let calls = stage.calls_during(|| {
                stage.ask(Request::SetViewport { viewport }).unwrap();
            });
            assert_eq!(methods(&calls), CAST_AND_SIZE);
            assert_eq!(calls[1].params["width"], viewport.width);
            assert_eq!(bounds(&calls[2]), bounded);
        }
    }

    #[test]
    fn no_cast_starts_before_the_browser_has_answered_every_resize() {
        let stage = Stage::opened();
        let first = stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        let resizes = "Emulation.setDeviceMetricsOverride";
        stage.browser.cdp.hold(resizes);
        let calls = stage.calls_during(|| {
            for viewport in [Viewport::MOBILE, Viewport::TABLET] {
                drop(stage.later(Request::SetViewport { viewport }));
            }
            stage.host.attach(Outbox::new());
            stage.host.detach(first);
        });
        assert_eq!(methods(&calls), ["Page.stopScreencast", resizes, resizes]);
        let calls = stage.calls_during(|| stage.browser.cdp.release(resizes));
        assert_eq!(methods(&calls), ["Page.startScreencast"]);
        assert_eq!(bounds(&calls[0]), (820, 1180));
    }

    #[test]
    fn a_widget_that_attaches_during_a_resize_gets_a_cast_of_the_new_size() {
        let stage = Stage::opened();
        let resizes = "Emulation.setDeviceMetricsOverride";
        stage.browser.cdp.hold(resizes);
        let resized = stage.later(Request::SetViewport {
            viewport: Viewport::MOBILE,
        });
        let calls = stage.calls_during(|| {
            stage.host.attach(Outbox::new());
        });
        assert!(!methods(&calls).contains(&"Page.startScreencast"));
        stage.browser.cdp.release(resizes);
        wait_for(&resized).unwrap();
        let started = stage.wait_for_calls("Page.startScreencast", 1);
        assert_eq!(bounds(&started[0]), (390, 844));
    }

    #[test]
    fn a_cast_goes_on_with_its_old_bounds_after_a_refused_resize() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        stage.browser.cdp.answer_once(
            "Emulation.setDeviceMetricsOverride",
            Err(unavailable("not supported")),
        );
        let calls = stage.calls_during(|| {
            let refused = stage.ask(Request::SetViewport {
                viewport: Viewport::MOBILE,
            });
            assert_eq!(code(refused), ErrorCode::Unavailable);
        });
        assert_eq!(methods(&calls), CAST_AND_SIZE);
        assert_eq!(bounds(&calls[2]), (1280, 800));
    }

    fn open_a_chooser(stage: &Stage, session: &str, mode: &str) -> FileChooser {
        let before = stage.view().file_chooser.map(|chooser| chooser.id);
        let opened = json!({"frameId": "main", "mode": mode, "backendNodeId": 42});
        stage.emit(Some(session), "Page.fileChooserOpened", opened);
        let is_new = |view: &SessionView| {
            let chooser = view.file_chooser.map(|chooser| chooser.id);
            chooser.is_some() && chooser != before
        };
        stage.until(is_new).file_chooser.unwrap()
    }

    fn shown_to(window: &Outbox) -> FileChooser {
        newest_view(window).file_chooser.unwrap()
    }

    fn upload(to: UploadTo, files: &[&std::path::Path]) -> Request {
        let files = files.iter().map(|file| file.to_path_buf()).collect();
        Request::Upload { to, files }
    }

    #[test]
    fn a_file_chooser_belongs_to_whoever_acted_last_and_takes_files_once() {
        let stage = Stage::opened();
        let file = stage.files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();

        stage.ask_from_shell(click(selector("#pick"), 1)).unwrap();
        let windows = [(); 2].map(|()| {
            let window = Outbox::new();
            stage.host.attach(window.clone());
            window
        });
        let shown = |mode: &str| {
            let chooser = open_a_chooser(&stage, "page", mode);
            let for_whom = windows.each_ref().map(|w| shown_to(w).is_for_the_window);
            (chooser, for_whom)
        };
        assert_eq!(shown("selectMultiple").1, [false, false]);
        assert!(stage.notices().iter().any(|n| n.contains("upload")));

        let pressed = stage.input(mouse_press(Button::Left));
        stage.ask(pressed).unwrap();
        let (chooser, for_whom) = shown("selectSingle");
        assert_eq!((chooser.multiple, for_whom), (false, [true, false]));

        let to = || UploadTo::Chooser(chooser.id);
        for (request, refused) in [
            (upload(to(), &[&file, &file]), ErrorCode::InvalidRequest),
            (upload(to(), &[]), ErrorCode::InvalidRequest),
            (
                upload(to(), &[&stage.files.path().join("absent")]),
                ErrorCode::InvalidRequest,
            ),
            (
                upload(to(), &[stage.files.path()]),
                ErrorCode::InvalidRequest,
            ),
            (
                upload(UploadTo::Chooser(chooser.id - 1), &[&file]),
                ErrorCode::NotFound,
            ),
        ] {
            assert_eq!(code(stage.ask(request)), refused);
        }
        assert_eq!(stage.view().file_chooser, Some(chooser));
        assert_eq!(stage.ask(upload(to(), &[&file])), Ok(Reply::Done));
        let given = stage.browser.cdp.calls_of("DOM.setFileInputFiles");
        assert_eq!(given.len(), 1);
        assert_eq!(given[0].params["files"], json!([file]));
        assert_eq!(given[0].params["backendNodeId"], 42);
        assert_eq!(stage.view().file_chooser, None);
        assert_eq!(
            code(stage.ask(upload(UploadTo::OpenChooser, &[&file]))),
            ErrorCode::NotFound
        );
    }

    #[test]
    fn a_drop_of_anything_but_files_is_refused_and_ends_no_stretch() {
        let stage = Stage::opened();
        let file = stage.files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();
        let drop = |files: Vec<PathBuf>| {
            let (x, y) = (1.0, 2.0);
            stage.ask(stage.input(InputEvent::Drop { x, y, files }))
        };
        let live = stage.view().live;
        for refused in [
            vec![],
            vec!["a.png".into()],
            vec![file.clone(), stage.files.path().join("absent")],
            vec![stage.files.path().to_owned()],
        ] {
            assert_eq!(code(drop(refused)), ErrorCode::InvalidRequest);
        }
        let drags = || stage.browser.cdp.calls_of("Input.dispatchDragEvent").len();
        assert_eq!((drags(), stage.view().live), (0, live));
        assert_eq!(drop(vec![file]), Ok(Reply::Done));
        assert_eq!(drags(), 3);
    }

    #[test]
    fn only_a_press_or_a_key_makes_a_file_chooser_one_of_the_window() {
        let stage = Stage::opened();
        let window = Outbox::new();
        stage.host.attach(window.clone());
        let opens_for_the_window = || {
            open_a_chooser(&stage, "page", "selectSingle");
            shown_to(&window).is_for_the_window
        };
        let mods = Mods::default();
        let (x, y, held) = (1.0, 2.0, Vec::new());
        let passing = [
            InputEvent::Move {
                x,
                y,
                held: held.clone(),
                mods,
            },
            InputEvent::Wheel {
                x,
                y,
                dx: 0.0,
                dy: 9.0,
                held,
                mods,
            },
        ];
        for event in passing {
            stage.ask_from_shell(click(selector("#pick"), 1)).unwrap();
            stage.ask(stage.input(event.clone())).unwrap();
            assert!(!opens_for_the_window(), "{event:?}");

            let pressed = stage.input(mouse_press(Button::Left));
            stage.ask(pressed).unwrap();
            stage.ask(stage.input(event.clone())).unwrap();
            assert!(opens_for_the_window(), "{event:?}");
        }

        stage.ask_from_shell(click(selector("#pick"), 1)).unwrap();
        let event = mouse_press(Button::Left);
        let live = stage.view().live - 1;
        assert_eq!(
            code(stage.ask(Request::Input { live, event })),
            ErrorCode::Conflict
        );
        assert!(!opens_for_the_window());

        let scrolls = "DOM.scrollIntoViewIfNeeded";
        let before = stage.browser.cdp.calls_of(scrolls).len();
        stage.browser.cdp.hold(scrolls);
        let picks = click(selector("#pick"), 1);
        let clicked = stage.host.submit(picks, Origin::Cli);
        stage.wait_for_calls(scrolls, before + 1);
        let pressed = stage.input(mouse_press(Button::Left));
        stage.ask(pressed).unwrap();
        stage.browser.cdp.release(scrolls);
        wait_for(&clicked).unwrap();
        assert!(!opens_for_the_window());
    }

    #[test]
    fn a_file_chooser_ends_with_the_frame_or_the_document_of_its_input() {
        let stage = Stage::opened();
        let ends = [
            ("Page.frameDetached", json!({"frameId": "inside"})),
            (
                "Page.frameNavigated",
                json!({"frame": {
                    "id": "inside", "parentId": "main", "loaderId": "l", "url": "http://h/next"
                }}),
            ),
        ];
        for (method, params) in ends {
            let opened = json!({"frameId": "inside", "mode": "selectSingle", "backendNodeId": 42});
            stage.emit(PAGE, "Page.fileChooserOpened", opened);
            stage.until(|view| view.file_chooser.is_some());
            let mut of_another = params.clone();
            match method {
                "Page.frameDetached" => of_another["frameId"] = json!("other"),
                _ => of_another["frame"]["id"] = json!("other"),
            }
            stage.emit(PAGE, method, of_another);
            stage.settle();
            assert!(stage.view().file_chooser.is_some(), "{method}");
            stage.emit(PAGE, method, params);
            stage.settle();
            assert_eq!(stage.view().file_chooser, None, "{method}");
        }
    }

    #[test]
    fn a_file_chooser_stays_open_until_the_browser_has_taken_the_files() {
        let stage = Stage::opened();
        let file = stage.files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();
        let gives = "DOM.setFileInputFiles";
        let chooser = open_a_chooser(&stage, "page", "selectSingle");
        let request = || upload(UploadTo::Chooser(chooser.id), &[&file]);
        let refused = Error::new(ErrorCode::Unavailable, "Node is not a file input element");
        stage.browser.cdp.answer_once(gives, Err(refused));
        assert_eq!(code(stage.ask(request())), ErrorCode::InvalidRequest);
        assert_eq!(stage.view().file_chooser, Some(chooser));

        stage.browser.cdp.hold(gives);
        let (first, second) = (stage.later(request()), stage.later(request()));
        stage.wait_for_calls(gives, 2);
        stage.settle();
        assert_eq!(stage.browser.cdp.calls_of(gives).len(), 2);
        stage.browser.cdp.release(gives);
        assert_eq!(wait_for(&first).map(|answer| answer.reply), Ok(Reply::Done));
        let second = wait_for(&second).map(|answer| answer.reply);
        assert_eq!(code(second), ErrorCode::NotFound);
        assert_eq!(stage.view().file_chooser, None);
    }

    #[test]
    fn files_for_the_open_chooser_reach_none_that_opened_while_they_waited() {
        let stage = Stage::opened();
        let file = stage.files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();
        let gives = "DOM.setFileInputFiles";
        open_a_chooser(&stage, "page", "selectSingle");
        stage.browser.cdp.hold(gives);
        let first = stage.later(upload(UploadTo::Element("#one".into()), &[&file]));
        stage.wait_for_calls(gives, 1);
        let waiting = stage.later(upload(UploadTo::OpenChooser, &[&file]));
        stage.settle();
        let newer = open_a_chooser(&stage, "page", "selectSingle");
        stage.browser.cdp.release(gives);
        wait_for(&first).unwrap();
        let waited = wait_for(&waiting).map(|answer| answer.reply);
        assert_eq!(code(waited), ErrorCode::NotFound);
        assert_eq!(stage.browser.cdp.calls_of(gives).len(), 1);
        assert_eq!(
            stage.view().file_chooser.map(|chooser| chooser.id),
            Some(newer.id)
        );
    }

    #[test]
    fn a_chooser_takes_no_files_again_while_the_browser_owes_an_answer() {
        let limits = Limits {
            answer: Duration::from_millis(80),
            ..Default::default()
        };
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        let file = stage.files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();
        let gives = "DOM.setFileInputFiles";
        let chooser = open_a_chooser(&stage, "page", "selectSingle");
        let request = || upload(UploadTo::Chooser(chooser.id), &[&file]);
        stage.browser.cdp.hold(gives);
        assert_eq!(code(stage.ask(request())), ErrorCode::OutcomeUnknown);
        assert_eq!(code(stage.ask(request())), ErrorCode::Conflict);
        assert_eq!(stage.browser.cdp.calls_of(gives).len(), 1);
        stage.browser.cdp.release(gives);
        stage.until(|view| view.file_chooser.is_none());
    }

    #[test]
    fn what_the_command_line_types_or_uploads_opens_no_chooser_of_the_window() {
        let stage = Stage::opened();
        let file = stage.files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();
        let window = Outbox::new();
        stage.host.attach(window.clone());
        let typed = |target: Option<Target>| Request::Type {
            clear: false,
            text: "a".into(),
            target,
            submit: false,
        };
        for request in [
            typed(None),
            typed(Some(selector("#one"))),
            upload(UploadTo::Element("#one".into()), &[&file]),
        ] {
            let pressed = stage.input(mouse_press(Button::Left));
            stage.ask(pressed).unwrap();
            stage.ask_from_shell(request.clone()).unwrap();
            open_a_chooser(&stage, "page", "selectSingle");
            assert!(!shown_to(&window).is_for_the_window, "{request:?}");
        }
    }

    fn opened_with_a_picture() -> (Stage, PathBuf) {
        let stage = Stage::opened();
        let file = stage.files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();
        (stage, file)
    }

    fn drop_of(stage: &Stage, file: &std::path::Path, count: usize) -> Request {
        let files = vec![file.to_owned(); count];
        let (x, y) = (1.0, 2.0);
        stage.input(InputEvent::Drop { x, y, files })
    }

    const DRAGS: &str = "Input.dispatchDragEvent";
    const GIVES: &str = "DOM.setFileInputFiles";

    #[test]
    fn files_without_an_open_chooser_wait_for_none() {
        let (stage, file) = opened_with_a_picture();
        stage.browser.cdp.hold(GIVES);
        let first = stage.later(upload(UploadTo::Element("#one".into()), &[&file]));
        stage.wait_for_calls(GIVES, 1);
        let waiting = stage.later(upload(UploadTo::OpenChooser, &[&file]));
        stage.settle();
        let opened = open_a_chooser(&stage, "page", "selectSingle");
        stage.browser.cdp.release(GIVES);
        wait_for(&first).unwrap();
        let waited = wait_for(&waiting).map(|answer| answer.reply);
        assert_eq!(code(waited), ErrorCode::NotFound);
        assert_eq!(stage.browser.cdp.calls_of(GIVES).len(), 1);
        assert_eq!(stage.view().file_chooser, Some(opened));
    }

    #[test]
    fn a_drop_reaches_no_page_that_came_while_its_place_was_looked_up() {
        let (stage, file) = opened_with_a_picture();
        let looks = "DOM.getNodeForLocation";
        stage.browser.cdp.hold(looks);
        let dropped = stage.later(drop_of(&stage, &file, 2));
        stage.wait_for_calls(looks, 1);
        stage.commit("http://localhost:3000/next");
        stage.browser.cdp.release(looks);
        let dropped = wait_for(&dropped).map(|answer| answer.reply);
        assert_eq!(code(dropped), ErrorCode::Conflict);
        assert!(stage.browser.cdp.calls_of(DRAGS).is_empty());
    }

    #[test]
    fn a_drop_on_a_place_that_cannot_be_looked_up_is_refused() {
        for method in ["DOM.getNodeForLocation", "DOM.describeNode"] {
            for cause in [ErrorCode::Unavailable, ErrorCode::Timeout] {
                let (stage, file) = opened_with_a_picture();
                stage
                    .browser
                    .cdp
                    .answer(method, Err(Error::new(cause, "no answer")));
                assert!(stage.ask(drop_of(&stage, &file, 2)).is_err(), "{method}");
                assert!(stage.browser.cdp.calls_of(DRAGS).is_empty(), "{method}");
            }
        }
    }

    fn drop_inside_a_frame(stage: &Stage, file: &std::path::Path) -> Request {
        let files = vec![file.to_owned(); 2];
        let (x, y) = (50.0, 45.0);
        stage.input(InputEvent::Drop { x, y, files })
    }

    #[test]
    fn a_drop_into_a_frame_that_cannot_be_looked_into_is_refused() {
        let (stage, file) = opened_with_a_picture();
        let cdp = &stage.browser.cdp;
        show_a_frame_of_another_process(cdp);
        cdp.hold("Fetch.enable");
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.wait_for_calls("Fetch.enable", 2);
        assert!(stage.ask(drop_inside_a_frame(&stage, &file)).is_err());
        cdp.release("Fetch.enable");
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 1);
        stage.settle();
        assert_eq!(
            stage.ask(drop_inside_a_frame(&stage, &file)),
            Ok(Reply::Done)
        );
        assert_eq!(cdp.calls_of(DRAGS).len(), 3);
        for method in [
            "DOM.getNodeForLocation",
            "Page.createIsolatedWorld",
            "DOM.getBoxModel",
        ] {
            let (stage, file) = opened_with_a_picture();
            let cdp = &stage.browser.cdp;
            show_a_frame_of_another_process(cdp);
            attach_a_frame(&stage);
            stage.settle();
            let failing = if method == "DOM.getBoxModel" {
                "page"
            } else {
                "inner"
            };
            cdp.answer_with(method, move |call| {
                if call.session.as_deref() == Some(failing) {
                    return Err(Error::new(ErrorCode::Unavailable, "no answer"));
                }
                Ok(json!({"backendNodeId": 70, "nodeId": 7, "frameId": "main",
                    "executionContextId": 3}))
            });
            let dropped = stage.ask(drop_inside_a_frame(&stage, &file));
            assert!(dropped.is_err(), "{method}");
            assert!(cdp.calls_of(DRAGS).is_empty(), "{method}");
        }
    }

    #[test]
    fn a_drop_reaches_no_document_that_came_into_its_frame_meanwhile() {
        for inside in [true, false] {
            let (stage, file) = opened_with_a_picture();
            let cdp = &stage.browser.cdp;
            show_a_frame_of_another_process(cdp);
            attach_a_frame(&stage);
            stage.settle();
            cdp.hold("DOM.getBoxModel");
            let dropped = stage.later(drop_inside_a_frame(&stage, &file));
            stage.wait_for_calls("DOM.getBoxModel", 1);
            let changed = if inside { "frame-1" } else { "frame-9" };
            shows_another_document(&stage, "inner", changed);
            stage.settle();
            cdp.release("DOM.getBoxModel");
            let dropped = wait_for(&dropped).map(|answer| answer.reply);
            if inside {
                assert_eq!(code(dropped), ErrorCode::Conflict);
                assert!(cdp.calls_of(DRAGS).is_empty());
            } else {
                assert_eq!(dropped, Ok(Reply::Done));
            }
        }
    }

    #[test]
    fn a_drop_reaches_nothing_that_a_removed_frame_covered() {
        let (stage, file) = opened_with_a_picture();
        let looks = "Page.getLayoutMetrics";
        stage.browser.cdp.hold(looks);
        let dropped = stage.later(drop_of(&stage, &file, 1));
        stage.wait_for_calls(looks, 1);
        let gone = json!({"frameId": "frame-9"});
        stage.emit(PAGE, "Page.frameDetached", gone);
        stage.browser.cdp.release(looks);
        let dropped = wait_for(&dropped).map(|answer| answer.reply);
        assert_eq!(code(dropped), ErrorCode::Conflict);
        assert!(stage.browser.cdp.calls_of(DRAGS).is_empty());
    }

    #[test]
    fn a_drop_into_a_frame_that_nobody_told_of_is_refused_and_one_on_its_edge_is_not() {
        let (stage, file) = opened_with_a_picture();
        show_a_frame_of_another_process(&stage.browser.cdp);
        assert!(stage.ask(drop_inside_a_frame(&stage, &file)).is_err());
        assert!(stage.browser.cdp.calls_of(DRAGS).is_empty());
        let (x, y, files) = (12.0, 45.0, vec![file]);
        let on_the_edge = stage.input(InputEvent::Drop { x, y, files });
        assert_eq!(stage.ask(on_the_edge), Ok(Reply::Done));
    }

    fn show_a_file_input(stage: &Stage) {
        let node =
            json!({"nodeName": "INPUT", "backendNodeId": 42, "attributes": ["type", "file"]});
        let node = Ok(json!({"node": node}));
        stage.browser.cdp.answer("DOM.describeNode", node);
        let element = json!({"selector": "#one", "tag": "input", "text": ""});
        let result = json!({"result": {"value": element, "objectId": "o2"}});
        stage
            .browser
            .cdp
            .answer("Runtime.callFunctionOn", Ok(result));
    }

    fn releases_of_a_drop(stage: &Stage) -> usize {
        let releases = stage.browser.cdp.calls_of("Runtime.releaseObjectGroup");
        let is_of_a_drop = |call: &&Call| call.params["objectGroup"] == DROP_OBJECTS;
        releases.iter().filter(is_of_a_drop).count()
    }

    #[test]
    fn whatever_ends_a_drop_on_an_open_chooser_lets_go_of_its_input() {
        type End = fn(&Stage, &std::path::Path);
        let refused: End = |stage, file| {
            let refused = stage.ask(drop_of(stage, file, 2));
            assert_eq!(code(refused), ErrorCode::InvalidRequest);
        };
        let failed: End = |stage, file| {
            let cause = Error::new(ErrorCode::Unavailable, "no answer");
            stage.browser.cdp.answer(DRAGS, Err(cause));
            assert!(stage.ask(drop_of(stage, file, 1)).is_err());
        };
        let left: End = |stage, file| {
            let method = "Runtime.callFunctionOn";
            let before = stage.browser.cdp.calls_of(method).len();
            stage.ask(drop_of(stage, file, 1)).unwrap();
            let calls = stage.browser.cdp.calls_of(method).len() - before;
            assert_eq!((calls, releases_of_a_drop(stage)), (3, 1));
            open_a_chooser(stage, "page", "selectSingle");
            stage.browser.cdp.hold(method);
            let dropped = stage.later(drop_of(stage, file, 1));
            stage.wait_for_calls(method, before + 4);
            stage.commit("http://localhost:3000/next");
            let dropped = wait_for(&dropped).map(|answer| answer.reply);
            assert_eq!(code(dropped), ErrorCode::Conflict);
        };
        for (end, releases) in [(refused, 1), (failed, 1), (left, 2)] {
            let (stage, file) = opened_with_a_picture();
            show_a_file_input(&stage);
            open_a_chooser(&stage, "page", "selectSingle");
            end(&stage, &file);
            stage.settle();
            assert_eq!(releases_of_a_drop(&stage), releases);
        }
    }

    #[test]
    fn a_drop_on_an_open_chooser_needs_no_name_of_its_frame() {
        let (stage, file) = opened_with_a_picture();
        show_a_file_input(&stage);
        let nameless = Ok(json!({"backendNodeId": 42, "nodeId": 7}));
        stage.browser.cdp.answer("DOM.getNodeForLocation", nameless);
        open_a_chooser(&stage, "page", "selectSingle");
        stage.ask(drop_of(&stage, &file, 1)).unwrap();
        let worlds = stage.browser.cdp.calls_of("Page.createIsolatedWorld");
        assert!(worlds.len() > 1);
        assert!(worlds.iter().all(|call| call.params["frameId"] == "main"));
    }

    #[test]
    fn a_click_that_could_not_press_leaves_the_chooser_to_the_window() {
        for sends_the_move in [false, true] {
            let (stage, queue) = opened_behind_a_queue(Limits::default());
            let window = Outbox::new();
            stage.host.attach(window.clone());
            let pressed = stage.input(mouse_press(Button::Left));
            stage.ask(pressed).unwrap();
            if sends_the_move {
                queue.takes_one_and_is_full_for(MOUSE);
            } else {
                queue.is_full_for(&[MOUSE]);
            }
            let refused = stage.ask_from_shell(click(Target::Point { x: 1.0, y: 2.0 }, 1));
            assert_eq!(code(refused), ErrorCode::Unavailable);
            open_a_chooser(&stage, "page", "selectSingle");
            assert!(shown_to(&window).is_for_the_window, "{sends_the_move}");
        }
    }

    #[test]
    fn a_drop_waits_for_no_answer_once_a_frame_was_removed() {
        let (stage, file) = opened_with_a_picture();
        let looks = "DOM.getNodeForLocation";
        stage.browser.cdp.hold(looks);
        let dropped = stage.later(drop_of(&stage, &file, 1));
        stage.wait_for_calls(looks, 1);
        let gone = json!({"frameId": "frame-9", "reason": "remove"});
        stage.emit(PAGE, "Page.frameDetached", gone);
        let dropped = wait_for(&dropped).map(|answer| answer.reply);
        assert_eq!(code(dropped), ErrorCode::Conflict);
    }

    #[test]
    fn a_drop_goes_on_when_another_frame_moves_to_another_process() {
        let (stage, file) = opened_with_a_picture();
        let looks = "DOM.getNodeForLocation";
        stage.browser.cdp.hold(looks);
        let dropped = stage.later(drop_of(&stage, &file, 1));
        stage.wait_for_calls(looks, 1);
        let moved = json!({"frameId": "frame-9", "reason": "swap"});
        stage.emit(PAGE, "Page.frameDetached", moved);
        stage.settle();
        stage.browser.cdp.release(looks);
        wait_for(&dropped).unwrap();
        assert_eq!(stage.browser.cdp.calls_of(DRAGS).len(), 3);
    }

    #[test]
    fn a_refused_drop_leaves_no_listener_on_the_open_input() {
        let (stage, file) = opened_with_a_picture();
        show_a_file_input(&stage);
        open_a_chooser(&stage, "page", "selectSingle");
        let refused = stage.ask(drop_of(&stage, &file, 2));
        assert_eq!(code(refused), ErrorCode::InvalidRequest);
        stage.settle();
        let called = stage.browser.cdp.calls_of("Runtime.callFunctionOn");
        let count_of = |text: &str| {
            let has = |call: &&Call| text_of(&call.params, "functionDeclaration").contains(text);
            called.iter().filter(has).count()
        };
        let (added, removed) = (".addEventListener(", ".removeEventListener(");
        assert_eq!(count_of(added), count_of(removed));
    }

    #[test]
    fn a_double_click_of_the_command_line_opens_one_chooser() {
        let stage = Stage::opened();
        let older = open_a_chooser(&stage, "page", "selectSingle");
        stage.ask_from_shell(click(selector("#pick"), 2)).unwrap();
        let first = open_a_chooser(&stage, "page", "selectSingle");
        assert_ne!(first.id, older.id);
        let again = json!({"frameId": "main", "mode": "selectSingle", "backendNodeId": 43});
        stage.emit(PAGE, "Page.fileChooserOpened", again);
        stage.settle();
        assert_eq!(stage.view().file_chooser, Some(first));
        stage.ask_from_shell(click(selector("#pick"), 2)).unwrap();
        assert_ne!(open_a_chooser(&stage, "page", "selectSingle").id, first.id);
    }

    #[test]
    fn a_drop_is_given_up_as_soon_as_its_page_is_gone() {
        let (stage, file) = opened_with_a_picture();
        let looks = "DOM.getNodeForLocation";
        stage.browser.cdp.hold(looks);
        let dropped = stage.later(drop_of(&stage, &file, 2));
        stage.wait_for_calls(looks, 1);
        stage.commit("http://localhost:3000/next");
        let dropped = wait_for(&dropped).map(|answer| answer.reply);
        assert_eq!(code(dropped), ErrorCode::Conflict);
        let pressed = stage.input(mouse_press(Button::Left));
        assert_eq!(stage.ask(pressed), Ok(Reply::Done));
        let looked = stage.browser.cdp.calls().len();
        stage.browser.cdp.release(looks);
        stage.settle();
        assert_eq!(stage.browser.cdp.calls().len(), looked);
    }

    #[test]
    fn files_given_to_a_frame_that_is_gone_hold_nothing_back() {
        let (stage, file) = opened_with_a_picture();
        attach_a_frame(&stage);
        open_a_chooser(&stage, "inner", "selectSingle");
        stage.browser.cdp.hold(GIVES);
        let given = stage.later(upload(UploadTo::OpenChooser, &[&file]));
        stage.wait_for_calls(GIVES, 1);
        let gone = json!({"sessionId": "inner"});
        stage.emit(PAGE, "Target.detachedFromTarget", gone);
        let given = wait_for(&given).map(|answer| answer.reply);
        assert_eq!(code(given), ErrorCode::OutcomeUnknown);
        let next = stage.later(upload(UploadTo::Element("#one".into()), &[&file]));
        stage.wait_for_calls(GIVES, 2);
        stage.browser.cdp.release(GIVES);
        wait_for(&next).unwrap();
    }

    #[test]
    fn a_drop_into_a_frame_that_is_gone_holds_nothing_back() {
        let (stage, file) = opened_with_a_picture();
        show_a_frame_of_another_process(&stage.browser.cdp);
        attach_a_frame(&stage);
        stage.settle();
        stage.browser.cdp.hold(DRAGS);
        let dropped = stage.later(drop_inside_a_frame(&stage, &file));
        stage.wait_for_calls(DRAGS, 3);
        let gone = json!({"sessionId": "inner"});
        stage.emit(PAGE, "Target.detachedFromTarget", gone);
        let dropped = wait_for(&dropped).map(|answer| answer.reply);
        assert_eq!(code(dropped), ErrorCode::OutcomeUnknown);
        let next = upload(UploadTo::Element("#one".into()), &[&file]);
        assert_eq!(stage.ask(next), Ok(Reply::Done));
    }

    #[test]
    fn files_reach_no_chooser_that_was_replaced_while_its_input_was_looked_up() {
        let (stage, file) = opened_with_a_picture();
        let looks = "DOM.describeNode";
        open_a_chooser(&stage, "page", "selectSingle");
        stage.browser.cdp.hold(looks);
        let given = stage.later(upload(UploadTo::OpenChooser, &[&file]));
        stage.wait_for_calls(looks, 1);
        let opened = json!({"frameId": "main", "mode": "selectSingle", "backendNodeId": 43});
        stage.emit(PAGE, "Page.fileChooserOpened", opened);
        stage.browser.cdp.release(looks);
        let given = wait_for(&given).map(|answer| answer.reply);
        assert_eq!(code(given), ErrorCode::NotFound);
        assert!(stage.browser.cdp.calls_of(GIVES).is_empty());
        assert!(stage.view().file_chooser.is_some());
    }

    #[test]
    fn a_drop_waits_for_the_files_that_are_being_given() {
        let (stage, file) = opened_with_a_picture();
        stage.browser.cdp.hold(GIVES);
        let given = stage.later(upload(UploadTo::Element("#one".into()), &[&file]));
        stage.wait_for_calls(GIVES, 1);
        let dropped = stage.later(drop_of(&stage, &file, 1));
        stage.settle();
        assert!(stage.browser.cdp.calls_of(DRAGS).is_empty());
        stage.browser.cdp.release(GIVES);
        wait_for(&given).unwrap();
        wait_for(&dropped).unwrap();
        assert_eq!(stage.browser.cdp.calls_of(DRAGS).len(), 3);
    }

    #[test]
    fn what_the_command_line_could_not_send_leaves_the_chooser_to_the_window() {
        let (stage, file) = opened_with_a_picture();
        let window = Outbox::new();
        stage.host.attach(window.clone());
        let absent = Request::Type {
            clear: false,
            text: "a".into(),
            target: Some(selector("#absent")),
            submit: false,
        };
        let nothing = Request::Type {
            clear: false,
            text: String::new(),
            target: None,
            submit: false,
        };
        let nowhere = upload(UploadTo::Element("#absent".into()), &[&file]);
        let several = upload(UploadTo::Element("#one".into()), &[&file, &file]);
        let unopened = upload(UploadTo::OpenChooser, &[&file]);
        for request in [absent, nothing, nowhere, several, unopened] {
            let names_an_absent_one = format!("{request:?}").contains("#absent");
            if names_an_absent_one {
                let none = Ok(json!({"nodeId": 0}));
                stage.browser.cdp.answer_once("DOM.querySelector", none);
            }
            let pressed = stage.input(mouse_press(Button::Left));
            stage.ask(pressed).unwrap();
            let _ = stage.ask_from_shell(request.clone());
            let chooser = open_a_chooser(&stage, "page", "selectSingle");
            assert!(shown_to(&window).is_for_the_window, "{request:?}");
            let id = chooser.id;
            stage.ask(Request::DismissChooser { id }).unwrap();
        }
    }

    #[test]
    fn a_file_chooser_ends_with_its_dismissal_its_page_and_its_frame() {
        let stage = Stage::opened();
        let first = open_a_chooser(&stage, "page", "selectSingle");
        let second = open_a_chooser(&stage, "page", "selectSingle");
        let dismiss = |id| stage.ask(Request::DismissChooser { id }).unwrap();
        dismiss(first.id);
        assert_eq!(stage.view().file_chooser, Some(second));
        dismiss(second.id);
        assert_eq!(stage.view().file_chooser, None);

        open_a_chooser(&stage, "page", "selectSingle");
        stage.commit("http://localhost:3000/next");
        stage.until(|view| view.file_chooser.is_none());

        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame"));
        open_a_chooser(&stage, "inner", "selectSingle");
        let gone = json!({"sessionId": "inner"});
        stage.emit(PAGE, "Target.detachedFromTarget", gone);
        stage.until(|view| view.file_chooser.is_none());
    }

    #[test]
    fn the_page_is_prepared_before_it_is_used() {
        let stage = Stage::new();
        let calls = stage.browser.cdp.calls();
        let of_page = on("page", &calls);
        for method in events()
            .map(|(method, _)| method)
            .into_iter()
            .chain(["Fetch.enable", "Target.setAutoAttach"])
        {
            assert_eq!(
                of_page.iter().filter(|m| *m == method).count(),
                1,
                "{method}"
            );
        }
        let called = |method: &str| calls.iter().find(|call| call.method == method).unwrap();
        assert_eq!(called("Target.attachToTarget").params["targetId"], "main");
        assert_eq!(
            called("Fetch.enable").params,
            json!({"patterns": [
                {"urlPattern": "file://*"},
                {"urlPattern": "*", "resourceType": "Document", "requestStage": "Response"}
            ]})
        );
        assert_eq!(
            called("Browser.setDownloadBehavior").params["behavior"],
            "deny"
        );
        let attaching: Vec<&Call> = calls
            .iter()
            .filter(|call| call.method == "Target.setAutoAttach")
            .collect();
        assert_eq!(attaching.len(), 2);
        assert_eq!(attaching[1].session, None);
        assert!(attaching.iter().all(|call| call.params == auto_attach()));
        assert_eq!(stage.view().load, Load::Blank);
    }

    #[test]
    fn without_a_file_root_no_file_is_opened_and_nothing_is_sent() {
        let stage = Stage::new();
        let calls = stage.calls_during(|| {
            for url in ["file:///etc/hosts", "blob:http://h/1", "javascript:1"] {
                assert_eq!(code(stage.ask(open(url))), ErrorCode::NavigationRefused);
            }
        });
        assert_eq!(calls, []);
        assert_eq!(stage.view().url, "");
        for (id, kind) in [("document", "Document"), ("picture", "Image")] {
            pause(&stage, "page", id, kind, "file:///etc/hosts");
        }
        let failed = stage.wait_for_calls("Fetch.failRequest", 2);
        assert_eq!(failed[0].params["requestId"], "document");
        assert_eq!(failed[1].params["requestId"], "picture");
        assert!(
            stage
                .browser
                .cdp
                .calls_of("Fetch.continueRequest")
                .is_empty()
        );
    }

    #[test]
    fn with_a_file_root_a_file_inside_it_opens() {
        let (stage, _root, url) = with_a_file();
        assert!(matches!(stage.ask(open(&url)), Ok(Reply::Session(_))));
        assert_eq!(
            stage.browser.cdp.calls_of("Page.navigate")[0].params["url"],
            url.as_str()
        );
        pause(&stage, "page", "1", "Document", &url);
        let passed = stage.wait_for_calls("Fetch.continueRequest", 1);
        assert_eq!(passed[0].params["requestId"], "1");
        stage.commit(&url);
        stage.settle();
        assert_eq!(stage.browser.cdp.calls_of("Page.navigate").len(), 1);
        assert_eq!(
            code(stage.ask(open("file:///etc/hosts"))),
            ErrorCode::NavigationRefused
        );
    }

    #[test]
    fn a_refused_file_request_is_failed_and_its_reason_is_shown() {
        let (stage, _root, url) = with_a_file();
        stage.open(&url);
        pause(&stage, "page", "7", "Document", "file:///etc/hosts");
        let failed = stage.wait_for_calls("Fetch.failRequest", 1);
        assert_eq!(failed[0].session.as_deref(), PAGE);
        assert_eq!(
            failed[0].params,
            json!({"requestId": "7", "errorReason": "AccessDenied"})
        );
        stage.emit(
            PAGE,
            "Page.frameNavigated",
            json!({"frame": {"id": "main", "url": "chrome-error://chromewebdata/", "unreachableUrl": "file:///etc/hosts"}}),
        );
        let view = stage.until(|view| matches!(view.load, Load::Failed { .. }));
        let outside = "Git ワークツリーの外のファイルは開けません";
        assert!(matches!(&view.load, Load::Failed { reason } if reason.contains(outside)));
        assert_eq!(view.url, url);
        let notices = stage.notices();
        assert!(
            notices
                .iter()
                .any(|n| n.contains("file:///etc/hosts") && n.contains(outside))
        );
    }

    #[test]
    fn a_child_frame_at_any_depth_is_guarded_before_it_runs() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.emit(
            Some("inner"),
            "Target.attachedToTarget",
            child("innermost", "frame-2"),
        );
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 2);
        let calls = stage.browser.cdp.calls();
        for session in ["inner", "innermost"] {
            let methods = on(session, &calls);
            assert_eq!(methods.last().unwrap(), "Runtime.runIfWaitingForDebugger");
            for method in events()
                .map(|(method, _)| method)
                .into_iter()
                .chain(["Fetch.enable", "Target.setAutoAttach"])
            {
                assert!(methods.iter().any(|m| m == method), "{session} {method}");
            }
        }
        pause(&stage, "innermost", "9", "Image", "file:///etc/hosts");
        let failed = stage.wait_for_calls("Fetch.failRequest", 1);
        assert_eq!(failed[0].session.as_deref(), Some("innermost"));
        assert!(
            stage
                .browser
                .cdp
                .calls_of("Target.detachFromTarget")
                .is_empty()
        );
    }

    const GUARDS: [&str; 2] = ["Fetch.enable", "Target.setAutoAttach"];
    const READS: &str = "Network.getResponseBody";

    fn ask_for_a_body(stage: &Stage, seq: u64) -> Result<ResponseBody> {
        match stage.ask(Request::ResponseBody { seq })? {
            Reply::ResponseBody(body) => Ok(*body),
            other => panic!("{other:?}"),
        }
    }

    /// The number of the newest request. Each change of a request takes one, too.
    fn sends(stage: &Stage, session: Option<&str>, id: &str) -> u64 {
        let request = json!({"requestId": id, "type": "Fetch", "timestamp": 1.0, "wallTime": 1.0,
            "request": {"url": format!("{HOME}api"), "method": "GET", "headers": {}}});
        stage.emit(session, "Network.requestWillBeSent", request);
        stage.settle();
        newest(stage)
    }

    fn newest(stage: &Stage) -> u64 {
        let filter = Default::default();
        match stage.ask(Request::Network { filter }) {
            Ok(Reply::Network(entries)) => entries.last().unwrap().seq,
            other => panic!("{other:?}"),
        }
    }

    fn answers(stage: &Stage, session: Option<&str>, id: &str, mime: &str) {
        let response = json!({"requestId": id, "timestamp": 1.1,
            "response": {"status": 500, "mimeType": mime, "headers": {}}});
        stage.emit(session, "Network.responseReceived", response);
        let finished = json!({"requestId": id, "timestamp": 1.2, "encodedDataLength": 10});
        stage.emit(session, "Network.loadingFinished", finished);
        stage.settle();
    }

    #[test]
    fn a_body_is_read_where_its_request_was_made_and_only_when_it_is_asked_for() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        let requests = [(PAGE, "1"), (Some("inner"), "2")].map(|(session, id)| {
            let seq = sends(&stage, session, id);
            answers(&stage, session, id, "application/json");
            (seq, session, id)
        });
        assert!(stage.browser.cdp.calls_of(READS).is_empty());
        let sent =
            json!({"body": r#"{"error":"none left","token":"t0p"}"#, "base64Encoded": false});
        stage.browser.cdp.answer(READS, Ok(sent));
        for (seq, session, id) in requests {
            let body = ask_for_a_body(&stage, seq).unwrap();
            let shown = r#"{"error":"none left","token":"[非表示]"}"#;
            assert_eq!(body.text.as_deref(), Some(shown));
            assert_eq!((body.status, body.is_redacted), (Some(500), true));
            let read = stage.browser.cdp.calls_of(READS).pop().unwrap();
            assert_eq!(read.session.as_deref(), session);
            assert_eq!(read.params["requestId"], id);
        }
    }

    #[test]
    fn a_body_is_text_only_if_it_reads_as_text() {
        let stage = Stage::opened();
        let long = "あ".repeat(crate::limits::MAX_BODY_CHARS + 1);
        let cases = [
            (
                "image/png",
                STANDARD.encode([0x89, b'P', 0, 0xff]),
                true,
                None,
                false,
            ),
            (
                "",
                STANDARD.encode("{\"a\":1}"),
                true,
                Some("{\"a\":1}".into()),
                false,
            ),
            (
                "text/plain",
                String::new(),
                false,
                Some(String::new()),
                false,
            ),
            (
                "text/plain",
                long.clone(),
                false,
                Some(long[3..].to_owned()),
                true,
            ),
        ];
        for (n, (mime, body, encoded, text, is_cut)) in cases.into_iter().enumerate() {
            let id = n.to_string();
            let seq = sends(&stage, PAGE, &id);
            answers(&stage, PAGE, &id, mime);
            let sent = json!({"body": body, "base64Encoded": encoded});
            stage.browser.cdp.answer(READS, Ok(sent));
            let read = ask_for_a_body(&stage, seq).unwrap();
            assert_eq!((read.text, read.is_cut), (text, is_cut), "{mime}");
        }
    }

    #[test]
    fn a_body_that_is_not_there_is_refused_with_its_cause() {
        let stage = Stage::opened();
        let refused = |seq| ask_for_a_body(&stage, seq).unwrap_err();
        assert_eq!(refused(9).code, ErrorCode::NotFound);

        let first = sends(&stage, PAGE, "1");
        assert_eq!(refused(first).code, ErrorCode::Conflict);
        let failed = json!({"requestId": "1", "timestamp": 2.0, "errorText": "net::ERR_FAILED"});
        stage.emit(PAGE, "Network.loadingFailed", failed);
        stage.settle();
        let error = refused(first);
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(error.message.contains("net::ERR_FAILED"), "{error}");

        let second = sends(&stage, PAGE, "2");
        let moved = json!({"requestId": "2", "type": "Fetch", "timestamp": 2.0, "wallTime": 2.0,
            "request": {"url": format!("{HOME}moved"), "method": "GET", "headers": {}},
            "redirectResponse": {"status": 302, "mimeType": "", "headers": {}}});
        stage.emit(PAGE, "Network.requestWillBeSent", moved);
        answers(&stage, PAGE, "2", "text/plain");
        assert!(refused(second).message.contains("転送"));
        assert!(stage.browser.cdp.calls_of(READS).is_empty());

        let gone = Error::new(
            ErrorCode::Unavailable,
            "No resource with given identifier found",
        );
        stage.browser.cdp.answer(READS, Err(gone));
        let error = refused(newest(&stage));
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(error.message.starts_with(BODY_IS_GONE), "{error}");
    }

    #[test]
    fn a_body_that_its_page_never_read_is_read_although_the_request_does_not_finish() {
        let stage = Stage::opened();
        let seq = sends(&stage, PAGE, "1");
        let response = json!({"requestId": "1", "timestamp": 1.1,
            "response": {"status": 500, "mimeType": "text/plain", "headers": {}}});
        stage.emit(PAGE, "Network.responseReceived", response);
        stage.settle();
        let on_its_way = Error::new(ErrorCode::Unavailable, "No data found for resource");
        stage.browser.cdp.answer(READS, Err(on_its_way));
        let method = "Network.streamResourceContent";
        for told in KNOW_NO_BODY {
            let left = Error::new(ErrorCode::Unavailable, told);
            stage.browser.cdp.answer_once(method, Err(left));
            let error = ask_for_a_body(&stage, seq).unwrap_err();
            assert_eq!(error.code, ErrorCode::NotFound);
        }
        let split = &"在庫".as_bytes()[..5];
        for (arrived, shown) in [(&b""[..], None), (split, Some("在")), (&[0, 255], None)] {
            let sent = json!({"bufferedData": STANDARD.encode(arrived)});
            stage.browser.cdp.answer(method, Ok(sent));
            match ask_for_a_body(&stage, seq) {
                Ok(body) => {
                    assert_eq!((body.text.as_deref(), body.is_finished), (shown, false));
                    assert_eq!(body.bytes, arrived.len() as u64);
                }
                Err(error) => {
                    assert!(arrived.is_empty());
                    assert_eq!(error.code, ErrorCode::Conflict);
                }
            }
        }
    }

    fn conditions(calls: &[Call]) -> Vec<(Option<&str>, bool, f64)> {
        let calls = calls.iter().filter(|call| call.method == IMITATES);
        calls
            .map(|call| {
                let latency = call.params["latency"].as_f64().unwrap();
                (
                    call.session.as_deref(),
                    call.params["offline"] == true,
                    latency,
                )
            })
            .collect()
    }

    fn connect(stage: &Stage, connection: Connection) -> Result<SessionView> {
        match stage.ask(Request::SetConnection { connection })? {
            Reply::Session(view) => Ok(*view),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_connection_reaches_every_frame_also_the_one_that_comes_later() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("first", "frame-1"));
        stage.settle();
        assert!(stage.browser.cdp.calls_of(IMITATES).is_empty());

        let calls = stage.calls_during(|| {
            let view = connect(&stage, Connection::Offline).unwrap();
            assert_eq!(view.connection, Connection::Offline);
        });
        let mut told = conditions(&calls);
        told.sort_by_key(|(session, ..)| *session == PAGE);
        assert_eq!(told, [(Some("first"), true, 0.0), (PAGE, true, 0.0)]);

        let calls = stage.calls_during(|| {
            stage.emit(PAGE, "Target.attachedToTarget", child("later", "frame-2"));
        });
        assert_eq!(conditions(&calls), [(Some("later"), true, 0.0)]);
        let of_the_frame = on("later", &calls);
        let place = |method: &str| of_the_frame.iter().position(|known| known == method);
        assert!(place(IMITATES).unwrap() < place("Runtime.runIfWaitingForDebugger").unwrap());

        let calls = stage.calls_during(|| {
            connect(&stage, Connection::Online).unwrap();
        });
        let told = conditions(&calls);
        assert_eq!(told.len(), 3);
        assert!(told.iter().all(|(_, offline, _)| !offline));
    }

    #[test]
    fn a_refused_connection_leaves_the_last_one_to_the_page_and_its_frames() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        connect(&stage, Connection::Slow3g).unwrap();
        let refusal = Error::new(ErrorCode::Unavailable, "no");
        stage.browser.cdp.answer_once(IMITATES, Ok(json!({})));
        stage.browser.cdp.answer_once(IMITATES, Err(refusal));
        let calls = stage.calls_during(|| {
            let error = connect(&stage, Connection::Offline).unwrap_err();
            assert_eq!(error.code, ErrorCode::Unavailable);
        });
        assert_eq!(stage.view().connection, Connection::Slow3g);
        let last = conditions(&calls).pop().unwrap();
        assert_eq!(last, (Some("inner"), false, 2_000.0));
    }

    #[test]
    fn a_held_page_keeps_its_connection() {
        let stage = Stage::opened();
        stage.freeze();
        let calls = stage.calls_during(|| {
            let error = connect(&stage, Connection::Offline).unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
        });
        assert_eq!(conditions(&calls), []);
        assert_eq!(stage.view().connection, Connection::Online);
    }

    #[test]
    fn a_page_begins_with_the_connection_it_is_given() {
        for connection in Connection::ALL {
            let browser = FakeBrowser::default();
            show_a_page(&browser);
            let cdp = Box::new(browser.cdp.clone());
            let attached = Page::attach(
                cdp,
                Viewport::DESKTOP,
                connection,
                Appearance::default(),
                Limits::default(),
            );
            assert!(attached.is_ok());
            let calls = browser.cdp.calls();
            let told = conditions(&calls);
            match connection {
                Connection::Online => assert_eq!(told, []),
                Connection::Slow4g => assert_eq!(told, [(PAGE, false, 562.5)]),
                Connection::Slow3g => assert_eq!(told, [(PAGE, false, 2_000.0)]),
                Connection::Offline => assert_eq!(told, [(PAGE, true, 0.0)]),
            }
        }
    }

    fn features(calls: &[Call]) -> Vec<(Option<&str>, &str, &str)> {
        let calls = calls.iter().filter(|call| call.method == PRETENDS);
        calls
            .map(|call| {
                let features = call.params["features"].as_array().unwrap();
                let names: Vec<&str> = features.iter().map(|f| text_of(f, "name")).collect();
                assert_eq!(names, ["prefers-color-scheme", "prefers-reduced-motion"]);
                let value = |place: usize| text_of(&features[place], "value");
                (call.session.as_deref(), value(0), value(1))
            })
            .collect()
    }

    fn appear(colors: Option<Colors>, motion: Option<Motion>) -> Request {
        Request::SetAppearance { colors, motion }
    }

    const DARK: Option<Colors> = Some(Colors::Dark);
    const REDUCED: Option<Motion> = Some(Motion::Reduced);

    #[test]
    fn an_appearance_reaches_every_frame_also_the_one_that_comes_later() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("first", "frame-1"));
        stage.settle();
        assert!(stage.browser.cdp.calls_of(PRETENDS).is_empty());

        let calls = stage.calls_during(|| {
            stage.ask(appear(DARK, None)).unwrap();
        });
        let mut told = features(&calls);
        told.sort_by_key(|(session, ..)| *session == PAGE);
        assert_eq!(told, [(Some("first"), "dark", ""), (PAGE, "dark", "")]);
        assert_eq!(stage.view().appearance.colors, Colors::Dark);
        assert_eq!(stage.view().tabs[0].appearance, stage.view().appearance);

        let calls = stage.calls_during(|| {
            stage.emit(PAGE, "Target.attachedToTarget", child("later", "frame-2"));
        });
        assert_eq!(features(&calls), [(Some("later"), "dark", "")]);
        let of_the_frame = on("later", &calls);
        let place = |method: &str| of_the_frame.iter().position(|known| known == method);
        assert!(place(PRETENDS).unwrap() < place("Runtime.runIfWaitingForDebugger").unwrap());

        let calls = stage.calls_during(|| {
            stage.ask(appear(Some(Colors::Auto), None)).unwrap();
        });
        let told = features(&calls);
        assert_eq!(told.len(), 3);
        assert!(told.iter().all(|told| (told.1, told.2) == ("", "")));
    }

    #[test]
    fn two_changes_that_overtake_their_answers_are_both_kept() {
        let stage = Stage::opened();
        stage.browser.cdp.hold(PRETENDS);
        let first = stage.later(appear(DARK, None));
        let second = stage.later(appear(None, REDUCED));
        stage.wait_for_calls(PRETENDS, 2);
        stage.browser.cdp.release(PRETENDS);
        wait_for(&first).unwrap();
        wait_for(&second).unwrap();
        let both = Appearance {
            colors: Colors::Dark,
            motion: Motion::Reduced,
        };
        assert_eq!(stage.view().appearance, both);
        let calls = stage.browser.cdp.calls_of(PRETENDS);
        assert_eq!(features(&calls).last(), Some(&(PAGE, "dark", "reduce")));
    }

    #[test]
    fn a_refused_appearance_leaves_the_last_one_to_the_page_and_its_frames() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.ask(appear(None, REDUCED)).unwrap();
        let refusal = Error::new(ErrorCode::Unavailable, "no");
        stage.browser.cdp.answer_once(PRETENDS, Ok(json!({})));
        stage.browser.cdp.answer_once(PRETENDS, Err(refusal));
        let calls = stage.calls_during(|| {
            let error = stage.ask(appear(DARK, None)).unwrap_err();
            assert_eq!(error.code, ErrorCode::Unavailable);
        });
        let left = stage.view().appearance;
        assert_eq!((left.colors, left.motion), (Colors::Auto, Motion::Reduced));
        let last = features(&calls).pop().unwrap();
        assert_eq!(last, (Some("inner"), "", "reduce"));
    }

    #[test]
    fn a_held_page_keeps_its_appearance() {
        let stage = Stage::opened();
        stage.freeze();
        let calls = stage.calls_during(|| {
            let error = stage.ask(appear(DARK, None)).unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
        });
        assert_eq!(features(&calls), []);
        assert_eq!(stage.view().appearance, Appearance::default());
    }

    #[test]
    fn a_page_begins_with_the_appearance_it_is_given() {
        for (colors, name) in [
            ("", Colors::Auto),
            ("light", Colors::Light),
            ("dark", Colors::Dark),
        ]
        .map(|(name, colors)| (colors, name))
        {
            for (motion, value) in [
                (Motion::Auto, ""),
                (Motion::Full, "no-preference"),
                (Motion::Reduced, "reduce"),
            ] {
                let browser = FakeBrowser::default();
                show_a_page(&browser);
                let cdp = Box::new(browser.cdp.clone());
                let appearance = Appearance { colors, motion };
                let (size, online) = (Viewport::DESKTOP, Connection::Online);
                let attached = Page::attach(cdp, size, online, appearance, Limits::default());
                assert!(attached.is_ok());
                let calls = browser.cdp.calls();
                match appearance == Appearance::default() {
                    true => assert_eq!(features(&calls), []),
                    false => assert_eq!(features(&calls), [(PAGE, name, value)]),
                }
            }
        }
    }

    fn resumed(stage: &Stage) -> Vec<String> {
        stage
            .browser
            .cdp
            .calls_of("Runtime.runIfWaitingForDebugger")
            .into_iter()
            .filter_map(|call| call.session)
            .collect()
    }

    fn blanked(stage: &Stage) -> usize {
        let navigations = stage.browser.cdp.calls_of("Page.navigate");
        navigations
            .iter()
            .filter(|call| call.params["url"] == BLANK)
            .count()
    }

    #[test]
    fn a_child_frame_waits_until_both_its_guards_are_confirmed() {
        for late in GUARDS {
            let stage = Stage::opened();
            stage.browser.cdp.hold(late);
            stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
            stage.wait_for_calls("Log.enable", 2);
            stage.settle();
            assert_eq!(resumed(&stage), [""; 0], "{late}");
            stage.browser.cdp.release(late);
            stage.settle();
            assert_eq!(resumed(&stage), ["inner"], "{late}");
        }
    }

    #[test]
    fn a_child_frame_that_cannot_be_guarded_ends_the_page_and_never_runs() {
        for refused in GUARDS {
            let stage = Stage::opened();
            stage
                .browser
                .cdp
                .answer(refused, Err(unavailable("not supported")));
            stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
            stage.wait_for_calls("Page.navigate", 2);
            stage.settle();
            assert_eq!((blanked(&stage), resumed(&stage)), (1, vec![]), "{refused}");
            assert!(matches!(stage.view().load, Load::Failed { .. }));
        }
    }

    #[test]
    fn a_child_frame_whose_guard_is_not_confirmed_in_time_never_runs() {
        let stage = Stage::set(Setting {
            limits: Limits {
                answer: Duration::from_millis(50),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.open(HOME);
        stage.browser.cdp.hold("Fetch.enable");
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.wait_for_calls("Page.navigate", 2);
        stage.browser.cdp.release("Fetch.enable");
        stage.settle();
        assert_eq!((blanked(&stage), resumed(&stage)), (1, vec![]));
        assert!(matches!(stage.view().load, Load::Failed { .. }));
    }

    #[test]
    fn a_late_guard_of_a_frame_that_is_gone_resumes_no_other() {
        let stage = Stage::opened();
        let gone = |session: &str| {
            let params = json!({"sessionId": session});
            stage.emit(PAGE, "Target.detachedFromTarget", params);
        };
        stage.emit(PAGE, "Target.attachedToTarget", child("outer", "frame-1"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 1);
        stage.browser.cdp.hold("Fetch.enable");
        for (parent, session, target) in [("page", "a", "frame-2"), ("outer", "b", "frame-3")] {
            stage.emit(
                Some(parent),
                "Target.attachedToTarget",
                child(session, target),
            );
        }
        stage.wait_for_calls("Fetch.enable", 4);
        gone("a");
        gone("outer");
        stage.settle();
        stage.browser.cdp.release("Fetch.enable");
        stage.browser.cdp.hold("Fetch.enable");
        for session in ["c", "d"] {
            let target = format!("frame-{}", if session == "c" { 2 } else { 3 });
            stage.emit(PAGE, "Target.attachedToTarget", child(session, &target));
        }
        stage.wait_for_calls("Fetch.enable", 6);
        stage.settle();
        assert_eq!(resumed(&stage), ["outer"]);
        stage.browser.cdp.release("Fetch.enable");
        stage.settle();
        assert_eq!(resumed(&stage), ["outer", "c", "d"]);
        assert_eq!(blanked(&stage), 0);
    }

    struct WithoutGuards(FakeCdp);

    impl Cdp for WithoutGuards {
        fn share(&self) -> Box<dyn Cdp> {
            self.0.share()
        }

        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
            if GUARDS.contains(&method) {
                return Err(unavailable("not sent"));
            }
            self.0.send(session, method, params)
        }

        fn call(
            &mut self,
            session: Option<&str>,
            method: &str,
            params: Value,
            timeout: Duration,
        ) -> Result<Value> {
            self.0.call(session, method, params, timeout)
        }

        fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
            self.0.next(wait)
        }

        fn heard(&self) -> u64 {
            self.0.heard()
        }
    }

    struct LaunchedWithoutGuards(FakeBrowser);

    impl Launcher for LaunchedWithoutGuards {
        fn launch(&mut self, _browser: Option<&Path>) -> Result<Launched> {
            Ok(Launched {
                cdp: Box::new(WithoutGuards(self.0.cdp.clone())),
                process: Box::new(self.0.process.clone()),
                product: "FakeChrome/1.0".into(),
            })
        }
    }

    #[test]
    fn a_child_frame_whose_guard_cannot_be_sent_never_runs() {
        let browser = FakeBrowser::default();
        show_a_page(&browser);
        let launcher = LaunchedWithoutGuards(browser.clone());
        let stage = Stage::raise_with(Box::new(launcher), browser, Setting::default());
        stage.open(HOME);
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.wait_for_calls("Page.navigate", 2);
        stage.settle();
        assert_eq!((blanked(&stage), resumed(&stage)), (1, vec![]));
    }

    #[test]
    fn the_page_reported_again_is_detached_and_not_closed() {
        let stage = Stage::opened();
        let again = |session: &str| {
            json!({"sessionId": session, "waitingForDebugger": false,
                "targetInfo": {"targetId": "main", "type": "page", "url": HOME}})
        };
        let calls = stage.calls_during(|| {
            stage.emit(None, "Target.attachedToTarget", again("page"));
            stage.emit(None, "Target.attachedToTarget", again("second"));
            stage.settle();
        });
        assert_eq!(methods(&calls), ["Target.detachFromTarget"]);
        assert_eq!(calls[0].params["sessionId"], "second");
        stage.emit(
            None,
            "Target.detachedFromTarget",
            json!({"sessionId": "second"}),
        );
        stage.settle();
        assert_eq!(stage.view().phase, Phase::Ready);
    }

    #[test]
    fn a_child_frame_that_comes_back_is_guarded_again() {
        let stage = Stage::opened();
        let attach = |session: &str| {
            stage.calls_during(|| {
                stage.emit(PAGE, "Target.attachedToTarget", child(session, "frame-1"));
                stage.settle();
            })
        };
        let first = on("a", &attach("a"));
        stage.emit(PAGE, "Target.detachedFromTarget", json!({"sessionId": "a"}));
        let second = on("b", &attach("b"));
        assert_eq!(first, second);
        assert_eq!(second.last().unwrap(), "Runtime.runIfWaitingForDebugger");
    }

    #[test]
    fn a_popup_is_guarded_closed_and_only_then_resumed_so_its_opener_goes_on() {
        let stage = Stage::opened();
        let calls = stage.calls_during(|| {
            stage.emit(
                None,
                "Target.attachedToTarget",
                json!({"sessionId": "p", "waitingForDebugger": true,
                    "targetInfo": {"targetId": "popup", "type": "page", "url": ""}}),
            );
        });
        let sent: Vec<_> = calls
            .iter()
            .map(|call| (call.session.as_deref(), call.method.as_str()))
            .collect();
        assert_eq!(
            sent,
            [
                (Some("p"), "Fetch.enable"),
                (Some("p"), "Target.setAutoAttach"),
                (None, "Target.closeTarget"),
                (Some("p"), "Runtime.runIfWaitingForDebugger"),
            ]
        );
        assert_eq!(calls[0].params, guards()[0].1);
        assert_eq!(calls[2].params["targetId"], "popup");
    }

    fn a_popup() -> Value {
        json!({"sessionId": "p", "waitingForDebugger": true,
            "targetInfo": {"targetId": "popup", "type": "page", "url": ""}})
    }

    #[test]
    fn a_popup_that_the_browser_did_not_close_is_closed_again_and_runs_once() {
        let stage = Stage::opened();
        let refused = || Err(unavailable("refused"));
        for _ in 0..2 {
            stage
                .browser
                .cdp
                .answer_once("Target.closeTarget", refused());
        }
        let calls = stage.calls_during(|| {
            stage.emit(None, "Target.attachedToTarget", a_popup());
            stage.wait_for_calls("Target.closeTarget", 3);
            stage.settle();
        });
        let of_the_end = methods(&calls).split_off(2);
        let closes = "Target.closeTarget";
        let runs = "Runtime.runIfWaitingForDebugger";
        assert_eq!(of_the_end, [closes, runs, closes, closes]);
    }

    #[test]
    fn a_popup_whose_guards_are_not_confirmed_in_time_is_closed_and_never_runs() {
        let stage = with_short_limits();
        stage.browser.cdp.hold("Fetch.enable");
        let calls = stage.calls_during(|| {
            stage.emit(None, "Target.attachedToTarget", a_popup());
            stage.wait_for_calls("Target.closeTarget", 1);
            stage.browser.cdp.release("Fetch.enable");
            stage.settle();
        });
        let runs = "Runtime.runIfWaitingForDebugger";
        assert!(!methods(&calls).contains(&runs));
    }

    #[test]
    fn a_popup_runs_although_the_first_order_to_run_was_not_taken() {
        let (stage, queue) = opened_behind_a_queue(Limits::default());
        let runs = "Runtime.runIfWaitingForDebugger";
        queue.is_full_for(&[runs]);
        stage.emit(None, "Target.attachedToTarget", a_popup());
        let ran = stage
            .browser
            .cdp
            .wait_for_calls(runs, 1, Duration::from_secs(3));
        assert_eq!(ran[0].session.as_deref(), Some("p"));
        stage.settle();
        assert_eq!(stage.browser.cdp.calls_of(runs).len(), 1);
    }

    #[test]
    fn a_popup_is_not_closed_while_the_order_to_run_is_not_taken() {
        let (stage, queue) = opened_behind_a_queue(Limits::default());
        let (runs, closes) = ("Runtime.runIfWaitingForDebugger", "Target.closeTarget");
        queue.is_full_for(&[runs; 20]);
        stage.emit(None, "Target.attachedToTarget", a_popup());
        let cdp = &stage.browser.cdp;
        cdp.wait_for_calls(closes, 1, SOON);
        let gone = json!({"targetId": "popup"});
        stage.emit(None, "Target.targetDestroyed", gone);
        stage.settle();
        let ran = cdp.wait_for_calls(runs, 1, Duration::from_secs(3));
        assert_eq!(ran[0].session.as_deref(), Some("p"));
    }

    #[test]
    fn a_button_is_released_although_the_first_order_was_not_taken() {
        const MOUSE: &str = "Input.dispatchMouseEvent";
        for is_refused_before_leaving in [false, true] {
            let (stage, queue) = opened_behind_a_queue(Limits::default());
            let other = stage.host.board.admit_a_window();
            let window = stage.host.board.admit_a_window();
            stage.host.watch(window, Outbox::new());
            stage.ask(stage.input(mouse_press(Button::Left))).unwrap();
            queue.is_full_for(&[MOUSE]);
            if is_refused_before_leaving {
                let release = stage.input(mouse_release(Button::Left));
                assert!(stage.ask(release).is_err());
            }
            stage.host.unwatch(window);
            let calls = stage
                .browser
                .cdp
                .wait_for_calls(MOUSE, 2, Duration::from_secs(3));
            assert_eq!(calls[1].params["type"], "mouseReleased");
            stage.settle();
            assert_eq!(stage.browser.cdp.calls_of(MOUSE).len(), 2);
            stage.host.board.dismiss(other);
        }
    }

    #[test]
    fn a_popup_that_could_not_be_guarded_never_runs() {
        for guard in GUARDS {
            let stage = Stage::opened();
            stage.browser.cdp.answer(guard, Err(unavailable("refused")));
            let no_page = Err(unavailable("refused"));
            stage.browser.cdp.answer("Target.closeTarget", no_page);
            let calls = stage.calls_during(|| {
                stage.emit(
                    None,
                    "Target.attachedToTarget",
                    json!({"sessionId": "p", "waitingForDebugger": true,
                        "targetInfo": {"targetId": "popup", "type": "page", "url": ""}}),
                );
                stage.wait_for_calls("Target.closeTarget", 1);
                stage.settle();
            });
            let runs = "Runtime.runIfWaitingForDebugger";
            assert!(!methods(&calls).contains(&runs), "{guard}");
        }
    }

    #[test]
    fn the_page_gets_its_size_again_once_a_popup_is_gone() {
        const SIZE: &str = "Emulation.setDeviceMetricsOverride";
        let stage = Stage::opened();
        let viewport = Viewport::TABLET;
        stage.ask(Request::SetViewport { viewport }).unwrap();
        let gone = |target: &str| {
            let calls = stage.calls_during(|| {
                stage.emit(None, "Target.targetDestroyed", json!({"targetId": target}));
            });
            calls
                .into_iter()
                .filter(|call| call.method == SIZE)
                .collect()
        };
        let none: Vec<Call> = Vec::new();
        assert_eq!(gone("popup"), none);
        let opening = stage.calls_during(|| {
            stage.emit(
                None,
                "Target.attachedToTarget",
                json!({"sessionId": "p", "waitingForDebugger": true,
                    "targetInfo": {"targetId": "popup", "type": "page", "url": ""}}),
            );
        });
        assert!(!methods(&opening).contains(&SIZE));
        let sized: Vec<Call> = gone("popup");
        assert_eq!(sized.len(), 1);
        assert_eq!(sized[0].session.as_deref(), PAGE);
        assert_eq!(sized[0].params, metrics_of(viewport));
        assert_eq!(gone("popup"), none);
    }

    #[test]
    fn a_popup_is_closed_and_listed_and_a_worker_is_released() {
        let stage = Stage::opened();
        let calls = stage.calls_during(|| {
            stage.emit(
                PAGE,
                "Page.windowOpen",
                json!({"url": "http://localhost:3000/help?token=s3cret"}),
            );
            stage.emit(
                None,
                "Target.attachedToTarget",
                json!({"sessionId": "p", "waitingForDebugger": true,
                    "targetInfo": {"targetId": "popup", "type": "page", "url": ""}}),
            );
            stage.emit(
                None,
                "Target.attachedToTarget",
                json!({"sessionId": "w", "waitingForDebugger": true,
                    "targetInfo": {"targetId": "worker", "type": "service_worker", "url": "x"}}),
            );
            stage.settle();
        });
        assert_eq!(
            methods(&calls),
            [
                "Fetch.enable",
                "Target.setAutoAttach",
                "Runtime.runIfWaitingForDebugger",
                "Target.closeTarget",
                "Runtime.runIfWaitingForDebugger",
                "Target.detachFromTarget"
            ]
        );
        assert_eq!(calls[2].session.as_deref(), Some("w"));
        assert_eq!(calls[3].params["targetId"], "popup");
        let notices = stage.notices();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("http://localhost:3000/help"));
        assert!(!notices[0].contains("s3cret"));
    }

    #[test]
    fn a_worker_is_detached_only_once_it_has_been_resumed() {
        for resumed in [Ok(json!({})), Err(unavailable("gone"))] {
            let stage = Stage::opened();
            let resuming = "Runtime.runIfWaitingForDebugger";
            stage.browser.cdp.hold(resuming);
            stage.browser.cdp.answer(resuming, resumed);
            let worker = json!({"targetId": "worker", "type": "service_worker", "url": "x"});
            for (parent, session) in [(PAGE, "of the page"), (None, "of the browser")] {
                stage.emit(
                    parent,
                    "Target.attachedToTarget",
                    json!({"sessionId": session, "waitingForDebugger": true, "targetInfo": worker}),
                );
            }
            stage.wait_for_calls(resuming, 2);
            stage.settle();
            assert_eq!(stage.browser.cdp.calls_of("Target.detachFromTarget"), []);
            stage.browser.cdp.release(resuming);
            let detached = stage.wait_for_calls("Target.detachFromTarget", 2);
            let detached: Vec<(Option<&str>, &str)> = detached
                .iter()
                .map(|call| {
                    let session = text_of(&call.params, "sessionId");
                    (call.session.as_deref(), session)
                })
                .collect();
            assert_eq!(detached, [(PAGE, "of the page"), (None, "of the browser")]);
        }
    }

    #[test]
    fn a_page_that_moves_to_a_blob_is_returned_to_blank_once() {
        let stage = Stage::opened();
        stage.browser.cdp.answer(
            "Page.getNavigationHistory",
            Ok(json!({"currentIndex": 2, "entries": [
                {"id": 1, "url": HOME, "title": "Home"},
                {"id": 2, "url": "blob:http://localhost:3000/1", "title": ""},
                {"id": 3, "url": BLANK, "title": ""}]})),
        );
        let calls = stage.calls_during(|| {
            stage.commit("blob:http://localhost:3000/1");
            for method in ["Page.frameStartedLoading", "Page.frameStoppedLoading"] {
                stage.emit(PAGE, method, json!({"frameId": "main"}));
            }
            stage.commit(BLANK);
            stage.emit(PAGE, "Page.loadEventFired", json!({}));
            stage.settle();
        });
        let returned: Vec<&Call> = calls
            .iter()
            .filter(|c| c.method == "Page.navigate")
            .collect();
        assert_eq!(returned.len(), 1);
        assert_eq!(returned[0].params["url"], BLANK);
        let view = stage.view();
        assert!(matches!(&view.load, Load::Failed { reason } if reason.contains("blob:")));
        assert_eq!(view.url, HOME);
        assert!(view.can_go_back);
        assert!(
            stage
                .notices()
                .iter()
                .any(|notice| notice.contains("blob:"))
        );

        stage
            .ask(Request::History {
                step: HistoryStep::Back,
            })
            .unwrap();
        let back = stage.browser.cdp.calls_of("Page.navigateToHistoryEntry");
        assert_eq!(back[0].params["entryId"], 1);
    }

    #[test]
    fn a_blank_page_and_a_failed_load_stay_where_they_are() {
        let stage = Stage::opened();
        let unreachable = "http://localhost:1/";
        let calls = stage.calls_during(|| {
            stage.commit(BLANK);
            stage.emit(
                PAGE,
                "Page.frameNavigated",
                json!({"frame": {"id": "main", "url": "chrome-error://chromewebdata/", "unreachableUrl": unreachable}}),
            );
            stage.settle();
        });
        assert!(!methods(&calls).contains(&"Page.navigate"));
        let view = stage.view();
        assert_eq!(view.url, unreachable);
        assert!(matches!(view.load, Load::Failed { .. }));
    }

    #[test]
    fn what_a_child_frame_shows_causes_no_call() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 1);
        let before = stage.view();
        let calls = stage.calls_during(|| {
            for url in ["data:text/html,x", "blob:http://h/1", BLANK, "about:srcdoc"] {
                for session in ["page", "inner"] {
                    stage.emit(
                        Some(session),
                        "Page.frameNavigated",
                        json!({"frame": {"id": "child", "parentId": "main", "url": url}}),
                    );
                }
            }
            stage.settle();
        });
        assert_eq!(calls, []);
        assert_eq!(stage.view(), before);
    }

    #[test]
    fn back_and_forward_skip_what_may_not_be_opened() {
        let stage = Stage::opened();
        let entry = |id: u64, url: &str| json!({"id": id, "url": url, "title": format!("T{id}")});
        let entries = [
            entry(1, HOME),
            entry(2, "blob:http://localhost:3000/1"),
            entry(3, HOME),
            entry(4, "data:text/html,x"),
        ];
        stage.browser.cdp.answer(
            "Page.getNavigationHistory",
            Ok(json!({"currentIndex": 2, "entries": entries})),
        );
        stage.commit(HOME);
        let view = stage.until(|view| view.title == "T3");
        assert!(view.can_go_back && !view.can_go_forward);
        let step = |step| stage.ask(Request::History { step });
        assert_eq!(step(HistoryStep::Back), Ok(Reply::Done));
        let went = stage.browser.cdp.calls_of("Page.navigateToHistoryEntry");
        assert_eq!(went[0].params["entryId"], 1);
        assert_eq!(code(step(HistoryStep::Forward)), ErrorCode::NotFound);
        step(HistoryStep::Reload).unwrap();
        step(HistoryStep::Stop).unwrap();
        assert_eq!(stage.browser.cdp.calls_of("Page.reload").len(), 1);
        assert_eq!(stage.browser.cdp.calls_of("Page.stopLoading").len(), 1);
    }

    #[test]
    fn reloading_a_page_that_was_left_opens_the_last_address() {
        let stage = Stage::opened();
        stage.commit("blob:http://localhost:3000/1");
        stage.wait_for_calls("Page.navigate", 2);
        let step = HistoryStep::Reload;
        stage.ask(Request::History { step }).unwrap();
        let navigations = stage.wait_for_calls("Page.navigate", 3);
        assert_eq!(navigations[2].params["url"], HOME);
        assert!(stage.browser.cdp.calls_of("Page.reload").is_empty());
    }

    #[test]
    fn a_crashed_page_is_a_crash_with_its_reason() {
        for (session, method, params) in [
            (None, "Target.targetCrashed", json!({"targetId": "main"})),
            (PAGE, "Inspector.targetCrashed", json!({})),
        ] {
            let stage = Stage::opened();
            stage.emit(None, "Target.targetCrashed", json!({"targetId": "other"}));
            stage.settle();
            assert_eq!(stage.view().phase, Phase::Ready);
            stage.emit(session, method, params);
            let view = stage.until(|view| view.phase != Phase::Ready);
            let reason = "ページがクラッシュしました".to_owned();
            assert_eq!(view.phase, Phase::Crashed { reason });
        }
    }

    #[test]
    fn a_failed_load_gives_its_cause_and_keeps_the_address() {
        let stage = Stage::new();
        stage.browser.cdp.answer(
            "Page.navigate",
            Ok(json!({"frameId": "main", "loaderId": "l", "errorText": "net::ERR_CONNECTION_REFUSED"})),
        );
        let error = stage.ask(open("localhost:3000")).unwrap_err();
        assert_eq!(error.code, ErrorCode::LoadFailed);
        assert!(error.message.contains("net::ERR_CONNECTION_REFUSED"));
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();
        let view = stage.view();
        assert_eq!(
            view.load,
            Load::Failed {
                reason: error.message
            }
        );
        assert_eq!(view.url, "http://localhost:3000");
    }

    #[test]
    fn a_link_that_fails_shows_the_cause_the_network_gave() {
        let stage = Stage::opened();
        stage.emit(
            PAGE,
            "Network.requestWillBeSent",
            json!({"requestId": "n", "frameId": "main", "type": "Document", "request": {"url": "http://localhost:1/"}}),
        );
        stage.emit(PAGE, "Page.frameStartedLoading", json!({"frameId": "main"}));
        stage.emit(
            PAGE,
            "Network.loadingFailed",
            json!({"requestId": "n", "errorText": "net::ERR_NAME_NOT_RESOLVED"}),
        );
        stage.emit(
            PAGE,
            "Page.frameNavigated",
            json!({"frame": {"id": "main", "url": "chrome-error://chromewebdata/", "unreachableUrl": "http://localhost:1/"}}),
        );
        let view = stage.until(|view| matches!(view.load, Load::Failed { .. }));
        assert!(
            matches!(view.load, Load::Failed { reason } if reason.contains("NAME_NOT_RESOLVED"))
        );
    }

    #[test]
    fn a_load_ends_only_after_its_own_commit() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Page.navigate");
        let answered = stage.later(open("http://localhost:3000/slow"));
        stage.wait_for_calls("Page.navigate", 2);
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();
        assert_eq!(stage.view().load, Load::Loading);
        stage.browser.cdp.release("Page.navigate");
        wait_for(&answered).unwrap();
        stage.commit("http://localhost:3000/slow");
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.until(|view| view.load == Load::Loaded);

        stage
            .browser
            .cdp
            .answer("Page.navigate", Ok(json!({"frameId": "main"})));
        stage.ask(open("http://localhost:3000/slow#part")).unwrap();
        stage.until(|view| view.load == Load::Loaded);
    }

    #[test]
    fn the_late_commit_of_a_replaced_address_does_not_touch_the_new_one() {
        let stage = Stage::new();
        stage.browser.cdp.answer_once(
            "Page.navigate",
            Ok(json!({"loaderId": "old", "errorText": "net::ERR_HTTP_RESPONSE_CODE_FAILURE"})),
        );
        stage.ask(open("http://localhost:3000/404")).unwrap_err();
        stage.ask(open(HOME)).unwrap();
        stage.emit(
            PAGE,
            "Page.frameNavigated",
            json!({"frame": {"id": "main", "loaderId": "old", "url": "chrome-error://chromewebdata/",
                "unreachableUrl": "http://localhost:3000/404"}}),
        );
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();
        let view = stage.view();
        assert_eq!((view.url.as_str(), &view.load), (HOME, &Load::Loading));
        stage.commit(HOME);
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.until(|view| view.load == Load::Loaded);
    }

    #[test]
    fn an_older_page_that_loads_first_does_not_finish_a_newer_open() {
        let (first, second) = (
            "http://localhost:3000/first",
            "http://localhost:3000/second",
        );
        let stage = Stage::opened();
        stage.browser.cdp.hold("Page.navigate");
        let older = stage.later(open(first));
        let newer = stage.later(open(second));
        stage.wait_for_calls("Page.navigate", 3);
        stage.commit(first);
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();
        let is_loading = |view: &SessionView| view.url == second && view.load == Load::Loading;
        assert!(is_loading(&stage.view()), "{:?}", stage.view());
        stage.browser.cdp.release("Page.navigate");
        assert_eq!(wait_for(&older).unwrap_err().code, ErrorCode::Conflict);
        let Reply::Session(replied) = wait_for(&newer).unwrap().reply else {
            panic!("no session")
        };
        assert!(is_loading(&replied), "{replied:?}");
        stage.settle();
        assert!(is_loading(&stage.view()), "{:?}", stage.view());
        stage.commit(second);
        stage.settle();
        assert!(is_loading(&stage.view()), "{:?}", stage.view());
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        assert_eq!(stage.until(|view| view.load == Load::Loaded).url, second);
    }

    struct Bench {
        page: Page,
        state: State,
        cdp: FakeCdp,
        histories_answered: usize,
        shown: &'static str,
    }

    const FIRST: &str = "http://localhost:3000/first";
    const SECOND: &str = "http://localhost:3000/second";
    const THIRD: &str = "http://localhost:3000/third";
    const BLOB: &str = "blob:http://localhost:3000/1";

    impl Bench {
        fn new() -> Self {
            let browser = FakeBrowser::default();
            show_a_page(&browser);
            for method in ["Page.navigate", "Page.getNavigationHistory"] {
                browser.cdp.hold(method);
            }
            let cdp = Box::new(browser.cdp.clone());
            let Ok(page) = Page::attach(
                cdp,
                Viewport::DESKTOP,
                Connection::Online,
                Appearance::default(),
                Limits::default(),
            ) else {
                panic!("the page is not attached")
            };
            Self {
                page,
                state: state_of("/repo"),
                cdp: browser.cdp,
                histories_answered: 0,
                shown: BLANK,
            }
        }

        fn open(&mut self, url: &str) -> mpsc::Receiver<Result<Answer>> {
            let (answer, answered) = mpsc::channel();
            self.page
                .open(&mut self.state, url.to_owned(), None, Some(answer));
            answered
        }

        fn navigated(&mut self, number: usize, answer: Value) {
            let call = &self.cdp.calls_of("Page.navigate")[number];
            self.page.on_answer(&mut self.state, call.id, Ok(answer));
        }

        fn answered(&mut self, answer: Value) {
            let newest = self.page.navigation.request;
            let asked = |step: &Step| matches!(step.then, Then::Navigated(n) if n == newest);
            let steps = &self.page.steps;
            let (&id, _) = steps.iter().find(|(_, sent)| asked(&sent.step)).unwrap();
            self.page.on_answer(&mut self.state, id, Ok(answer));
        }

        fn emit(&mut self, method: &str, params: Value) {
            let event = CdpEvent {
                session: PAGE.map(str::to_owned),
                method: method.to_owned(),
                params,
            };
            assert_eq!(self.page.on_event(&mut self.state, &event), None);
        }

        fn commit(&mut self, url: &'static str) {
            self.shown = url;
            self.emit(
                "Page.frameNavigated",
                json!({"frame": {"id": "main", "loaderId": loader_of(url), "url": url}}),
            );
        }

        fn load(&mut self) {
            self.emit("Page.loadEventFired", json!({}));
        }

        fn begin_loading(&mut self) {
            self.emit("Page.frameStartedLoading", json!({"frameId": "main"}));
        }

        fn stop_loading(&mut self) {
            self.emit("Page.frameStoppedLoading", json!({"frameId": "main"}));
        }

        fn move_within(&mut self, url: &str) {
            self.emit(
                "Page.navigatedWithinDocument",
                json!({"frameId": "main", "url": url}),
            );
        }

        fn answer_a_history(&mut self) -> bool {
            let asked = self.cdp.calls_of("Page.getNavigationHistory");
            let Some(call) = asked.get(self.histories_answered) else {
                return false;
            };
            self.histories_answered += 1;
            let entry = json!({"id": 1, "url": self.shown, "title": self.shown});
            let history = json!({"currentIndex": 0, "entries": [entry]});
            self.page.on_answer(&mut self.state, call.id, Ok(history));
            true
        }

        fn settle(&mut self) {
            while self.answer_a_history() {}
        }

        fn shows(&self) -> (&str, &Load) {
            (&self.state.url, &self.state.load)
        }

        fn left_for_blank(&self) -> usize {
            let mut calls = self.cdp.calls_of("Page.navigate");
            calls.retain(|call| call.params["url"] == BLANK);
            calls.len()
        }
    }

    fn orders(left: &mut [usize], order: &mut Vec<usize>, look: &mut impl FnMut(&[usize])) {
        if left.iter().all(|&count| count == 0) {
            return look(order);
        }
        for track in 0..left.len() {
            if left[track] > 0 {
                left[track] -= 1;
                order.push(track);
                orders(left, order, look);
                order.pop();
                left[track] += 1;
            }
        }
    }

    #[test]
    fn in_every_order_only_its_own_page_finishes_an_open() {
        let aborted = json!({"loaderId": loader_of(FIRST), "errorText": "net::ERR_ABORTED"});
        let committed = json!({"loaderId": loader_of(FIRST)});
        let mut tried = 0;
        orders(&mut [1, 1, 4, 3], &mut Vec::new(), &mut |order| {
            for first_answer in [&aborted, &committed] {
                tried += 1;
                let mut bench = Bench::new();
                let (older, newer) = (bench.open(FIRST), bench.open(SECOND));
                let mut happened = 0;
                for &track in order {
                    match (track, happened) {
                        (0, _) => bench.navigated(0, first_answer.clone()),
                        (1, _) => bench.navigated(1, json!({"loaderId": loader_of(SECOND)})),
                        (2, 0) => bench.commit(FIRST),
                        (2, 2) => bench.commit(SECOND),
                        (2, _) => bench.load(),
                        _ => {
                            bench.answer_a_history();
                        }
                    }
                    happened += usize::from(track == 2);
                    let (url, load) = bench.shows();
                    assert_eq!(url, SECOND, "{order:?}");
                    assert!(happened == 4 || *load == Load::Loading, "{order:?}");
                    if let Ok(replied) = newer.try_recv() {
                        let Reply::Session(view) = replied.unwrap().reply else {
                            panic!("no session")
                        };
                        assert_eq!(view.url, SECOND, "{order:?}");
                        assert!(happened == 4 || view.load == Load::Loading, "{order:?}");
                    }
                }
                bench.settle();
                assert_eq!(bench.shows(), (SECOND, &Load::Loaded), "{order:?}");
                assert_eq!(bench.state.title, SECOND, "{order:?}");
                let replied = older.try_recv().unwrap();
                assert_eq!(replied.unwrap_err().code, ErrorCode::Conflict);
            }
        });
        assert_eq!(tried, 2 * 2520);
    }

    #[test]
    fn in_every_order_an_older_page_that_commits_last_is_never_the_page_opened() {
        enum Event {
            Commit(&'static str),
            Load,
        }
        use Event::{Commit, Load as Loaded};
        let mut tried = 0;
        for events in [
            vec![Commit(SECOND), Commit(FIRST), Loaded],
            vec![Commit(SECOND), Loaded, Commit(FIRST), Loaded],
            vec![Commit(FIRST), Commit(SECOND), Commit(FIRST), Loaded],
        ] {
            orders(
                &mut [1, 1, events.len(), 3],
                &mut Vec::new(),
                &mut |order| {
                    tried += 1;
                    let mut bench = Bench::new();
                    let (older, newer) = (bench.open(FIRST), bench.open(SECOND));
                    let mut left = events.iter();
                    let mut is_second_there = false;
                    for &track in order {
                        match track {
                            0 | 1 => {
                                let loader = loader_of([FIRST, SECOND][track]);
                                bench.navigated(track, json!({"loaderId": loader}));
                            }
                            2 => match left.next() {
                                Some(Commit(url)) => {
                                    is_second_there = *url == SECOND;
                                    bench.commit(url);
                                }
                                _ => bench.load(),
                            },
                            _ => {
                                bench.answer_a_history();
                            }
                        }
                        let (url, load) = bench.shows();
                        assert_eq!(url, SECOND, "{order:?}");
                        assert!(is_second_there || *load != Load::Loaded, "{order:?}");
                        assert_ne!(bench.state.title, FIRST, "{order:?}");
                        match newer.try_recv() {
                            Ok(Ok(replied)) => {
                                let Reply::Session(view) = replied.reply else {
                                    panic!("no session")
                                };
                                assert_eq!(view.url, SECOND, "{order:?}");
                                assert!(is_second_there || view.load == Load::Loading);
                            }
                            Ok(Err(error)) => assert_eq!(error.code, ErrorCode::LoadFailed),
                            Err(_) => {}
                        }
                    }
                    bench.settle();
                    assert!(matches!(bench.shows(), (SECOND, Load::Failed { .. })));
                    let replied = older.try_recv().unwrap();
                    assert_eq!(replied.unwrap_err().code, ErrorCode::Conflict);

                    bench.commit(THIRD);
                    bench.load();
                    bench.settle();
                    assert_eq!(bench.shows(), (THIRD, &Load::Loaded), "{order:?}");
                },
            );
        }
        assert_eq!(tried, 1_120 + 2_520 + 2_520);
    }

    #[test]
    fn a_newer_open_answered_after_an_older_page_took_its_place_is_told_so() {
        let mut bench = Bench::new();
        let (older, newer) = (bench.open(FIRST), bench.open(SECOND));
        assert!(older.try_recv().unwrap().is_err());
        bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
        bench.commit(SECOND);
        bench.commit(FIRST);
        bench.load();
        bench.settle();
        assert_eq!(bench.shows(), (SECOND, &Load::Loading));
        let target = bench.state.view().target;
        bench.navigated(1, json!({"loaderId": loader_of(SECOND)}));
        let error = newer.try_recv().unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::LoadFailed);
        bench.settle();
        let reason = error.message;
        assert_eq!(bench.shows(), (SECOND, &Load::Failed { reason }));
        assert_eq!(bench.state.view().target, target);
    }

    #[test]
    fn a_document_that_comes_out_of_turn_takes_the_boxes_away_too() {
        let mut bench = Bench::new();
        let place = crate::model::CssRect {
            x: 1.0,
            y: 1.0,
            width: 5.0,
            height: 5.0,
        };
        let selector = Some("#save".to_owned());
        let placed = Some(inspect::Place {
            rect: place,
            scroll: (0.0, 0.0),
            node: None,
        });
        bench.state.add_note("A".into(), selector, placed).unwrap();
        let (_older, _newer) = (bench.open(FIRST), bench.open(SECOND));
        bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
        bench.commit(FIRST);
        bench.settle();
        let Reply::Notes(notes) = bench.state.listed_notes() else {
            panic!("no notes");
        };
        assert_eq!((&notes[0].selector, &notes[0].rect), (&None, &None));
    }

    #[test]
    fn however_many_opens_were_replaced_no_older_page_is_ever_the_one_opened() {
        for replaced in [1, 1_025, MAX_LOADERS - 1] {
            for (late, is_page_shown_between) in [
                (0, false),
                (0, true),
                (replaced / 2, true),
                (replaced - 1, true),
            ] {
                let mut bench = Bench::new();
                let old = "http://localhost:3000/old";
                for number in 0..replaced {
                    drop(bench.open(old));
                    bench.answered(json!({"loaderId": format!("old {number}")}));
                }
                if is_page_shown_between {
                    drop(bench.open(FIRST));
                    bench.commit(FIRST);
                    bench.load();
                    bench.answered(json!({"loaderId": loader_of(FIRST)}));
                    bench.settle();
                    assert_eq!(bench.shows(), (FIRST, &Load::Loaded), "{replaced}");
                }
                let newest = bench.open(SECOND);
                bench.commit(SECOND);
                bench.load();
                let frame = json!({"id": "main", "loaderId": format!("old {late}"), "url": old});
                bench.emit("Page.frameNavigated", json!({"frame": frame}));
                bench.load();
                bench.answered(json!({"loaderId": loader_of(SECOND)}));
                let error = newest.try_recv().unwrap().unwrap_err();
                assert_eq!(error.code, ErrorCode::LoadFailed, "{replaced}");
                bench.settle();
                assert!(matches!(bench.shows(), (SECOND, Load::Failed { .. })));

                bench.commit(THIRD);
                bench.load();
                bench.settle();
                assert_eq!(bench.shows(), (THIRD, &Load::Loaded), "{replaced}");
            }
        }
    }

    #[test]
    fn an_open_is_refused_before_a_page_that_may_still_arrive_is_forgotten() {
        let mut bench = Bench::new();
        for number in 0..=MAX_LOADERS {
            drop(bench.open(FIRST));
            bench.answered(json!({"loaderId": format!("old {number}")}));
        }
        let before = (bench.state.url.clone(), bench.state.load.clone());
        let sent = bench.cdp.calls().len();
        let refused = bench.open(SECOND).try_recv().unwrap().unwrap_err();
        assert_eq!(refused.code, ErrorCode::Unavailable);
        assert_eq!(bench.cdp.calls().len(), sent);
        assert_eq!((bench.state.url.clone(), bench.state.load.clone()), before);

        bench.commit(BLOB);
        assert_eq!(
            bench.left_for_blank(),
            1,
            "a refused page is left all the same"
        );
    }

    #[test]
    fn a_download_is_a_failed_open_whether_or_not_the_browser_names_an_error() {
        for error in ["", ABORTED] {
            let mut bench = Bench::new();
            let opened = bench.open(FIRST);
            let refused = json!({"loaderId": "1", "isDownload": true, "errorText": error});
            bench.answered(refused);
            let refused = opened.try_recv().unwrap().unwrap_err();
            assert_eq!(refused.code, ErrorCode::LoadFailed, "{error}");
            assert!(refused.message.contains("ダウンロード"), "{refused:?}");
            let reason = refused.message;
            assert_eq!(bench.shows(), (FIRST, &Load::Failed { reason }), "{error}");
        }
    }

    #[test]
    fn an_open_that_the_browser_has_given_up_leaves_nothing_to_remember() {
        for (name, value) in [("errorText", json!(ABORTED)), ("isDownload", json!(true))] {
            let mut bench = Bench::new();
            for number in 0..=MAX_LOADERS {
                drop(bench.open(FIRST));
                bench.answered(json!({"loaderId": format!("old {number}"), name: value}));
            }
            let newest = bench.open(SECOND);
            bench.answered(json!({"loaderId": loader_of(SECOND)}));
            assert!(newest.try_recv().unwrap().is_ok(), "{name}");
        }
    }

    #[test]
    fn the_loads_that_have_not_ended_are_remembered_within_a_bound() {
        let mut bench = Bench::new();
        for number in 0..=MAX_LOADERS {
            let request = request_for_a_document("main", &number.to_string(), FIRST);
            bench.emit("Network.requestWillBeSent", request);
        }
        assert_eq!(bench.page.documents_under_way.len(), MAX_LOADERS);
        for number in [1, MAX_LOADERS] {
            let before = bench.state.view().target;
            bench.emit("Network.loadingFailed", failure_of(&number.to_string()));
            assert_eq!(bench.state.view().target, before + 1, "{number}");
        }
    }

    #[test]
    fn a_page_that_moved_to_a_blob_is_left_while_an_older_open_is_unanswered() {
        for moves_before_the_newer_answer in [false, true] {
            for is_loaded_before in [false, true] {
                let mut bench = Bench::new();
                drop((bench.open(FIRST), bench.open(SECOND)));
                let second = json!({"loaderId": loader_of(SECOND)});
                if !moves_before_the_newer_answer {
                    bench.navigated(1, second.clone());
                }
                bench.commit(SECOND);
                if is_loaded_before {
                    bench.load();
                    bench.settle();
                }
                bench.commit(BLOB);
                let is_left = |bench: &Bench| {
                    let notices = bench.state.recorder.console(&Default::default());
                    assert_eq!(notices.len(), 1);
                    assert!(notices[0].text.contains("blob:"), "{}", notices[0].text);
                    assert_eq!(bench.left_for_blank(), 1);
                    let (url, load) = bench.shows();
                    assert_eq!(url, SECOND);
                    assert!(matches!(load, Load::Failed { reason } if reason.contains("blob:")));
                };
                is_left(&bench);
                bench.load();
                bench.settle();
                if moves_before_the_newer_answer {
                    bench.navigated(1, second);
                }
                is_left(&bench);
                bench.navigated(2, json!({"loaderId": loader_of(BLANK)}));
                bench.commit(BLANK);
                bench.load();
                bench.settle();
                is_left(&bench);
                bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
                bench.settle();
                is_left(&bench);
            }
        }
    }

    #[test]
    fn a_page_that_moves_to_a_blob_is_left_before_its_own_open_is_answered() {
        for committed in [[FIRST, SECOND, BLOB].as_slice(), &[FIRST, BLOB], &[BLOB]] {
            for is_answered_before_blank in [true, false] {
                let mut bench = Bench::new();
                let opened = bench.open(FIRST);
                for url in committed {
                    bench.commit(url);
                    bench.load();
                }
                assert_eq!(bench.left_for_blank(), 1);
                let error = opened.try_recv().unwrap().unwrap_err();
                assert_eq!(error.code, ErrorCode::LoadFailed);
                assert!(error.message.contains("blob:"), "{}", error.message);
                let answer = json!({"loaderId": loader_of(FIRST)});
                if is_answered_before_blank {
                    bench.navigated(0, answer.clone());
                }
                bench.navigated(1, json!({"loaderId": loader_of(BLANK)}));
                bench.commit(BLANK);
                bench.load();
                bench.settle();
                if !is_answered_before_blank {
                    bench.navigated(0, answer);
                }
                bench.settle();
                assert_eq!(bench.left_for_blank(), 1);
                let notices = bench.state.recorder.console(&Default::default());
                assert_eq!(notices.len(), 1);
                assert!(
                    matches!(bench.shows(), (FIRST, Load::Failed { reason }) if reason.contains("blob:"))
                );

                drop(bench.open(SECOND));
                bench.navigated(2, json!({"loaderId": loader_of(SECOND)}));
                bench.commit(SECOND);
                bench.load();
                bench.settle();
                assert_eq!(bench.shows(), (SECOND, &Load::Loaded));
                drop(bench.open(THIRD));
                bench.navigated(3, json!({"errorText": "net::ERR_ABORTED"}));
                assert_eq!(bench.left_for_blank(), 1);
                assert!(
                    matches!(bench.shows(), (THIRD, Load::Failed { reason }) if reason.contains("ERR_ABORTED"))
                );
            }
        }
    }

    #[test]
    fn an_older_page_with_a_refused_address_is_left_also_when_it_commits_last() {
        let mut bench = Bench::new();
        drop((bench.open(FIRST), bench.open(SECOND)));
        for (number, url) in [FIRST, SECOND].into_iter().enumerate() {
            bench.navigated(number, json!({"loaderId": loader_of(url)}));
        }
        bench.commit(SECOND);
        assert_eq!(bench.left_for_blank(), 0);
        bench.emit(
            "Page.frameNavigated",
            json!({"frame": {"id": "main", "loaderId": loader_of(FIRST), "url": BLOB}}),
        );
        assert_eq!(bench.left_for_blank(), 1);
        assert!(
            matches!(bench.shows(), (SECOND, Load::Failed { reason }) if reason.contains("blob:"))
        );
    }

    #[test]
    fn a_page_that_moves_on_is_shown_once_every_older_open_is_answered() {
        for is_loaded_before in [true, false] {
            let mut bench = Bench::new();
            drop((bench.open(FIRST), bench.open(SECOND)));
            bench.navigated(1, json!({"loaderId": loader_of(SECOND)}));
            bench.commit(SECOND);
            if is_loaded_before {
                bench.load();
                bench.settle();
                assert_eq!(bench.shows(), (SECOND, &Load::Loaded));
            }
            bench.commit(THIRD);
            bench.load();
            bench.settle();
            assert_eq!(bench.shows(), (SECOND, &Load::Loading));
            bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
            bench.settle();
            assert_eq!(bench.shows(), (THIRD, &Load::Loaded));
            assert_eq!(bench.state.title, THIRD);
        }
    }

    #[test]
    fn only_a_history_asked_after_the_load_of_the_page_shown_ends_its_load() {
        let loading_first = |bench: &Bench| bench.shows() == (FIRST, &Load::Loading);
        let mut bench = Bench::new();
        drop(bench.open(FIRST));
        bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
        bench.commit(FIRST);
        bench.load();
        assert!(bench.answer_a_history());
        assert!(loading_first(&bench), "asked before the load");

        bench.emit("Page.frameStartedLoading", json!({"frameId": "main"}));
        assert!(bench.answer_a_history());
        assert!(loading_first(&bench), "asked before the page began again");
        bench.emit("Page.frameStoppedLoading", json!({"frameId": "main"}));
        bench.commit(SECOND);
        assert!(bench.answer_a_history());
        assert_eq!(bench.shows(), (SECOND, &Load::Loading));
        bench.load();
        bench.settle();
        assert_eq!(bench.shows(), (SECOND, &Load::Loaded));
    }

    #[test]
    fn a_page_that_moves_on_before_its_open_is_answered_is_shown() {
        let mut bench = Bench::new();
        let opened = bench.open(FIRST);
        bench.commit(FIRST);
        bench.load();
        bench.commit(SECOND);
        bench.settle();
        assert_eq!(bench.shows(), (FIRST, &Load::Loading));
        bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
        assert!(opened.try_recv().unwrap().is_ok());
        bench.settle();
        assert_eq!(bench.shows(), (SECOND, &Load::Loading));
        bench.load();
        bench.settle();
        assert_eq!(bench.shows(), (SECOND, &Load::Loaded));
    }

    #[test]
    fn an_open_within_the_page_ends_with_the_load_of_that_page() {
        let part = "http://localhost:3000/first#part";
        for is_loaded_before in [true, false] {
            let mut bench = Bench::new();
            drop(bench.open(FIRST));
            bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
            bench.commit(FIRST);
            if is_loaded_before {
                bench.load();
                bench.settle();
            }
            drop(bench.open(part));
            bench.emit(
                "Page.navigatedWithinDocument",
                json!({"frameId": "main", "url": part}),
            );
            bench.navigated(1, json!({"frameId": "main"}));
            bench.settle();
            let expected = if is_loaded_before {
                Load::Loaded
            } else {
                Load::Loading
            };
            assert_eq!(bench.shows(), (part, &expected));
            bench.load();
            bench.settle();
            assert_eq!(bench.shows(), (part, &Load::Loaded));
        }
    }

    #[test]
    fn an_older_page_changes_nothing_when_a_newer_open_fails() {
        let mut bench = Bench::new();
        drop(bench.open(FIRST));
        let newer = bench.open(SECOND);
        bench.commit(FIRST);
        bench.load();
        bench.settle();
        assert_eq!(bench.shows(), (SECOND, &Load::Loading));
        let aborted = json!({"loaderId": loader_of(SECOND), "errorText": "net::ERR_ABORTED"});
        bench.navigated(1, aborted);
        let error = newer.try_recv().unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::LoadFailed);
        assert!(error.message.contains("ERR_ABORTED"), "{error}");
        bench.settle();
        assert_eq!(bench.left_for_blank(), 0);
        let reason = error.message;
        assert_eq!(bench.shows(), (SECOND, &Load::Failed { reason }));
    }

    #[test]
    fn in_every_order_a_failed_open_keeps_its_address_and_its_reason() {
        let aborted = json!({"loaderId": loader_of(FIRST), "errorText": "net::ERR_ABORTED"});
        let committed = json!({"loaderId": loader_of(FIRST)});
        let refused = json!({"loaderId": loader_of(SECOND), "errorText": "net::ERR_ABORTED"});
        let mut tried = 0;
        orders(&mut [1, 1, 5, 2], &mut Vec::new(), &mut |order| {
            for first_answer in [&aborted, &committed] {
                tried += 1;
                let mut bench = Bench::new();
                let (older, newer) = (bench.open(FIRST), bench.open(SECOND));
                let (mut happened, mut has_failed) = (0, false);
                for &track in order {
                    match (track, happened) {
                        (0, _) => bench.navigated(0, first_answer.clone()),
                        (1, _) => bench.navigated(1, refused.clone()),
                        (2, 0) => bench.begin_loading(),
                        (2, 1) => bench.commit(FIRST),
                        (2, 2) => bench.move_within("http://localhost:3000/first#start"),
                        (2, 3) => bench.load(),
                        (2, _) => bench.stop_loading(),
                        _ => {
                            bench.answer_a_history();
                        }
                    }
                    happened += usize::from(track == 2);
                    has_failed |= track == 1;
                    let (url, load) = bench.shows();
                    assert_eq!(url, SECOND, "{order:?}");
                    match load {
                        Load::Failed { reason } => assert!(reason.contains("ERR_ABORTED")),
                        other => assert!(!has_failed && *other == Load::Loading, "{order:?}"),
                    }
                }
                bench.settle();
                assert!(matches!(bench.shows(), (SECOND, Load::Failed { .. })));
                assert_eq!(bench.left_for_blank(), 0);
                for (opened, code) in [(older, ErrorCode::Conflict), (newer, ErrorCode::LoadFailed)]
                {
                    assert_eq!(opened.try_recv().unwrap().unwrap_err().code, code);
                }

                let part = "http://localhost:3000/first#part";
                bench.begin_loading();
                bench.move_within(part);
                bench.stop_loading();
                bench.shown = part;
                bench.settle();
                assert_eq!(bench.shows(), (part, &Load::Loaded), "{order:?}");
                assert_eq!(bench.state.title, part);
                bench.begin_loading();
                assert_eq!(bench.shows(), (part, &Load::Loading));
                bench.commit(THIRD);
                bench.load();
                bench.settle();
                assert_eq!(bench.shows(), (THIRD, &Load::Loaded));
            }
        });
        assert_eq!(tried, 2 * 1512);
    }

    #[test]
    fn an_open_replaced_after_its_answer_does_not_wipe_a_later_failure() {
        let mut bench = Bench::new();
        let older = bench.open(FIRST);
        bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
        assert!(older.try_recv().unwrap().is_ok());
        drop(bench.open(SECOND));
        bench.navigated(1, json!({"errorText": "net::ERR_ABORTED"}));
        bench.commit(FIRST);
        bench.load();
        bench.settle();
        assert!(matches!(bench.shows(), (SECOND, Load::Failed { .. })));
    }

    #[test]
    fn a_page_that_is_followed_after_a_failed_open_is_shown_at_once() {
        for is_first_answered_late in [true, false] {
            let mut bench = Bench::new();
            drop((bench.open(FIRST), bench.open(SECOND)));
            let first = json!({"loaderId": loader_of(FIRST)});
            if !is_first_answered_late {
                bench.navigated(0, first.clone());
            }
            bench.navigated(1, json!({"errorText": "net::ERR_ABORTED"}));
            bench.commit(FIRST);
            bench.load();
            bench.commit(THIRD);
            if is_first_answered_late {
                bench.settle();
                assert!(matches!(bench.shows(), (SECOND, Load::Failed { .. })));
                bench.navigated(0, first);
            }
            assert_eq!(bench.shows(), (THIRD, &Load::Loading));
            bench.load();
            bench.settle();
            assert_eq!(bench.shows(), (THIRD, &Load::Loaded));
        }
    }

    #[test]
    fn a_page_restored_after_a_failed_open_is_shown_although_its_open_was_replaced() {
        let mut bench = Bench::new();
        drop((bench.open(FIRST), bench.open(SECOND)));
        for number in [0, 1] {
            let answer = json!({"loaderId": loader_of([FIRST, SECOND][number]), "errorText": "net::ERR_ABORTED"});
            bench.navigated(number, answer);
        }
        bench.shown = FIRST;
        bench.emit(
            "Page.frameNavigated",
            json!({"type": "BackForwardCacheRestore",
                "frame": {"id": "main", "loaderId": loader_of(FIRST), "url": FIRST}}),
        );
        bench.settle();
        assert_eq!(bench.shows(), (FIRST, &Load::Loaded));
    }

    #[test]
    fn a_blank_page_after_a_failed_open_leaves_its_reason() {
        let mut bench = Bench::new();
        drop(bench.open(FIRST));
        bench.navigated(0, json!({"errorText": "net::ERR_ABORTED"}));
        let failed = bench.state.load.clone();
        assert!(matches!(failed, Load::Failed { .. }));
        bench.commit(BLANK);
        bench.begin_loading();
        bench.stop_loading();
        bench.settle();
        assert_eq!(bench.shows(), (FIRST, &failed));
    }

    #[test]
    fn the_error_page_of_a_failed_open_is_shown_with_its_reason() {
        let mut bench = Bench::new();
        drop((bench.open(FIRST), bench.open(SECOND)));
        let answer =
            json!({"loaderId": loader_of(SECOND), "errorText": "net::ERR_CONNECTION_REFUSED"});
        bench.navigated(1, answer);
        let failed = bench.state.load.clone();
        bench.emit(
            "Page.frameNavigated",
            json!({"frame": {"id": "main", "loaderId": loader_of(SECOND),
                "url": "chrome-error://chromewebdata/", "unreachableUrl": SECOND}}),
        );
        bench.load();
        bench.settle();
        assert_eq!(bench.shows(), (SECOND, &failed));
        bench.begin_loading();
        assert_eq!(bench.shows(), (SECOND, &Load::Loading));
    }

    #[test]
    fn a_page_that_moved_to_a_blob_is_left_also_when_every_open_after_it_fails() {
        let aborted = json!({"errorText": "net::ERR_ABORTED"});
        for commits_before_the_newer_open in [true, false] {
            let mut bench = Bench::new();
            drop(bench.open(FIRST));
            if commits_before_the_newer_open {
                bench.commit(BLOB);
                assert_eq!(bench.left_for_blank(), 1);
                drop(bench.open(SECOND));
                bench.navigated(2, aborted.clone());
                assert_eq!(bench.left_for_blank(), 2);
                bench.navigated(3, aborted.clone());
                assert_eq!(bench.left_for_blank(), 2);
            } else {
                drop(bench.open(SECOND));
                bench.navigated(1, aborted.clone());
                bench.commit(BLOB);
                assert_eq!(bench.left_for_blank(), 1);
            }
            let (url, load) = bench.shows();
            assert_eq!(url, SECOND);
            assert!(matches!(load, Load::Failed { reason } if reason.contains("blob:")));
            let notices = bench.state.recorder.console(&Default::default());
            assert_eq!(notices.len(), 1);
        }
    }

    #[test]
    fn a_replaced_open_is_told_so_at_once_and_only_a_late_one_gets_its_own_loading_page() {
        let commit = Duration::from_millis(300);
        let stage = Stage::set(Setting {
            limits: Limits {
                commit,
                ..Default::default()
            },
            ..Default::default()
        });
        stage.browser.cdp.hold("Page.navigate");
        let started = Instant::now();
        let older = stage.later(open(FIRST));
        let newer = stage.later(open(SECOND));
        assert_eq!(wait_for(&older).unwrap_err().code, ErrorCode::Conflict);
        assert!(started.elapsed() < commit);
        let Reply::Session(view) = wait_for(&newer).unwrap().reply else {
            panic!("no session")
        };
        assert!(started.elapsed() >= commit);
        assert_eq!((view.url.as_str(), view.load), (SECOND, Load::Loading));
    }

    #[test]
    fn the_reason_for_leaving_a_page_outlasts_what_that_page_still_reports() {
        let mut bench = Bench::new();
        let opened = bench.open(FIRST);
        bench.emit("Target.attachedToTarget", child("inner", "frame-1"));
        let guard = bench.cdp.calls_of("Fetch.enable").pop().unwrap();
        let refused = Err(unavailable("not supported"));
        bench.page.on_answer(&mut bench.state, guard.id, refused);
        bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
        let error = opened.try_recv().unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::LoadFailed);
        bench.commit(FIRST);
        bench.load();
        bench.navigated(1, json!({"loaderId": loader_of(BLANK)}));
        bench.commit(BLANK);
        bench.load();
        bench.settle();
        let reason = error.message;
        assert_eq!(bench.shows(), (FIRST, &Load::Failed { reason }));
        assert_eq!(bench.left_for_blank(), 1);
    }

    #[test]
    fn a_page_that_cannot_be_left_keeps_the_reason_while_it_moves_within_itself() {
        let mut bench = Bench::new();
        drop(bench.open(FIRST));
        bench.navigated(0, json!({"loaderId": loader_of(FIRST)}));
        bench.commit(FIRST);
        bench.load();
        bench.emit("Target.attachedToTarget", child("inner", "frame-1"));
        let guard = bench.cdp.calls_of("Fetch.enable").pop().unwrap();
        let refused = Err(unavailable("not supported"));
        bench.page.on_answer(&mut bench.state, guard.id, refused);
        let reason = bench.state.load.clone();
        assert!(matches!(reason, Load::Failed { .. }));
        bench.navigated(1, json!({"errorText": "net::ERR_ABORTED"}));
        bench.move_within("http://localhost:3000/first#part");
        bench.begin_loading();
        bench.stop_loading();
        bench.settle();
        assert_eq!(bench.state.load, reason);
    }

    #[test]
    fn a_freeze_waits_until_the_page_that_is_left_is_gone() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Page.navigate");
        stage.commit(BLOB);
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.wait_for_calls("Page.navigate", 2);
        let freeze = stage.later(Request::Freeze);
        stage.settle();
        assert_eq!(holds(&stage), [""; 0]);
        assert!(freeze.try_recv().is_err());
        stage.browser.cdp.release("Page.navigate");
        wait_for(&freeze).unwrap();
        assert_eq!(holds(&stage), ["held"]);
    }

    #[test]
    fn an_address_opened_while_the_page_returns_to_blank_keeps_loading() {
        let stage = Stage::opened();
        stage.commit("blob:http://localhost:3000/1");
        stage.wait_for_calls("Page.navigate", 2);
        let next = "http://localhost:3000/next";
        stage.ask(open(next)).unwrap();
        stage.commit(BLANK);
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();
        let view = stage.view();
        assert_eq!((view.url.as_str(), view.load), (next, Load::Loading));
    }

    #[test]
    fn a_page_is_loaded_together_with_its_title() {
        let stage = Stage::opened();
        stage.browser.cdp.answer(
            "Page.getNavigationHistory",
            Ok(json!({"currentIndex": 0, "entries": [{"id": 1, "url": HOME, "title": "新しい題名"}]})),
        );
        stage.browser.cdp.hold("Page.getNavigationHistory");
        stage.commit("http://localhost:3000/next");
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();
        let view = stage.view();
        assert_eq!((view.title.as_str(), view.load), ("", Load::Loading));
        stage.browser.cdp.release("Page.getNavigationHistory");
        stage.browser.cdp.release("Page.getNavigationHistory");
        let view = stage.until(|view| view.load == Load::Loaded);
        assert_eq!(view.title, "新しい題名");
    }

    #[test]
    fn a_slow_address_is_answered_while_it_loads_and_a_newer_one_replaces_it() {
        let stage = Stage::set(Setting {
            limits: Limits {
                commit: Duration::from_millis(50),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.browser.cdp.hold("Page.navigate");
        let Ok(Reply::Session(view)) = stage.ask(open("http://localhost:3000/slow")) else {
            panic!("no session")
        };
        assert_eq!(view.load, Load::Loading);

        let stage = Stage::new();
        stage.browser.cdp.hold("Page.navigate");
        let first = stage.later(open("http://localhost:3000/1"));
        let second = stage.later(open("http://localhost:3000/2"));
        stage.wait_for_calls("Page.navigate", 2);
        stage.browser.cdp.release("Page.navigate");
        assert_eq!(wait_for(&first).unwrap_err().code, ErrorCode::Conflict);
        assert!(wait_for(&second).is_ok());
        assert_eq!(stage.view().url, "http://localhost:3000/2");
    }

    #[test]
    fn a_dialog_is_dismissed_and_listed() {
        let stage = Stage::opened();
        for (kind, accepted) in [("confirm", false), ("beforeunload", true)] {
            stage.emit(
                PAGE,
                "Page.javascriptDialogOpening",
                json!({"type": kind, "message": "本当に？"}),
            );
            let count = 1 + usize::from(accepted);
            let calls = stage.wait_for_calls("Page.handleJavaScriptDialog", count);
            assert_eq!(calls[count - 1].params["accept"], accepted);
        }
        assert!(stage.notices()[0].contains("本当に？"));
    }

    const PRESSES: &str = "Input.dispatchMouseEvent";
    const ASKS: &str = "Do it?";

    fn click_that_accepts(message: &str) -> Request {
        Request::Click {
            target: Target::Point { x: 1.0, y: 2.0 },
            button: Button::Left,
            count: 1,
            accept_dialog: Some(message.into()),
        }
    }

    fn open_a_dialog(stage: &Stage, session: Option<&str>, kind: &str, message: &str) -> bool {
        let answers = "Page.handleJavaScriptDialog";
        let before = stage.browser.cdp.calls_of(answers).len();
        let dialog = json!({"type": kind, "message": message});
        stage.emit(session, "Page.javascriptDialogOpening", dialog);
        let calls = stage.wait_for_calls(answers, before + 1);
        calls[before].params["accept"].as_bool().unwrap()
    }

    #[test]
    fn only_the_named_confirm_that_opens_during_the_click_is_accepted_and_once() {
        let stage = Stage::opened();
        assert!(!open_a_dialog(&stage, PAGE, "confirm", ASKS));
        stage.browser.cdp.hold(PRESSES);
        let click = click_that_accepts(ASKS);
        let clicked = stage.host.submit(click, Origin::Cli);
        stage.wait_for_calls(PRESSES, 3);
        assert!(!open_a_dialog(&stage, PAGE, "confirm", "Do another thing?"));
        assert!(!open_a_dialog(&stage, PAGE, "prompt", ASKS));
        assert!(!open_a_dialog(&stage, Some("child"), "confirm", ASKS));
        assert!(open_a_dialog(&stage, PAGE, "confirm", ASKS));
        assert!(!open_a_dialog(&stage, PAGE, "confirm", ASKS));
        stage.browser.cdp.release(PRESSES);
        let Reply::Acted(acted) = wait_for(&clicked).unwrap().reply else {
            panic!("the click told nothing");
        };
        let since = acted.since;
        let with_entries = false;
        let observe = Request::Observe {
            since,
            with_entries,
        };
        let Ok(Reply::Observed(observed)) = stage.ask(observe) else {
            panic!("nothing was observed");
        };
        let accepted: Vec<bool> = observed.dialogs.iter().map(|d| d.accepted).collect();
        assert_eq!(accepted, [false, false, false, true, false]);
        assert!(!open_a_dialog(&stage, PAGE, "confirm", ASKS));
    }

    fn tells_what_is_hit(stage: &Stage, told: &'static str) {
        stage
            .browser
            .cdp
            .answer_with("Runtime.callFunctionOn", move |call| {
                let function = call.params["functionDeclaration"].as_str().unwrap();
                let asks_what_is_hit = function.contains("isTransparent");
                Ok(if asks_what_is_hit {
                    json!({"result": {"value": told}})
                } else if call.params["returnByValue"] == true {
                    json!({"result": {"value": {"selector": "#over", "tag": "div", "text": ""}}})
                } else {
                    json!({"result": {"objectId": "over"}})
                })
            });
    }

    #[test]
    fn a_click_on_a_covered_element_presses_nothing_and_names_what_lies_over_it() {
        let stage = Stage::opened();
        for (told, hit) in [("target", Hit::Target), ("unknown", Hit::Unknown)] {
            tells_what_is_hit(&stage, told);
            let clicked = stage.ask_from_shell(click(selector("#save"), 1));
            let Ok(Reply::Acted(acted)) = clicked else {
                panic!("{clicked:?}");
            };
            assert_eq!(acted.hit, Some(hit));
        }
        tells_what_is_hit(&stage, "covered");
        let calls = stage.calls_during(|| {
            let clicked = stage.ask_from_shell(click(selector("#save"), 1));
            let Ok(Reply::Covered(cover)) = clicked else {
                panic!("{clicked:?}");
            };
            assert_eq!(cover.selector, "#over");
        });
        assert!(!methods(&calls).contains(&PRESSES));
    }

    #[test]
    fn an_action_is_dated_when_it_starts_and_not_when_it_was_asked() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Input.insertText");
        drop(stage.later(typed("A", "#a", false)));
        stage.wait_for_calls("Input.insertText", 1);
        let click = click(Target::Point { x: 1.0, y: 2.0 }, 1);
        let clicked = stage.host.submit(click, Origin::Cli);
        stage.emit(
            PAGE,
            "Runtime.consoleAPICalled",
            json!({"type": "error", "args": [{"type": "string", "value": "of the typing"}]}),
        );
        let before = stage.until(|view| view.console_seq > 0).console_seq;
        stage.browser.cdp.release("Input.insertText");
        let Reply::Acted(acted) = wait_for(&clicked).unwrap().reply else {
            panic!("the click told nothing");
        };
        assert_eq!(acted.since.console, before);
    }

    #[test]
    fn a_reload_from_the_shell_tells_the_document_it_replaces() {
        let stage = Stage::opened();
        let documents = stage.view().now.unwrap().documents;
        let Ok(Reply::Acted(acted)) = stage.ask_from_shell(RELOAD) else {
            panic!("the reload told nothing");
        };
        assert_eq!(acted.since.documents, documents);
        stage.commit(HOME);
        stage.until(|view| view.now.unwrap().documents == documents + 1);
        assert_eq!(stage.ask(RELOAD), Ok(Reply::Done));
    }

    #[test]
    fn text_replaces_only_what_was_selected_in_a_field() {
        let clearing = |text: &str| Request::Type {
            clear: true,
            text: text.into(),
            target: Some(selector("#name")),
            submit: false,
        };
        let selects = |stage: &Stage, value: Value| {
            let selected = json!({"result": {"value": value}});
            stage
                .browser
                .cdp
                .answer("Runtime.callFunctionOn", Ok(selected));
        };
        let types = ["Input.insertText", "Input.dispatchKeyEvent"];
        let stage = Stage::opened();
        selects(&stage, json!(true));
        stage.ask(clearing("new")).unwrap();
        assert_eq!(stage.browser.cdp.calls_of(types[0]).len(), 1);
        assert!(stage.browser.cdp.calls_of(types[1]).is_empty());
        stage.ask(clearing("")).unwrap();
        let keys = stage.browser.cdp.calls_of(types[1]);
        assert_eq!(keys[0].params["key"], "Backspace");
        selects(&stage, json!(false));
        assert_eq!(code(stage.ask(clearing("new"))), ErrorCode::NotFound);
        assert_eq!(stage.browser.cdp.calls_of(types[0]).len(), 1);
    }

    #[test]
    fn a_look_for_a_condition_does_not_hold_up_what_a_person_does() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Page.createIsolatedWorld");
        let sought = Sought::Selector(".toast".into());
        let looking = stage.host.submit(Request::Probe { sought }, Origin::Cli);
        stage.wait_for_calls("Page.createIsolatedWorld", 1);
        let press = stage.input(mouse_press(Button::Left));
        assert_eq!(stage.ask(press), Ok(Reply::Done));
        stage.browser.cdp.pass("Page.createIsolatedWorld");
        stage.freeze();
        let sought = Sought::Selector(".toast".into());
        let refused = stage.ask_from_shell(Request::Probe { sought });
        assert_eq!(code(refused), ErrorCode::Conflict);
        drop(looking);
    }

    #[test]
    fn a_path_is_compared_whole_and_without_the_query() {
        let stage = Stage::opened();
        show_within(&stage, "http://localhost:3000/orders?token=a#top");
        for (path, sight) in [
            ("/orders", Sight::Visible),
            ("/order", Sight::Absent),
            ("/", Sight::Absent),
        ] {
            let sought = Sought::UrlPath(path.into());
            let seen = stage.ask(Request::Probe { sought });
            assert_eq!(seen, Ok(Reply::Sight(sight)), "{path}");
        }
    }

    #[test]
    fn a_click_scrolls_to_the_element_and_hits_its_centre() {
        let stage = Stage::opened();
        let calls = stage.calls_during(|| {
            assert_eq!(stage.ask(click(selector("#save"), 2)), Ok(Reply::Done));
        });
        let mouse: Vec<(&str, u64)> = calls
            .iter()
            .filter(|call| call.method == "Input.dispatchMouseEvent")
            .map(|call| {
                assert_eq!(
                    (&call.params["x"], &call.params["y"]),
                    (&json!(60.0), &json!(40.0))
                );
                (
                    call.params["type"].as_str().unwrap(),
                    call.params["clickCount"].as_u64().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            mouse,
            [
                ("mouseMoved", 0),
                ("mousePressed", 1),
                ("mouseReleased", 1),
                ("mousePressed", 2),
                ("mouseReleased", 2)
            ]
        );
        let scrolled = methods(&calls)
            .iter()
            .position(|m| *m == "DOM.scrollIntoViewIfNeeded");
        assert!(scrolled < methods(&calls).iter().position(|m| m.starts_with("Input.")));

        stage.browser.cdp.answer(
            "DOM.scrollIntoViewIfNeeded",
            Err(unavailable("Node does not have a layout object")),
        );
        let calls = stage.calls_during(|| {
            assert_eq!(
                code(stage.ask(click(selector("#save"), 1))),
                ErrorCode::NotFound
            );
            for (x, y) in [(1280.0, 1.0), (1.0, 800.0), (-1.0, 1.0)] {
                let outside = Target::Point { x, y };
                assert_eq!(code(stage.ask(click(outside, 1))), ErrorCode::NotFound);
            }
            let at = Target::Point { x: 1.0, y: 1.0 };
            assert_eq!(code(stage.ask(click(at, 9))), ErrorCode::InvalidRequest);
        });
        assert!(methods(&calls).iter().all(|m| !m.starts_with("Input.")));
    }

    #[test]
    fn only_a_tab_first_takes_the_focus_from_the_browser_window() {
        let stage = Stage::opened();
        let calls_of = |name: &str| {
            let key = crate::keys::parse(name).unwrap();
            let calls = stage.calls_during(|| {
                stage.ask(Request::Press { key }).unwrap();
            });
            let sent = methods(&calls).into_iter();
            sent.filter(|m| m.starts_with("Input.") || *m == "Page.bringToFront")
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        const KEY: &str = "Input.dispatchKeyEvent";
        for tab in ["Tab", "Shift+Tab"] {
            assert_eq!(calls_of(tab), ["Page.bringToFront", KEY, KEY], "{tab}");
        }
        assert_eq!(calls_of("ArrowDown"), [KEY, KEY]);
    }

    #[test]
    fn typing_focuses_inserts_and_submits_in_this_order() {
        let stage = Stage::opened();
        let type_into = |target| Request::Type {
            clear: false,
            text: "日本語".into(),
            target,
            submit: true,
        };
        let calls = stage.calls_during(|| {
            stage.ask(type_into(Some(selector("input")))).unwrap();
        });
        let sent = methods(&calls);
        assert_eq!(
            sent[sent.len() - 4..],
            [
                "DOM.focus",
                "Input.insertText",
                "Input.dispatchKeyEvent",
                "Input.dispatchKeyEvent"
            ]
        );
        assert_eq!(calls[sent.len() - 2].params["text"], "\r");

        stage
            .browser
            .cdp
            .answer("DOM.focus", Err(unavailable("Element is not focusable")));
        let calls = stage.calls_during(|| {
            assert_eq!(
                code(stage.ask(type_into(Some(selector("div"))))),
                ErrorCode::NotFound
            );
        });
        assert_eq!(methods(&calls).last(), Some(&"DOM.focus"));
    }

    fn buttons_told(calls: &[Call]) -> Vec<(String, String, u64)> {
        let is_of_the_mouse = |call: &&Call| call.method == "Input.dispatchMouseEvent";
        let told = |call: &Call| {
            let word = |name: &str| call.params[name].as_str().unwrap_or("-").to_owned();
            let buttons = call.params["buttons"].as_u64().unwrap();
            (word("type"), word("button"), buttons)
        };
        calls.iter().filter(is_of_the_mouse).map(told).collect()
    }

    #[test]
    fn the_browser_is_told_every_button_that_stays_down() {
        for (first, second, bit, other_bit) in [
            (Button::Left, Button::Right, 1, 2),
            (Button::Right, Button::Left, 2, 1),
        ] {
            let stage = Stage::opened();
            let (x, y, count, mods) = (1.0, 2.0, 1, Mods::default());
            let press = |button, held| InputEvent::Press {
                x,
                y,
                button,
                count,
                held,
                mods,
            };
            let release = |button, held| InputEvent::Release {
                x,
                y,
                button,
                count,
                held,
                mods,
            };
            let held = vec![first];
            let drag = InputEvent::Move {
                x,
                y,
                held: held.clone(),
                mods,
            };
            let turn = InputEvent::Wheel {
                x,
                y,
                dx: 0.0,
                dy: 1.0,
                held: held.clone(),
                mods,
            };
            let calls = stage.calls_during(|| {
                for event in [
                    press(first, Vec::new()),
                    press(second, held.clone()),
                    release(second, held.clone()),
                    drag,
                    turn,
                    release(first, Vec::new()),
                ] {
                    assert_eq!(stage.ask(stage.input(event)), Ok(Reply::Done));
                }
            });
            let (one, other) = (button_name(first), button_name(second));
            let expected = [
                ("mousePressed", one, bit),
                ("mousePressed", other, bit | other_bit),
                ("mouseReleased", other, bit),
                ("mouseMoved", one, bit),
                ("mouseWheel", "-", bit),
                ("mouseReleased", one, 0),
            ];
            let expected = expected.map(|(kind, name, bits)| (kind.into(), name.into(), bits));
            assert_eq!(buttons_told(&calls), expected);
        }
    }

    #[test]
    fn a_click_of_the_command_line_holds_no_other_button() {
        let stage = Stage::opened();
        let calls = stage.calls_during(|| {
            let click = click(Target::Point { x: 1.0, y: 2.0 }, 1);
            stage.ask_from_shell(click).unwrap();
        });
        let expected = [
            ("mouseMoved", "none", 0),
            ("mousePressed", "left", 1),
            ("mouseReleased", "left", 0),
        ];
        let expected = expected.map(|(kind, name, bits)| (kind.into(), name.into(), bits));
        assert_eq!(buttons_told(&calls), expected);
    }

    #[test]
    fn input_becomes_the_events_of_the_browser() {
        let mods = Mods {
            shift: true,
            ctrl: false,
            alt: true,
            meta: true,
        };
        let [(method, wheel)] = &input_calls(&InputEvent::Wheel {
            x: 1.0,
            y: 2.0,
            dx: 3.0,
            dy: -4.0,
            held: vec![Button::Left, Button::Right],
            mods,
        })[..] else {
            panic!("one call")
        };
        assert_eq!(*method, "Input.dispatchMouseEvent");
        assert_eq!(
            *wheel,
            json!({"type": "mouseWheel", "x": 1.0, "y": 2.0, "deltaX": 3.0, "deltaY": -4.0, "buttons": 3, "modifiers": 13})
        );
        let drag = input_calls(&InputEvent::Move {
            x: 1.0,
            y: 2.0,
            held: vec![Button::Middle],
            mods: Mods::default(),
        });
        assert_eq!(
            (&drag[0].1["button"], &drag[0].1["buttons"]),
            (&json!("middle"), &json!(4))
        );
        let key = |text: Option<&str>, command: Option<&str>| {
            input_calls(&InputEvent::Key {
                key: "a".into(),
                code: "KeyA".into(),
                key_code: 65,
                text: text.map(Into::into),
                command: command.map(Into::into),
                mods: Mods::default(),
            })
        };
        let typed = key(Some("a"), None);
        assert_eq!(
            (&typed[0].1["type"], &typed[0].1["text"]),
            (&json!("keyDown"), &json!("a"))
        );
        assert_eq!(typed[1].1["type"], "keyUp");
        assert!(typed[1].1["text"].is_null());
        let copied = key(None, Some("copy"));
        assert_eq!(copied[0].1["type"], "rawKeyDown");
        assert_eq!(copied[0].1["commands"], json!(["copy"]));
    }

    #[test]
    fn an_evaluation_gives_its_value_or_what_was_thrown() {
        let stage = Stage::opened();
        let answer = |result: Value| stage.browser.cdp.answer("Runtime.evaluate", Ok(result));
        answer(json!({"result": {"type": "object", "value": {"a": [1]}}}));
        assert_eq!(
            stage.ask(evaluate("x")),
            Ok(Reply::Value(json!({"a": [1]})))
        );
        answer(json!({"result": {"type": "undefined"}}));
        assert_eq!(stage.ask(evaluate("x")), Ok(Reply::Value(Value::Null)));
        answer(json!({"result": {"type": "number", "unserializableValue": "NaN"}}));
        assert_eq!(stage.ask(evaluate("x")), Ok(Reply::Value(json!("NaN"))));
        answer(
            json!({"result": {}, "exceptionDetails": {"text": "Uncaught",
            "exception": {"description": "ReferenceError: x is not defined"}}}),
        );
        let error = stage.ask(evaluate("x")).unwrap_err();
        assert_eq!(error.code, ErrorCode::EvaluationFailed);
        assert_eq!(error.message, "ReferenceError: x is not defined");
        answer(json!({"result": {"value": "x".repeat(MAX_EVALUATION_BYTES)}}));
        assert_eq!(code(stage.ask(evaluate("x"))), ErrorCode::TooLarge);
    }

    #[test]
    fn a_late_answer_is_unknown_for_a_change_and_a_timeout_for_a_picture() {
        let stage = Stage::set(Setting {
            limits: Limits {
                answer: Duration::from_millis(50),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.browser.cdp.hold("Runtime.evaluate");
        stage.browser.cdp.hold("Page.captureScreenshot");
        assert_eq!(code(stage.ask(evaluate("x"))), ErrorCode::OutcomeUnknown);
        let shot = Request::Screenshot { full_page: false };
        assert_eq!(code(stage.ask(shot)), ErrorCode::Timeout);
    }

    #[test]
    fn frames_go_on_while_a_request_waits() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        stage.browser.cdp.hold("Runtime.evaluate");
        let waiting = stage.later(evaluate("x"));
        stage.wait_for_calls("Runtime.evaluate", 1);
        stage.emit(PAGE, "Page.screencastFrame", frame(1, 1.0));
        stage.wait_for_calls("Page.screencastFrameAck", 1);
        assert!(waiting.try_recv().is_err());
        stage.browser.cdp.release("Runtime.evaluate");
        wait_for(&waiting).unwrap();
    }

    #[test]
    fn a_picture_is_stored_privately_and_sent_with_its_size() {
        let stage = Stage::opened();
        let answer = wait_for(&stage.later(Request::Screenshot { full_page: false })).unwrap();
        let Reply::Shot(shot) = answer.reply else {
            panic!("no picture")
        };
        assert_eq!((shot.width, shot.height), (2560, 1600));
        assert_eq!(std::fs::read(&shot.path).unwrap(), answer.blob);
        assert!(shot.path.starts_with(stage.files.path().join("shots")));
        let taken = stage.browser.cdp.calls_of("Page.captureScreenshot");
        assert_eq!(taken[0].params, json!({"format": "png"}));

        stage.browser.cdp.answer(
            "Page.captureScreenshot",
            Ok(json!({"data": "bm90IGEgcG5n"})),
        );
        let shot = Request::Screenshot { full_page: false };
        assert_eq!(code(stage.ask(shot)), ErrorCode::Unavailable);
    }

    #[test]
    fn a_full_page_is_scaled_down_to_the_largest_side_of_a_picture() {
        let stage = Stage::opened();
        for (height, scale) in [(1000.0, 1.0), (16384.0, 0.25)] {
            stage.browser.cdp.answer(
                "Page.getLayoutMetrics",
                Ok(json!({"cssContentSize": {"width": 1280.0, "height": height}})),
            );
            stage.ask(Request::Screenshot { full_page: true }).unwrap();
            let taken = stage.browser.cdp.calls_of("Page.captureScreenshot");
            let params = &taken.last().unwrap().params;
            assert_eq!(params["captureBeyondViewport"], true);
            assert_eq!(params["clip"]["height"], height);
            assert_eq!(params["clip"]["scale"], scale);
        }
    }

    #[test]
    fn a_full_page_is_measured_in_css_pixels_whatever_the_scale_of_the_page() {
        let stage = Stage::opened();
        stage.browser.cdp.answer(
            "Page.getLayoutMetrics",
            Ok(
                json!({"cssContentSize": {"width": 1200.0, "height": 10000.0},
                "cssVisualViewport": {"scale": 0.325}}),
            ),
        );
        stage.ask(Request::Screenshot { full_page: true }).unwrap();
        let taken = stage.browser.cdp.calls_of("Page.captureScreenshot");
        assert_eq!(
            taken[0].params["clip"],
            json!({"x": 0, "y": 0, "width": 1200.0, "height": 10000.0, "scale": 0.4096})
        );
    }

    #[test]
    fn every_size_is_asked_for_with_the_scale_the_browser_was_started_with() {
        let stage = Stage::opened();
        let custom = Viewport::custom(600, 700).unwrap();
        for viewport in [Viewport::MOBILE, Viewport::TABLET, custom] {
            stage.ask(Request::SetViewport { viewport }).unwrap();
        }
        let asked = stage
            .browser
            .cdp
            .calls_of("Emulation.setDeviceMetricsOverride");
        assert_eq!(asked.len(), 4);
        for call in asked {
            assert_eq!(call.params["deviceScaleFactor"], Viewport::SCALE);
        }
    }

    #[test]
    fn a_freeze_stops_the_page_and_shows_its_picture_to_every_widget() {
        let stage = Stage::opened();
        let (first, second) = (Outbox::new(), Outbox::new());
        stage.host.attach(first.clone());
        stage.wait_for_calls("Page.startScreencast", 1);
        stage
            .ask(Request::SetViewport {
                viewport: Viewport::MOBILE,
            })
            .unwrap();
        stage.browser.cdp.answer(
            "Page.getLayoutMetrics",
            Ok(json!({"cssVisualViewport": {"scale": 0.325}})),
        );
        stage.browser.cdp.answer(
            "Page.captureScreenshot",
            Ok(json!({"data": STANDARD.encode(png(780, 1688))})),
        );
        let mut frozen = None;
        let calls = stage.calls_during(|| frozen = Some(stage.freeze()));
        assert_eq!(
            methods(&calls),
            [
                "Page.stopScreencast",
                "Page.waitForDebugger",
                "Page.getFrameTree",
                "Page.createIsolatedWorld",
                "Runtime.callFunctionOn",
                "DOM.getFlattenedDocument",
                "DOM.getDocument",
                "Runtime.releaseObjectGroup",
                "Runtime.callFunctionOn",
                "Runtime.callFunctionOn",
                "Page.getLayoutMetrics",
                "Page.captureScreenshot",
                "Runtime.callFunctionOn"
            ]
        );
        let frozen = frozen.unwrap();
        assert!((frozen.css_width - 1200.0).abs() < 1e-6, "{frozen:?}");
        assert_eq!(std::fs::read(&frozen.path).unwrap(), png(780, 1688));
        stage.host.attach(second.clone());
        for outbox in [first, second] {
            let mut shown = std::iter::from_fn(|| outbox.next(SOON));
            let meta = shown.find_map(|outgoing| match outgoing {
                Outgoing::Frame(meta, _) => Some(meta),
                _ => None,
            });
            let meta = meta.unwrap();
            assert_eq!(
                (meta.format, meta.frozen),
                (ImageFormat::Png, Some(frozen.id))
            );
        }
        let calls = stage.calls_during(|| {
            stage.ask(Request::Unfreeze).unwrap();
        });
        assert_eq!(
            methods(&calls),
            [
                "Runtime.callFunctionOn",
                "Runtime.runIfWaitingForDebugger",
                "Page.startScreencast"
            ]
        );
        assert_eq!(stage.view().frozen, None);
    }

    #[test]
    fn a_picture_is_taken_only_once_the_page_is_held_and_measured() {
        const STEPS: [&str; 6] = [
            "Page.getFrameTree",
            "Page.createIsolatedWorld",
            "DOM.getFlattenedDocument",
            "DOM.getDocument",
            "Page.getLayoutMetrics",
            "Page.captureScreenshot",
        ];
        let stage = Stage::opened();
        for method in STEPS {
            stage.browser.cdp.hold(method);
        }
        let before = stage.browser.cdp.calls().len();
        let freeze = stage.later(Request::Freeze);
        for (at, method) in STEPS.into_iter().enumerate() {
            stage.settle();
            let calls = stage.browser.cdp.calls().split_off(before);
            let mut steps = methods(&calls);
            assert_eq!(steps[0], "Page.waitForDebugger");
            steps.retain(|method| STEPS.contains(method));
            assert_eq!(steps, STEPS[..=at]);
            assert!(freeze.try_recv().is_err());
            assert_eq!(stage.view().frozen, None);
            stage.browser.cdp.release(method);
        }
        wait_for(&freeze).unwrap();
        assert!(stage.view().frozen.is_some());
    }

    #[test]
    fn a_page_that_is_not_held_or_measured_shows_no_picture_and_stays_live() {
        for refused in [
            "Page.getFrameTree",
            "Page.createIsolatedWorld",
            "Runtime.callFunctionOn",
            "Page.getLayoutMetrics",
        ] {
            let stage = Stage::opened();
            stage.host.attach(Outbox::new());
            stage.wait_for_calls("Page.startScreencast", 1);
            stage.browser.cdp.hold(refused);
            stage
                .browser
                .cdp
                .answer_once(refused, Err(unavailable("not supported")));
            let freeze = stage.later(Request::Freeze);
            stage.wait_for_calls(refused, 1);
            stage.settle();
            assert!(freeze.try_recv().is_err(), "{refused}");
            stage.browser.cdp.release(refused);
            let error = wait_for(&freeze).unwrap_err();
            assert_eq!(error.code, ErrorCode::Unavailable, "{refused}");
            stage.wait_for_calls("Page.startScreencast", 2);
            stage.settle();
            assert_eq!(stage.view().frozen, None);
            let calls = stage.browser.cdp.calls();
            assert!(!methods(&calls).contains(&"Page.captureScreenshot"));
            assert_eq!(holds(&stage), ["held", "let go"], "{refused}");
        }
    }

    #[test]
    fn a_frozen_page_is_changed_by_no_client_and_shows_the_element_picked() {
        let stage = Stage::opened();
        let frozen = stage.freeze();
        let refused = || {
            vec![
                evaluate("document.body.remove()"),
                click(Target::Point { x: 1.0, y: 1.0 }, 1),
                Request::Type {
                    clear: false,
                    text: "x".into(),
                    target: None,
                    submit: false,
                },
                stage.input(InputEvent::Insert { text: "x".into() }),
                open(HOME),
                Request::History {
                    step: HistoryStep::Reload,
                },
                Request::SetViewport {
                    viewport: Viewport::MOBILE,
                },
                Request::Resize {
                    width: Some(500),
                    height: None,
                },
                Request::Screenshot { full_page: true },
                Request::Freeze,
            ]
        };
        let calls = stage.calls_during(|| {
            for request in refused() {
                assert_eq!(
                    code(stage.ask(request.clone())),
                    ErrorCode::Conflict,
                    "{request:?}"
                );
                assert_eq!(code(stage.ask_from_shell(request)), ErrorCode::Conflict);
            }
        });
        assert_eq!(calls, []);
        assert_eq!(stage.view().frozen, Some(frozen.clone()));
        let picked = stage.ask(Request::FeedbackAdd {
            frame: frozen.id,
            mark: MarkRequest::Element(Target::Point { x: 20.0, y: 30.0 }),
            comment: String::new(),
        });
        let Ok(Reply::Annotation(picked)) = picked else {
            panic!("{picked:?}")
        };
        let rect = CssRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 40.0,
        };
        assert_eq!((picked.frame, picked.mark.rect()), (frozen.id, rect));
        let inspected = Request::Inspect {
            target: selector("#save"),
        };
        assert!(matches!(stage.ask(inspected), Ok(Reply::Element(_))));
    }

    #[test]
    fn a_picture_of_the_viewport_is_the_frozen_one_until_the_page_goes_on() {
        let stage = Stage::opened();
        let picture = |stage: &Stage| {
            let answer = wait_for(&stage.later(Request::Screenshot { full_page: false })).unwrap();
            let Reply::Shot(shot) = answer.reply else {
                panic!("no picture")
            };
            assert_eq!(std::fs::read(&shot.path).unwrap(), answer.blob);
            (shot, answer.blob)
        };
        let answer_with = |png: Vec<u8>| {
            let data = STANDARD.encode(png);
            let taken = Ok(json!({ "data": data }));
            stage.browser.cdp.answer("Page.captureScreenshot", taken);
        };
        answer_with(png(780, 1688));
        let frozen = stage.freeze();
        answer_with(png(20, 10));
        let calls = stage.calls_during(|| {
            for _ in 0..2 {
                let (shot, blob) = picture(&stage);
                assert_eq!((shot.width, shot.height), (780, 1688));
                assert_eq!(blob, std::fs::read(&frozen.path).unwrap());
                assert_ne!(shot.path, frozen.path);
            }
        });
        assert_eq!(calls, []);
        stage.ask(Request::Unfreeze).unwrap();
        assert_eq!(picture(&stage).1, png(20, 10));
    }

    #[test]
    fn a_freeze_waits_for_an_earlier_evaluation_and_refuses_a_later_one() {
        let stage = Stage::set(Setting {
            limits: Limits {
                answer: Duration::from_millis(500),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.browser.cdp.hold("Runtime.evaluate");
        assert_eq!(
            code(stage.ask(evaluate("slow()"))),
            ErrorCode::OutcomeUnknown
        );
        let freeze = stage.later(Request::Freeze);
        assert_eq!(code(stage.ask(evaluate("late()"))), ErrorCode::Conflict);
        stage.settle();
        assert!(freeze.try_recv().is_err());
        assert!(
            stage
                .browser
                .cdp
                .calls_of("Page.captureScreenshot")
                .is_empty()
        );
        assert_eq!(stage.view().frozen, None);
        stage.browser.cdp.release("Runtime.evaluate");
        wait_for(&freeze).unwrap();
        assert!(stage.view().frozen.is_some());
        let evaluated = stage.browser.cdp.calls_of("Runtime.evaluate");
        assert!(
            evaluated
                .iter()
                .all(|call| call.params["expression"] != "late()")
        );
    }

    #[test]
    fn a_title_that_changes_without_an_event_is_shown() {
        let stage = Stage::set(Setting {
            limits: Limits {
                title: Duration::from_millis(20),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.open(HOME);
        let entry = json!({"id": 1, "url": HOME, "title": "3 件の通知"});
        let history = json!({"currentIndex": 0, "entries": [entry]});
        stage
            .browser
            .cdp
            .answer("Page.getNavigationHistory", Ok(history));
        stage.until(|view| view.title == "3 件の通知");
    }

    #[test]
    fn a_page_that_does_not_let_go_is_replaced_with_its_browser() {
        let stage = Stage::set(Setting {
            limits: Limits {
                commit: Duration::from_millis(200),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.open(HOME);
        let second = stage.launcher.add();
        show_a_page(&second);
        stage.browser.cdp.hold("Runtime.getHeapUsage");
        stage.browser.cdp.hold("Page.navigate");
        drop(stage.later(open(NEXT)));
        let opened = second.cdp.wait_for_calls("Page.navigate", 1, SOON);
        assert_eq!(opened[0].params["url"], NEXT);
        assert_eq!(stage.browser.process.stops(), 1);
        let view = stage.until(|view| view.phase == Phase::Ready);
        assert_eq!((view.url.as_str(), &view.load), (NEXT, &Load::Loading));
    }

    #[test]
    fn a_slow_server_does_not_restart_the_browser() {
        let stage = Stage::set(Setting {
            limits: Limits {
                commit: Duration::from_secs(2),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.open(HOME);
        stage.browser.cdp.hold("Page.navigate");
        assert!(stage.ask(open(NEXT)).is_ok());
        stage.settle();
        assert_eq!(stage.browser.process.stops(), 0);
        assert_eq!(stage.view().load, Load::Loading);
    }

    fn command(name: &str) -> InputEvent {
        InputEvent::Key {
            key: name.into(),
            code: name.into(),
            key_code: 67,
            text: None,
            command: Some(name.into()),
            mods: Mods::default(),
        }
    }

    #[test]
    fn a_copy_reads_the_selection_before_its_key_and_holds_back_what_follows() {
        for name in ["copy", "cut"] {
            let stage = Stage::opened();
            let cdp = &stage.browser.cdp;
            let selected = json!({"result": {"type": "string", "value": "選択"}});
            cdp.answer("Runtime.evaluate", Ok(selected));
            cdp.hold("Runtime.evaluate");
            let calls = stage.calls_during(|| {
                let copied = stage.later(stage.input(command(name)));
                let text = "x".into();
                let typed = stage.later(stage.input(InputEvent::Insert { text }));
                stage.settle();
                assert!(cdp.calls_of("Input.dispatchKeyEvent").is_empty());
                assert!(cdp.calls_of("Input.insertText").is_empty());
                cdp.release("Runtime.evaluate");
                let reply = wait_for(&copied).unwrap().reply;
                assert_eq!(reply, Reply::Copied("選択".into()));
                assert_eq!(wait_for(&typed).unwrap().reply, Reply::Done);
            });
            assert_eq!(
                methods(&calls),
                [
                    "Runtime.evaluate",
                    "Input.dispatchKeyEvent",
                    "Input.dispatchKeyEvent",
                    "Input.insertText"
                ]
            );
        }
    }

    #[test]
    fn a_copy_in_a_frame_of_another_process_reads_its_selection() {
        let stage = Stage::opened();
        let cdp = &stage.browser.cdp;
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 1);
        stage.settle();
        cdp.answer_with("Runtime.evaluate", |call| {
            Ok(match call.session.as_deref() {
                Some("inner") => json!({"result": {"type": "string", "value": "中"}}),
                _ => json!({"result": {"type": "object", "subtype": "null", "value": null}}),
            })
        });
        let copied = stage.ask(stage.input(command("copy")));
        assert_eq!(copied, Ok(Reply::Copied("中".into())));
        assert_eq!(cdp.calls_of("Input.dispatchKeyEvent").len(), 2);
    }

    #[test]
    fn a_screenshot_that_met_a_new_document_is_taken_again() {
        for full_page in [false, true] {
            let stage = Stage::opened();
            let cdp = &stage.browser.cdp;
            cdp.hold("Page.captureScreenshot");
            let taken = stage.later(Request::Screenshot { full_page });
            stage.wait_for_calls("Page.captureScreenshot", 1);
            cdp.pass("Page.captureScreenshot");
            stage.commit(NEXT);
            assert!(matches!(wait_for(&taken).unwrap().reply, Reply::Shot(_)));
            assert_eq!(cdp.calls_of("Page.captureScreenshot").len(), 2);
        }
    }

    fn between_two_documents(method: &str) -> Error {
        unavailable(format!("{method}: Not attached to an active page"))
    }

    #[test]
    fn a_screenshot_between_two_documents_waits_for_the_next_one() {
        let measures = "Page.getLayoutMetrics";
        let captures = "Page.captureScreenshot";
        for (full_page, method) in [(false, captures), (true, captures), (true, measures)] {
            let stage = Stage::opened();
            let cdp = &stage.browser.cdp;
            for _ in 0..3 {
                cdp.answer_once(method, Err(between_two_documents(method)));
            }
            let taken = stage.ask(Request::Screenshot { full_page });
            assert!(matches!(taken, Ok(Reply::Shot(_))), "{method}: {taken:?}");
            assert_eq!(cdp.calls_of(method).len(), 4, "{method}");
        }
    }

    #[test]
    fn a_screenshot_of_a_page_that_never_comes_is_late_and_is_not_taken_any_more() {
        let stage = Stage::set(Setting {
            limits: Limits {
                answer: Duration::from_millis(200),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.open(HOME);
        let method = "Page.captureScreenshot";
        let cdp = &stage.browser.cdp;
        cdp.answer(method, Err(between_two_documents(method)));
        let taken = stage.ask(Request::Screenshot { full_page: false });
        assert_eq!(code(taken), ErrorCode::Timeout);
        let calls = stage.calls_during(|| std::thread::sleep(CAPTURE_AGAIN_AFTER * 3));
        assert_eq!(calls, []);
    }

    #[test]
    fn a_search_for_an_element_holds_back_no_navigation_and_ends_with_it() {
        let requests = [
            click(selector("#save"), 1),
            typed("A", "#a", false),
            Request::Upload {
                to: UploadTo::Element("#f".into()),
                files: vec!["/etc/hosts".into()],
            },
        ];
        for request in requests {
            let stage = Stage::opened();
            let cdp = &stage.browser.cdp;
            cdp.hold("DOM.querySelector");
            let asked = stage.later(request);
            stage.wait_for_calls("DOM.querySelector", 1);
            pause(&stage, "page", "next", "Document", NEXT);
            stage.wait_for_calls("Fetch.continueRequest", 1);
            stage.commit(NEXT);
            assert_eq!(wait_for(&asked).unwrap_err().code, ErrorCode::Conflict);
            cdp.release("DOM.querySelector");
            stage.ask(click(selector("#save"), 1)).unwrap();
        }
    }

    #[test]
    fn a_promise_that_never_settles_keeps_no_later_freeze_from_the_page() {
        let stage = Stage::set(Setting {
            limits: Limits {
                answer: Duration::from_millis(200),
                ..Default::default()
            },
            ..Default::default()
        });
        let cdp = &stage.browser.cdp;
        cdp.hold("Runtime.evaluate");
        let pending = stage.later(evaluate("new Promise(() => {})"));
        stage.wait_for_calls("Runtime.evaluate", 1);
        cdp.pass("Runtime.evaluate");
        assert_eq!(
            wait_for(&pending).unwrap_err().code,
            ErrorCode::OutcomeUnknown
        );
        assert!(stage.ask(Request::Freeze).is_ok());
        assert!(stage.view().frozen.is_some());
    }

    #[test]
    fn a_freeze_fails_when_an_earlier_evaluation_does_not_end() {
        let stage = Stage::set(Setting {
            limits: Limits {
                freeze: Duration::from_millis(80),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.host.attach(Outbox::new());
        stage.browser.cdp.hold("Runtime.evaluate");
        let evaluation = stage.later(evaluate("forever()"));
        assert_eq!(code(stage.ask(Request::Freeze)), ErrorCode::Conflict);
        assert_eq!(stage.view().frozen, None);
        assert_eq!(holds(&stage), [""; 0]);
        stage.wait_for_calls("Page.startScreencast", 2);
        assert_eq!(stage.browser.cdp.calls_of("Page.stopScreencast").len(), 1);
        stage.browser.cdp.release("Runtime.evaluate");
        wait_for(&evaluation).unwrap();
        assert_eq!(
            stage.ask(evaluate("again()")),
            Ok(Reply::Value(Value::Null))
        );
    }

    #[test]
    fn a_picture_that_cannot_be_taken_leaves_the_page_live() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        stage
            .browser
            .cdp
            .answer_once("Page.captureScreenshot", Err(unavailable("no surface")));
        assert_eq!(code(stage.ask(Request::Freeze)), ErrorCode::Unavailable);
        assert_eq!(stage.view().frozen, None);
        assert_eq!(holds(&stage), ["held", "let go"]);
        stage.wait_for_calls("Page.startScreencast", 2);

        stage.browser.cdp.hold("Page.captureScreenshot");
        let cancelled = stage.later(Request::Freeze);
        stage.wait_for_calls("Page.captureScreenshot", 2);
        stage.ask(Request::Unfreeze).unwrap();
        assert_eq!(wait_for(&cancelled).unwrap_err().code, ErrorCode::Conflict);
        stage.browser.cdp.release("Page.captureScreenshot");
        stage.settle();
        assert_eq!(stage.view().frozen, None);
    }

    #[test]
    fn a_navigation_that_commits_under_a_frozen_picture_ends_the_freeze() {
        let stage = Stage::opened();
        let frozen = stage.freeze();
        stage.commit("http://localhost:3000/late");
        stage.until(|view| view.frozen.is_none());
        let late = Request::FeedbackAdd {
            frame: frozen.id,
            mark: MarkRequest::Element(Target::Point { x: 1.0, y: 1.0 }),
            comment: String::new(),
        };
        assert_eq!(code(stage.ask(late)), ErrorCode::Conflict);
    }

    fn holds(stage: &Stage) -> Vec<&'static str> {
        let what = |call: &Call| match call.method.as_str() {
            "Page.waitForDebugger" => Some("held"),
            "Runtime.runIfWaitingForDebugger" => Some("let go"),
            _ => None,
        };
        let mut calls = stage.browser.cdp.calls();
        calls.retain(|call| call.session.as_deref() == PAGE);
        calls.iter().filter_map(what).collect()
    }

    fn functions(calls: &[Call]) -> Vec<(&'static str, Value)> {
        let what = |call: &Call| {
            let function = call.params["functionDeclaration"].as_str()?;
            let name = match function {
                _ if function.contains("held.push") => "hold",
                _ if function.contains("delete globalThis") => "let go",
                _ if function.contains("scrollLeft") => "scrolled",
                _ if function.contains("animations.length") => "shown",
                _ => return None,
            };
            Some((name, call.params["executionContextId"].clone()))
        };
        calls.iter().filter_map(what).collect()
    }

    #[test]
    fn a_page_that_moves_while_it_is_frozen_is_let_go_at_once() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        stage.freeze();
        stage.commit("http://localhost:3000/late");
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.wait_for_calls("Page.startScreencast", 2);
        assert_eq!(holds(&stage), ["held", "let go"]);
        assert_eq!(stage.notices(), [""; 0]);
        stage.ask(Request::Unfreeze).unwrap();
        stage.settle();
        assert_eq!(holds(&stage), ["held", "let go"]);
    }

    #[test]
    fn a_page_that_cannot_be_let_go_is_reported() {
        let stage = Stage::opened();
        stage.freeze();
        stage.browser.cdp.answer_once(
            "Runtime.runIfWaitingForDebugger",
            Err(unavailable("not supported")),
        );
        stage.ask(Request::Unfreeze).unwrap();
        stage.until(|view| view.console_seq > 0);
        let notices = stage.notices();
        assert!(notices[0].contains("not supported"), "{notices:?}");
        assert!(notices[0].contains("再起動"), "{notices:?}");
    }

    #[test]
    fn a_frame_that_goes_with_a_page_that_moves_is_not_reported() {
        let stage = Stage::opened();
        stage.emit(PAGE, "Target.attachedToTarget", child("other", "frame-1"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 1);
        has_loaded(&stage, "other", "frame-1");
        stage.freeze();
        stage
            .browser
            .cdp
            .answer_with("Runtime.runIfWaitingForDebugger", |call| {
                match call.session.as_deref() {
                    PAGE => Ok(json!({})),
                    _ => Err(unavailable("Session with given id not found.")),
                }
            });
        stage.commit("http://localhost:3000/late");
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 3);
        stage.settle();
        assert_eq!(stage.notices(), [""; 0]);
    }

    #[test]
    fn a_page_can_be_frozen_again_and_each_hold_is_let_go() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        for round in 1..=3 {
            stage.freeze();
            let calls = stage.calls_during(|| {
                stage.ask(Request::Unfreeze).unwrap();
            });
            assert_eq!(functions(&calls), [("let go", json!(3))]);
            assert_eq!(holds(&stage).len(), 2 * round);
            stage.wait_for_calls("Page.startScreencast", round + 1);
        }
        assert_eq!(holds(&stage)[..4], ["held", "let go", "held", "let go"]);
    }

    #[test]
    fn a_page_let_go_while_it_is_being_held_keeps_nothing_held() {
        let stage = Stage::opened();
        for held_back in ["Page.createIsolatedWorld", "Runtime.callFunctionOn"] {
            stage.browser.cdp.hold(held_back);
            let before = stage.browser.cdp.calls_of(held_back).len();
            let freeze = stage.later(Request::Freeze);
            stage.wait_for_calls(held_back, before + 1);
            let calls = stage.calls_during(|| {
                stage.ask(Request::Unfreeze).unwrap();
                assert_eq!(wait_for(&freeze).unwrap_err().code, ErrorCode::Conflict);
                stage.browser.cdp.release(held_back);
            });
            let expected = if held_back == "Runtime.callFunctionOn" {
                vec![("let go", json!(3))]
            } else {
                Vec::new()
            };
            assert_eq!(functions(&calls), expected, "{held_back}");
            let last = calls.last().unwrap();
            assert_eq!(last.method, "Runtime.runIfWaitingForDebugger");
        }
        stage.freeze();
    }

    #[test]
    fn a_picture_is_taken_again_until_nothing_scrolls_any_more() {
        let stage = Stage::opened();
        let mut places = ["0,517", "0,685", "0,900", "0,900"].into_iter();
        let mut pictures = 0;
        stage
            .browser
            .cdp
            .answer_with("Page.getLayoutMetrics", move |_| {
                pictures += 1;
                Ok(json!({"cssVisualViewport": {"pageY": 100 * pictures}}))
            });
        stage
            .browser
            .cdp
            .answer_with("Runtime.callFunctionOn", move |call| {
                let function = call.params["functionDeclaration"].as_str().unwrap();
                let is_place = function.contains("scrollLeft");
                let value = is_place.then(|| places.next().unwrap());
                Ok(json!({"result": {"value": value}}))
            });
        stage.freeze();
        let taken = stage.browser.cdp.calls_of("Page.captureScreenshot");
        assert_eq!(taken.len(), 3);
        show_a_page(&stage.browser);
        let target = Target::Point { x: 1.0, y: 1.0 };
        stage.ask(Request::Inspect { target }).unwrap();
        let looked = stage.browser.cdp.calls_of("DOM.getNodeForLocation");
        assert_eq!(looked[0].params["y"], 301);
    }

    #[test]
    fn a_held_animation_is_shown_where_it_stands_before_the_picture_is_taken() {
        for (is_any_held, expected, taken) in [
            (
                true,
                ["hold", "shown", "shown", "scrolled", "scrolled"].as_slice(),
                2,
            ),
            (false, &["hold", "shown", "scrolled", "scrolled"], 1),
        ] {
            let stage = Stage::opened();
            stage
                .browser
                .cdp
                .answer_with("Runtime.callFunctionOn", move |call| {
                    let function = call.params["functionDeclaration"].as_str().unwrap();
                    let value = function
                        .contains("animations.length")
                        .then_some(is_any_held);
                    Ok(json!({"result": {"value": value}}))
                });
            let mut pictures = [png(100, 50), png(200, 50)].into_iter();
            let mut last = Value::Null;
            stage
                .browser
                .cdp
                .answer_with("Page.captureScreenshot", move |_| {
                    if let Some(picture) = pictures.next() {
                        last = json!({"data": STANDARD.encode(picture)});
                    }
                    Ok(last.clone())
                });
            let mut frozen = None;
            let calls = stage.calls_during(|| frozen = Some(stage.freeze()));
            let done: Vec<&str> = functions(&calls).iter().map(|(what, _)| *what).collect();
            assert_eq!(done, expected);
            let shown = std::fs::read(frozen.unwrap().path).unwrap();
            assert_eq!(shown, png(100 * taken, 50));
        }
    }

    #[test]
    fn a_page_that_never_stops_scrolling_is_let_go_after_a_bounded_time() {
        let stage = Stage::set(Setting {
            limits: at_once(),
            ..Default::default()
        });
        stage.open(HOME);
        let mut place = 0;
        stage
            .browser
            .cdp
            .answer_with("Runtime.callFunctionOn", move |_| {
                place += 1;
                Ok(json!({"result": {"value": place}}))
            });
        assert_eq!(code(stage.ask(Request::Freeze)), ErrorCode::Timeout);
        assert_eq!(holds(&stage), ["held", "let go"]);
        assert_eq!(stage.view().frozen, None);
    }

    #[test]
    fn frames_of_another_process_are_held_and_let_go_with_the_page() {
        let stage = waiting_shortly_for_frames();
        stage.emit(PAGE, "Target.attachedToTarget", child("other", "frame-1"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 1);
        has_loaded(&stage, "other", "frame-1");
        stage.browser.cdp.hold("Fetch.enable");
        stage.emit(PAGE, "Target.attachedToTarget", child("new", "frame-2"));
        stage.wait_for_calls("Fetch.enable", 3);
        stage
            .browser
            .cdp
            .answer_with("Page.createIsolatedWorld", |call| {
                let is_page = call.session.as_deref() == PAGE;
                Ok(json!({"executionContextId": if is_page { 3 } else { 8 }}))
            });
        let in_order = |calls: &[Call], wanted: &[&str]| -> Vec<(String, String)> {
            let calls = calls.iter().filter(|c| wanted.contains(&c.method.as_str()));
            calls
                .map(|c| (c.session.clone().unwrap(), c.method.clone()))
                .collect()
        };
        let pair = |session: &str, method: &str| (session.to_owned(), method.to_owned());
        let calls = stage.calls_during(|| {
            stage.freeze();
        });
        assert_eq!(
            in_order(&calls, &["Page.waitForDebugger"]),
            [
                pair("page", "Page.waitForDebugger"),
                pair("other", "Page.waitForDebugger")
            ]
        );
        let mut held = functions(&calls);
        held.retain(|(what, _)| *what == "hold");
        assert_eq!(held.len(), 2);
        assert!(held.contains(&("hold", json!(8))));
        let taken = in_order(&calls, &["Page.captureScreenshot"]);
        assert_eq!(taken, [pair("page", "Page.captureScreenshot")]);

        let calls = stage.calls_during(|| {
            stage.ask(Request::Unfreeze).unwrap();
        });
        let ends = ["Runtime.callFunctionOn", "Runtime.runIfWaitingForDebugger"];
        assert_eq!(
            in_order(&calls, &ends),
            [
                pair("page", ends[0]),
                pair("page", ends[1]),
                pair("other", ends[0]),
                pair("other", ends[1])
            ]
        );
    }

    type Happening = (&'static str, &'static str, fn(&Stage));

    fn waiting_shortly_for_frames() -> Stage {
        let frame = Duration::from_millis(60);
        let limits = Limits {
            frame,
            ..Default::default()
        };
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        stage
    }

    fn attach_a_frame(stage: &Stage) {
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 1);
        has_loaded(stage, "inner", "frame-1");
    }

    fn shows_another_document(stage: &Stage, session: &str, frame: &str) {
        let frame = json!({"id": frame, "parentId": "main", "loaderId": "new", "url": HOME});
        let params = json!({"frame": frame});
        stage.emit(Some(session), "Page.frameNavigated", params);
    }

    fn has_reached(stage: &Stage, session: &str, frame: &str, loader: &str, name: &str) {
        let params = json!({"frameId": frame, "loaderId": loader, "name": name});
        stage.emit(Some(session), "Page.lifecycleEvent", params);
    }

    fn is_painted(stage: &Stage, session: &str, frame: &str, loader: &str) {
        has_reached(stage, session, frame, loader, "firstPaint");
    }

    fn has_loaded(stage: &Stage, session: &str, frame: &str) {
        let params = json!({"frameId": frame});
        stage.emit(Some(session), "Page.frameStoppedLoading", params);
    }

    fn picked(stage: &Stage) -> Result<String> {
        let target = Target::Point { x: 50.0, y: 45.0 };
        let mark = MarkRequest::Element(target);
        let frame = stage.view().frozen.map_or(0, |frozen| frozen.id);
        let comment = String::new();
        let added = stage.ask(Request::FeedbackAdd {
            frame,
            mark,
            comment,
        })?;
        let Reply::Annotation(annotation) = added else {
            panic!("{added:?}")
        };
        match annotation.mark {
            Mark::Element(element) => Ok(element.selector),
            Mark::Region(region) => panic!("{region:?}"),
        }
    }

    #[test]
    fn a_frame_of_another_process_that_cannot_be_held_is_only_picked_as_a_whole() {
        for (is_held, expected) in [(true, "#f >>> #save"), (false, "#f")] {
            let stage = Stage::opened();
            show_a_frame_of_another_process(&stage.browser.cdp);
            attach_a_frame(&stage);
            stage
                .browser
                .cdp
                .answer_with("Page.getFrameTree", move |call| {
                    match call.session.as_deref() {
                        PAGE => Ok(json!({"frameTree": {"frame": {"id": "main"}}})),
                        _ if is_held => Ok(json!({"frameTree": {"frame": {"id": "frame-1"}}})),
                        _ => Err(unavailable("not supported")),
                    }
                });
            stage.freeze();
            assert_eq!(picked(&stage).unwrap(), expected);
            stage.ask(Request::Unfreeze).unwrap();
            stage.settle();
            assert_eq!(resumed(&stage), ["inner", "page", "inner"]);
            let target = Target::Point { x: 50.0, y: 45.0 };
            let Ok(Reply::Element(live)) = stage.ask(Request::Inspect { target }) else {
                panic!("nothing is there")
            };
            assert_eq!(live.selector, "#f >>> #save");
        }
    }

    #[test]
    fn a_picture_waits_until_the_frames_of_other_processes_are_held_and_do_not_scroll() {
        let stage = Stage::opened();
        attach_a_frame(&stage);
        let mut places = ["0,500", "0,900", "0,900"].into_iter();
        stage
            .browser
            .cdp
            .answer_with("Runtime.callFunctionOn", move |call| {
                let function = call.params["functionDeclaration"].as_str().unwrap();
                let is_place =
                    function.contains("scrollLeft") && call.session.as_deref() == Some("inner");
                let value = is_place.then(|| places.next().unwrap());
                Ok(json!({"result": {"value": value}}))
            });
        let calls = stage.calls_during(|| {
            stage.freeze();
        });
        let place = |wanted: &dyn Fn(&Call) -> bool| calls.iter().position(wanted).unwrap();
        let first_picture = place(&|call| call.method == "Page.captureScreenshot");
        let is_hold = |call: &Call| functions(std::slice::from_ref(call)) == [("hold", json!(3))];
        let of_inner = |call: &Call| call.session.as_deref() == Some("inner");
        assert!(place(&|call| of_inner(call) && is_hold(call)) < first_picture);
        let pictures = methods(&calls);
        let pictures = pictures.iter().filter(|m| **m == "Page.captureScreenshot");
        assert_eq!(pictures.count(), 2);
    }

    #[test]
    fn a_frame_whose_guards_are_confirmed_during_a_freeze_starts_only_after_it() {
        for is_attached_before in [true, false] {
            let stage = waiting_shortly_for_frames();
            let attach = || stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
            show_a_frame_of_another_process(&stage.browser.cdp);
            stage.browser.cdp.hold("Fetch.enable");
            if is_attached_before {
                attach();
                stage.wait_for_calls("Fetch.enable", 2);
            }
            stage.freeze();
            if !is_attached_before {
                attach();
                stage.wait_for_calls("Fetch.enable", 2);
            }
            stage.browser.cdp.release("Fetch.enable");
            stage.settle();
            assert_eq!(resumed(&stage), [""; 0], "{is_attached_before}");
            assert_eq!(picked(&stage).unwrap(), "#f");
            stage.ask(Request::Unfreeze).unwrap();
            stage.settle();
            assert_eq!(resumed(&stage), ["page", "inner"]);
        }
    }

    #[test]
    fn a_frame_of_another_process_that_does_not_answer_is_waited_for_only_so_long() {
        let stage = Stage::set(Setting {
            limits: Limits {
                frame: Duration::from_millis(50),
                ..Default::default()
            },
            ..Default::default()
        });
        stage.open(HOME);
        show_a_frame_of_another_process(&stage.browser.cdp);
        attach_a_frame(&stage);
        stage.browser.cdp.hold("Page.createIsolatedWorld");
        let freeze = stage.later(Request::Freeze);
        stage.wait_for_calls("Page.createIsolatedWorld", 1);
        stage.browser.cdp.release("Page.createIsolatedWorld");
        stage.browser.cdp.hold("Page.createIsolatedWorld");
        stage.wait_for_calls("Page.createIsolatedWorld", 2);
        wait_for(&freeze).unwrap();
        let before = stage.browser.cdp.calls().len();
        stage.browser.cdp.release("Page.createIsolatedWorld");
        stage.settle();
        assert_eq!(stage.browser.cdp.calls().len(), before);
        assert_eq!(picked(&stage).unwrap(), "#f");
        stage.ask(Request::Unfreeze).unwrap();
        stage.settle();
        assert_eq!(resumed(&stage), ["inner", "page", "inner"]);
    }

    #[test]
    fn a_page_with_a_frame_of_another_process_stays_frozen_longer_than_that() {
        let frame = Duration::from_millis(50);
        let limits = Limits {
            frame,
            ..Default::default()
        };
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        show_a_frame_of_another_process(&stage.browser.cdp);
        attach_a_frame(&stage);
        let frozen = stage.freeze();
        std::thread::sleep(2 * frame);
        assert_eq!(picked(&stage).unwrap(), "#f >>> #save");
        assert_eq!(stage.view().frozen, Some(frozen));
    }

    fn answered(stage: &Stage, session: &str, frame: &str, id: &str) {
        let answer = json!({"requestId": id, "resourceType": "Document", "frameId": frame,
            "responseStatusCode": 200, "request": {"url": "http://localhost:3000/next"}});
        stage.emit(Some(session), "Fetch.requestPaused", answer);
    }

    fn continued(stage: &Stage) -> Vec<(String, Value)> {
        stage.settle();
        let calls = stage.browser.cdp.calls_of("Fetch.continueRequest");
        let calls = calls.into_iter();
        calls
            .map(|call| (call.session.unwrap(), call.params["requestId"].clone()))
            .collect()
    }

    #[test]
    fn a_document_that_arrives_during_a_freeze_waits_for_its_end() {
        let stage = Stage::opened();
        attach_a_frame(&stage);
        stage.emit(PAGE, "Target.attachedToTarget", child("gone", "frame-2"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 2);
        has_loaded(&stage, "gone", "frame-2");
        let of = |session: &str, id: &str| (session.to_owned(), json!(id));
        let mut expected = vec![of("page", "live")];
        answered(&stage, "page", "within", "live");
        assert_eq!(continued(&stage), expected);

        stage.browser.cdp.hold("Page.captureScreenshot");
        let freeze = stage.later(Request::Freeze);
        stage.wait_for_calls("Page.captureScreenshot", 1);
        answered(&stage, "page", "within", "early");
        assert_eq!(continued(&stage), expected);
        for (session, frame) in [("page", "main"), ("inner", "frame-1")] {
            answered(&stage, session, frame, "holds back commands");
            expected.push(of(session, "holds back commands"));
        }
        assert_eq!(continued(&stage), expected);
        stage.browser.cdp.release("Page.captureScreenshot");
        wait_for(&freeze).unwrap();

        answered(&stage, "inner", "frame-1", "late");
        pause(&stage, "page", "sent", "Image", "http://localhost:3000/a");
        expected.push(of("page", "sent"));
        assert_eq!(continued(&stage), expected);
        let calls = stage.calls_during(|| {
            stage.ask(Request::Unfreeze).unwrap();
        });
        expected.extend([of("page", "early"), of("inner", "late")]);
        assert_eq!(continued(&stage), expected);
        let first: Vec<&str> = methods(&calls)[..2].to_vec();
        assert_eq!(first, ["Fetch.continueRequest"; 2], "while the page waits");

        stage.freeze();
        answered(&stage, "gone", "within", "of nobody");
        stage.settle();
        let detached = json!({"sessionId": "gone"});
        stage.emit(PAGE, "Target.detachedFromTarget", detached);
        stage.until(|view| view.frozen.is_none());
        assert_eq!(continued(&stage), expected);
    }

    #[test]
    fn a_frame_that_shows_another_document_all_the_same_ends_the_freeze_with_a_notice() {
        let navigated = |session: &str| {
            let frame = json!({"id": "frame-1", "parentId": "main", "url": "data:text/html,new"});
            (
                session.to_owned(),
                "Page.frameNavigated",
                json!({"frame": frame}),
            )
        };
        let detached = json!({"sessionId": "inner"});
        for (session, method, params) in [
            navigated("page"),
            navigated("inner"),
            ("page".to_owned(), "Target.detachedFromTarget", detached),
        ] {
            let stage = Stage::opened();
            attach_a_frame(&stage);
            stage.emit(Some(&session), method, params.clone());
            stage.settle();
            assert_eq!(stage.notices(), [""; 0]);
            if method == "Target.detachedFromTarget" {
                attach_a_frame(&stage);
                stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 2);
            }
            stage.freeze();
            stage.emit(Some(&session), method, params);
            stage.until(|view| view.frozen.is_none());
            assert_eq!(holds(&stage), ["held", "let go"]);
            let notices = stage.notices();
            assert_eq!(notices.len(), 1);
            assert!(notices[0].contains("フレーム"), "{notices:?}");
            assert_eq!(picked(&stage).unwrap_err().code, ErrorCode::Conflict);
        }
    }

    #[test]
    fn a_document_that_arrives_while_the_picture_is_taken_is_shown_first_and_then_held() {
        let ends: [Happening; 7] = [
            ("inner", "frame-1", |stage| {
                has_loaded(stage, "inner", "frame-1")
            }),
            ("inner", "frame-1", |stage| {
                is_painted(stage, "inner", "frame-1", "new")
            }),
            ("page", "frame-3", |stage| {
                has_loaded(stage, "page", "frame-3")
            }),
            ("page", "frame-3", |stage| {
                is_painted(stage, "page", "frame-3", "new")
            }),
            ("page", "frame-3", |stage| {
                stage.emit(PAGE, "Page.frameDetached", json!({"frameId": "frame-3"}));
            }),
            ("inner", "frame-3", |stage| {
                stage.emit(
                    PAGE,
                    "Target.detachedFromTarget",
                    json!({"sessionId": "inner"}),
                );
            }),
            ("page", "main", |stage| {
                stage.emit(PAGE, "Page.loadEventFired", json!({}))
            }),
        ];
        for (number, (session, frame, ends)) in ends.into_iter().enumerate() {
            let stage = Stage::set(Setting {
                limits: Limits {
                    frame: 2 * SOON,
                    ..Default::default()
                },
                ..Default::default()
            });
            stage.open(HOME);
            attach_a_frame(&stage);
            stage.browser.cdp.hold("Page.captureScreenshot");
            let freeze = stage.later(Request::Freeze);
            stage.wait_for_calls("Page.captureScreenshot", 1);
            shows_another_document(&stage, session, frame);
            has_loaded(&stage, "another", frame);
            is_painted(&stage, session, frame, "old");
            has_reached(&stage, session, frame, "new", "init");
            stage.settle();
            assert_eq!(resumed(&stage), ["inner", "page", "inner"], "{number}");
            assert_eq!(holds(&stage), ["held", "let go"], "{number}");

            ends(&stage);
            stage.wait_for_calls("Page.captureScreenshot", 2);
            assert!(freeze.try_recv().is_err());
            stage.browser.cdp.release("Page.captureScreenshot");
            wait_for(&freeze).unwrap();
            assert!(stage.view().frozen.is_some());
            assert_eq!(stage.notices(), [""; 0]);
            assert_eq!(holds(&stage), ["held", "let go", "held"], "{number}");
        }
    }

    #[test]
    fn a_freeze_waits_until_a_document_that_has_just_arrived_is_shown() {
        let arrivals: [Happening; 3] = [
            ("page", "main", |stage| {
                stage.commit("http://localhost:3000/next")
            }),
            ("page", "frame-3", |stage| {
                shows_another_document(stage, "page", "frame-3")
            }),
            ("new", "frame-2", |stage| {
                stage.emit(PAGE, "Target.attachedToTarget", child("new", "frame-2"));
            }),
        ];
        for (session, frame, arrives) in arrivals {
            let stage = Stage::opened();
            arrives(&stage);
            stage.settle();
            let freeze = stage.later(Request::Freeze);
            stage.settle();
            assert_eq!(holds(&stage), [""; 0], "{frame}");
            assert!(freeze.try_recv().is_err(), "{frame}");
            has_loaded(&stage, session, frame);
            wait_for(&freeze).unwrap();
            assert_eq!(holds(&stage), ["held"], "{frame}");
        }
        let stage = Stage::opened();
        let frame = json!({"id": "main", "loaderId": "back", "url": HOME});
        let restored = json!({"type": "BackForwardCacheRestore", "frame": frame});
        stage.emit(PAGE, "Page.frameNavigated", restored);
        stage.settle();
        let begun = Instant::now();
        stage.freeze();
        assert!(begun.elapsed() < Limits::default().frame);
    }

    #[test]
    fn a_document_that_is_not_shown_is_waited_for_only_so_long() {
        let stage = waiting_shortly_for_frames();
        stage.browser.cdp.hold("Page.captureScreenshot");
        shows_another_document(&stage, "page", "frame-3");
        stage.settle();
        let freeze = stage.later(Request::Freeze);
        stage.wait_for_calls("Page.captureScreenshot", 1);
        shows_another_document(&stage, "page", "frame-3");
        stage.wait_for_calls("Page.captureScreenshot", 2);
        stage.browser.cdp.release("Page.captureScreenshot");
        wait_for(&freeze).unwrap();
        assert_eq!(holds(&stage), ["held", "let go", "held"]);
    }

    #[test]
    fn a_page_that_shows_nothing_yet_is_not_frozen_while_its_style_sheets_would_wait() {
        let limits = Limits {
            frame: Duration::from_millis(20),
            freeze: Duration::from_millis(200),
            ..Default::default()
        };
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        stage.commit("http://localhost:3000/next");
        let error = stage.ask(Request::Freeze).unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(error.message.contains("読み込み"), "{}", error.message);
        assert_eq!(holds(&stage), [""; 0]);
        let loader = loader_of("http://localhost:3000/next");
        is_painted(&stage, "page", "main", &loader);
        stage.freeze();
    }

    #[test]
    fn a_frame_of_another_process_that_shows_nothing_yet_is_picked_as_a_whole() {
        let stage = waiting_shortly_for_frames();
        show_a_frame_of_another_process(&stage.browser.cdp);
        attach_a_frame(&stage);
        shows_another_document(&stage, "inner", "frame-1");
        let calls = stage.calls_during(|| {
            stage.freeze();
            assert_eq!(picked(&stage).unwrap(), "#f");
        });
        assert_eq!(on("inner", &calls), [""; 0]);
        stage.ask(Request::Unfreeze).unwrap();

        has_reached(&stage, "inner", "frame-1", "new", "load");
        stage.settle();
        stage.freeze();
        assert_eq!(picked(&stage).unwrap(), "#f >>> #save");
    }

    #[test]
    fn a_frame_that_never_stops_changing_ends_the_freeze_after_a_bounded_time() {
        let answer = Duration::from_millis(400);
        let limits = Limits {
            answer,
            ..Default::default()
        };
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        stage.browser.cdp.hold("Page.captureScreenshot");
        stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        let freeze = stage.later(Request::Freeze);
        let begun = Instant::now();
        let error = loop {
            shows_another_document(&stage, "page", "frame-3");
            stage.settle();
            has_loaded(&stage, "page", "frame-3");
            stage.settle();
            if let Ok(answered) = freeze.try_recv() {
                break answered.unwrap_err();
            }
            assert!(begun.elapsed() < SOON);
        };
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(begun.elapsed() >= answer);
        stage.wait_for_calls("Page.startScreencast", 2);
        assert_eq!(holds(&stage).last(), Some(&"let go"));
        assert_eq!(stage.view().frozen, None);
    }

    #[test]
    fn a_frame_that_attaches_while_the_picture_is_taken_starts_and_is_in_the_picture() {
        let stage = Stage::opened();
        show_a_frame_of_another_process(&stage.browser.cdp);
        stage.browser.cdp.hold("Page.captureScreenshot");
        let freeze = stage.later(Request::Freeze);
        stage.wait_for_calls("Page.captureScreenshot", 1);
        stage.emit(PAGE, "Target.attachedToTarget", child("inner", "frame-1"));
        stage.wait_for_calls("Runtime.runIfWaitingForDebugger", 2);
        stage.settle();
        assert_eq!(resumed(&stage), ["page", "inner"]);
        has_loaded(&stage, "inner", "frame-1");
        stage.browser.cdp.release("Page.captureScreenshot");
        wait_for(&freeze).unwrap();
        assert_eq!(picked(&stage).unwrap(), "#f >>> #save");
        let stopped = stage.browser.cdp.calls_of("Page.waitForDebugger");
        let stopped: Vec<_> = stopped.iter().map(|call| call.session.as_deref()).collect();
        assert_eq!(stopped, [PAGE, PAGE, Some("inner")]);
    }

    #[test]
    fn a_page_whose_scripts_cannot_be_stopped_is_not_frozen() {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        let refusal = || Err(unavailable("not supported"));
        stage
            .browser
            .cdp
            .answer_once("Page.waitForDebugger", refusal());
        let error = stage.ask(Request::Freeze).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains("not supported"), "{}", error.message);
        stage.settle();
        assert_eq!(stage.view().frozen, None);
        assert_eq!(holds(&stage), ["held", "let go"]);
        stage.wait_for_calls("Page.startScreencast", 2);

        stage
            .browser
            .cdp
            .answer_once("Page.waitForDebugger", refusal());
        stage.browser.cdp.hold("Page.waitForDebugger");
        stage.freeze();
        stage.browser.cdp.release("Page.waitForDebugger");
        stage.until(|view| view.frozen.is_none());
        let notices = stage.notices();
        assert!(
            matches!(&notices[..], [one] if one.contains("固定できません")),
            "{notices:?}"
        );
        stage.freeze();
        assert_eq!(picked(&stage).unwrap(), "#save");
    }

    #[test]
    fn a_frame_of_another_process_whose_scripts_cannot_be_stopped_is_picked_as_a_whole() {
        for is_late in [false, true] {
            let stage = Stage::opened();
            show_a_frame_of_another_process(&stage.browser.cdp);
            attach_a_frame(&stage);
            stage
                .browser
                .cdp
                .answer_with("Page.waitForDebugger", |call| {
                    match call.session.as_deref() {
                        PAGE => Ok(json!({})),
                        _ => Err(unavailable("not supported")),
                    }
                });
            if is_late {
                stage.browser.cdp.hold("Page.waitForDebugger");
            }
            stage.freeze();
            stage.browser.cdp.release("Page.waitForDebugger");
            stage.settle();
            assert_eq!(picked(&stage).unwrap(), "#f", "{is_late}");
            assert_eq!(stage.notices(), [""; 0]);
        }
    }

    #[test]
    fn a_look_waits_until_the_picture_is_taken_and_a_freeze_until_the_look_has_ended() {
        let stage = Stage::opened();
        let inspect = || Request::Inspect {
            target: selector("#save"),
        };
        stage.browser.cdp.hold("DOM.getOuterHTML");
        let looked = stage.later(inspect());
        stage.wait_for_calls("DOM.getOuterHTML", 1);
        let freeze = stage.later(Request::Freeze);
        stage.settle();
        assert_eq!(holds(&stage), [""; 0]);
        stage.browser.cdp.hold("Page.captureScreenshot");
        stage.browser.cdp.release("DOM.getOuterHTML");
        wait_for(&looked).unwrap();
        stage.wait_for_calls("Page.captureScreenshot", 1);

        let looked = stage.later(inspect());
        stage.settle();
        assert_eq!(stage.browser.cdp.calls_of("DOM.querySelector").len(), 1);
        stage.browser.cdp.release("Page.captureScreenshot");
        wait_for(&freeze).unwrap();
        wait_for(&looked).unwrap();
        assert_eq!(stage.browser.cdp.calls_of("DOM.querySelector").len(), 2);
    }

    #[test]
    fn the_last_widget_detaching_ends_a_freeze() {
        let stage = Stage::opened();
        stage.ask_from_shell(Request::Status).unwrap();
        let first = stage.host.attach(Outbox::new());
        let second = stage.host.attach(Outbox::new());
        stage.freeze();
        stage.host.detach(first);
        stage.settle();
        assert!(stage.view().frozen.is_some());
        stage.host.detach(second);
        stage.until(|view| view.frozen.is_none());
        assert_eq!(holds(&stage), ["held", "let go"]);
        assert!(stage.browser.cdp.calls_of("Page.startScreencast").len() == 1);
    }

    #[test]
    fn a_page_that_answers_nothing_takes_a_bounded_number_of_requests() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Input.insertText");
        let live = stage.view().live;
        let insert = || Request::Input {
            live,
            event: InputEvent::Insert { text: "x".into() },
        };
        let waiting: Vec<_> = (0..MAX_JOBS).map(|_| stage.later(insert())).collect();
        assert_eq!(code(stage.ask(insert())), ErrorCode::Unavailable);
        stage.browser.cdp.release("Input.insertText");
        assert!(waiting.iter().all(|answered| wait_for(answered).is_ok()));
    }

    fn resize(viewport: Viewport) -> Request {
        Request::SetViewport { viewport }
    }

    #[test]
    fn every_path_that_waits_for_the_page_shares_one_limit() {
        let stage = Stage::opened();
        let resizes = "Emulation.setDeviceMetricsOverride";
        stage.browser.cdp.hold(resizes);
        let before = stage.browser.cdp.calls_of(resizes).len();
        let waiting: Vec<_> = (0..MAX_JOBS + 44)
            .map(|_| stage.later(resize(Viewport::MOBILE)))
            .collect();
        stage.settle();
        let sent = stage.browser.cdp.calls_of(resizes).len() - before;
        assert_eq!(sent, MAX_JOBS);
        let refused = &waiting[MAX_JOBS..];
        assert!(
            refused
                .iter()
                .all(|answered| wait_for(answered).unwrap_err().code == ErrorCode::Unavailable)
        );
        let view = stage.view();
        let calls = stage.calls_during(|| {
            for request in [
                open(HOME),
                Request::History {
                    step: HistoryStep::Back,
                },
                resize(Viewport::TABLET),
                Request::Resize {
                    width: None,
                    height: Some(600),
                },
                evaluate("x"),
                click(selector("#a"), 1),
                typed("A", "#a", true),
                stage.input(InputEvent::Insert { text: "x".into() }),
                Request::Inspect {
                    target: selector("#a"),
                },
                Request::Screenshot { full_page: false },
                Request::Screenshot { full_page: true },
                Request::Freeze,
            ] {
                let reply = stage.ask(request.clone());
                assert_eq!(code(reply), ErrorCode::Unavailable, "{request:?}");
            }
        });
        assert_eq!(calls, []);
        let after_an_input_that_was_given_up = SessionView {
            revision: view.revision + 1,
            live: view.live + 1,
            target: view.target + 1,
            ..view
        };
        assert_eq!(stage.view(), after_an_input_that_was_given_up);
        stage.browser.cdp.release(resizes);
        assert!(
            waiting[..MAX_JOBS]
                .iter()
                .all(|answered| wait_for(answered).is_ok())
        );
        stage.ask(evaluate("x")).unwrap();
    }

    #[test]
    fn an_open_that_is_refused_sends_nothing_not_even_its_size() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Input.insertText");
        let live = stage.view().live;
        let insert = || Request::Input {
            live,
            event: InputEvent::Insert { text: "x".into() },
        };
        let waiting: Vec<_> = (1..MAX_JOBS).map(|_| stage.later(insert())).collect();
        stage.wait_for_calls("Input.insertText", waiting.len());
        let before = stage.view();
        let url = "http://localhost:3000/next";
        let calls = stage.calls_during(|| {
            let open = Request::Open {
                url: url.into(),
                viewport: Some(Viewport::TABLET),
            };
            assert_eq!(code(stage.ask(open)), ErrorCode::Unavailable);
        });
        assert_eq!(calls, []);
        assert_eq!(stage.view(), before);
        let calls = stage.calls_during(|| {
            stage.ask(open(url)).unwrap();
        });
        assert_eq!(methods(&calls), ["Page.navigate"]);
        stage.browser.cdp.release("Input.insertText");
        assert!(waiting.iter().all(|answered| wait_for(answered).is_ok()));
    }

    #[test]
    fn freezing_again_and_again_a_page_that_does_not_answer_ends_at_the_limit() {
        let stage = Stage::opened();
        let holding = "Page.getFrameTree";
        stage.browser.cdp.hold(holding);
        for _ in 0..MAX_JOBS {
            let freeze = stage.later(Request::Freeze);
            stage.ask(Request::Unfreeze).unwrap();
            assert_eq!(wait_for(&freeze).unwrap_err().code, ErrorCode::Conflict);
        }
        assert_eq!(holds(&stage).last(), Some(&"let go"));
        let calls = stage.calls_during(|| {
            assert_eq!(code(stage.ask(Request::Freeze)), ErrorCode::Unavailable);
        });
        assert_eq!(calls, []);
        stage.browser.cdp.release(holding);
        let logged = stage.view().console_seq;
        stage.emit(
            PAGE,
            "Runtime.consoleAPICalled",
            json!({"type": "log", "args": []}),
        );
        stage.until(|view| view.console_seq > logged);
        stage.freeze();
    }

    #[test]
    fn a_page_that_answers_nothing_is_still_left_when_it_moves_to_a_blob() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Input.insertText");
        let live = stage.view().live;
        let insert = || Request::Input {
            live,
            event: InputEvent::Insert { text: "x".into() },
        };
        let _waiting: Vec<_> = (0..MAX_JOBS).map(|_| stage.later(insert())).collect();
        stage.wait_for_calls("Input.insertText", MAX_JOBS);
        stage.commit(BLOB);
        let navigations = stage.wait_for_calls("Page.navigate", 2);
        assert_eq!(navigations[1].params["url"], BLANK);
    }

    fn mark_at(frame: u64, x: f64, y: f64) -> Request {
        Request::FeedbackAdd {
            frame,
            mark: MarkRequest::Element(Target::Point { x, y }),
            comment: "広げる".into(),
        }
    }

    fn scrolled_by(stage: &Stage, y: f64) {
        stage.browser.cdp.answer(
            "Page.getLayoutMetrics",
            Ok(json!({"cssVisualViewport": {"scale": 1.0, "pageX": 5.0, "pageY": y}})),
        );
    }

    #[test]
    fn a_mark_uses_what_was_measured_at_the_freeze_and_measures_nothing_again() {
        let stage = Stage::opened();
        for y in [1200.25, 40.0] {
            scrolled_by(&stage, y);
            let frame = stage.freeze().id;
            stage.browser.cdp.hold("Page.getLayoutMetrics");
            let calls = stage.calls_during(|| {
                for _ in 0..3 {
                    stage.ask(mark_at(frame, 10.4, 20.5)).unwrap();
                }
                let target = Target::Point { x: 10.4, y: 20.5 };
                stage.ask(Request::Inspect { target }).unwrap();
            });
            assert!(!methods(&calls).contains(&"Page.getLayoutMetrics"));
            let mut places = calls;
            places.retain(|call| call.method == "DOM.getNodeForLocation");
            assert_eq!(places.len(), 4);
            let y = (20.5_f64 + y).round() as i64;
            assert!(places.iter().all(|c| c.params == json!({"x": 15, "y": y})));
            stage.browser.cdp.release("Page.getLayoutMetrics");
            stage.ask(Request::Unfreeze).unwrap();
        }
        assert_eq!(stage.feedback().annotations.len(), 6);
        let target = Target::Point { x: 1.0, y: 1.0 };
        let calls = stage.calls_during(|| {
            stage.ask(Request::Inspect { target }).unwrap();
        });
        assert!(methods(&calls).contains(&"Page.getLayoutMetrics"));
    }

    #[test]
    fn a_slow_look_at_a_frozen_page_holds_up_no_one_and_still_gives_its_mark() {
        for slow in [
            "DOM.getNodeForLocation",
            "Runtime.callFunctionOn",
            "DOM.getOuterHTML",
        ] {
            let stage = Stage::opened();
            let frame = stage.freeze().id;
            stage.browser.cdp.hold(slow);
            let marked = stage.later(mark_at(frame, 20.0, 30.0));
            stage.wait_for_calls(slow, 1);
            stage.emit(PAGE, "Page.screencastFrame", self::frame(1, 1.0));
            stage.wait_for_calls("Page.screencastFrameAck", 1);
            stage.settle();
            assert!(marked.try_recv().is_err(), "{slow}");
            assert_eq!(stage.feedback().annotations, []);
            stage.browser.cdp.release(slow);
            let marked = wait_for(&marked).unwrap().reply;
            assert!(matches!(marked, Reply::Annotation(_)), "{slow}");
            assert_eq!(stage.feedback().annotations.len(), 1);
        }
    }

    #[test]
    fn a_look_that_is_not_answered_in_time_marks_nothing_and_the_next_one_does() {
        let stage = Stage::set(Setting {
            limits: at_once(),
            ..Default::default()
        });
        stage.open(HOME);
        let frame = stage.freeze().id;
        stage.browser.cdp.hold("DOM.getNodeForLocation");
        let first = stage.later(mark_at(frame, 1.0, 1.0));
        assert_eq!(wait_for(&first).unwrap_err().code, ErrorCode::Timeout);
        assert_eq!(stage.feedback().annotations, []);
        stage.browser.cdp.release("DOM.getNodeForLocation");
        stage.ask(mark_at(frame, 2.0, 2.0)).unwrap();
        assert_eq!(stage.feedback().annotations.len(), 1);
    }

    #[test]
    fn a_look_that_outlives_its_picture_marks_nothing() {
        let ends: [fn(&Stage); 3] = [
            |stage| drop(stage.ask(Request::Unfreeze)),
            |stage| stage.commit("http://localhost:3000/late"),
            |stage| {
                stage.ask(Request::Unfreeze).unwrap();
                stage.freeze();
            },
        ];
        for ends in ends {
            let stage = Stage::opened();
            let frame = stage.freeze().id;
            stage.browser.cdp.hold("DOM.getNodeForLocation");
            let begun = stage.later(mark_at(frame, 1.0, 1.0));
            let waiting = stage.later(mark_at(frame, 2.0, 2.0));
            stage.wait_for_calls("DOM.getNodeForLocation", 1);
            ends(&stage);
            for refused in [begun, waiting] {
                assert_eq!(wait_for(&refused).unwrap_err().code, ErrorCode::Conflict);
            }
            stage.browser.cdp.release("DOM.getNodeForLocation");
            stage.settle();
            assert_eq!(stage.feedback().annotations, []);
            assert!(stage.browser.cdp.calls_of("DOM.describeNode").is_empty());
        }
    }

    #[test]
    fn looks_and_clicks_use_the_nodes_of_the_page_one_after_the_other() {
        let stage = Stage::opened();
        let target = || selector("#save");
        let inspect = || Request::Inspect { target: target() };
        let steps = |calls: &[Call]| -> Vec<String> {
            let known = [
                "DOM.getDocument",
                "DOM.getOuterHTML",
                "DOM.getBoxModel",
                "DOM.getContentQuads",
            ];
            let mut names = methods(calls);
            names.retain(|name| known.contains(name));
            names.into_iter().map(str::to_owned).collect()
        };
        let look = ["DOM.getDocument", "DOM.getBoxModel", "DOM.getOuterHTML"];
        let clicked = ["DOM.getDocument", "DOM.getContentQuads"];

        stage.browser.cdp.hold("DOM.getOuterHTML");
        let calls = stage.calls_during(|| {
            let answers = [inspect(), inspect(), click(target(), 1)].map(|r| stage.later(r));
            stage.wait_for_calls("DOM.getOuterHTML", 1);
            stage.settle();
            assert_eq!(stage.browser.cdp.calls_of("DOM.getDocument").len(), 1);
            stage.browser.cdp.release("DOM.getOuterHTML");
            for answer in answers {
                wait_for(&answer).unwrap();
            }
        });
        let mut order = steps(&calls);
        assert_eq!(order.drain(..3).as_slice(), look);
        assert!(
            order == [&look[..], &clicked[..]].concat()
                || order == [&clicked[..], &look[..]].concat(),
            "{order:?}"
        );

        stage.browser.cdp.hold("DOM.scrollIntoViewIfNeeded");
        let calls = stage.calls_during(|| {
            let answers = [click(target(), 1), inspect()].map(|r| stage.later(r));
            stage.wait_for_calls("DOM.scrollIntoViewIfNeeded", 2);
            stage.settle();
            stage.browser.cdp.release("DOM.scrollIntoViewIfNeeded");
            for answer in answers {
                wait_for(&answer).unwrap();
            }
        });
        assert_eq!(steps(&calls), [&clicked[..], &look[..]].concat());
    }

    #[test]
    fn marks_that_are_looked_up_together_stay_within_the_limit_of_annotations() {
        let stage = Stage::opened();
        let frame = stage.freeze().id;
        stage.browser.cdp.hold("DOM.getNodeForLocation");
        let marked: Vec<_> = (0..MAX_ANNOTATIONS + 2)
            .map(|_| stage.later(mark_at(frame, 1.0, 1.0)))
            .collect();
        stage.wait_for_calls("DOM.getNodeForLocation", 1);
        stage.settle();
        stage.browser.cdp.release("DOM.getNodeForLocation");
        let mut codes: Vec<_> = marked
            .iter()
            .map(|answered| wait_for(answered).err().map(|error| error.code))
            .collect();
        assert_eq!(
            codes.split_off(MAX_ANNOTATIONS),
            [Some(ErrorCode::TooLarge), Some(ErrorCode::TooLarge)]
        );
        assert!(codes.iter().all(Option::is_none));
        assert_eq!(stage.feedback().annotations.len(), MAX_ANNOTATIONS);
    }

    fn typed(text: &str, field: &str, submit: bool) -> Request {
        Request::Type {
            clear: false,
            text: text.into(),
            target: Some(selector(field)),
            submit,
        }
    }

    fn with_two_fields(limits: Limits) -> Stage {
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        stage.browser.cdp.answer_with("DOM.querySelector", |call| {
            Ok(json!({"nodeId": if call.params["selector"] == "#a" { 11 } else { 22 }}))
        });
        stage
    }

    fn acts(calls: &[Call]) -> Vec<String> {
        calls
            .iter()
            .filter_map(|call| match call.method.as_str() {
                "DOM.focus" => Some(format!("focus {}", call.params["nodeId"])),
                "Input.insertText" => Some(format!("insert {}", call.params["text"])),
                "Input.dispatchKeyEvent" => Some(format!("key {}", call.params["key"])),
                "Input.dispatchMouseEvent" => Some(format!("mouse {}", call.params["type"])),
                "Runtime.evaluate" => Some("evaluate".to_owned()),
                _ => None,
            })
            .collect()
    }

    fn at_once() -> Limits {
        Limits {
            answer: Duration::from_millis(100),
            ..Default::default()
        }
    }

    #[test]
    fn two_clients_that_type_at_once_each_reach_their_own_field() {
        let stage = with_two_fields(Limits::default());
        stage.browser.cdp.hold("DOM.focus");
        let calls = stage.calls_during(|| {
            let first = stage.later(typed("A", "#a", true));
            stage.wait_for_calls("DOM.focus", 1);
            let second = stage.host.submit(typed("B", "#b", false), Origin::Cli);
            stage.settle();
            stage.browser.cdp.release("DOM.focus");
            wait_for(&first).unwrap();
            wait_for(&second).unwrap();
        });
        assert_eq!(
            acts(&calls),
            [
                "focus 11",
                "insert \"A\"",
                "key \"Enter\"",
                "key \"Enter\"",
                "focus 22",
                "insert \"B\""
            ]
        );
    }

    #[test]
    fn what_may_move_the_focus_waits_in_order_until_the_typing_has_ended() {
        let stage = with_two_fields(Limits::default());
        stage.browser.cdp.hold("Input.insertText");
        let press = InputEvent::Press {
            x: 1.0,
            y: 1.0,
            button: Button::Left,
            count: 1,
            held: Vec::new(),
            mods: Mods::default(),
        };
        let calls = stage.calls_during(|| {
            let mut answers = vec![stage.later(typed("A", "#a", true))];
            stage.wait_for_calls("Input.insertText", 1);
            answers.push(stage.later(stage.input(press)));
            answers.push(stage.later(evaluate("other.focus()")));
            answers.push(stage.later(click(Target::Point { x: 1.0, y: 1.0 }, 1)));
            stage.settle();
            assert_eq!(
                acts(&stage.browser.cdp.calls()),
                ["focus 11", "insert \"A\""]
            );
            stage.browser.cdp.release("Input.insertText");
            for answer in answers {
                wait_for(&answer).unwrap();
            }
        });
        assert_eq!(
            acts(&calls)[2..],
            [
                "key \"Enter\"",
                "key \"Enter\"",
                "mouse \"mousePressed\"",
                "evaluate",
                "mouse \"mouseMoved\"",
                "mouse \"mousePressed\"",
                "mouse \"mouseReleased\""
            ]
        );
    }

    #[test]
    fn typing_waits_for_an_earlier_click() {
        let stage = with_two_fields(Limits::default());
        stage.browser.cdp.hold("DOM.scrollIntoViewIfNeeded");
        let calls = stage.calls_during(|| {
            let clicked = stage.later(click(selector("#b"), 1));
            stage.wait_for_calls("DOM.scrollIntoViewIfNeeded", 1);
            let typed = stage.later(typed("A", "#a", false));
            stage.settle();
            stage.browser.cdp.release("DOM.scrollIntoViewIfNeeded");
            wait_for(&clicked).unwrap();
            wait_for(&typed).unwrap();
        });
        assert_eq!(
            acts(&calls),
            [
                "mouse \"mouseMoved\"",
                "mouse \"mousePressed\"",
                "mouse \"mouseReleased\"",
                "focus 11",
                "insert \"A\""
            ]
        );
    }

    #[test]
    fn what_waits_too_long_for_a_typing_is_refused_and_never_sent() {
        let stage = with_two_fields(at_once());
        stage.browser.cdp.hold("DOM.focus");
        let calls = stage.calls_during(|| {
            let typing = stage.later(typed("A", "#a", true));
            assert_eq!(code(stage.ask(evaluate("x"))), ErrorCode::Conflict);
            assert_eq!(
                wait_for(&typing).unwrap_err().code,
                ErrorCode::OutcomeUnknown
            );
            stage.browser.cdp.release("DOM.focus");
        });
        assert_eq!(acts(&calls), ["focus 11"]);
        stage.ask(typed("B", "#b", false)).unwrap();
        stage.ask(evaluate("x")).unwrap();
    }

    #[test]
    fn typing_goes_on_once_an_earlier_evaluation_has_run_out_of_time() {
        let stage = with_two_fields(at_once());
        stage.browser.cdp.hold("Runtime.evaluate");
        let evaluation = stage.later(evaluate("new Promise(() => {})"));
        stage.wait_for_calls("Runtime.evaluate", 1);
        assert_eq!(
            wait_for(&evaluation).unwrap_err().code,
            ErrorCode::OutcomeUnknown
        );
        assert_eq!(stage.ask(typed("A", "#a", false)), Ok(Reply::Done));
    }

    #[test]
    fn a_text_that_is_not_inserted_is_not_submitted() {
        let stage = with_two_fields(at_once());
        stage
            .browser
            .cdp
            .answer_once("Input.insertText", Err(unavailable("no focused frame")));
        let calls = stage.calls_during(|| {
            let refused = stage.ask(typed("A", "#a", true)).unwrap_err();
            assert_eq!(refused.code, ErrorCode::Unavailable);
            assert!(refused.message.contains("Enter は送っていません"));
            stage.browser.cdp.hold("Input.insertText");
            assert_eq!(
                code(stage.ask(typed("B", "#b", true))),
                ErrorCode::OutcomeUnknown
            );
            stage.browser.cdp.release("Input.insertText");
        });
        assert_eq!(
            acts(&calls),
            ["focus 11", "insert \"A\"", "focus 22", "insert \"B\""]
        );
    }

    #[test]
    fn a_page_that_moves_gets_nothing_meant_for_the_one_before() {
        let moves: [fn(&Stage); 3] = [
            |stage| stage.commit("http://localhost:3000/next"),
            |stage| drop(stage.later(open("http://localhost:3000/next"))),
            |stage| {
                let step = HistoryStep::Reload;
                drop(stage.later(Request::History { step }));
            },
        ];
        for moves in moves {
            for (held, expected, sent) in [
                ("DOM.focus", ErrorCode::Conflict, &["focus 11"][..]),
                (
                    "Input.insertText",
                    ErrorCode::OutcomeUnknown,
                    &["focus 11", "insert \"A\""][..],
                ),
            ] {
                let stage = with_two_fields(Limits::default());
                stage.browser.cdp.hold(held);
                let calls = stage.calls_during(|| {
                    let typing = stage.later(typed("A", "#a", true));
                    stage.wait_for_calls(held, 1);
                    let waiting = stage.later(evaluate("x"));
                    stage.settle();
                    moves(&stage);
                    assert_eq!(wait_for(&typing).unwrap_err().code, expected);
                    assert_eq!(wait_for(&waiting).unwrap_err().code, ErrorCode::Conflict);
                    stage.browser.cdp.release(held);
                });
                assert_eq!(acts(&calls), sent);
                stage.ask(evaluate("x")).unwrap();
            }
        }
    }

    #[test]
    fn a_submission_that_moves_the_page_has_succeeded() {
        let stage = with_two_fields(Limits::default());
        stage.browser.cdp.hold("Input.dispatchKeyEvent");
        let typing = stage.later(typed("A", "#a", true));
        stage.wait_for_calls("Input.dispatchKeyEvent", 2);
        stage.commit("http://localhost:3000/next");
        stage.settle();
        assert_eq!(stage.ask(evaluate("x")), Ok(Reply::Value(Value::Null)));
        stage.browser.cdp.release("Input.dispatchKeyEvent");
        assert_eq!(wait_for(&typing).unwrap().reply, Reply::Done);
    }

    #[test]
    fn a_freeze_comes_after_what_still_waits_for_a_typing() {
        let stage = with_two_fields(Limits::default());
        stage.browser.cdp.hold("DOM.focus");
        let typing = stage.later(typed("A", "#a", false));
        stage.wait_for_calls("DOM.focus", 1);
        let evaluation = stage.later(evaluate("x"));
        let freeze = stage.later(Request::Freeze);
        stage.settle();
        assert_eq!(holds(&stage), [""; 0]);
        stage.browser.cdp.release("DOM.focus");
        for answer in [typing, evaluation, freeze] {
            wait_for(&answer).unwrap();
        }
        let calls = stage.browser.cdp.calls();
        let at = |method: &str| calls.iter().position(|call| call.method == method);
        assert!(at("Input.insertText") < at("Runtime.evaluate"));
        assert!(at("Runtime.evaluate") < at("Page.waitForDebugger"));
    }

    #[test]
    fn no_secret_of_an_address_is_shown_in_a_title_or_after_a_long_user_info() {
        let stage = Stage::opened();
        for (url, title, shown_url, shown_title) in [
            (
                "http://localhost:3000/?token=dummy".to_owned(),
                "localhost:3000/?token=dummy",
                "http://localhost:3000/?token=[非表示]",
                "localhost:3000/?token=[非表示]",
            ),
            (
                format!("https://dummy:{}@h.test/a", "x".repeat(5 * 2_048)),
                "Sign in: HTTPS://dummy:dummy@h.test/a now",
                "https://h.test/a",
                "Sign in: HTTPS://h.test/a now",
            ),
        ] {
            stage.browser.cdp.answer(
                "Page.getNavigationHistory",
                Ok(json!({"currentIndex": 0, "entries": [{"id": 1, "url": url, "title": title}]})),
            );
            stage.commit(&url);
            stage.emit(PAGE, "Page.loadEventFired", json!({}));
            let view = stage.until(|view| view.load == Load::Loaded && view.url == shown_url);
            assert_eq!(view.title, shown_title);
            let frozen = stage.freeze();
            assert_eq!(
                (frozen.url.as_str(), frozen.title.as_str()),
                (shown_url, shown_title)
            );
            stage.ask(Request::Unfreeze).unwrap();
        }
    }
}
