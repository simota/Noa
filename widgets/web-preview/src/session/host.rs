use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::board::{Board, Count, Restart};
use super::devtools::{Recorder, shown_text, shown_url};
use super::film::{Film, PlacedNote, Shown, Sight, already_recording, no_recording};
use super::inspect::Place;
use super::page::{
    Abandoned, Answers, Finding, Limits, Page, Purpose, Unprepared, held_for_annotating,
    held_with_a_relative, plain, reply,
};
use super::replay::Course;
use super::steps::{Hands, Heard, How, Place as PlaceOfAStep, StepBook};
use super::trial::{Choosing, Offer, Task};
use super::{Answer, Config, Origin, Session};
use crate::browser::{BrowserProcess, Cdp, CdpSignal, Launched, Launcher, is_blank};
use crate::error::{Error, ErrorCode, Result};
use crate::feedback::annotate::{self, Overlay};
use crate::feedback::prompt::{self, Control};
use crate::frame::Rgba;
use crate::limits::{
    MAX_ANNOTATIONS, MAX_COMMENT_CHARS, MAX_FRAME_SIDE, MAX_NOTE_CHARS, MAX_NOTES, MAX_RAISED,
    MAX_SHOTS, MAX_STILLS, STOP_GRACE,
};
use crate::model::{
    Acted, Annotation, Appearance, Connection, CssRect, ElementInfo, Feedback, FileChooser,
    FrameMeta, FrozenFrame, ImageFormat, Level, Load, Mark, Moment, Note, Observed, Phase,
    PromptDraft, Recording, SessionView, TabView, Target, Viewport,
};
use crate::outbox::Outbox;
use crate::proposal::{Choice, Proposal, Trial};
use crate::review::{
    self, Progress, Review, Seen, Speaker, Step, checked_words, no_annotation, no_proposal,
};
use crate::rules::Replay;
use crate::steps::Deed;
use crate::wire::{HistoryStep, MarkRequest, Raised, Reply, Request, replaced_by_another_open};
use crate::{frame, paths, policy, recordings};

const QUEUE: usize = 64;
const SIGNALS_AT_ONCE: usize = 64;
const MESSAGES_TAKE_AT_MOST: Duration = Duration::from_millis(100);
const WAIT_IN_USE: Duration = Duration::from_millis(4);
const WAIT_AT_REST: Duration = Duration::from_millis(30);
const IN_USE_AFTER_A_MESSAGE: Duration = Duration::from_secs(2);
const TIME_FOR_AN_EXIT_REPORT: Duration = Duration::from_millis(500);
const EXIT_LOOK_INTERVAL: Duration = Duration::from_millis(20);
const MOST_BOX_LOOKS: usize = 64;
const A_BOX_RETURNS_AFTER: Duration = Duration::from_millis(100);
const TIME_FOR_THE_LAST_LOOK: Duration = Duration::from_millis(500);
const CONTROL: &str = "web-preview-control";
const PNG: &str = "png";
const SHOTS: &str = "shots";
const LAST_ID: &str = "last-id";
const STUCK: &str = "前のページが応答せず移動できないため、ブラウザを再起動して開き直しました";
pub(super) const MOST_ADDRESSES_OF_A_TARGET: usize = 256;

enum Message {
    Request {
        request: Request,
        origin: Origin,
        answer: Answers,
    },
    Attach {
        watcher: u64,
        outbox: Arc<Outbox>,
    },
    BeginATurn,
    Detach {
        watcher: u64,
    },
    Launched(Result<Box<Live>>),
    Retired(Result<()>),
    LeaveTheTab {
        answer: Answers,
    },
    Dropped,
}

struct Live {
    page: Page,
    process: Box<dyn BrowserProcess>,
    product: String,
}

enum Errand {
    Launch {
        browser: Option<PathBuf>,
        viewport: Viewport,
        connection: Connection,
        appearance: Appearance,
    },
    Retire {
        cdp: Box<dyn Cdp>,
        process: Box<dyn BrowserProcess>,
    },
}

struct Keeper {
    launcher: Box<dyn Launcher>,
    limits: Limits,
    host: SyncSender<Message>,
}

impl Keeper {
    fn run(mut self, errands: Receiver<Errand>) {
        for errand in errands {
            let message = match errand {
                Errand::Launch {
                    browser,
                    viewport,
                    connection,
                    appearance,
                } => Message::Launched(self.launch(browser, viewport, connection, appearance)),
                Errand::Retire { cdp, process } => Message::Retired(retire(cdp, process)),
            };
            if self.host.send(message).is_err() {
                return;
            }
        }
    }

    fn launch(
        &mut self,
        browser: Option<PathBuf>,
        viewport: Viewport,
        connection: Connection,
        appearance: Appearance,
    ) -> Result<Box<Live>> {
        let Launched {
            cdp,
            process,
            product,
        } = self.launcher.launch(browser.as_deref())?;
        match Page::attach(cdp, viewport, connection, appearance, self.limits) {
            Ok(page) => Ok(Box::new(Live {
                page,
                process,
                product,
            })),
            Err(Unprepared { cdp, error }) => {
                let stopped = retire(cdp, process);
                Err(match stopped {
                    Ok(()) => error,
                    Err(left) => Error::new(
                        error.code,
                        format!("{error}（ブラウザを停止できませんでした: {left}）"),
                    ),
                })
            }
        }
    }
}

fn retire(mut cdp: Box<dyn Cdp>, mut process: Box<dyn BrowserProcess>) -> Result<()> {
    if cdp
        .send(None, "Browser.close", serde_json::json!({}))
        .is_ok()
    {
        let until = Instant::now() + STOP_GRACE;
        while process.exited().is_none() && Instant::now() < until {
            thread::sleep(EXIT_LOOK_INTERVAL);
        }
    }
    drop(cdp);
    process.stop()
}

struct PromptOrder {
    feedback: Feedback,
    control: Control,
    shots: Vec<(FrozenFrame, PathBuf)>,
    answer: Answers,
}

fn write_prompts(orders: Receiver<PromptOrder>) {
    for PromptOrder {
        feedback,
        control,
        shots,
        answer,
    } in orders
    {
        let draft = write_prompt(
            &feedback,
            &shots,
            |feedback, shots| prompt::compose(feedback, shots, &control),
            annotated,
        );
        reply(answer, draft.map(|draft| plain(Reply::Prompt(draft))));
    }
}

fn write_prompt(
    feedback: &Feedback,
    shots: &[(FrozenFrame, PathBuf)],
    compose: impl FnOnce(&Feedback, &[(u64, PathBuf)]) -> Result<PromptDraft>,
    annotated: impl Fn(&FrozenFrame, &[Annotation]) -> Result<Vec<u8>>,
) -> Result<PromptDraft> {
    let named: Vec<(u64, PathBuf)> = shots
        .iter()
        .map(|(frame, path)| (frame.id, path.clone()))
        .collect();
    let draft = compose(feedback, &named)?;
    for (frame, path) in shots {
        let marks: Vec<Annotation> = feedback
            .annotations
            .iter()
            .filter(|annotation| annotation.frame == frame.id)
            .cloned()
            .collect();
        paths::write_private(path, &annotated(frame, &marks)?)?;
    }
    Ok(draft)
}

fn annotated(shown: &FrozenFrame, annotations: &[Annotation]) -> Result<Vec<u8>> {
    let bytes = std::fs::read(&shown.path).map_err(|error| {
        Error::new(
            ErrorCode::Storage,
            format!("画像を読めません: {}: {error}", shown.path.display()),
        )
    })?;
    let mut image = frame::decode(ImageFormat::Png, &bytes)?;
    draw_marks(&mut image, shown, annotations);
    frame::encode_png(&image)
}

fn draw_marks(image: &mut Rgba, shown: &FrozenFrame, annotations: &[Annotation]) {
    let overlay = Overlay {
        annotations,
        hover: None,
        drag: None,
    };
    annotate::draw(image, shown.css_width, &overlay);
}

fn recorded_id(record: &Path) -> Result<Option<u64>> {
    let refused = |reason: String| {
        Error::new(
            ErrorCode::Storage,
            format!("最後の ID を読めません: {}: {reason}", record.display()),
        )
    };
    match std::fs::read(record) {
        Ok(bytes) => std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .map(Some)
            .ok_or_else(|| refused("数字ではありません".into())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(refused(error.to_string())),
    }
}

#[derive(Clone)]
pub(super) struct Shots {
    directory: PathBuf,
    record: PathBuf,
    last_id: Arc<Mutex<u64>>,
}

impl Shots {
    pub(super) fn open(state: &Path, now: u64) -> Result<Self> {
        let directory = state.join(SHOTS);
        paths::private_dir(&directory)?;
        let record = state.join(LAST_ID);
        let last_id = recorded_id(&record)?.map_or(now, |recorded| recorded.max(now));
        Ok(Self {
            directory,
            record,
            last_id: Arc::new(Mutex::new(last_id)),
        })
    }

    pub(super) fn next_id(&self) -> Result<u64> {
        let mut last_id = lock(&self.last_id);
        let id = last_id.checked_add(1).ok_or_else(|| {
            let full = "これ以上 ID を作れません";
            Error::new(
                ErrorCode::Storage,
                format!("{full}: {}", self.record.display()),
            )
        })?;
        paths::write_private(&self.record, id.to_string().as_bytes())?;
        *last_id = id;
        Ok(id)
    }

    fn path(&self, id: u64, kind: &str) -> PathBuf {
        self.directory.join(format!("{id:020}-{kind}.{PNG}"))
    }

    fn keep_newest(&self, needed: &[PathBuf]) -> Result<()> {
        let _one_tab_at_a_time = lock(&self.last_id);
        let failed = |error: std::io::Error| {
            Error::new(
                ErrorCode::Storage,
                format!(
                    "古い画像を整理できません: {}: {error}",
                    self.directory.display()
                ),
            )
        };
        let mut pictures = Vec::new();
        for entry in std::fs::read_dir(&self.directory).map_err(failed)? {
            let path = entry.map_err(failed)?.path();
            if path.extension().is_some_and(|extension| extension == PNG) {
                pictures.push(path);
            }
        }
        pictures.sort_unstable();
        let surplus = pictures.len().saturating_sub(MAX_SHOTS);
        for path in &pictures[..surplus] {
            if !needed.contains(path) {
                std::fs::remove_file(path).map_err(failed)?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct AddressesOfATarget {
    newest: String,
    behind_what_is_shown: HashMap<String, [u8; 32]>,
}

impl AddressesOfATarget {
    fn can_tell_apart(&mut self, url: &str) -> bool {
        if self.newest == url {
            return true;
        }
        url.clone_into(&mut self.newest);
        let digest = Sha256::digest(url).into();
        let known = self
            .behind_what_is_shown
            .entry(shown_url(url))
            .or_insert(digest);
        *known == digest && self.behind_what_is_shown.len() <= MOST_ADDRESSES_OF_A_TARGET
    }
}

pub(super) struct State {
    tab: u64,
    opener: Option<u64>,
    board: Arc<Board>,
    is_a_blank_popup: bool,
    identity: PathBuf,
    pub(super) file_root: Option<PathBuf>,
    phase: Phase,
    browser: Option<String>,
    pub(super) url: String,
    pub(super) title: String,
    pub(super) load: Load,
    documents: u64,
    load_since: Moment,
    pub(super) can_go_back: bool,
    pub(super) can_go_forward: bool,
    pub(super) viewport: Viewport,
    pub(super) connection: Connection,
    pub(super) appearance: Appearance,
    pub(super) frozen: Option<FrozenFrame>,
    is_held: bool,
    pub(super) recorder: Recorder,
    pub(super) steps: StepBook,
    last_step_seen_at: Option<(Moment, String, u64)>,
    step_to_begin: Option<(Speaker, Deed, How, PlaceOfAStep)>,
    pub(super) shots: Shots,
    pub(super) watchers: Vec<(u64, Arc<Outbox>)>,
    picture: Option<(FrameMeta, Arc<Vec<u8>>)>,
    is_picture_outdated: bool,
    picture_not_seen: Option<u32>,
    box_looks: BTreeMap<u64, BoxLook>,
    cleared_unseen: Vec<PlacedNote>,
    pub(super) live: u64,
    target: u64,
    addresses: AddressesOfATarget,
    pub(super) no_picture: Option<String>,
    pub(super) file_chooser: Option<FileChooser>,
    chooser_window: Option<u64>,
    film: Option<Film>,
    notes: Vec<PlacedNote>,
    pub(super) scroll: (f64, f64),
    pub(super) trial: Option<Trial>,
    published: Option<SessionView>,
}

struct BoxLook {
    unanswered: usize,
    from_ms: u32,
    scroll: (f64, f64),
    until: Instant,
}

struct Stopping {
    stills: u32,
    annotated: bool,
    answer: Answers,
    until: Instant,
}

impl State {
    fn new(config: &Config, shots: Shots, place: TabPlace) -> Self {
        let TabPlace {
            family,
            is_a_blank_popup,
            board,
            opener,
            viewport,
            connection,
            appearance,
        } = place;
        let tab = board.add_a_tab(
            family,
            TabView {
                id: 0,
                opener,
                is_active: false,
                is_frozen: false,
                is_down: false,
                url: String::new(),
                title: String::new(),
                load: Load::Blank,
                viewport,
                connection,
                appearance,
            },
        );
        Self {
            tab,
            is_a_blank_popup,
            opener,
            identity: config.identity.clone(),
            file_root: config.file_root.clone(),
            phase: Phase::Starting,
            browser: None,
            url: String::new(),
            title: String::new(),
            load: Load::Blank,
            documents: 0,
            load_since: Moment::default(),
            can_go_back: false,
            can_go_forward: false,
            viewport,
            connection,
            appearance,
            frozen: None,
            is_held: false,
            recorder: Recorder::new(),
            steps: StepBook::default(),
            last_step_seen_at: None,
            step_to_begin: None,
            shots,
            watchers: Vec::new(),
            picture: None,
            is_picture_outdated: false,
            picture_not_seen: None,
            box_looks: BTreeMap::new(),
            cleared_unseen: Vec::new(),
            live: board.count(Count::Live),
            target: board.count(Count::Target),
            addresses: AddressesOfATarget::default(),
            no_picture: None,
            file_chooser: None,
            chooser_window: None,
            film: None,
            notes: Vec::new(),
            scroll: (0.0, 0.0),
            trial: None,
            published: None,
            board,
        }
    }

    pub(super) fn moment(&self) -> Moment {
        let (console, network) = self.recorder.seqs();
        Moment {
            console,
            network,
            documents: self.documents,
        }
    }

    pub(super) fn begin_a_load(&mut self) {
        self.load_since = self.moment();
    }

    pub(super) fn acted(&self) -> Reply {
        Reply::Acted(Acted {
            tab: self.tab,
            since: self.moment(),
            hit: None,
        })
    }

    pub(super) fn observed_since_the_load(&self) -> Observed {
        self.recorder.observe(self.load_since, false)
    }

    pub(super) fn take_a_step(&self, id: u64, step: Step) -> Result<Annotation> {
        self.board.step(id, step)
    }

    fn place_of_a_step(&self, url: &str, viewport: Viewport) -> PlaceOfAStep {
        PlaceOfAStep {
            url: url.to_owned(),
            shown_url: shown_url(url),
            viewport,
            now: self.moment(),
        }
    }

    pub(super) fn hear_a_step(&mut self, heard: Heard, hands: &Hands) {
        if self.url.is_empty() || is_blank(&self.url) {
            return;
        }
        self.see_what_the_last_step_led_to();
        let place = self.place_of_a_step(&self.url, self.viewport);
        self.steps.hear(heard, hands, place);
    }

    fn see_what_the_last_step_led_to(&mut self) {
        let Some(since) = self.steps.moment_of_the_open_step() else {
            return;
        };
        let seen_at = (self.moment(), self.shown_address(), since.console);
        if self.last_step_seen_at.as_ref() == Some(&seen_at) {
            return;
        }
        let (errors, failed_requests) = self.recorder.failures_since(since);
        self.steps.see(errors, failed_requests, &seen_at.1);
        self.last_step_seen_at = Some(seen_at);
    }

    pub(super) fn begin_the_step(&mut self) {
        if let Some((by, deed, how, place)) = self.step_to_begin.take() {
            self.steps.add(by, deed, how, place);
        }
    }

    pub(super) fn trail(&mut self) -> Option<crate::steps::Trail> {
        self.see_what_the_last_step_led_to();
        self.steps.trail(self.tab)
    }

    pub(super) fn view(&mut self) -> SessionView {
        self.see_what_the_last_step_led_to();
        if self.frozen.is_none() && !self.addresses.can_tell_apart(&self.url) {
            self.begin_the_next_target();
            self.addresses.can_tell_apart(&self.url);
        }
        let (console_seq, network_seq) = self.recorder.seqs();
        let revision = self.published.as_ref().map_or(1, |view| view.revision);
        let mut view = SessionView {
            revision,
            identity: self.identity.clone(),
            phase: self.phase.clone(),
            browser: self.browser.clone(),
            url: self.shown_address(),
            title: self.title.clone(),
            load: self.shown_load(),
            can_go_back: self.can_go_back,
            can_go_forward: self.can_go_forward,
            viewport: self.viewport,
            frozen: self.frozen.clone(),
            console_seq,
            network_seq,
            feedback_revision: self.board.feedback_revision(),
            live: self.live,
            target: self.target,
            file_chooser: self.file_chooser,
            recording: self.film.as_ref().map(Film::state),
            tab: self.tab,
            turn: self.board.turn_of(self.tab),
            tabs: self.tabs(),
            now: Some(self.moment()),
            load_since: Some(self.load_since),
            agent_waits: Some(self.board.has_an_agent_waiting_at(Instant::now())),
            steps: Some(self.steps.glance()),
            trial: self.trial.clone(),
            connection: self.connection,
            appearance: self.appearance,
        };
        if self.published.as_ref() != Some(&view) {
            view.revision = self.board.count(Count::Revision);
            for (watcher, outbox) in &self.watchers {
                outbox.put_session(self.view_for(*watcher, &view));
            }
            self.published = Some(view.clone());
        }
        view
    }

    fn is_down(&self) -> bool {
        matches!(self.phase, Phase::NoBrowser { .. } | Phase::Crashed { .. })
    }

    fn view_for(&self, window: u64, view: &SessionView) -> SessionView {
        let mut view = view.clone();
        if let Some(chooser) = &mut view.file_chooser {
            chooser.is_for_the_window = self.chooser_window == Some(window);
        }
        view
    }

    fn show_the_picture_anew(&mut self) {
        if self.is_picture_outdated {
            self.picture = None;
        }
        if let Some((meta, _)) = &mut self.picture {
            meta.seq = self.board.count(Count::Frame);
            meta.live = self.live;
        }
    }

    fn tabs(&self) -> Vec<TabView> {
        let frozen = self.frozen.as_ref().map(|frame| frame.path.clone());
        let view = TabView {
            id: self.tab,
            opener: self.opener,
            is_active: false,
            is_frozen: self.is_held,
            is_down: self.is_down(),
            url: self.shown_address(),
            title: self.title.clone(),
            load: self.shown_load(),
            viewport: self.viewport,
            connection: self.connection,
            appearance: self.appearance,
        };
        self.board.show(view, frozen);
        self.board.tabs()
    }

    pub(super) fn is_filmed(&self) -> bool {
        self.film.as_ref().is_some_and(Film::wants_pictures)
    }

    pub(super) fn is_watched(&self) -> bool {
        !self.watchers.is_empty() || self.is_filmed()
    }

    fn drop_a_picture_nobody_watches(&mut self) {
        if !self.is_watched() {
            self.picture = None;
        }
    }

    fn film_what_is_shown_already(&mut self) {
        let Some((_, bytes)) = &self.picture else {
            return;
        };
        let Viewport { width, height, .. } = self.viewport;
        let is_sent_in_full = width.max(height) <= MAX_FRAME_SIDE;
        if frame::jpeg_size(bytes).is_ok_and(|size| self.viewport.is_filled_by(size))
            && is_sent_in_full
            && !self.is_picture_outdated
        {
            self.film_the_picture();
        }
    }

    fn film_the_picture(&mut self) {
        if let (Some(film), Some((meta, bytes))) = (&mut self.film, &self.picture)
            && meta.format == ImageFormat::Jpeg
        {
            let shown = Shown {
                css_width: meta.css_width,
                scroll: self.scroll,
                viewport: self.viewport,
            };
            let from_ms = film.on_picture(bytes, shown, Instant::now());
            self.picture_not_seen = from_ms.or(self.picture_not_seen);
        }
    }

    pub(super) fn begin_a_look_at_the_boxes(
        &mut self,
        number: u64,
        now: Instant,
        until: Instant,
    ) -> Vec<i64> {
        self.return_the_boxes(now);
        let is_overdue = |look: &BoxLook| now >= look.until;
        if self.box_looks.len() >= MOST_BOX_LOOKS || self.box_looks.values().any(is_overdue) {
            self.take_the_unseen_boxes_away();
        }
        let Some(from_ms) = self.picture_not_seen.take() else {
            return Vec::new();
        };
        let placed = self.notes.iter().chain(&self.cleared_unseen);
        let nodes: Vec<i64> = placed.filter_map(|placed| placed.node).collect();
        if !nodes.is_empty() {
            let look = BoxLook {
                unanswered: nodes.len(),
                from_ms,
                scroll: self.scroll,
                until,
            };
            self.box_looks.insert(number, look);
        }
        nodes
    }

    pub(super) fn see_the_box(&mut self, look: u64, node: i64, rect: Option<CssRect>) {
        let Some(present) = self.box_looks.get_mut(&look) else {
            return;
        };
        present.unanswered -= 1;
        let (from_ms, scroll) = (present.from_ms, present.scroll);
        if present.unanswered == 0 {
            self.box_looks.remove(&look);
        }
        let now = Instant::now();
        for placed in self.notes.iter_mut().chain(&mut self.cleared_unseen) {
            if placed.node != Some(node) {
                continue;
            }
            let is_here = match (rect, placed.note.rect) {
                (Some(rect), Some(noted)) => is_near(rect, noted),
                _ => false,
            };
            let returns = is_here.then_some(now);
            placed.sight = match placed.sight {
                Sight::Away { back_since } => Sight::Away {
                    back_since: back_since.filter(|_| is_here).or(returns),
                },
                Sight::Unseen if is_here && placed.is_scrolled_from(scroll) => Sight::Away {
                    back_since: returns,
                },
                Sight::Unseen | Sight::Here if is_here => Sight::Here,
                Sight::Unseen | Sight::Here => {
                    if let Some(film) = &mut self.film {
                        film.take_a_box_away(&placed.note, from_ms);
                    }
                    Sight::Away { back_since: None }
                }
            };
        }
        self.tell_the_film_where_the_boxes_are();
        if self.are_all_boxes_seen() {
            self.cleared_unseen.clear();
        }
    }

    fn tell_the_film_where_the_boxes_are(&mut self) {
        if let Some(film) = &mut self.film {
            film.on_notes(&self.notes, Instant::now());
        }
    }

    fn return_the_boxes(&mut self, now: Instant) {
        let mut is_any_back = false;
        for placed in &mut self.notes {
            if let Sight::Away {
                back_since: Some(since),
            } = placed.sight
                && now.duration_since(since) >= A_BOX_RETURNS_AFTER
            {
                placed.sight = Sight::Here;
                is_any_back = true;
            }
        }
        if is_any_back {
            self.tell_the_film_where_the_boxes_are();
        }
    }

    fn are_all_boxes_seen(&self) -> bool {
        self.box_looks.is_empty() && self.picture_not_seen.is_none()
    }

    fn take_the_unseen_boxes_away(&mut self) {
        let looks = std::mem::take(&mut self.box_looks);
        let unseen = looks
            .values()
            .map(|look| look.from_ms)
            .chain(self.picture_not_seen.take());
        let Some(from_ms) = unseen.min() else {
            return;
        };
        for placed in self.notes.iter_mut().chain(&mut self.cleared_unseen) {
            if placed.node.is_none() {
                continue;
            }
            if let Some(film) = &mut self.film {
                film.take_a_box_away(&placed.note, from_ms);
            }
            placed.sight = Sight::Away { back_since: None };
        }
        self.cleared_unseen.clear();
    }

    fn film_the_notes(&mut self) {
        if let Some(film) = &mut self.film {
            film.on_notes(&self.notes, Instant::now());
        }
    }

    pub(super) fn add_note(
        &mut self,
        text: String,
        selector: Option<String>,
        place: Option<Place>,
    ) -> Result<Reply> {
        if self.notes.len() >= MAX_NOTES {
            return Err(Error::new(
                ErrorCode::TooLarge,
                format!("説明は {MAX_NOTES} 件までです。note clear で消してから追加してください"),
            ));
        }
        let (rect, scroll, node) = place.map_or((None, (0.0, 0.0), None), |place| {
            (Some(place.rect), place.scroll, place.node)
        });
        self.notes.push(PlacedNote {
            note: Note {
                text,
                wants_a_box: selector.is_some(),
                selector,
                rect,
            },
            scroll,
            node,
            sight: Sight::Unseen,
        });
        self.film_the_notes();
        Ok(self.listed_notes())
    }

    pub(super) fn listed_notes(&self) -> Reply {
        Reply::Notes(
            self.notes
                .iter()
                .map(|placed| placed.note.clone())
                .collect(),
        )
    }

    fn clear_the_notes(&mut self) {
        let cleared = std::mem::take(&mut self.notes);
        if self.is_filmed() && !self.are_all_boxes_seen() {
            self.cleared_unseen.extend(cleared);
        }
        self.film_the_notes();
    }

    pub(super) fn show_at(&mut self, viewport: Viewport) {
        if self.viewport != viewport {
            self.viewport = viewport;
            self.is_picture_outdated = true;
            if let Some(film) = &mut self.film {
                film.on_resize(viewport, Instant::now());
            }
        }
    }

    pub(super) fn begin_another_document(&mut self) {
        self.documents += 1;
        self.take_the_unseen_boxes_away();
        self.is_picture_outdated = true;
        if let Some(film) = &mut self.film {
            film.on_another_document();
        }
        for PlacedNote { note, node, .. } in &mut self.notes {
            (note.selector, note.rect, *node) = (None, None, None);
        }
        self.film_the_notes();
    }

    pub(super) fn stands_still_with_a_relative(&self) -> bool {
        self.board.stands_still_with_a_relative(self.tab)
    }

    fn publish(&mut self) {
        self.view();
    }

    pub(super) fn shows_a_blank_popup(&self) -> bool {
        self.is_a_blank_popup && self.url.is_empty() && self.phase == Phase::Ready
    }

    pub(super) fn shown_address(&self) -> String {
        if self.shows_a_blank_popup() {
            "about:blank".into()
        } else {
            shown_url(&self.url)
        }
    }

    pub(super) fn shown_load(&self) -> Load {
        let load = match &self.load {
            Load::Blank if self.shows_a_blank_popup() => &Load::Loaded,
            load => load,
        };
        match (&self.no_picture, load) {
            (Some(reason), Load::Loading | Load::Loaded) => Load::Failed {
                reason: reason.clone(),
            },
            (_, load) => load.clone(),
        }
    }

    pub(super) fn open_file_chooser(&mut self, multiple: bool, window: Option<u64>) {
        self.chooser_window = window;
        self.file_chooser = Some(FileChooser {
            id: self.board.count(Count::Chooser),
            multiple,
            is_for_the_window: false,
        });
    }

    pub(super) fn has_a_picture_again(&mut self) {
        if self.no_picture.take().is_some() {
            self.publish();
        }
    }

    pub(super) fn begin_the_next_live_stretch(&mut self) {
        self.live = self.board.count(Count::Live);
        self.replace_the_target();
    }

    pub(super) fn replace_the_target(&mut self) {
        self.begin_the_next_target();
        self.publish();
    }

    fn begin_the_next_target(&mut self) {
        self.target = self.board.count(Count::Target);
        self.addresses = AddressesOfATarget::default();
    }

    pub(super) fn show_frame(
        &mut self,
        format: ImageFormat,
        css_width: f64,
        css_height: f64,
        bytes: Arc<Vec<u8>>,
    ) {
        let meta = FrameMeta {
            seq: self.board.count(Count::Frame),
            format,
            css_width,
            css_height,
            frozen: self.frozen.as_ref().map(|frame| frame.id),
            live: self.live,
        };
        for (_, outbox) in &self.watchers {
            outbox.put_frame(meta.clone(), bytes.clone());
        }
        self.picture = Some((meta, bytes));
        self.is_picture_outdated = false;
        self.film_the_picture();
    }

    pub(super) fn freeze(&mut self, frame: FrozenFrame, png: Arc<Vec<u8>>) {
        let (css_width, css_height) = (frame.css_width, frame.css_height);
        self.frozen = Some(frame);
        self.no_picture = None;
        self.show_frame(ImageFormat::Png, css_width, css_height, png);
        self.replace_the_target();
    }

    pub(super) fn frozen_picture(&self) -> Option<Arc<Vec<u8>>> {
        let (_, png) = self.picture.as_ref().filter(|_| self.frozen.is_some())?;
        Some(png.clone())
    }

    pub(super) fn thaw(&mut self) -> bool {
        let was_frozen = self.frozen.take().is_some();
        if was_frozen {
            self.picture = None;
            self.begin_the_next_live_stretch();
        }
        was_frozen
    }

    pub(super) fn forget_page(&mut self, reason: &str) {
        self.thaw();
        self.picture = None;
        self.no_picture = None;
        self.trial = None;
        self.file_chooser = None;
        self.can_go_back = false;
        self.can_go_forward = false;
        if self.load == Load::Loading {
            self.load = Load::Failed {
                reason: reason.to_owned(),
            };
        }
        self.recorder.abandon_requests(reason);
        self.recorder.forget_the_bodies();
    }

    pub(super) fn store_shot(&mut self, id: u64, kind: &str, png: &[u8]) -> Result<PathBuf> {
        let path = self.shots.path(id, kind);
        paths::write_private(&path, png)?;
        self.tidy_shots()?;
        Ok(path)
    }

    fn tidy_shots(&self) -> Result<()> {
        let mut needed = self.board.frozen_pictures();
        let Feedback {
            frames,
            annotations,
            ..
        } = self.board.feedback();
        let judged = annotations.into_iter().flat_map(|a| {
            let reported = a.review.after.map(|after| after.frame);
            let chosen = a.review.choice.and_then(|choice| choice.frame);
            [reported, chosen].into_iter().flatten()
        });
        needed.extend(
            frames
                .into_iter()
                .chain(judged)
                .chain(self.frozen.clone())
                .map(|f| f.path),
        );
        self.shots.keep_newest(&needed)
    }

    fn picture_to_mark(&self, frame: u64) -> Result<FrozenFrame> {
        let shown = self.frozen.as_ref().filter(|shown| shown.id == frame);
        let shown = shown.ok_or_else(|| {
            Error::new(
                ErrorCode::Conflict,
                "画面が変わりました。今の画面でもう一度選んでください",
            )
        })?;
        if self.board.feedback().annotations.len() >= MAX_ANNOTATIONS {
            return Err(Error::new(
                ErrorCode::TooLarge,
                format!("注釈は {MAX_ANNOTATIONS} 件までです。不要な注釈を削除してください"),
            ));
        }
        Ok(shown.clone())
    }

    pub(super) fn annotate(&mut self, frame: u64, mark: Mark, comment: String) -> Result<Reply> {
        let shown = self.picture_to_mark(frame)?;
        let annotation = Annotation {
            id: self.shots.next_id()?,
            frame,
            mark,
            comment,
            review: Review::default(),
        };
        let added = annotation.clone();
        self.board.change_feedback(move |feedback| {
            if feedback.frames.iter().all(|known| known.id != shown.id) {
                feedback.frames.push(shown);
            }
            feedback.annotations.push(added);
        });
        Ok(Reply::Annotation(Box::new(annotation)))
    }

    fn may_raise(&self) -> Result<()> {
        let annotations = self.board.feedback().annotations;
        let is_raised = |a: &&Annotation| a.review.is_raised_by_the_agent();
        let raised = annotations.iter().filter(is_raised).count();
        if raised < MAX_RAISED && annotations.len() < MAX_ANNOTATIONS {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::TooLarge,
            format!(
                "エージェントが付けられる注釈は {MAX_RAISED} 件まで、注釈は合わせて {MAX_ANNOTATIONS} 件までです。人の答えを待つか、いらない注釈を feedback withdraw で取り下げてください。完了した注釈は人が一覧から消せます"
            ),
        ))
    }

    /// The annotation of an agent that says the same of the same place and that nobody has answered:
    /// an agent that does not know whether its command arrived repeats it.
    fn raised_already(&self, frame: &FrozenFrame, mark: &Mark, comment: &str) -> Option<Raised> {
        let feedback = self.board.feedback();
        let selector_of = |mark: &Mark| match mark {
            Mark::Element(element) => Some(element.selector.clone()),
            Mark::Region(_) => None,
        };
        let is_the_same = |annotation: &&Annotation| {
            let made_on = feedback.frames.iter().find(|f| f.id == annotation.frame);
            annotation.review.awaits_a_decision()
                && annotation.comment == comment
                && selector_of(&annotation.mark) == selector_of(mark)
                && made_on.is_some_and(|f| {
                    (&f.url, f.viewport, f.appearance)
                        == (&frame.url, frame.viewport, frame.appearance)
                })
        };
        let annotation = feedback.annotations.iter().find(is_the_same)?.clone();
        let frame = feedback.frame_of(annotation.id)?.clone();
        Some(Raised {
            annotation,
            frame,
            is_shown: self.board.has_a_window(),
            was_there: true,
        })
    }

    /// The screen that is already annotated, when the new picture shows nothing else.
    fn annotated_screen_like(&self, frame: &FrozenFrame, png: &[u8]) -> Option<FrozenFrame> {
        let frames = self.board.feedback().frames;
        frames.into_iter().find(|known| {
            (&known.url, known.viewport, known.scroll) == (&frame.url, frame.viewport, frame.scroll)
                && known.appearance == frame.appearance
                && std::fs::read(&known.path).is_ok_and(|known| known == png)
        })
    }

    pub(super) fn raise(
        &mut self,
        frame: FrozenFrame,
        png: &[u8],
        element: ElementInfo,
        comment: String,
    ) -> Result<Reply> {
        within(element.rect, &frame).map_err(|_| not_drawn())?;
        let mark = Mark::Element(Box::new(element));
        if let Some(raised) = self.raised_already(&frame, &mark, &comment) {
            return Ok(Reply::Raised(Box::new(raised)));
        }
        self.may_raise()?;
        let frame = match self.annotated_screen_like(&frame, png) {
            Some(known) => known,
            None => FrozenFrame {
                path: self.store_shot(frame.id, "raised", png)?,
                trail: self.trail(),
                ..frame
            },
        };
        let annotation = Annotation {
            id: self.shots.next_id()?,
            frame: frame.id,
            mark,
            comment,
            review: Review::raised(),
        };
        let (added, shown) = (annotation.clone(), frame.clone());
        self.board.change_feedback(move |feedback| {
            if feedback.frames.iter().all(|known| known.id != shown.id) {
                feedback.frames.push(shown);
            }
            feedback.annotations.push(added);
        });
        Ok(Reply::Raised(Box::new(Raised {
            annotation,
            frame,
            is_shown: self.board.has_a_window(),
            was_there: false,
        })))
    }
}

#[derive(Default)]
struct Launching {
    restart: Option<Answers>,
    open: Option<Answers>,
}

impl Launching {
    fn answer(self, result: impl Fn() -> Result<Answer>) {
        for answer in self.restart.into_iter().chain(self.open) {
            reply(answer, result());
        }
    }
}

struct PromptBehindMarks {
    lookups: Vec<u64>,
    answer: Answers,
}

#[derive(Clone)]
struct Ended {
    reason: String,
    error: Error,
}

struct Ending {
    how: Ended,
    answers: Vec<Answers>,
    failure: Option<Error>,
}

struct Lost {
    reason: String,
    since: Instant,
}

struct Worker {
    state: State,
    directory: PathBuf,
    live: Option<Box<Live>>,
    lost: Option<Lost>,
    launching: Option<Launching>,
    has_launched: bool,
    retiring: usize,
    ending: Option<Ending>,
    restarts_followed: u64,
    own_restart: Option<u64>,
    keeper: Sender<Errand>,
    prompts: Sender<PromptOrder>,
    control: Control,
    behind_marks: Vec<PromptBehindMarks>,
    stopping: Option<Stopping>,
    course: Option<Course>,
    lease: Duration,
    last_message: Instant,
    ended: Arc<Mutex<Option<Ended>>>,
}

fn sheet_of(offered: &[Proposal], option: usize, values: &[f64]) -> Result<String> {
    let place = option.checked_sub(1);
    let proposal = place.and_then(|place| offered.get(place));
    proposal.ok_or_else(|| no_proposal(option))?.sheet(values)
}

fn is_near(one: CssRect, other: CssRect) -> bool {
    let sides = |rect: CssRect| [rect.x, rect.y, rect.width, rect.height];
    std::iter::zip(sides(one), sides(other)).all(|(one, other)| (one - other).abs() < 1.0)
}

fn not_ready(phase: &Phase) -> Error {
    match phase {
        Phase::Starting => Error::new(
            ErrorCode::Unavailable,
            "ブラウザを起動しています。少し待ってからもう一度実行してください",
        ),
        Phase::NoBrowser { searched } => Error::new(
            ErrorCode::NoBrowser,
            format!("ブラウザが見つかりません: {}", searched.join("、")),
        ),
        Phase::Crashed { reason } => Error::new(ErrorCode::BrowserCrashed, reason.clone()),
        Phase::Closed { reason } => ended_error(reason),
        Phase::Ready => Error::new(ErrorCode::Unavailable, "ブラウザが応答していません"),
    }
}

pub(super) fn ended_error(reason: &str) -> Error {
    Error::new(
        ErrorCode::Unavailable,
        format!("プレビューは終了しました: {reason}"),
    )
}

pub(super) fn checked_viewport(viewport: Viewport) -> Result<Viewport> {
    let presets = [Viewport::MOBILE, Viewport::TABLET, Viewport::DESKTOP];
    if presets.contains(&viewport) || Viewport::custom(viewport.width, viewport.height)? == viewport
    {
        Ok(viewport)
    } else {
        Err(Error::new(
            ErrorCode::InvalidRequest,
            "画面サイズは mobile、tablet、desktop または独自の幅と高さで指定してください",
        ))
    }
}

fn checked_comment(comment: String) -> Result<String> {
    let length = comment.chars().count();
    if length > MAX_COMMENT_CHARS {
        return Err(Error::new(
            ErrorCode::TooLarge,
            format!("コメントが長すぎます（{length} 文字、上限 {MAX_COMMENT_CHARS} 文字）"),
        ));
    }
    Ok(comment)
}

pub(super) fn not_drawn() -> Error {
    Error::new(
        ErrorCode::NotFound,
        "この要素は画面に表示されていないため、注釈を付けていません",
    )
}

fn within(region: CssRect, frame: &FrozenFrame) -> Result<CssRect> {
    let left = region.x.clamp(0.0, frame.css_width);
    let top = region.y.clamp(0.0, frame.css_height);
    let right = (region.x + region.width).clamp(0.0, frame.css_width);
    let bottom = (region.y + region.height).clamp(0.0, frame.css_height);
    if right > left && bottom > top {
        Ok(CssRect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    } else {
        Err(Error::new(
            ErrorCode::InvalidRequest,
            "範囲がページの画像の外にあります",
        ))
    }
}

pub(super) fn replaced_meanwhile() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "その間にページが別のものに替わったため、この操作は実行しませんでした。今のページでもう一度操作してください",
    )
}

fn speaker(origin: Origin) -> Speaker {
    match origin {
        Origin::Widget(_) => Speaker::Person,
        Origin::Cli => Speaker::Agent,
    }
}

fn is_replaying() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "手順をたどっている途中です。終わるのを待つか、steps stop で止めてからもう一度実行してください",
    )
}

impl Worker {
    fn go_on_replaying(&mut self, now: Instant) {
        let Some(mut course) = self.course.take() else {
            return;
        };
        if self.live.is_none() || self.ending.is_some() {
            let error = self.end_error();
            return course.stop(&mut self.state, error);
        }
        if let Some(request) = course.go_on(&mut self.state, now) {
            let (answer, answered) = mpsc::channel();
            self.act(request, Origin::Cli, answer, false);
            course.awaits(answered);
        }
        if self.state.steps.is_replaying() {
            self.course = Some(course);
        }
    }

    fn replay(&mut self, by: Speaker, from: Option<u64>, to: Option<u64>) -> Result<Reply> {
        if self.live.is_none() {
            return Err(not_ready(&self.state.phase));
        }
        self.state.see_what_the_last_step_led_to();
        self.course = Some(Course::begin(&mut self.state, by, from, to)?);
        Ok(self.listed_steps())
    }

    fn stop_the_replay(&mut self, reason: &str) {
        if let Some(course) = self.course.take() {
            course.stop(&mut self.state, Error::new(ErrorCode::Conflict, reason));
        }
    }

    fn listed_steps(&mut self) -> Reply {
        self.state.see_what_the_last_step_led_to();
        Reply::Steps(Box::new(self.state.steps.listed()))
    }

    fn note_a_step(&mut self, request: &Request, origin: Origin) {
        let stands_still = || {
            self.state
                .board
                .stands_still_with_a_relative(self.state.tab)
        };
        if self.live.is_none() || self.ending.is_some() || stands_still() {
            return;
        }
        let by = speaker(origin);
        let on_show = self.state.url.clone();
        let (deed, how) = match request {
            Request::History { step } if !on_show.is_empty() => match step {
                HistoryStep::Reload => (Deed::Reload, How::Reload(on_show.clone())),
                HistoryStep::Back if self.state.can_go_back => (Deed::Back, How::Back),
                HistoryStep::Forward if self.state.can_go_forward => (Deed::Forward, How::Forward),
                _ => return,
            },
            _ => return,
        };
        self.state.see_what_the_last_step_led_to();
        let place = self.state.place_of_a_step(&on_show, self.state.viewport);
        self.state.step_to_begin = Some((by, deed, how, place));
    }

    fn note_an_open(&mut self, url: &Result<String>, viewport: Option<Viewport>, origin: Origin) {
        let Ok(url) = url else {
            return;
        };
        if is_blank(url) || matches!(self.state.phase, Phase::NoBrowser { .. }) {
            return;
        }
        self.state.see_what_the_last_step_led_to();
        let viewport = viewport.unwrap_or(self.state.viewport);
        let place = self.state.place_of_a_step(url, viewport);
        let how = How::Open(url.clone());
        self.state.step_to_begin = Some((speaker(origin), Deed::Open, how, place));
    }

    fn run(mut self, queue: Receiver<Message>) {
        loop {
            // Taken before listening: an answer that came in time is heard
            // before anything is called late, however long this thread stood
            // still in between.
            let now = Instant::now();
            self.hear_the_browser(&queue);
            let started = Instant::now();
            while started.elapsed() < MESSAGES_TAKE_AT_MOST
                && let Ok(message) = queue.try_recv()
            {
                self.on_message(message);
            }
            self.tick(now);
            self.compose_what_waited_for_marks();
            self.publish();
            if self.has_ended() {
                break;
            }
        }
        self.say_goodbye(&queue);
    }

    fn publish(&mut self) {
        let live = self.live.as_ref();
        self.state.is_held = live.is_some_and(|live| live.page.is_held(&self.state));
        self.state.publish();
    }

    fn hear_the_browser(&mut self, queue: &Receiver<Message>) {
        let mut wait = self.wait();
        for _ in 0..SIGNALS_AT_ONCE {
            let Some(live) = self.live.as_mut().filter(|_| self.lost.is_none()) else {
                if !wait.is_zero()
                    && let Ok(message) = queue.recv_timeout(WAIT_AT_REST)
                {
                    self.on_message(message);
                }
                return;
            };
            let Some(signal) = live.page.next(wait) else {
                return;
            };
            wait = Duration::ZERO;
            self.on_signal(signal);
        }
    }

    fn wait(&self) -> Duration {
        if !self.state.is_watched() && self.last_message.elapsed() > IN_USE_AFTER_A_MESSAGE {
            WAIT_AT_REST
        } else {
            WAIT_IN_USE
        }
    }

    fn on_signal(&mut self, signal: CdpSignal) {
        let Some(live) = &mut self.live else {
            return;
        };
        match signal {
            CdpSignal::Event(event) => {
                if let Some(reason) = live.page.on_event(&mut self.state, &event) {
                    self.crash(&reason);
                }
            }
            CdpSignal::Answer { id, result } => {
                live.page.stand_still_with_a_relative(&mut self.state);
                live.page.on_answer(&mut self.state, id, result);
            }
            CdpSignal::Closed { reason } => {
                self.lost = Some(Lost {
                    reason,
                    since: Instant::now(),
                });
            }
        }
    }

    fn tick(&mut self, now: Instant) {
        let restart = self.state.board.restart_after(self.restarts_followed);
        self.tend_the_film(now);
        if let Some(live) = &mut self.live {
            if let Some(trial) = &self.state.trial
                && !self.state.board.is_tried(trial.annotation)
            {
                live.page.take_the_trial_off(&mut self.state);
            }
            live.page.tick(&mut self.state, now);
            if let Some(reason) = live.process.exited() {
                self.crash(&reason);
            } else if let Some(lost) = &self.lost
                && now.duration_since(lost.since) >= TIME_FOR_AN_EXIT_REPORT
            {
                let reason = lost.reason.clone();
                self.crash(&reason);
            }
        }
        if self
            .live
            .as_ref()
            .is_some_and(|live| live.page.cannot_be_left(now))
        {
            self.state.recorder.note(Level::Warning, STUCK);
            self.start_the_browser_anew(None, Launching::default());
        }
        self.follow(restart);
        self.go_on_replaying(now);
        if self.state.board.is_unused_at(now, self.lease) {
            self.end("使われていないため終了しました", None);
        }
        if self.ending.is_none()
            && let Some(reason) = self.state.board.over()
        {
            self.end(&reason, None);
        }
    }

    fn follow(&mut self, restart: Option<Restart>) {
        if self.ending.is_some() || self.launching.is_some() || self.lost.is_some() {
            return;
        }
        let Some(restart) = restart else {
            return;
        };
        if restart.changes_the_browser || self.state.is_down() {
            self.restarts_followed = restart.number;
            self.launch(Launching::default());
        } else if !restart.is_under_way {
            self.restarts_followed = restart.number;
        }
    }

    fn tend_the_film(&mut self, now: Instant) {
        let live = self.live.as_mut();
        let clicks = live.map_or_else(Vec::new, |live| live.page.take_clicks());
        let Some(film) = &mut self.state.film else {
            return;
        };
        for point in clicks {
            film.on_click(point, now);
        }
        film.tick(now);
        if film.wants_pictures() {
            return;
        }
        if film.never_began() {
            self.discard_the_film(&Error::new(
                ErrorCode::Unavailable,
                "録画を始められませんでした",
            ));
        }
        self.stop_filming();
        self.finish_once_the_boxes_are_seen(now);
    }

    fn stop_the_film(&mut self) {
        let now = Instant::now();
        self.tend_the_film(now);
        if let Some(film) = &mut self.state.film {
            film.stop(now);
        }
    }

    fn stop_filming(&mut self) {
        self.state.drop_a_picture_nobody_watches();
        if let Some(live) = &mut self.live {
            live.page.follow_watchers(&self.state);
        }
    }

    fn discard_the_film(&mut self, error: &Error) {
        if let Some(film) = self.state.film.take()
            && let Err(left) = film.discard(error)
        {
            let left = format!("使わない録画を削除できません: {left}");
            self.state.recorder.note(Level::Warning, &left);
        }
    }

    fn start_recording(&mut self, answer: Answers) {
        if self.state.film.is_some() {
            return reply(answer, Err(already_recording()));
        }
        let Some(live) = &mut self.live else {
            return reply(answer, Err(not_ready(&self.state.phase)));
        };
        let (shots, tab) = (&self.state.shots, self.state.tab);
        let unused_id = || loop {
            let id = shots.next_id()?;
            if std::fs::symlink_metadata(recordings::directory_of(&self.directory, id)).is_err() {
                return Ok(id);
            }
        };
        let begun = unused_id()
            .and_then(|id| Film::begin(&self.directory, id, tab, answer.clone(), Instant::now()));
        match begun {
            Ok(film) => {
                self.state.film = Some(film);
                self.state.film_the_notes();
                self.state.film_what_is_shown_already();
                live.page.follow_watchers(&self.state);
            }
            Err(error) => reply(answer, Err(error)),
        }
    }

    fn stop_recording(&mut self, stills: u32, annotated: bool, answer: Answers) {
        if stills > MAX_STILLS {
            let error = Error::new(
                ErrorCode::InvalidRequest,
                format!("静止画は {MAX_STILLS} 枚までです"),
            );
            return reply(answer, Err(error));
        }
        let now = Instant::now();
        self.tend_the_film(now);
        let film = self.state.film.as_mut().filter(|_| self.stopping.is_none());
        let Some(film) = film else {
            return reply(answer, Err(no_recording()));
        };
        film.stop(now);
        self.stopping = Some(Stopping {
            stills,
            annotated,
            answer,
            until: now + TIME_FOR_THE_LAST_LOOK,
        });
        self.stop_filming();
        self.finish_once_the_boxes_are_seen(now);
    }

    fn finish_once_the_boxes_are_seen(&mut self, now: Instant) {
        let is_seen = self.state.are_all_boxes_seen() || self.live.is_none();
        let is_due = |stopping: &mut Stopping| is_seen || now >= stopping.until;
        if let Some(stopping) = self.stopping.take_if(is_due) {
            let Stopping {
                stills,
                annotated,
                answer,
                ..
            } = stopping;
            let finished = self.finished_film(stills, annotated);
            reply(answer, finished.map(Reply::Recording).map(plain));
        }
    }

    fn finished_film(&mut self, stills: u32, annotated: bool) -> Result<Recording> {
        self.state.take_the_unseen_boxes_away();
        let film = self.state.film.take().ok_or_else(no_recording)?;
        film.finish(stills, annotated, Instant::now())
    }

    fn keep_what_was_filmed(&mut self, error: &Error) {
        if let Some(stopping) = &mut self.stopping {
            stopping.until = Instant::now();
            return self.finish_once_the_boxes_are_seen(Instant::now());
        }
        if !self.state.film.as_ref().is_some_and(Film::has_ended) {
            return self.discard_the_film(error);
        }
        if let Err(error) = self.finished_film(0, true) {
            self.state.recorder.note(Level::Warning, &error.message);
        }
        if let Err(left) = recordings::keep_the_newest(&self.directory) {
            let left = format!("古い録画を整理できません: {left}");
            self.state.recorder.note(Level::Warning, &left);
        }
    }

    fn retire_page(&mut self, abandoned: impl Into<Abandoned>) {
        self.lost = None;
        if let Some(live) = self.live.take() {
            let Live { page, process, .. } = *live;
            let cdp = page.abandon(&mut self.state, &abandoned.into());
            for prompt in &mut self.behind_marks {
                prompt.lookups.clear();
            }
            self.send_errand(Errand::Retire { cdp, process });
            self.retiring += 1;
        }
    }

    fn send_errand(&self, errand: Errand) {
        self.keeper
            .send(errand)
            .expect("the keeper runs as long as the worker holds its queue");
    }

    fn crash(&mut self, reason: &str) {
        let reason = shown_text(reason);
        self.retire_page(Error::new(ErrorCode::BrowserCrashed, reason.clone()));
        self.state.recorder.note(Level::Error, &reason);
        self.state.phase = Phase::Crashed { reason };
    }

    fn launch(&mut self, launching: Launching) {
        self.retire_page(Error::new(
            ErrorCode::Unavailable,
            "ブラウザを再起動したため、操作を中止しました",
        ));
        if std::mem::replace(&mut self.has_launched, true) {
            self.state.is_a_blank_popup = false;
            self.state.opener = None;
            self.state.board.leave_the_family(self.state.tab);
        }
        self.state.phase = Phase::Starting;
        self.launching = Some(launching);
        self.send_errand(Errand::Launch {
            browser: self.state.board.browser(),
            viewport: self.state.viewport,
            connection: self.state.connection,
            appearance: self.state.appearance,
        });
    }

    fn on_launched(&mut self, launched: Result<Box<Live>>) {
        let launching = self.launching.take().unwrap_or_default();
        if let Some(restart) = self.own_restart.take() {
            self.state.board.a_restart_is_over(restart);
        }
        match launched {
            Ok(live) => {
                self.live = Some(live);
                if let Some(ending) = &self.ending {
                    let error = ending.how.error.clone();
                    launching.answer(|| Err(error.clone()));
                    return self.retire_page(error);
                }
                self.on_ready(launching);
            }
            Err(error) => {
                let ending = self.ending.as_ref();
                let error = ending.map_or(error, |ending| ending.how.error.clone());
                if self.ending.is_none() {
                    self.state.forget_page(&error.message);
                    self.state.phase = if error.code == ErrorCode::NoBrowser {
                        let searched = error.message.lines().map(str::trim);
                        Phase::NoBrowser {
                            searched: searched
                                .filter(|line| !line.is_empty())
                                .map(str::to_owned)
                                .collect(),
                        }
                    } else {
                        Phase::Crashed {
                            reason: shown_text(&error.message),
                        }
                    };
                }
                launching.answer(|| Err(error.clone()));
            }
        }
    }

    fn on_ready(&mut self, launching: Launching) {
        let Some(live) = &mut self.live else {
            return;
        };
        self.state.browser = Some(live.product.clone());
        live.page.keep_viewport(&mut self.state);
        live.page.keep_connection(&mut self.state);
        live.page.keep_appearance(&mut self.state);
        live.page.follow_watchers(&self.state);
        let last_address = self.state.url.clone();
        if !last_address.is_empty() {
            live.page
                .open(&mut self.state, last_address, None, launching.open);
        }
        self.state.phase = Phase::Ready;
        self.state.begin_the_next_live_stretch();
        if let Some(answer) = launching.restart {
            let view = Box::new(self.state.view());
            reply(answer, Ok(plain(Reply::Session(view))));
        }
    }

    fn on_message(&mut self, message: Message) {
        match message {
            Message::Request {
                request,
                origin,
                answer,
            } => {
                self.last_message = Instant::now();
                if origin == Origin::Cli {
                    self.state.board.start_the_lease(self.last_message);
                }
                let is_a_freeze = matches!(request.inside(), Request::Freeze);
                self.on_request(request, origin, answer);
                if is_a_freeze {
                    self.publish();
                    let State { board, tab, .. } = &self.state;
                    board.a_freeze_is_begun_or_refused(*tab);
                }
            }
            Message::Attach { watcher, outbox } => self.on_attach(watcher, outbox),
            Message::BeginATurn => {
                self.state.begin_the_next_live_stretch();
                self.state.show_the_picture_anew();
                if let Some(live) = &mut self.live {
                    live.page.take_the_screen_back();
                }
            }
            Message::Detach { watcher } => self.on_detach(watcher),
            Message::Launched(launched) => self.on_launched(launched),
            Message::Retired(result) => {
                self.retiring -= 1;
                if let (Err(error), Some(ending)) = (result, &mut self.ending) {
                    ending.failure.get_or_insert(error);
                }
            }
            Message::LeaveTheTab { answer } => {
                self.stop_the_film();
                let tab = self.state.tab;
                let abandoned = Abandoned {
                    begun: Error::new(
                        ErrorCode::OutcomeUnknown,
                        format!(
                            "操作の途中でタブ {tab} が閉じました。操作は実行された可能性があります"
                        ),
                    ),
                    other: Error::new(ErrorCode::NotFound, format!("タブ {tab} は閉じられました")),
                };
                self.end_the_tab("タブを閉じました", abandoned, Some(answer));
            }
            Message::Dropped => self.end("サービスが終了しました", None),
        }
    }

    fn on_attach(&mut self, watcher: u64, outbox: Arc<Outbox>) {
        let view = self.state.view();
        outbox.put_session(self.state.view_for(watcher, &view));
        if let Some((meta, bytes)) = &self.state.picture {
            outbox.put_frame(meta.clone(), bytes.clone());
        }
        self.state.watchers.push((watcher, outbox));
        if let Some(live) = &mut self.live {
            live.page.follow_watchers(&self.state);
        }
    }

    fn on_detach(&mut self, watcher: u64) {
        let before = self.state.watchers.len();
        self.state.watchers.retain(|(id, _)| *id != watcher);
        if self.state.watchers.len() == before || !self.state.watchers.is_empty() {
            return;
        }
        let has_turned = self.state.board.has_a_window();
        let reason = if has_turned {
            "別のタブに切り替えました"
        } else {
            "ウィジェットが閉じられました"
        };
        if let Some(live) = &mut self.live {
            live.page.release(&mut self.state, reason);
            if has_turned {
                live.page.give_the_place_to_another_tab(&mut self.state);
            }
            live.page.follow_watchers(&self.state);
        }
        self.state.drop_a_picture_nobody_watches();
        let board = &self.state.board;
        if !has_turned && !board.is_within(self.lease) {
            self.end(reason, None);
        }
    }

    fn end(&mut self, reason: &str, answer: Option<Answers>) {
        if self.ending.is_none() {
            self.state.board.end(reason);
        }
        self.end_the_tab(reason, ended_error(reason).into(), answer);
    }

    fn end_the_tab(&mut self, reason: &str, abandoned: Abandoned, answer: Option<Answers>) {
        if let Some(ending) = &mut self.ending {
            ending.answers.extend(answer);
            return;
        }
        if !self.state.board.has(self.state.tab) {
            self.stop_the_film();
        }
        self.keep_what_was_filmed(&abandoned.other);
        let error = abandoned.other.clone();
        self.retire_page(abandoned);
        for prompt in std::mem::take(&mut self.behind_marks) {
            reply(prompt.answer, Err(error.clone()));
        }
        self.state.phase = Phase::Closed {
            reason: reason.to_owned(),
        };
        self.ending = Some(Ending {
            how: Ended {
                reason: reason.to_owned(),
                error,
            },
            answers: answer.into_iter().collect(),
            failure: None,
        });
    }

    fn end_error(&self) -> Error {
        let ending = self.ending.as_ref();
        ending.map_or_else(
            || not_ready(&self.state.phase),
            |ending| ending.how.error.clone(),
        )
    }

    fn has_ended(&self) -> bool {
        self.ending.is_some()
            && self.live.is_none()
            && self.launching.is_none()
            && self.retiring == 0
    }

    fn say_goodbye(self, queue: &Receiver<Message>) {
        let Some(ending) = self.ending else {
            return;
        };
        for answer in ending.answers {
            let result = match &ending.failure {
                Some(error) => Err(error.clone()),
                None => Ok(plain(Reply::Done)),
            };
            reply(answer, result);
        }
        let Ended { reason, error } = ending.how.clone();
        *lock(&self.ended) = Some(ending.how);
        for (_, outbox) in &self.state.watchers {
            outbox.end(&reason);
        }
        for message in queue.try_iter() {
            match message {
                Message::Request { answer, .. } => {
                    reply(answer, Err(error.clone()));
                }
                Message::Attach { outbox, .. } => outbox.end(&reason),
                Message::Detach { .. }
                | Message::BeginATurn
                | Message::Launched(_)
                | Message::Retired(_)
                | Message::Dropped => {}
                Message::LeaveTheTab { answer } => reply(answer, Ok(plain(Reply::Done))),
            }
        }
    }

    fn is_on_show(&mut self, target: u64, request: &Request) -> bool {
        let view = self.state.view();
        let is_there = match request.inside() {
            Request::Open { url, .. } => *url == view.url,
            Request::Unfreeze => view.frozen.is_some(),
            _ => true,
        };
        target == view.target && is_there
    }

    fn on_request(&mut self, mut request: Request, origin: Origin, answer: Answers) {
        let mut is_aimed = false;
        while let Request::At {
            target,
            request: inside,
        } = request
        {
            if !self.is_on_show(target, &inside) {
                return reply(answer, Err(replaced_meanwhile()));
            }
            request = *inside;
            is_aimed = true;
        }
        if self.course.is_some() && request.rules().replay == Replay::IsDisturbed {
            match origin {
                Origin::Cli => return reply(answer, Err(is_replaying())),
                Origin::Widget(_) => {
                    self.stop_the_replay("人がページを操作したため、手順をたどるのを止めました");
                }
            }
        }
        self.act(request, origin, answer, is_aimed);
    }

    fn act(&mut self, request: Request, origin: Origin, answer: Answers, is_aimed: bool) {
        self.carry_out(request, origin, answer, is_aimed);
        self.state.step_to_begin = None;
    }

    fn carry_out(&mut self, request: Request, origin: Origin, answer: Answers, is_aimed: bool) {
        let is_held = self
            .live
            .as_ref()
            .is_some_and(|live| live.page.is_held(&self.state));
        if is_held && !request.rules().is_answered_while_held() {
            return reply(answer, Err(held_for_annotating()));
        }
        self.note_a_step(&request, origin);
        let result = match request {
            Request::Attach | Request::Status => Ok(Reply::Session(Box::new(self.state.view()))),
            Request::Console { filter } => Ok(Reply::Console(self.state.recorder.console(&filter))),
            Request::Network { filter } => Ok(Reply::Network(self.state.recorder.network(&filter))),
            Request::Observe {
                since,
                with_entries,
            } => Ok(Reply::Observed(Box::new(
                self.state.recorder.observe(since, with_entries),
            ))),
            Request::Steps => Ok(self.listed_steps()),
            Request::StepsStop => {
                self.stop_the_replay("手順をたどるのを止めました");
                Ok(self.listed_steps())
            }
            Request::StepsClear => {
                self.state.steps.clear();
                Ok(self.listed_steps())
            }
            Request::Close => return self.end("閉じる操作で終了しました", Some(answer)),
            Request::FeedbackList => Ok(Reply::Feedback(self.state.board.feedback())),
            Request::FeedbackAwait if self.ending.is_none() => {
                self.state.board.an_agent_waits_at(Instant::now());
                Ok(Reply::Feedback(self.state.board.feedback()))
            }
            _ if self.ending.is_some() => Err(self.end_error()),
            request
                if request.rules().needs_a_running_page()
                    && self
                        .state
                        .board
                        .stands_still_with_a_relative(self.state.tab) =>
            {
                Err(held_with_a_relative())
            }
            Request::FeedbackAdd {
                frame,
                mark,
                comment,
            } => return self.add_annotation(frame, mark, comment, answer),
            Request::FeedbackRaise { target, comment } => {
                return self.raise_an_annotation(target, comment, answer);
            }
            Request::FeedbackWithdraw { id } => self.state.board.withdraw(id).map(|()| Reply::Done),
            Request::FeedbackEdit { id, comment } => checked_comment(comment)
                .and_then(|comment| self.take_a_step(id, Step::Rewrite(comment))),
            Request::FeedbackDelete { id } => self.delete_annotation(id),
            Request::FeedbackClear => {
                if !self.state.board.feedback().annotations.is_empty() {
                    self.state
                        .board
                        .change_feedback(|feedback| feedback.annotations.clear());
                }
                Ok(Reply::Done)
            }
            Request::FeedbackPrompt => return self.order_prompt(answer),
            Request::FeedbackStart { id } => self.take_a_step(id, Step::Start),
            Request::FeedbackAsk { id, text } => self.take_a_step(id, Step::Ask(text)),
            Request::FeedbackOffer {
                id,
                text,
                proposals,
            } => return self.offer(id, text, proposals, answer),
            Request::FeedbackTry { trial } => return self.try_on(trial, answer),
            Request::FeedbackChoose {
                seen,
                option,
                values,
                words,
            } => return self.choose(seen, (option, values), words, answer),
            Request::FeedbackReport {
                id,
                text,
                picture: false,
            } => self.take_a_step(id, Step::Report(text, None)),
            Request::FeedbackReport { id, text, .. } => {
                return self.report_with_a_picture(id, text, answer);
            }
            Request::FeedbackReply { id, text } => self.take_a_step(id, Step::Reply(text)),
            Request::FeedbackAccept { seen } => {
                let changed = seen.changed;
                self.take_a_step(seen.id, Step::Accept { changed })
            }
            Request::FeedbackDecide {
                seen: Seen { id, changed },
                decision,
                words,
            } => {
                let step = Step::Decide {
                    changed,
                    decision,
                    words,
                };
                self.take_a_step(id, step)
            }
            Request::FeedbackHand { seen } => {
                let board = &self.state.board;
                board.change_feedback(|feedback| review::hand(feedback, &seen));
                Ok(Reply::Feedback(board.feedback()))
            }
            Request::FeedbackPutAway { seen } => {
                let board = &self.state.board;
                board.change_feedback(|feedback| review::drop_the_accepted(feedback, &seen));
                Ok(Reply::Feedback(board.feedback()))
            }
            Request::Notes => Ok(self.state.listed_notes()),
            Request::StepsReplay { .. } if self.course.is_some() => Err(is_replaying()),
            Request::StepsReplay { from, to } => self.replay(speaker(origin), from, to),
            Request::NotesClear => {
                self.state.clear_the_notes();
                Ok(Reply::Done)
            }
            Request::NoteAdd { text, selector } => return self.add_note(text, selector, answer),
            Request::RecordStart => return self.start_recording(answer),
            Request::RecordStop { stills, annotated } => {
                return self.stop_recording(stills, annotated, answer);
            }
            Request::Restart { browser } => return self.restart(browser, answer),
            Request::Open { viewport, .. } if is_aimed => {
                let on_show = self.state.url.clone();
                let file_root = self.state.file_root.as_deref();
                let url = policy::check(&on_show, file_root).map(|()| on_show);
                self.note_an_open(&url, viewport, origin);
                return self.open(url, viewport, answer);
            }
            Request::Open { url, viewport } => {
                let url = policy::normalize(&url, self.state.file_root.as_deref());
                self.note_an_open(&url, viewport, origin);
                return self.open(url, viewport, answer);
            }
            Request::SetViewport { viewport } => {
                return self.resize(checked_viewport(viewport), answer);
            }
            Request::SetConnection { connection } => return self.connect(connection, answer),
            Request::SetAppearance { colors, motion } => {
                let last = match &self.live {
                    Some(live) => live.page.asked_appearance(),
                    None => self.state.appearance,
                };
                return self.appear(last.with(colors, motion), answer);
            }
            Request::Resize { width, height } => {
                let last = match &self.live {
                    Some(live) => live.page.asked_viewport(),
                    None => self.state.viewport,
                };
                let (width, height) = (width.unwrap_or(last.width), height.unwrap_or(last.height));
                return self.resize(Viewport::custom(width, height), answer);
            }
            Request::Unfreeze | Request::DismissChooser { .. } if self.live.is_none() => {
                Ok(Reply::Done)
            }
            request => match &mut self.live {
                Some(live) => return live.page.request(&mut self.state, request, origin, answer),
                None => Err(not_ready(&self.state.phase)),
            },
        };
        reply(answer, result.map(plain));
    }

    fn resize(&mut self, viewport: Result<Viewport>, answer: Answers) {
        let viewport = match viewport {
            Ok(viewport) => viewport,
            Err(error) => return reply(answer, Err(error)),
        };
        if let Some(live) = &mut self.live {
            let state = &mut self.state;
            return live.page.set_viewport(state, viewport, Some(answer));
        }
        self.state.viewport = viewport;
        let view = Box::new(self.state.view());
        reply(answer, Ok(plain(Reply::Session(view))));
    }

    fn connect(&mut self, connection: Connection, answer: Answers) {
        if let Some(live) = &mut self.live {
            let state = &mut self.state;
            return live.page.set_connection(state, connection, Some(answer));
        }
        self.state.connection = connection;
        let view = Box::new(self.state.view());
        reply(answer, Ok(plain(Reply::Session(view))));
    }

    fn appear(&mut self, appearance: Appearance, answer: Answers) {
        if let Some(live) = &mut self.live {
            let state = &mut self.state;
            return live.page.set_appearance(state, appearance, Some(answer));
        }
        self.state.appearance = appearance;
        let view = Box::new(self.state.view());
        reply(answer, Ok(plain(Reply::Session(view))));
    }

    fn restart(&mut self, browser: Option<PathBuf>, answer: Answers) {
        if self.launching.is_some() {
            return reply(answer, Err(not_ready(&Phase::Starting)));
        }
        let launching = Launching {
            restart: Some(answer),
            open: None,
        };
        self.start_the_browser_anew(browser, launching);
    }

    fn start_the_browser_anew(&mut self, browser: Option<PathBuf>, launching: Launching) {
        self.restarts_followed = self.state.board.restart(browser);
        self.own_restart = Some(self.restarts_followed);
        self.launch(launching);
    }

    fn open(&mut self, url: Result<String>, viewport: Option<Viewport>, answer: Answers) {
        let checked = url.and_then(|url| Ok((url, viewport.map(checked_viewport).transpose()?)));
        let (url, viewport) = match checked {
            Ok(checked) => checked,
            Err(error) => return reply(answer, Err(error)),
        };
        if matches!(self.state.phase, Phase::NoBrowser { .. }) {
            return reply(answer, Err(not_ready(&self.state.phase)));
        }
        let has_no_picture = self.state.no_picture.is_some();
        if has_no_picture {
            self.retire_page(Error::new(
                ErrorCode::Unavailable,
                "ページが応答しないため、ブラウザを再起動しました",
            ));
        }
        if let Some(live) = &mut self.live {
            let state = &mut self.state;
            return live.page.open(state, url, viewport, Some(answer));
        }
        if let Some(viewport) = viewport {
            self.state.viewport = viewport;
        }
        self.state.begin_the_step();
        self.state.url = url;
        self.state.load = Load::Loading;
        match &mut self.launching {
            Some(launching) => {
                if let Some(earlier) = launching.open.replace(answer) {
                    reply(earlier, Err(replaced_by_another_open()));
                }
            }
            None => {
                let launching = Launching {
                    restart: None,
                    open: Some(answer),
                };
                if has_no_picture {
                    self.start_the_browser_anew(None, launching);
                } else {
                    self.launch(launching);
                }
            }
        }
        self.state.replace_the_target();
    }

    fn add_annotation(&mut self, frame: u64, mark: MarkRequest, comment: String, answer: Answers) {
        let shown = self.state.picture_to_mark(frame);
        let checked = shown.and_then(|shown| Ok((shown, checked_comment(comment)?)));
        let (shown, comment) = match checked {
            Ok(checked) => checked,
            Err(error) => return reply(answer, Err(error)),
        };
        let added = match (mark, &mut self.live) {
            (MarkRequest::Region(region), _) => within(region, &shown)
                .and_then(|region| self.state.annotate(frame, Mark::Region(region), comment)),
            (MarkRequest::Element(target), Some(live)) => {
                let purpose = Purpose::Annotation { frame, comment };
                return live.page.look(&mut self.state, target, purpose, answer);
            }
            (MarkRequest::Element(_), None) => Err(not_ready(&self.state.phase)),
        };
        reply(answer, added.map(plain));
    }

    fn raise_an_annotation(&mut self, target: Target, comment: String, answer: Answers) {
        match (checked_words(&comment), &mut self.live) {
            (Ok(comment), Some(live)) => {
                live.page.raise(&mut self.state, target, comment, answer);
            }
            (Ok(_), None) => reply(answer, Err(not_ready(&self.state.phase))),
            (Err(error), _) => reply(answer, Err(error)),
        }
    }

    fn add_note(&mut self, text: String, selector: Option<String>, answer: Answers) {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let length = text.chars().count();
        let added = if text.is_empty() || length > MAX_NOTE_CHARS {
            Err(Error::new(
                ErrorCode::InvalidRequest,
                format!("説明は 1〜{MAX_NOTE_CHARS} 文字で指定してください（{length} 文字）"),
            ))
        } else {
            match (selector, &mut self.live) {
                (None, _) => self.state.add_note(text, None, None),
                (Some(selector), Some(live)) => {
                    let target = Target::Selector(selector.clone());
                    let purpose = Purpose::Note { text, selector };
                    return live.page.look(&mut self.state, target, purpose, answer);
                }
                (Some(_), None) => Err(not_ready(&self.state.phase)),
            }
        };
        reply(answer, added.map(plain));
    }

    fn take_a_step(&mut self, id: u64, step: Step) -> Result<Reply> {
        let annotation = self.state.take_a_step(id, step)?;
        Ok(Reply::Annotation(Box::new(annotation)))
    }

    fn report_with_a_picture(&mut self, id: u64, text: String, answer: Answers) {
        let feedback = self.state.board.feedback();
        let may_report = review::check(&feedback, id, &Step::Report(text.clone(), None));
        let frame = feedback.frame_of(id).cloned();
        let frame = may_report.and_then(|()| frame.ok_or_else(|| no_annotation(id)));
        let of_it = feedback.annotations.into_iter().find(|a| a.id == id);
        let choice = of_it.and_then(|annotation| annotation.review.choice);
        match (frame, &mut self.live) {
            (Ok(frame), Some(live)) => {
                let finding = Finding {
                    id,
                    text,
                    frame,
                    comparison: None,
                };
                let state = &mut self.state;
                live.page
                    .photograph_a_finding(state, finding, choice, answer);
            }
            (Ok(_), None) => reply(answer, Err(not_ready(&self.state.phase))),
            (Err(error), _) => reply(answer, Err(error)),
        }
    }

    fn put_a_task(&mut self, task: Result<Task>, answer: Answers) {
        match (task, &mut self.live) {
            (Ok(task), Some(live)) => live.page.try_on(&mut self.state, task, answer),
            (Ok(_), None) => reply(answer, Err(not_ready(&self.state.phase))),
            (Err(error), _) => reply(answer, Err(error)),
        }
    }

    fn offer(&mut self, id: u64, text: String, proposals: Vec<Proposal>, answer: Answers) {
        let feedback = self.state.board.feedback();
        let step = Step::Offer(text.clone(), proposals.clone());
        let task = review::check(&feedback, id, &step).and_then(|()| {
            let frame = feedback.frame_of(id).cloned();
            Ok(Task::Offer(Offer {
                id,
                text,
                proposals,
                frame: frame.ok_or_else(|| no_annotation(id))?,
            }))
        });
        self.put_a_task(task, answer);
    }

    fn try_on(&mut self, trial: Option<Trial>, answer: Answers) {
        let feedback = self.state.board.feedback();
        let task = match trial {
            None => Ok(Task::Put {
                trial: None,
                css: String::new(),
                frame: None,
            }),
            Some(trial) => {
                let id = trial.annotation;
                let of_it = feedback.annotations.iter().find(|a| a.id == id);
                let offered = of_it.map_or(&[][..], |a| a.review.offered());
                sheet_of(offered, trial.option, &trial.values).and_then(|css| {
                    let frame = feedback.frame_of(id).cloned();
                    Ok(Task::Put {
                        trial: Some(trial),
                        css,
                        frame: Some(frame.ok_or_else(|| no_annotation(id))?),
                    })
                })
            }
        };
        self.put_a_task(task, answer);
    }

    fn choose(
        &mut self,
        Seen { id, changed }: Seen,
        (option, values): (Option<usize>, Vec<f64>),
        words: String,
        answer: Answers,
    ) {
        let feedback = self.state.board.feedback();
        let Some(annotation) = feedback.annotations.iter().find(|a| a.id == id) else {
            return reply(answer, Err(no_annotation(id)));
        };
        let review = &annotation.review;
        let is_chosen = |choice: &Choice| choice.is_the_same_as(option, &values);
        if matches!(review.progress, Progress::Handed | Progress::Accepted)
            && review.changed == changed + 1
            && review.choice.as_ref().is_some_and(is_chosen)
        {
            let annotation = Box::new(annotation.clone());
            return reply(answer, Ok(plain(Reply::Annotation(annotation))));
        }
        let choice = Box::new(Choice {
            option,
            values: Vec::new(),
            css: String::new(),
            changes: Vec::new(),
            left_out: 0,
            frame: None,
        });
        let step = Step::Choose {
            changed,
            choice,
            words: words.clone(),
        };
        let Some(option) = option else {
            let kept = self.take_a_step(id, step);
            return reply(answer, kept.map(plain));
        };
        let task = review::check(&feedback, id, &step).and_then(|()| {
            let css = sheet_of(review.offered(), option, &values)?;
            let frame = feedback.frame_of(id).cloned();
            Ok(Task::Choose(Choosing {
                id,
                changed,
                option,
                values,
                words,
                css,
                frame: frame.ok_or_else(|| no_annotation(id))?,
            }))
        });
        self.put_a_task(task, answer);
    }

    fn delete_annotation(&mut self, id: u64) -> Result<Reply> {
        let board = &self.state.board;
        if board.feedback().annotations.iter().all(|a| a.id != id) {
            return Err(no_annotation(id));
        }
        board.change_feedback(|feedback| feedback.annotations.retain(|a| a.id != id));
        Ok(Reply::Done)
    }

    fn order_prompt(&mut self, answer: Answers) {
        let live = self.live.as_ref();
        let lookups = live.map_or_else(Vec::new, |live| live.page.open_lookups_for_marks());
        if lookups.is_empty() {
            self.compose_prompt(answer);
        } else {
            self.behind_marks
                .push(PromptBehindMarks { lookups, answer });
        }
    }

    fn compose_what_waited_for_marks(&mut self) {
        let live = self.live.as_ref();
        let is_open = |job: &u64| live.is_some_and(|live| live.page.is_wanted(*job));
        let has_waited =
            |prompt: &mut PromptBehindMarks| !prompt.lookups.iter().any(|job| is_open(job));
        let ready: Vec<_> = self.behind_marks.extract_if(.., has_waited).collect();
        for prompt in ready {
            self.compose_prompt(prompt.answer);
        }
    }

    fn compose_prompt(&mut self, answer: Answers) {
        let feedback = self.state.board.feedback();
        let is_open = |a: &Annotation| a.review.progress.waits_for_the_agent();
        if !feedback.annotations.iter().any(is_open) {
            return reply(answer, Err(prompt::nothing_to_hand_over(&feedback)));
        }
        if let Err(error) = self.state.tidy_shots() {
            return reply(answer, Err(error));
        }
        let is_needed = |frame: &&FrozenFrame| {
            let mut marks = feedback.annotations.iter();
            marks.any(|a| a.frame == frame.id && is_open(a))
        };
        let named = feedback.frames.iter().filter(is_needed).map(|frame| {
            let id = self.state.shots.next_id()?;
            Ok((frame.clone(), self.state.shots.path(id, "annotated")))
        });
        let shots = match named.collect::<Result<_>>() {
            Ok(shots) => shots,
            Err(error) => return reply(answer, Err(error)),
        };
        self.prompts
            .send(PromptOrder {
                feedback,
                control: self.control.clone(),
                shots,
                answer,
            })
            .expect("the prompt writer runs as long as the worker holds its queue");
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct TabPlace {
    pub family: Option<u64>,
    pub is_a_blank_popup: bool,
    pub board: Arc<Board>,
    pub opener: Option<u64>,
    pub viewport: Viewport,
    pub connection: Connection,
    pub appearance: Appearance,
}

pub(super) struct Host {
    tab: u64,
    pub(super) board: Arc<Board>,
    queue: SyncSender<Message>,
    ended: Arc<Mutex<Option<Ended>>>,
}

fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> Result<()> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
        .map(drop)
        .map_err(|error| {
            Error::new(
                ErrorCode::Unavailable,
                format!("プレビューを開始できません: {error}"),
            )
        })
}

impl Host {
    #[cfg(test)]
    fn start_within(
        config: Config,
        launcher: Box<dyn Launcher>,
        limits: Limits,
        now_ms: u64,
    ) -> Result<Arc<Host>> {
        let shots = Shots::open(&config.state, now_ms)?;
        let place = TabPlace {
            family: None,
            is_a_blank_popup: false,
            board: Board::new(now_ms, config.browser.clone()),
            opener: None,
            viewport: Viewport::DESKTOP,
            connection: Connection::Online,
            appearance: Appearance::default(),
        };
        Self::start_in(place, &config, shots, |_| launcher, limits)
    }

    pub fn start_in(
        place: TabPlace,
        config: &Config,
        shots: Shots,
        launcher: impl FnOnce(u64) -> Box<dyn Launcher>,
        limits: Limits,
    ) -> Result<Arc<Host>> {
        let board = place.board.clone();
        let (queue, messages) = mpsc::sync_channel(QUEUE);
        let (keeper, errands) = mpsc::channel();
        let (prompts, orders) = mpsc::channel();
        let ended = Arc::new(Mutex::new(None));
        let is_the_first_tab = board.tabs().is_empty();
        let mut state = State::new(config, shots, place);
        if is_the_first_tab
            && let Err(left) = recordings::remove_what_was_never_finished(&config.state)
        {
            let left = format!("未完の録画を削除できません: {left}");
            state.recorder.note(Level::Warning, &left);
        }
        let tab = state.tab;
        let launcher = launcher(tab);
        let host = queue.clone();
        let without_threads = |_: &Error| board.remove(tab);
        spawn("web-preview-browser", move || {
            Keeper {
                launcher,
                limits,
                host,
            }
            .run(errands);
        })
        .inspect_err(without_threads)?;
        spawn("web-preview-prompts", move || write_prompts(orders)).inspect_err(without_threads)?;
        let mut worker = Worker {
            state,
            directory: config.state.clone(),
            live: None,
            lost: None,
            launching: None,
            has_launched: false,
            retiring: 0,
            ending: None,
            restarts_followed: board.restarts(),
            own_restart: None,
            keeper,
            prompts,
            control: Control {
                program: std::env::current_exe().unwrap_or_else(|_| CONTROL.into()),
                repo: config.identity.clone(),
            },
            behind_marks: Vec::new(),
            stopping: None,
            course: None,
            lease: config.lease,
            last_message: Instant::now(),
            ended: ended.clone(),
        };
        spawn("web-preview-session", move || {
            worker.launch(Launching::default());
            worker.run(messages);
        })
        .inspect_err(without_threads)?;
        Ok(Arc::new(Host {
            tab,
            board,
            queue,
            ended,
        }))
    }

    pub fn tab(&self) -> u64 {
        self.tab
    }

    pub fn watch(&self, window: u64, outbox: Arc<Outbox>) {
        let message = Message::Attach {
            watcher: window,
            outbox: outbox.clone(),
        };
        if self.queue.send(message).is_err() {
            outbox.end(&self.ended().unwrap_or_default());
        }
    }

    pub fn begin_a_turn(&self) {
        let _ = self.queue.send(Message::BeginATurn);
    }

    pub fn unwatch(&self, window: u64) {
        let _ = self.queue.send(Message::Detach { watcher: window });
    }

    pub fn leave(&self) -> Receiver<Result<Answer>> {
        let (answer, answered) = mpsc::channel();
        let message = Message::LeaveTheTab {
            answer: answer.clone(),
        };
        if self.queue.send(message).is_err() {
            reply(answer, Ok(plain(Reply::Done)));
        }
        answered
    }

    fn end_error(&self) -> Error {
        let ended = lock(&self.ended);
        ended
            .as_ref()
            .map_or_else(|| ended_error(""), |ended| ended.error.clone())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.queue.send(Message::Dropped);
    }
}

impl Session for Host {
    fn submit(&self, request: Request, origin: Origin) -> Receiver<Result<Answer>> {
        let (answer, answered) = mpsc::channel();
        let message = Message::Request {
            request,
            origin,
            answer: answer.clone(),
        };
        if self.ended().is_some() || self.queue.send(message).is_err() {
            reply(answer, Err(self.end_error()));
        }
        answered
    }

    fn attach(&self, outbox: Arc<Outbox>) -> u64 {
        let window = self.board.admit_a_window();
        self.watch(window, outbox);
        window
    }

    fn detach(&self, window: u64) {
        self.board.dismiss(window);
        self.unwatch(window);
    }

    fn expect_a_window_to_come_back(&self) {
        self.board.start_the_lease(Instant::now());
    }

    fn ended(&self) -> Option<String> {
        let ended = lock(&self.ended);
        ended.as_ref().map(|ended| ended.reason.clone())
    }
}

#[cfg(test)]
pub(super) mod stage {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::super::devtools::now_ms;
    use super::super::inspect::tests::show_a_button;
    use super::*;
    use crate::testkit::{Call, FakeBrowser, FakeLauncher, scratch};
    use crate::wire::InputEvent;

    pub const SOON: Duration = Duration::from_secs(20);
    pub const PAGE: Option<&str> = Some("page");
    pub const HOME: &str = "http://localhost:3000/";

    pub struct Setting {
        pub file_root: Option<PathBuf>,
        pub lease: Duration,
        pub limits: Limits,
        pub now_ms: u64,
        pub files: TempDir,
    }

    impl Default for Setting {
        fn default() -> Self {
            Self {
                file_root: None,
                lease: SOON,
                limits: Limits::default(),
                now_ms: now_ms(),
                files: scratch(),
            }
        }
    }

    pub fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes
    }

    pub fn state_of(identity: &str) -> State {
        let config = Config {
            identity: identity.into(),
            file_root: None,
            state: identity.into(),
            browser: None,
            lease: SOON,
        };
        let shots = Shots {
            directory: identity.into(),
            record: identity.into(),
            last_id: Arc::default(),
        };
        let place = TabPlace {
            family: None,
            is_a_blank_popup: false,
            board: Board::new(1_000, None),
            opener: None,
            viewport: Viewport::DESKTOP,
            connection: Connection::Online,
            appearance: Appearance::default(),
        };
        State::new(&config, shots, place)
    }

    pub fn loader_of(url: &str) -> String {
        format!("loader of {url}")
    }

    pub fn show_a_page(browser: &FakeBrowser) {
        let cdp = &browser.cdp;
        cdp.answer(
            "Target.getTargets",
            Ok(json!({"targetInfos": [{"type": "service_worker", "targetId": "w"}, {"type": "page", "targetId": "main"}]})),
        );
        cdp.answer("Target.attachToTarget", Ok(json!({"sessionId": "page"})));
        cdp.answer_with("Page.navigate", |call| {
            let loader = loader_of(call.params["url"].as_str().unwrap());
            Ok(json!({"frameId": "main", "loaderId": loader}))
        });
        show_a_button(cdp);
        cdp.answer(
            "Page.captureScreenshot",
            Ok(json!({"data": STANDARD.encode(png(2560, 1600))})),
        );
        let process = browser.process.clone();
        cdp.answer_with("Browser.close", move |_| {
            process.exit("closed");
            Ok(json!({}))
        });
    }

    pub struct Stage {
        pub host: Arc<Host>,
        pub launcher: FakeLauncher,
        pub browser: FakeBrowser,
        pub files: TempDir,
    }

    impl Stage {
        pub fn new() -> Self {
            Self::set(Setting::default())
        }

        pub fn set(setting: Setting) -> Self {
            let launcher = FakeLauncher::new();
            let browser = launcher.add();
            show_a_page(&browser);
            let stage = Self::raise(launcher, browser, setting);
            stage.until(|view| view.phase == Phase::Ready);
            stage
        }

        pub fn raise(launcher: FakeLauncher, browser: FakeBrowser, setting: Setting) -> Self {
            let handed = Box::new(launcher.clone());
            Self {
                launcher,
                ..Self::raise_with(handed, browser, setting)
            }
        }

        pub fn raise_with(
            launcher: Box<dyn Launcher>,
            browser: FakeBrowser,
            setting: Setting,
        ) -> Self {
            let files = setting.files;
            let config = Config {
                identity: "/repo".into(),
                file_root: setting.file_root,
                state: files.path().to_owned(),
                browser: None,
                lease: setting.lease,
            };
            let host = Host::start_within(config, launcher, setting.limits, setting.now_ms);
            let host = host.unwrap();
            Self {
                host,
                launcher: FakeLauncher::new(),
                browser,
                files,
            }
        }

        pub fn opened() -> Self {
            let stage = Self::new();
            stage.open(HOME);
            stage
        }

        pub fn open(&self, url: &str) {
            self.ask(Request::Open {
                url: url.into(),
                viewport: None,
            })
            .unwrap();
            self.commit(url);
            self.emit(PAGE, "Page.loadEventFired", json!({}));
            self.until(|view| view.load == Load::Loaded && view.url == url);
            self.settle();
        }

        pub fn commit(&self, url: &str) {
            self.emit(
                PAGE,
                "Page.frameNavigated",
                json!({"frame": {"id": "main", "loaderId": loader_of(url), "url": url}}),
            );
        }

        pub fn emit(&self, session: Option<&str>, method: &str, params: Value) {
            self.browser.cdp.emit(session, method, params);
        }

        pub fn later(&self, request: Request) -> Receiver<Result<Answer>> {
            self.host.submit(request, Origin::Widget(1))
        }

        pub fn ask(&self, request: Request) -> Result<Reply> {
            wait_for(&self.later(request)).map(|answer| answer.reply)
        }

        pub fn ask_from_shell(&self, request: Request) -> Result<Reply> {
            wait_for(&self.host.submit(request, Origin::Cli)).map(|answer| answer.reply)
        }

        pub fn input(&self, event: InputEvent) -> Request {
            let live = self.view().live;
            Request::Input { live, event }
        }

        pub fn view(&self) -> SessionView {
            match self.ask(Request::Status) {
                Ok(Reply::Session(view)) => *view,
                other => panic!("{other:?}"),
            }
        }

        pub fn until(&self, holds: impl Fn(&SessionView) -> bool) -> SessionView {
            let until = Instant::now() + SOON;
            loop {
                let view = self.view();
                if holds(&view) {
                    return view;
                }
                assert!(Instant::now() < until, "{view:?}");
            }
        }

        /// Eight rounds of the host, each of which has heard its browser out.
        /// Answers alone show nothing: a busy host gives many in one round.
        pub fn settle(&self) {
            for _ in 0..8 {
                let cdp = self.launcher.last_launched();
                let cdp = cdp.unwrap_or_else(|| self.browser.cdp.clone());
                let (times, until) = (cdp.times_heard_out(), Instant::now() + SOON);
                while !cdp.is_heard_out_since(times, Duration::from_millis(50))
                    && self.view().phase == Phase::Ready
                {
                    assert!(Instant::now() < until, "the host hears no browser");
                }
                self.view();
            }
        }

        pub fn notices(&self) -> Vec<String> {
            let filter = Default::default();
            match self.ask(Request::Console { filter }) {
                Ok(Reply::Console(entries)) => entries.into_iter().map(|e| e.text).collect(),
                other => panic!("{other:?}"),
            }
        }

        pub fn feedback(&self) -> Feedback {
            match self.ask(Request::FeedbackList) {
                Ok(Reply::Feedback(feedback)) => feedback,
                other => panic!("{other:?}"),
            }
        }

        pub fn freeze(&self) -> FrozenFrame {
            let Ok(Reply::Session(view)) = self.ask(Request::Freeze) else {
                panic!("the page was not frozen");
            };
            view.frozen.unwrap()
        }

        pub fn calls_during(&self, act: impl FnOnce()) -> Vec<Call> {
            self.settle();
            let before = self.browser.cdp.calls().len();
            act();
            self.settle();
            self.browser.cdp.calls().split_off(before)
        }

        pub fn wait_for_calls(&self, method: &str, count: usize) -> Vec<Call> {
            self.browser.cdp.wait_for_calls(method, count, SOON)
        }

        pub fn wait_for_end(&self) -> String {
            let until = Instant::now() + SOON;
            loop {
                if let Some(reason) = self.host.ended() {
                    return reason;
                }
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    pub fn wait_for(answered: &Receiver<Result<Answer>>) -> Result<Answer> {
        answered.recv_timeout(SOON).expect("an answer")
    }

    pub fn methods(calls: &[Call]) -> Vec<&str> {
        calls.iter().map(|call| call.method.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::{Value, json};

    use tempfile::TempDir;

    use super::super::devtools::now_ms;
    use super::stage::*;
    use super::*;
    use crate::browser::CallId;
    use crate::limits::{MAX_HOST_JSON, PROTOCOL_VERSION};
    use crate::model::{Colors, Target};
    use crate::outbox::Outgoing;
    use crate::review::{Progress, Seen};
    use crate::service::Server;
    use crate::testkit::{FakeBrowser, FakeCdp, FakeLauncher, scratch, short_scratch};
    use crate::wire::{
        ClientMessage, HistoryStep, InputEvent, ServerMessage, read_message, write_message,
    };

    fn region(x: f64, y: f64, width: f64, height: f64) -> MarkRequest {
        MarkRequest::Region(CssRect {
            x,
            y,
            width,
            height,
        })
    }

    fn add(frame: u64, mark: MarkRequest) -> Request {
        Request::FeedbackAdd {
            frame,
            mark,
            comment: "余白を広げる".into(),
        }
    }

    fn annotation(reply: Result<Reply>) -> Annotation {
        match reply {
            Ok(Reply::Annotation(annotation)) => *annotation,
            other => panic!("{other:?}"),
        }
    }

    fn code(reply: Result<Reply>) -> ErrorCode {
        reply.unwrap_err().code
    }

    fn deeds(stage: &Stage) -> Vec<Deed> {
        match stage.ask(Request::Steps) {
            Ok(Reply::Steps(steps)) => steps.steps.into_iter().map(|step| step.deed).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_an_open_that_is_taken_is_a_step() {
        let stage = Stage::opened();
        let open = |url: &str| Request::Open {
            url: url.into(),
            viewport: None,
        };
        assert!(stage.ask(open("javascript:1")).is_err());
        let step = HistoryStep::Forward;
        assert!(stage.ask(Request::History { step }).is_err());
        assert_eq!(deeds(&stage), [Deed::Open]);
        let step = HistoryStep::Reload;
        stage.ask_from_shell(Request::History { step }).unwrap();
        assert_eq!(deeds(&stage), [Deed::Open, Deed::Reload]);
    }

    #[test]
    fn a_browser_exit_gives_its_reason_and_restart_returns_to_the_last_url() {
        let stage = Stage::opened();
        let viewport = Viewport::MOBILE;
        stage.ask(Request::SetViewport { viewport }).unwrap();
        stage.browser.process.exit("exit status 5: no memory");
        stage.browser.cdp.close("the pipe was closed");
        let view = stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
        assert_eq!(
            view.phase,
            Phase::Crashed {
                reason: "exit status 5: no memory".into()
            }
        );
        assert_eq!(view.url, HOME);

        let second = stage.launcher.add();
        show_a_page(&second);
        let restart = Request::Restart { browser: None };
        assert!(matches!(stage.ask(restart), Ok(Reply::Session(_))));
        let navigations = second.cdp.wait_for_calls("Page.navigate", 1, SOON);
        assert_eq!(navigations[0].params["url"], HOME);
        let metrics = second.cdp.calls_of("Emulation.setDeviceMetricsOverride");
        assert_eq!(metrics[0].params["width"], viewport.width);
        assert_eq!(stage.view().phase, Phase::Ready);
        assert_eq!(stage.browser.process.stops(), 1);
    }

    #[test]
    fn a_closed_pipe_without_an_exit_report_is_a_crash_too() {
        let stage = Stage::opened();
        stage.browser.cdp.close("the pipe was closed");
        let view = stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
        assert_eq!(
            view.phase,
            Phase::Crashed {
                reason: "the pipe was closed".into()
            }
        );
    }

    #[test]
    fn opening_an_address_after_a_crash_starts_the_browser_again() {
        let stage = Stage::opened();
        stage.browser.process.exit("signal 9");
        stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
        let evaluate = Request::Evaluate {
            expression: "1".into(),
        };
        assert_eq!(code(stage.ask(evaluate)), ErrorCode::BrowserCrashed);
        let second = stage.launcher.add();
        show_a_page(&second);
        let url = "http://localhost:3000/next";
        let open = Request::Open {
            url: url.into(),
            viewport: None,
        };
        assert!(matches!(stage.ask(open), Ok(Reply::Session(view)) if view.url == url));
        assert_eq!(second.cdp.calls_of("Page.navigate")[0].params["url"], url);
    }

    #[test]
    fn a_crash_answers_every_waiting_request() {
        let stage = Stage::opened();
        stage.browser.cdp.hold("Runtime.evaluate");
        let evaluation = stage.later(Request::Evaluate {
            expression: "1".into(),
        });
        let freeze = stage.later(Request::Freeze);
        stage.wait_for_calls("Runtime.evaluate", 1);
        stage.settle();
        stage.browser.process.exit("signal 9");
        for waiting in [evaluation, freeze] {
            assert_eq!(
                wait_for(&waiting).unwrap_err().code,
                ErrorCode::BrowserCrashed
            );
        }
    }

    #[test]
    fn a_missing_browser_names_the_places_searched_and_takes_a_path() {
        let launcher = FakeLauncher::new();
        launcher.add_failure(Error::new(
            ErrorCode::NoBrowser,
            "/Applications\n~/Applications\n",
        ));
        let stage = Stage::raise(launcher, Default::default(), Setting::default());
        let view = stage.until(|view| view.phase != Phase::Starting);
        assert_eq!(
            view.phase,
            Phase::NoBrowser {
                searched: vec!["/Applications".into(), "~/Applications".into()]
            }
        );
        let open = Request::Open {
            url: HOME.into(),
            viewport: None,
        };
        assert_eq!(code(stage.ask(open)), ErrorCode::NoBrowser);

        show_a_page(&stage.launcher.add());
        let browser = Some(PathBuf::from("/opt/chrome"));
        let restart = Request::Restart {
            browser: browser.clone(),
        };
        stage.ask(restart).unwrap();
        assert_eq!(stage.view().phase, Phase::Ready);
        assert_eq!(stage.launcher.asked(), [None, browser]);
    }

    #[test]
    fn a_browser_whose_page_cannot_be_prepared_is_stopped() {
        let launcher = FakeLauncher::new();
        let browser = launcher.add();
        show_a_page(&browser);
        browser.cdp.answer(
            "Fetch.enable",
            Err(Error::new(ErrorCode::Unavailable, "not supported")),
        );
        let stage = Stage::raise(launcher, browser, Setting::default());
        let view = stage.until(|view| view.phase != Phase::Starting);
        assert_eq!(
            view.phase,
            Phase::Crashed {
                reason: "not supported".into()
            }
        );
        assert_eq!(stage.browser.process.stops(), 1);
        assert!(stage.browser.cdp.calls_of("Page.navigate").is_empty());
    }

    #[test]
    fn close_answers_once_the_browser_is_gone_and_refuses_what_follows() {
        let stage = Stage::opened();
        let outbox = Outbox::new();
        stage.host.attach(outbox.clone());
        assert_eq!(stage.ask(Request::Close), Ok(Reply::Done));
        assert_eq!(stage.browser.process.stops(), 1);
        assert_eq!(stage.browser.cdp.calls_of("Browser.close").len(), 1);
        let reason = stage.wait_for_end();
        assert_eq!(code(stage.ask(Request::Status)), ErrorCode::Unavailable);
        let last = std::iter::from_fn(|| outbox.next(Duration::from_secs(1))).last();
        assert_eq!(last, Some(Outgoing::Ended { reason }));
    }

    #[test]
    fn the_last_widget_detaching_ends_a_session_no_shell_has_used() {
        let stage = Stage::opened();
        let (first, second) = (
            stage.host.attach(Outbox::new()),
            stage.host.attach(Outbox::new()),
        );
        stage.host.detach(first);
        stage.settle();
        assert_eq!(stage.host.ended(), None);
        stage.host.detach(second);
        assert_eq!(stage.wait_for_end(), "ウィジェットが閉じられました");
        assert_eq!(stage.browser.process.stops(), 1);
    }

    #[test]
    fn a_session_the_shell_has_used_lasts_until_the_end_of_its_lease() {
        let lease = Duration::from_millis(1_500);
        let stage = Stage::set(Setting {
            lease,
            ..Default::default()
        });
        let widget = stage.host.attach(Outbox::new());
        thread::sleep(lease);
        assert_eq!(stage.host.ended(), None);
        let used = Instant::now();
        stage.ask_from_shell(Request::Status).unwrap();
        stage.host.detach(widget);
        stage.settle();
        assert_eq!(stage.host.ended(), None);
        assert_eq!(stage.wait_for_end(), "使われていないため終了しました");
        assert!(used.elapsed() >= lease);
    }

    #[test]
    fn a_dropped_host_stops_its_browser() {
        let Stage { host, browser, .. } = Stage::opened();
        drop(host);
        let until = Instant::now() + SOON;
        while browser.process.stops() == 0 {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_change_raises_the_revision_and_reaches_every_widget() {
        let stage = Stage::opened();
        let outbox = Outbox::new();
        stage.host.attach(outbox.clone());
        let before = stage.view();
        assert_eq!(stage.view().revision, before.revision);
        stage.emit(
            PAGE,
            "Runtime.consoleAPICalled",
            json!({"type": "log", "args": [{"type": "string", "value": "hi"}]}),
        );
        let after = stage.until(|view| view.console_seq > before.console_seq);
        assert!(after.revision > before.revision);
        let Some(Outgoing::Session(sent)) = outbox.next(SOON) else {
            panic!("no session")
        };
        assert_eq!(*sent, after);
    }

    #[test]
    fn a_mark_is_kept_with_its_picture_and_goes_with_its_last_annotation() {
        let stage = Stage::opened();
        let frozen = stage.freeze();
        let target = Target::Point { x: 20.0, y: 30.0 };
        let element = annotation(stage.ask(add(frozen.id, MarkRequest::Element(target))));
        assert_eq!(element.frame, frozen.id);
        assert!(matches!(&element.mark, Mark::Element(info) if info.selector == "#save"));
        let clipped = annotation(stage.ask(add(frozen.id, region(1200.0, -10.0, 500.0, 50.0))));
        assert_eq!(
            clipped.mark.rect(),
            CssRect {
                x: 1200.0,
                y: 0.0,
                width: 80.0,
                height: 40.0
            }
        );
        assert!(clipped.id > element.id && element.id > frozen.id);

        let listed = stage.feedback();
        assert_eq!(listed.frames, [frozen]);
        assert_eq!(listed.annotations.len(), 2);
        assert_eq!(stage.view().feedback_revision, listed.revision);

        stage.ask(Request::Unfreeze).unwrap();
        let edit = Request::FeedbackEdit {
            id: clipped.id,
            comment: "短く".into(),
        };
        assert_eq!(annotation(stage.ask(edit)).comment, "短く");
        let delete = |id| Request::FeedbackDelete { id };
        stage.ask(delete(element.id)).unwrap();
        assert_eq!(stage.feedback().frames.len(), 1);
        stage.ask(delete(clipped.id)).unwrap();
        let empty = stage.feedback();
        assert!(empty.frames.is_empty() && empty.annotations.is_empty());
        assert!(empty.revision > listed.revision);
        assert_eq!(code(stage.ask(delete(clipped.id))), ErrorCode::NotFound);
        assert_eq!(
            code(stage.ask(Request::FeedbackPrompt)),
            ErrorCode::NotFound
        );
    }

    #[test]
    fn a_mark_outside_the_picture_or_over_a_limit_is_refused() {
        let stage = Stage::opened();
        let frame = stage.freeze().id;
        assert_eq!(
            code(stage.ask(add(frame, region(2000.0, 10.0, 5.0, 5.0)))),
            ErrorCode::InvalidRequest
        );
        let long = Request::FeedbackAdd {
            frame,
            mark: region(1.0, 1.0, 5.0, 5.0),
            comment: "あ".repeat(MAX_COMMENT_CHARS + 1),
        };
        assert_eq!(code(stage.ask(long)), ErrorCode::TooLarge);
        for _ in 0..MAX_ANNOTATIONS {
            stage.ask(add(frame, region(1.0, 1.0, 5.0, 5.0))).unwrap();
        }
        assert_eq!(
            code(stage.ask(add(frame, region(1.0, 1.0, 5.0, 5.0)))),
            ErrorCode::TooLarge
        );
        assert_eq!(stage.feedback().annotations.len(), MAX_ANNOTATIONS);
        stage.ask(Request::FeedbackClear).unwrap();
        assert!(stage.feedback().annotations.is_empty());
    }

    fn marked() -> (Stage, FrozenFrame, u64) {
        let stage = Stage::opened();
        let frame = stage.freeze();
        let id = mark_id(&stage, frame.id);
        stage.ask(Request::Unfreeze).unwrap();
        (stage, frame, id)
    }

    fn review_of(stage: &Stage, id: u64) -> Review {
        let feedback = stage.feedback();
        let annotation = feedback.annotations.into_iter().find(|a| a.id == id);
        annotation.expect("the annotation is there").review
    }

    fn report(id: u64, picture: bool) -> Request {
        let text = "余白を 16px にしました".into();
        Request::FeedbackReport { id, text, picture }
    }

    fn goes_through_the_steps(stage: &Stage) {
        stage.browser.cdp.hold("Page.navigate");
        let (from, to) = (Some(1), None);
        stage.ask(Request::StepsReplay { from, to }).unwrap();
        assert!(stage.view().steps.unwrap().replaying.is_some());
    }

    fn is_going_through_the_steps(stage: &Stage) -> bool {
        stage.view().steps.unwrap().replaying.is_some()
    }

    fn a_proposal() -> Proposal {
        Proposal {
            name: "広め".into(),
            css: "button { padding: 16px }".into(),
            adjust: Vec::new(),
        }
    }

    fn trial_of(id: u64) -> Option<Trial> {
        Some(Trial {
            annotation: id,
            option: 0,
            values: Vec::new(),
        })
    }

    #[test]
    fn a_replay_is_not_disturbed_by_what_an_agent_does_to_the_page() {
        let (stage, _, id) = marked();
        stage
            .ask(Request::FeedbackHand { seen: seen(&stage) })
            .unwrap();
        stage.ask_from_shell(Request::FeedbackStart { id }).unwrap();
        goes_through_the_steps(&stage);
        let offer = Request::FeedbackOffer {
            id,
            text: "どちらにしますか".into(),
            proposals: vec![a_proposal()],
        };
        let click = Request::Click {
            target: Target::Selector("#save".into()),
            button: crate::wire::Button::Left,
            count: 1,
            accept_dialog: None,
        };
        let raise = Request::FeedbackRaise {
            target: Target::Selector("#save".into()),
            comment: "薄い".into(),
        };
        for request in [click, offer, report(id, true), raise] {
            let calls = stage.calls_during(|| {
                let refused = stage.ask_from_shell(request.clone());
                assert_eq!(refused, Err(is_replaying()), "{request:?}");
            });
            assert_eq!(calls, [], "{request:?}");
            assert!(is_going_through_the_steps(&stage), "{request:?}");
        }
        assert_eq!(review_of(&stage, id).progress, Progress::Working);
        for request in [Request::Status, report(id, false)] {
            let answered = stage.ask_from_shell(request.clone());
            assert!(answered.is_ok(), "{request:?}: {answered:?}");
            assert!(is_going_through_the_steps(&stage), "{request:?}");
        }
    }

    #[test]
    fn an_annotation_of_an_agent_without_words_or_a_page_is_refused() {
        let stage = Stage::opened();
        let raise = |comment: &str| {
            let request = Request::FeedbackRaise {
                target: Target::Selector("#save".into()),
                comment: comment.into(),
            };
            stage.ask_from_shell(request).unwrap_err().code
        };
        let calls = stage.calls_during(|| {
            for comment in ["", " \n", &"あ".repeat(MAX_COMMENT_CHARS + 1)] {
                assert_eq!(raise(comment), ErrorCode::InvalidRequest);
            }
        });
        assert_eq!(calls, []);
        assert_eq!(stage.feedback().annotations, []);
        stage.emit(PAGE, "Page.frameStartedLoading", json!({"frameId": "main"}));
        stage.until(|view| view.load != Load::Loaded);
        assert_eq!(raise("薄い"), ErrorCode::Conflict);
        assert_eq!(stage.feedback().annotations, []);
    }

    #[test]
    fn a_person_who_tries_or_chooses_a_proposal_ends_a_replay() {
        let choose = |id, option| Request::FeedbackChoose {
            seen: Seen { id, changed: 1 },
            option,
            values: Vec::new(),
            words: String::new(),
        };
        let try_on = |trial| Request::FeedbackTry { trial };
        for (request, ends) in [
            (
                &(|id| try_on(trial_of(id))) as &dyn Fn(u64) -> Request,
                true,
            ),
            (&|id| choose(id, Some(1)), true),
            (&|_| try_on(None), false),
            (&|id| choose(id, None), false),
        ] {
            let (stage, _, id) = marked();
            goes_through_the_steps(&stage);
            let request = request(id);
            drop(stage.ask(request.clone()));
            assert_eq!(is_going_through_the_steps(&stage), !ends, "{request:?}");
        }
    }

    fn seen(stage: &Stage) -> Vec<Seen> {
        let annotations = stage.feedback().annotations;
        annotations.iter().map(Annotation::seen).collect()
    }

    #[test]
    fn an_annotation_goes_to_the_agent_and_back_until_the_person_accepts_it() {
        let (stage, frame, id) = marked();
        assert_eq!(stage.view().agent_waits, Some(false));
        let waiting = stage.ask_from_shell(Request::FeedbackAwait);
        assert!(matches!(waiting, Ok(Reply::Feedback(_))), "{waiting:?}");
        assert_eq!(stage.view().agent_waits, Some(true));

        let hand = Request::FeedbackHand { seen: seen(&stage) };
        stage.ask(hand).unwrap();
        assert_eq!(review_of(&stage, id).progress, Progress::Handed);
        stage.ask_from_shell(Request::FeedbackStart { id }).unwrap();
        assert_eq!(review_of(&stage, id).progress, Progress::Working);

        let data = STANDARD.encode(written_as_png(&white(800, 600)));
        let taken = Ok(json!({ "data": data }));
        stage.browser.cdp.answer("Page.captureScreenshot", taken);
        let scrolled = Ok(json!({ "result": { "value": [0, 120.5] } }));
        stage.browser.cdp.answer("Runtime.evaluate", scrolled);
        let reported = annotation(stage.ask_from_shell(report(id, true)));
        let after = reported.review.after.clone().unwrap();
        assert_eq!(reported.review.progress, Progress::Reported);
        assert_eq!(after.frame.viewport, frame.viewport);
        assert_eq!(after.frame.scroll, Some((0.0, 120.5)));
        assert_eq!(
            (after.frame.css_width, after.frame.css_height),
            (400.0, 300.0)
        );
        assert_eq!(read_from_png(&after.frame.path).width, 800);
        assert!(stage.view().frozen.is_none());

        let text = "まだ狭いです".into();
        stage.ask(Request::FeedbackReply { id, text }).unwrap();
        assert_eq!(review_of(&stage, id).progress, Progress::Handed);
        let old = reported.seen();
        let accept = |seen| Request::FeedbackAccept { seen };
        assert_eq!(code(stage.ask(accept(old))), ErrorCode::Conflict);
        let unread = stage.ask_from_shell(report(id, false));
        assert_eq!(code(unread), ErrorCode::Conflict);
        stage.ask_from_shell(Request::FeedbackStart { id }).unwrap();
        let again = annotation(stage.ask_from_shell(report(id, false)));
        assert_eq!(again.review.after, None);
        assert_eq!(again.review.talk.len(), 3);
        stage.ask(accept(again.seen())).unwrap();
        assert_eq!(review_of(&stage, id).progress, Progress::Accepted);
        assert_eq!(
            code(stage.ask_from_shell(Request::FeedbackStart { id })),
            ErrorCode::Conflict
        );
        assert_eq!(
            code(stage.ask(Request::FeedbackPrompt)),
            ErrorCode::NotFound
        );
        let put_away = Request::FeedbackPutAway { seen: seen(&stage) };
        stage.ask(put_away).unwrap();
        assert!(stage.feedback().frames.is_empty());
    }

    #[test]
    fn a_finding_on_another_screen_or_page_is_refused_and_reports_nothing() {
        let (stage, _, id) = marked();
        stage.ask_from_shell(Request::FeedbackStart { id }).unwrap();
        let before = review_of(&stage, id);
        let refused = |told: &str| {
            let calls = stage.calls_during(|| {
                let error = stage.ask_from_shell(report(id, true)).unwrap_err();
                assert_eq!(error.code, ErrorCode::Conflict);
                assert!(error.message.contains(told), "{error}");
            });
            assert!(!methods(&calls).contains(&"Page.captureScreenshot"));
            assert_eq!(review_of(&stage, id), before);
        };
        let resize = |viewport| Request::SetViewport { viewport };
        let annotated = stage.view().viewport;
        let other = Viewport::custom(1111, 700).unwrap();
        stage.ask(resize(other)).unwrap();
        refused(&format!("viewport {}", annotated.name()));
        stage.ask(resize(annotated)).unwrap();
        let colors = |colors| Request::SetAppearance {
            colors: Some(colors),
            motion: None,
        };
        stage.ask(colors(Colors::Dark)).unwrap();
        refused("appearance --colors auto --motion auto");
        stage.ask(colors(Colors::Auto)).unwrap();
        stage.open("http://localhost:3000/other");
        refused("/other");
        stage.open(HOME);
        stage.freeze();
        refused("固定");
        assert_eq!(
            annotation(stage.ask_from_shell(report(id, false)))
                .review
                .progress,
            Progress::Reported
        );
    }

    #[test]
    fn a_finding_is_not_reported_when_the_comment_or_the_page_changes_meanwhile() {
        let (stage, _, id) = marked();
        let start = || stage.ask_from_shell(Request::FeedbackStart { id }).unwrap();
        start();
        stage.browser.cdp.hold("Page.captureScreenshot");
        let count = stage.browser.cdp.calls_of("Page.captureScreenshot").len();
        let late = stage.later(report(id, true));
        stage.wait_for_calls("Page.captureScreenshot", count + 1);
        let comment = "やはり色を変える".to_owned();
        stage.ask(Request::FeedbackEdit { id, comment }).unwrap();
        stage.browser.cdp.release("Page.captureScreenshot");
        let refused = wait_for(&late).map(|answer| answer.reply);
        assert_eq!(code(refused), ErrorCode::Conflict);
        assert_eq!(review_of(&stage, id).progress, Progress::Written);

        start();
        stage.browser.cdp.hold("Page.captureScreenshot");
        let count = stage.browser.cdp.calls_of("Page.captureScreenshot").len();
        let late = stage.later(report(id, true));
        stage.wait_for_calls("Page.captureScreenshot", count + 1);
        stage.commit(HOME);
        let refused = wait_for(&late).map(|answer| answer.reply);
        assert_eq!(code(refused), ErrorCode::Conflict);
        assert_eq!(review_of(&stage, id).progress, Progress::Working);
    }

    #[test]
    fn a_wait_is_no_longer_shown_once_the_agent_is_gone() {
        let board = Board::new(1, None);
        let now = Instant::now();
        assert!(!board.has_an_agent_waiting_at(now));
        board.an_agent_waits_at(now);
        assert!(board.has_an_agent_waiting_at(now + Duration::from_secs(1)));
        assert!(!board.has_an_agent_waiting_at(now + Duration::from_secs(4)));
    }

    fn started_at(now_ms: u64, files: TempDir) -> Stage {
        let stage = Stage::set(Setting {
            now_ms,
            files,
            ..Default::default()
        });
        stage.open(HOME);
        stage
    }

    fn mark_id(stage: &Stage, frame: u64) -> u64 {
        annotation(stage.ask(add(frame, region(1.0, 1.0, 5.0, 5.0)))).id
    }

    #[test]
    fn the_ids_of_the_next_host_are_higher_whatever_its_clock_says() {
        let first = started_at(1_000, scratch());
        let frame = first.freeze().id;
        assert_eq!(frame, 1_001);
        let marks = [(); 3].map(|()| mark_id(&first, frame));
        assert_eq!(marks, [1_002, 1_003, 1_004]);
        first.ask(Request::Close).unwrap();
        first.wait_for_end();

        let next = started_at(900, first.files);
        let frame = next.freeze().id;
        assert_eq!(frame, 1_005);
        assert_eq!(mark_id(&next, frame), 1_006);
    }

    struct Connection(UnixStream);

    impl Connection {
        fn to(socket: &Path) -> Self {
            let stream = UnixStream::connect(socket).unwrap();
            stream.set_read_timeout(Some(SOON)).unwrap();
            Self(stream)
        }

        fn ask(&self, id: u64, request: Request) -> Result<Reply> {
            let message = ClientMessage::Request {
                id,
                protocol_version: PROTOCOL_VERSION,
                request,
                comes_back_after_a_cut: false,
            };
            write_message(&mut &self.0, &message, &[]).unwrap();
            loop {
                match read_message(&mut &self.0, MAX_HOST_JSON).unwrap() {
                    Some((ServerMessage::Reply { id: of, result }, _)) if of == id => {
                        return result;
                    }
                    Some(_) => {}
                    None => panic!("the host hung up"),
                }
            }
        }

        fn attach(&self) -> SessionView {
            match self.ask(1, Request::Attach) {
                Ok(Reply::Session(view)) => *view,
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn what_was_made_for_the_page_of_an_ended_host_does_not_reach_the_next_one() {
        let run = short_scratch();
        let socket = run.path().canonicalize().unwrap().join("run/s.sock");
        paths::private_dir(socket.parent().unwrap()).unwrap();
        let insert = |view: &SessionView, text: &str| Request::Input {
            live: view.live,
            event: InputEvent::Insert { text: text.into() },
        };
        let reload = |view: &SessionView| {
            let step = HistoryStep::Reload;
            Request::History { step }.at(view.target)
        };
        let inserted = |stage: &Stage| {
            let calls = stage.browser.cdp.calls_of("Input.insertText");
            let texts = calls.iter().map(|call| call.params["text"].clone());
            texts.collect::<Vec<_>>()
        };

        let first = started_at(1_000, scratch());
        let server = Server::start(first.host.clone(), &socket).unwrap();
        let connection = Connection::to(&socket);
        let seen = connection.attach();
        assert_eq!(
            connection.ask(2, insert(&seen, "on the first")),
            Ok(Reply::Done)
        );
        assert_eq!(inserted(&first), ["on the first"]);
        let made_for_the_first = [insert(&seen, "for the first"), reload(&seen)];
        server.stop().unwrap();
        first.wait_for_end();

        let next = started_at(2_000, first.files);
        let _server = Server::start(next.host.clone(), &socket).unwrap();
        let connection = Connection::to(&socket);
        let shown = connection.attach();
        assert_eq!((&shown.identity, &shown.url), (&seen.identity, &seen.url));
        let calls = next.calls_during(|| {
            for (id, request) in (2..).zip(made_for_the_first) {
                assert_eq!(code(connection.ask(id, request)), ErrorCode::Conflict);
            }
        });
        assert_eq!(calls, []);

        assert_eq!(
            connection.ask(4, insert(&shown, "on the second")),
            Ok(Reply::Done)
        );
        assert_eq!(inserted(&next), ["on the second"]);
        connection.ask(5, reload(&shown)).unwrap();
        assert_eq!(next.browser.cdp.calls_of("Page.reload").len(), 1);
    }

    #[test]
    fn the_ids_of_a_host_that_was_killed_are_not_used_again() {
        let files = scratch();
        let killed = Shots::open(files.path(), 1_000).unwrap();
        for id in 1_001..=1_004 {
            assert_eq!(killed.next_id(), Ok(id));
        }
        drop(killed);
        let next = Shots::open(files.path(), 900).unwrap();
        assert_eq!(next.next_id(), Ok(1_005));
        assert_eq!(next.next_id(), Ok(1_006));
        drop(next);
        let later = Shots::open(files.path(), 5_000).unwrap();
        assert_eq!(later.next_id(), Ok(5_001));
        drop(later);
        std::fs::write(files.path().join(LAST_ID), u64::MAX.to_string()).unwrap();
        let last = Shots::open(files.path(), 900).unwrap();
        assert_eq!(last.next_id().unwrap_err().code, ErrorCode::Storage);
    }

    #[test]
    fn an_id_that_cannot_be_written_down_is_not_given_out() {
        let stage = started_at(1_000, scratch());
        let frame = stage.freeze().id;
        assert_eq!(mark_id(&stage, frame), 1_002);
        let listed = stage.feedback();
        let record = stage.files.path().join(LAST_ID);
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap();
        let button = MarkRequest::Element(Target::Selector("#save".into()));
        for refused in [
            add(frame, region(1.0, 1.0, 5.0, 5.0)),
            add(frame, button),
            Request::Screenshot { full_page: false },
            Request::FeedbackPrompt,
        ] {
            assert_eq!(code(stage.ask(refused)), ErrorCode::Storage);
        }
        assert_eq!(stage.feedback(), listed);
        stage.ask(Request::Unfreeze).unwrap();
        assert_eq!(code(stage.ask(Request::Freeze)), ErrorCode::Storage);
        assert_eq!(stage.view().frozen, None);

        std::fs::remove_dir(&record).unwrap();
        assert_eq!(stage.freeze().id, 1_003);
    }

    #[test]
    fn a_record_without_a_number_refuses_the_start_and_is_named() {
        for written in [&b""[..], b"abc", b"-1", b"\xff", b"1 2"] {
            let files = scratch();
            let record = files.path().join(LAST_ID);
            std::fs::write(&record, written).unwrap();
            let config = Config {
                identity: "/repo".into(),
                file_root: None,
                state: files.path().to_owned(),
                browser: None,
                lease: SOON,
            };
            let launcher = FakeLauncher::new();
            let handed = Box::new(launcher.clone());
            let started = Host::start_within(config, handed, Limits::OF_A_SESSION, now_ms());
            let refused = started.err().unwrap();
            assert_eq!(refused.code, ErrorCode::Storage);
            assert!(refused.message.contains(record.to_str().unwrap()));
            assert!(launcher.asked().is_empty());
            assert_eq!(std::fs::read(&record).unwrap(), written);
        }
    }

    #[test]
    fn a_late_mark_never_lands_on_a_picture_another_widget_froze() {
        let stage = Stage::opened();
        let first = stage.freeze();
        stage.ask(Request::Unfreeze).unwrap();
        stage.open("http://localhost:3000/other");
        let second = stage.freeze();
        assert!(second.id > first.id);
        assert_eq!(second.url, "http://localhost:3000/other");
        let marks = || {
            [
                MarkRequest::Element(Target::Point { x: 1.0, y: 1.0 }),
                region(1.0, 1.0, 5.0, 5.0),
            ]
        };
        let refuse_all = |frame| {
            let calls = stage.calls_during(|| {
                for mark in marks() {
                    assert_eq!(code(stage.ask(add(frame, mark))), ErrorCode::Conflict);
                }
            });
            assert_eq!(calls, []);
            assert_eq!(stage.feedback(), Feedback::default());
        };
        refuse_all(first.id);
        stage.ask(Request::Unfreeze).unwrap();
        refuse_all(second.id);
    }

    #[test]
    fn annotations_outlive_a_restart() {
        let stage = Stage::opened();
        let frame = stage.freeze().id;
        stage.ask(add(frame, region(1.0, 1.0, 5.0, 5.0))).unwrap();
        show_a_page(&stage.launcher.add());
        stage.ask(Request::Restart { browser: None }).unwrap();
        assert_eq!(stage.view().frozen, None);
        assert_eq!(stage.feedback().annotations.len(), 1);
    }

    #[test]
    fn a_prompt_gets_one_annotated_picture_per_frozen_frame() {
        let directory = scratch();
        let stage = Stage::opened();
        for url in [HOME, "http://localhost:3000/other"] {
            stage.open(url);
            let frame = stage.freeze().id;
            stage.ask(add(frame, region(1.0, 1.0, 5.0, 5.0))).unwrap();
            stage.ask(Request::Unfreeze).unwrap();
        }
        let feedback = stage.feedback();
        let shots: Vec<(FrozenFrame, PathBuf)> = feedback
            .frames
            .iter()
            .map(|frame| (frame.clone(), directory.path().join(frame.id.to_string())))
            .collect();
        let draft = PromptDraft {
            revision: 2,
            text: "prompt".into(),
            screenshots: Vec::new(),
            shortened: false,
        };
        let written = write_prompt(
            &feedback,
            &shots,
            |given, named| {
                assert_eq!(given, &feedback);
                assert_eq!(named.len(), 2);
                assert_eq!(named[1], (feedback.frames[1].id, shots[1].1.clone()));
                Ok(draft.clone())
            },
            |frame, marks| {
                assert!(marks.iter().all(|mark| mark.frame == frame.id));
                Ok(format!("{} with {}", frame.id, marks.len()).into_bytes())
            },
        );
        assert_eq!(written, Ok(draft));
        for (frame, path) in &shots {
            let picture = std::fs::read_to_string(path).unwrap();
            assert_eq!(picture, format!("{} with 1", frame.id));
        }
        let refused = write_prompt(
            &feedback,
            &shots,
            |_, _| Err(Error::new(ErrorCode::TooLarge, "3")),
            |_, _| panic!("no picture is drawn for a prompt that does not exist"),
        );
        assert_eq!(refused.unwrap_err().code, ErrorCode::TooLarge);
    }

    fn white(width: u32, height: u32) -> Rgba {
        Rgba {
            width,
            height,
            pixels: vec![255; 4 * width as usize * height as usize],
        }
    }

    fn written_as_png(image: &Rgba) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&image.pixels).unwrap();
        writer.finish().unwrap();
        bytes
    }

    fn read_from_png(path: &std::path::Path) -> Rgba {
        let file = std::io::BufReader::new(std::fs::File::open(path).unwrap());
        let mut reader = png::Decoder::new(file).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        Rgba {
            width: info.width,
            height: info.height,
            pixels,
        }
    }

    #[test]
    fn a_prompt_tells_of_each_mark_and_its_picture_shows_them_where_they_were_made() {
        let directory = scratch();
        let stage = Stage::opened();
        let data = STANDARD.encode(written_as_png(&white(800, 600)));
        let taken = Ok(json!({ "data": data }));
        stage.browser.cdp.answer("Page.captureScreenshot", taken);
        let frozen = stage.freeze();
        assert_eq!((frozen.css_width, frozen.css_height), (400.0, 300.0));
        let button = MarkRequest::Element(Target::Selector("#save".into()));
        let element = annotation(stage.ask(add(frozen.id, button)));
        let region = annotation(stage.ask(add(frozen.id, region(200.0, 150.0, 50.0, 40.0))));
        stage.ask(Request::Unfreeze).unwrap();

        let annotated = directory.path().join("annotated.png");
        let shots = [(frozen.clone(), annotated.clone())];
        let control = Control {
            program: CONTROL.into(),
            repo: "/work".into(),
        };
        let draft = write_prompt(
            &stage.feedback(),
            &shots,
            |feedback, shots| prompt::compose(feedback, shots, &control),
            |frame, marks| {
                let mut image = read_from_png(&frame.path);
                draw_marks(&mut image, frame, marks);
                Ok(written_as_png(&image))
            },
        )
        .unwrap();
        assert_eq!(draft.screenshots, std::slice::from_ref(&annotated));
        assert!(!draft.shortened);
        for told in [
            HOME,
            "#save",
            "<button id=\"save\">保存</button>",
            "display: block",
            annotated.to_str().unwrap(),
        ] {
            assert!(draft.text.contains(told), "{told} in {}", draft.text);
        }
        assert_eq!(draft.text.matches("余白を広げる").count(), 2);

        let image = read_from_png(&annotated);
        assert_eq!((image.width, image.height), (800, 600));
        let is_white = |x: f64, y: f64| {
            let (x, y) = ((2.0 * x) as usize, (2.0 * y) as usize);
            let at = 4 * (y * image.width as usize + x);
            image.pixels[at..at + 4] == [255; 4]
        };
        for mark in [&element, &region] {
            let CssRect {
                x,
                y,
                width,
                height,
            } = mark.mark.rect();
            let (middle, centre) = (x + width / 2.0, y + height / 2.0);
            for (x, y) in [
                (middle, y),
                (middle, y + height),
                (x, centre),
                (x + width, centre),
            ] {
                let near = (-4..=4).map(|by| f64::from(by) / 2.0);
                let mut around = near.flat_map(|by| [(x + by, y), (x, y + by)]);
                assert!(around.any(|(x, y)| !is_white(x, y)), "no edge at {x}, {y}");
            }
            assert!(is_white(middle, centre));
        }
        assert!(is_white(350.0, 250.0));
        assert_eq!(read_from_png(&frozen.path), white(800, 600));
    }

    #[test]
    fn a_prompt_that_is_too_long_is_refused_until_comments_are_deleted() {
        let stage = Stage::opened();
        let frame = stage.freeze().id;
        let marks: Vec<u64> = (0..MAX_ANNOTATIONS)
            .map(|_| {
                let long = Request::FeedbackAdd {
                    frame,
                    mark: region(1.0, 1.0, 5.0, 5.0),
                    comment: "𠮷".repeat(MAX_COMMENT_CHARS),
                };
                annotation(stage.ask(long)).id
            })
            .collect();
        assert_eq!(
            code(stage.ask(Request::FeedbackPrompt)),
            ErrorCode::TooLarge
        );
        for &id in &marks[2..] {
            stage.ask(Request::FeedbackDelete { id }).unwrap();
        }
        let reply = stage.ask(Request::FeedbackPrompt);
        assert_ne!(reply.map_err(|error| error.code), Err(ErrorCode::TooLarge));
    }

    const HOLDS_THE_FIRST: &str = "DOM.getOuterHTML";
    const HOLDS_THE_SECOND: &str = "DOM.getDocument";

    fn button_with(frame: u64, comment: &str) -> Request {
        Request::FeedbackAdd {
            frame,
            mark: MarkRequest::Element(Target::Selector("#save".into())),
            comment: comment.into(),
        }
    }

    fn region_with(frame: u64, comment: &str) -> Request {
        Request::FeedbackAdd {
            frame,
            mark: region(1.0, 1.0, 5.0, 5.0),
            comment: comment.into(),
        }
    }

    fn marking_within(limits: Limits) -> (Stage, u64) {
        let stage = Stage::set(Setting {
            limits,
            ..Default::default()
        });
        stage.open(HOME);
        let data = STANDARD.encode(written_as_png(&white(800, 600)));
        let taken = Ok(json!({ "data": data }));
        stage.browser.cdp.answer("Page.captureScreenshot", taken);
        let frame = stage.freeze().id;
        (stage, frame)
    }

    struct Ordered {
        stage: Stage,
        frame: u64,
        marks: [Receiver<Result<Answer>>; 2],
        prompt: Receiver<Result<Answer>>,
    }

    impl Ordered {
        fn behind_two_marks(first_of_all: Option<&str>, limits: Limits) -> Self {
            let (stage, frame) = marking_within(limits);
            if let Some(comment) = first_of_all {
                stage.ask(region_with(frame, comment)).unwrap();
            }
            let cdp = &stage.browser.cdp;
            let looked_up = cdp.calls_of(HOLDS_THE_FIRST).len();
            cdp.hold(HOLDS_THE_FIRST);
            let marks =
                ["甲を直す", "乙を直す"].map(|comment| stage.later(button_with(frame, comment)));
            stage.wait_for_calls(HOLDS_THE_FIRST, looked_up + 1);
            let prompt = stage.later(Request::FeedbackPrompt);
            stage.settle();
            Self {
                stage,
                frame,
                marks,
                prompt,
            }
        }

        fn waits(&self) {
            self.stage.settle();
            let answered = self.prompt.recv_timeout(Duration::from_millis(100));
            assert!(answered.is_err(), "{:?}", answered.map(|_| "a prompt"));
        }

        fn end_the_first(&self) {
            self.stage.browser.cdp.hold(HOLDS_THE_SECOND);
            self.stage.browser.cdp.release(HOLDS_THE_FIRST);
            annotation(wait_for(&self.marks[0]).map(|answer| answer.reply));
        }

        fn end_the_second(&self) {
            self.stage.browser.cdp.release(HOLDS_THE_SECOND);
            annotation(wait_for(&self.marks[1]).map(|answer| answer.reply));
        }

        fn tells(&self, revision: u64, comments: &[&str]) {
            let Ok(Reply::Prompt(draft)) = wait_for(&self.prompt).map(|answer| answer.reply) else {
                panic!("no prompt");
            };
            assert_eq!(draft.revision, revision);
            assert_eq!(draft.text.matches("を直す").count(), comments.len());
            for comment in comments {
                assert!(draft.text.contains(comment), "{comment} in {}", draft.text);
            }
        }
    }

    #[test]
    fn a_prompt_holds_every_mark_that_was_asked_for_before_it() {
        for first_of_all in [Some("最初を直す"), None] {
            let ordered = Ordered::behind_two_marks(first_of_all, Limits::default());
            ordered.waits();
            ordered.end_the_first();
            ordered.waits();
            ordered.end_the_second();
            let comments: Vec<&str> = first_of_all
                .into_iter()
                .chain(["甲を直す", "乙を直す"])
                .collect();
            ordered.tells(comments.len() as u64, &comments);
        }
    }

    #[test]
    fn a_prompt_goes_on_without_a_mark_that_is_refused_or_takes_too_long() {
        let short = Limits {
            answer: Duration::from_millis(1_500),
            ..Limits::default()
        };
        for (limits, is_late) in [(Limits::default(), false), (short, true)] {
            let ordered = Ordered::behind_two_marks(Some("最初を直す"), limits);
            ordered.end_the_first();
            ordered.waits();
            let cdp = &ordered.stage.browser.cdp;
            if !is_late {
                let gone = Error::new(ErrorCode::NotFound, "gone");
                cdp.answer(HOLDS_THE_SECOND, Err(gone));
                cdp.release(HOLDS_THE_SECOND);
            }
            let refused = wait_for(&ordered.marks[1]).unwrap_err().code;
            assert_eq!(refused == ErrorCode::Timeout, is_late);
            ordered.tells(2, &["最初を直す", "甲を直す"]);
        }
    }

    #[test]
    fn a_prompt_behind_marks_that_are_all_refused_says_that_there_is_none() {
        let ordered = Ordered::behind_two_marks(None, Limits::default());
        ordered.waits();
        ordered.stage.ask(Request::Unfreeze).unwrap();
        for mark in &ordered.marks {
            assert_eq!(wait_for(mark).unwrap_err().code, ErrorCode::Conflict);
        }
        let error = wait_for(&ordered.prompt).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(error.message, "注釈がありません");
    }

    #[test]
    fn a_mark_that_comes_after_a_prompt_does_not_hold_it_back() {
        let ordered = Ordered::behind_two_marks(Some("最初を直す"), Limits::default());
        let (stage, cdp) = (&ordered.stage, &ordered.stage.browser.cdp);
        let third = stage.later(button_with(ordered.frame, "丙を直す"));
        stage.settle();
        ordered.end_the_first();
        ordered.waits();
        cdp.hold(HOLDS_THE_FIRST);
        let looked_up = cdp.calls_of(HOLDS_THE_FIRST).len();
        cdp.release(HOLDS_THE_SECOND);
        stage.wait_for_calls(HOLDS_THE_FIRST, looked_up + 1);
        ordered.waits();
        cdp.hold(HOLDS_THE_SECOND);
        cdp.release(HOLDS_THE_FIRST);
        ordered.tells(3, &["最初を直す", "甲を直す", "乙を直す"]);
        assert!(third.try_recv().is_err());
        cdp.release(HOLDS_THE_SECOND);
        annotation(wait_for(&third).map(|answer| answer.reply));
    }

    #[test]
    fn a_question_about_an_element_does_not_hold_a_prompt_back() {
        let (stage, frame) = marking_within(Limits::default());
        stage.ask(region_with(frame, "最初を直す")).unwrap();
        stage.browser.cdp.hold(HOLDS_THE_FIRST);
        let inspected = stage.later(Request::Inspect {
            target: Target::Selector("#save".into()),
        });
        stage.settle();
        let prompt = stage.ask(Request::FeedbackPrompt);
        assert!(matches!(prompt, Ok(Reply::Prompt(draft)) if draft.revision == 1));
        assert!(inspected.try_recv().is_err());
    }

    #[test]
    fn a_prompt_that_waits_for_marks_is_refused_when_the_session_ends() {
        let ordered = Ordered::behind_two_marks(Some("最初を直す"), Limits::default());
        ordered.waits();
        ordered.stage.ask(Request::Close).unwrap();
        let ended = [&ordered.marks[0], &ordered.marks[1], &ordered.prompt];
        for refused in ended.map(|answered| wait_for(answered).unwrap_err()) {
            assert_eq!(refused.code, ErrorCode::Unavailable);
        }
    }

    #[test]
    fn a_prompt_goes_on_with_what_is_stored_when_the_browser_is_gone() {
        for restarts in [false, true] {
            let ordered = Ordered::behind_two_marks(Some("最初を直す"), Limits::default());
            ordered.end_the_first();
            ordered.waits();
            if restarts {
                show_a_page(&ordered.stage.launcher.add());
                let restart = Request::Restart { browser: None };
                ordered.stage.ask(restart).unwrap();
            } else {
                ordered.stage.browser.process.exit("signal 9");
            }
            assert!(wait_for(&ordered.marks[1]).is_err());
            ordered.tells(2, &["最初を直す", "甲を直す"]);
        }
    }

    #[test]
    fn only_the_newest_pictures_and_those_in_use_are_kept() {
        let stage = Stage::opened();
        let frozen = stage.freeze();
        stage
            .ask(add(frozen.id, region(1.0, 1.0, 5.0, 5.0)))
            .unwrap();
        stage.ask(Request::Unfreeze).unwrap();
        for _ in 0..MAX_SHOTS + 5 {
            stage.ask(Request::Screenshot { full_page: false }).unwrap();
        }
        let shots = stage.files.path().join("shots");
        assert_eq!(std::fs::read_dir(shots).unwrap().count(), MAX_SHOTS + 1);
        assert!(frozen.path.exists());
    }

    #[test]
    fn a_viewport_outside_its_limits_is_refused_and_changes_nothing() {
        let stage = Stage::opened();
        let calls = stage.calls_during(|| {
            for viewport in [
                Viewport {
                    width: 100_000,
                    ..Viewport::DESKTOP
                },
                Viewport {
                    mobile: true,
                    ..Viewport::DESKTOP
                },
            ] {
                let request = Request::SetViewport { viewport };
                assert_eq!(code(stage.ask(request)), ErrorCode::InvalidRequest);
            }
            for (width, height) in [(Some(199), None), (None, Some(2161))] {
                let request = Request::Resize { width, height };
                assert_eq!(code(stage.ask(request)), ErrorCode::InvalidRequest);
            }
        });
        assert_eq!(calls, []);
        assert_eq!(stage.view().viewport, Viewport::DESKTOP);
    }

    const RESIZES: &str = "Emulation.setDeviceMetricsOverride";

    fn width(width: u32) -> Request {
        Request::Resize {
            width: Some(width),
            height: None,
        }
    }

    fn height(height: u32) -> Request {
        Request::Resize {
            width: None,
            height: Some(height),
        }
    }

    fn shown_size(reply: Result<Reply>) -> Viewport {
        let Ok(Reply::Session(view)) = reply else {
            panic!("{reply:?}")
        };
        view.viewport
    }

    fn sizes_asked(stage: &Stage) -> Vec<(u64, u64)> {
        let asked = stage.browser.cdp.calls_of(RESIZES);
        let side = |params: &serde_json::Value, name: &str| params[name].as_u64().unwrap();
        asked
            .iter()
            .map(|call| (side(&call.params, "width"), side(&call.params, "height")))
            .collect()
    }

    #[test]
    fn a_change_of_size_is_answered_with_the_session_that_has_it() {
        let stage = Stage::opened();
        let before = stage.view().revision;
        let reply = stage.ask(Request::SetViewport {
            viewport: Viewport::MOBILE,
        });
        assert_eq!(shown_size(reply), Viewport::MOBILE);
        let Ok(Reply::Session(view)) = stage.ask(width(500)) else {
            panic!("no session")
        };
        assert_eq!(view.viewport, Viewport::custom(500, 844).unwrap());
        assert!(view.revision > before);
    }

    #[test]
    fn a_width_and_a_height_changed_before_any_answer_both_count() {
        let stage = Stage::opened();
        stage.browser.cdp.hold(RESIZES);
        let changes = [stage.later(width(500)), stage.later(height(600))];
        stage.settle();
        assert_eq!(sizes_asked(&stage)[1..], [(500, 800), (500, 600)]);
        stage.browser.cdp.release(RESIZES);
        let [_, last] = changes.map(|change| wait_for(&change).map(|answer| answer.reply));
        let size = Viewport::custom(500, 600).unwrap();
        assert_eq!(shown_size(last), size);
        assert_eq!(stage.view().viewport, size);
    }

    #[test]
    fn a_side_that_a_window_did_not_touch_stays_as_another_window_set_it() {
        let stage = Stage::opened();
        stage.browser.cdp.hold(RESIZES);
        let changes = [width(500), width(520), width(700), height(600)];
        let changes = changes.map(|change| stage.later(change));
        stage.settle();
        assert_eq!(sizes_asked(&stage).last(), Some(&(700, 600)));
        stage.browser.cdp.release(RESIZES);
        for change in changes {
            wait_for(&change).unwrap();
        }
        assert_eq!(stage.view().viewport, Viewport::custom(700, 600).unwrap());
    }

    #[test]
    fn a_resize_without_a_side_makes_the_present_size_a_custom_one() {
        let stage = Stage::opened();
        let viewport = Viewport::MOBILE;
        stage.ask(Request::SetViewport { viewport }).unwrap();
        let reply = stage.ask(Request::Resize {
            width: None,
            height: None,
        });
        let shown = shown_size(reply);
        assert_eq!((shown.width, shown.height), (390, 844));
        assert!(shown.custom && !shown.mobile);
        let asked = stage.browser.cdp.calls_of(RESIZES);
        assert_eq!(asked.last().unwrap().params["mobile"], false);
    }

    #[test]
    fn a_resize_after_a_refusal_goes_on_from_the_size_the_browser_has() {
        let stage = Stage::opened();
        refuse_the_next_viewport(&stage.browser);
        assert_eq!(code(stage.ask(width(500))), ErrorCode::Unavailable);
        assert_eq!(
            shown_size(stage.ask(height(600))),
            Viewport::custom(1280, 600).unwrap()
        );

        stage.browser.cdp.hold(RESIZES);
        refuse_the_next_viewport(&stage.browser);
        let refused = stage.later(width(700));
        let taken = stage.later(width(700));
        stage.settle();
        stage.browser.cdp.release(RESIZES);
        assert_eq!(wait_for(&refused).unwrap_err().code, ErrorCode::Unavailable);
        wait_for(&taken).unwrap();
        assert_eq!(
            shown_size(stage.ask(height(500))),
            Viewport::custom(700, 500).unwrap()
        );
    }

    struct NewestSizeAnsweredFirst {
        cdp: FakeCdp,
        sizes: Vec<CallId>,
        ready: Vec<CdpSignal>,
    }

    impl NewestSizeAnsweredFirst {
        fn holds_a_size(&self) -> bool {
            matches!(self.ready.last(), Some(CdpSignal::Answer { id, .. }) if self.sizes.contains(id))
        }
    }

    impl Cdp for NewestSizeAnsweredFirst {
        fn share(&self) -> Box<dyn Cdp> {
            self.cdp.share()
        }

        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
            let id = self.cdp.send(session, method, params)?;
            if method == RESIZES {
                self.sizes.push(id);
            }
            Ok(id)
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
            if self.ready.is_empty() {
                self.ready.extend(self.cdp.next(wait));
                while self.holds_a_size()
                    && let Some(signal) = self.cdp.next(Duration::ZERO)
                {
                    self.ready.push(signal);
                }
            }
            self.ready.pop()
        }

        fn heard(&self) -> u64 {
            self.cdp.heard()
        }
    }

    struct LaunchesNewestSizeFirst(FakeBrowser);

    impl Launcher for LaunchesNewestSizeFirst {
        fn launch(&mut self, _browser: Option<&std::path::Path>) -> Result<Launched> {
            Ok(Launched {
                cdp: Box::new(NewestSizeAnsweredFirst {
                    cdp: self.0.cdp.clone(),
                    sizes: Vec::new(),
                    ready: Vec::new(),
                }),
                process: Box::new(self.0.process.clone()),
                product: "FakeChrome/1.0".into(),
            })
        }
    }

    #[test]
    fn a_late_answer_to_an_earlier_resize_does_not_undo_a_later_one() {
        let desktop = || Request::SetViewport {
            viewport: Viewport::DESKTOP,
        };
        let neither_side = || Request::Resize {
            width: None,
            height: None,
        };
        let same_size = Viewport::custom(1280, 800).unwrap();
        let wide = |height| Viewport::custom(700, height).unwrap();
        let refused = || Err(Error::new(ErrorCode::Unavailable, "not supported"));
        for (earlier, later, answers, ends_at) in [
            (
                desktop(),
                neither_side(),
                [Ok(json!({})), Ok(json!({}))],
                same_size,
            ),
            (
                width(500),
                width(700),
                [Ok(json!({})), Ok(json!({}))],
                wide(844),
            ),
            (
                desktop(),
                width(700),
                [Ok(json!({})), refused()],
                Viewport::DESKTOP,
            ),
            (desktop(), width(700), [refused(), Ok(json!({}))], wide(800)),
        ] {
            let case = format!("{earlier:?}, {later:?}, {answers:?}");
            let browser = FakeBrowser::default();
            show_a_page(&browser);
            let launcher = Box::new(LaunchesNewestSizeFirst(browser.clone()));
            let stage = Stage::raise_with(launcher, browser, Setting::default());
            stage.until(|view| view.phase == Phase::Ready);
            stage.open(HOME);
            let viewport = Viewport::MOBILE;
            stage.ask(Request::SetViewport { viewport }).unwrap();
            stage.host.attach(Outbox::new());
            stage.wait_for_calls("Page.startScreencast", 1);

            stage.browser.cdp.hold(RESIZES);
            let are_taken = answers.each_ref().map(|answer| answer.is_ok());
            for answer in answers {
                stage.browser.cdp.answer_once(RESIZES, answer);
            }
            let asked = [stage.later(earlier), stage.later(later)];
            stage.settle();
            let calls = stage.calls_during(|| stage.browser.cdp.release(RESIZES));
            for (asked, is_taken) in asked.iter().zip(are_taken) {
                let answered = wait_for(asked).map(|answer| answer.reply);
                assert_eq!(answered.is_ok(), is_taken, "{case}");
                if is_taken {
                    assert_eq!(shown_size(answered), ends_at, "{case}");
                }
            }
            assert_eq!(stage.view().viewport, ends_at, "{case}");
            assert_eq!(methods(&calls), ["Page.startScreencast"], "{case}");
            assert_eq!(calls[0].params["maxWidth"], ends_at.width, "{case}");
            let next = shown_size(stage.ask(height(600)));
            assert_eq!(
                next,
                Viewport::custom(ends_at.width, 600).unwrap(),
                "{case}"
            );
        }
    }

    struct FirstSizeUnanswered {
        cdp: FakeCdp,
        is_kept_back: Arc<AtomicBool>,
        first: Option<CallId>,
        answer: Option<CdpSignal>,
    }

    impl Cdp for FirstSizeUnanswered {
        fn share(&self) -> Box<dyn Cdp> {
            self.cdp.share()
        }

        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
            let id = self.cdp.send(session, method, params)?;
            if method == RESIZES && self.is_kept_back.load(Ordering::Relaxed) {
                self.first.get_or_insert(id);
            }
            Ok(id)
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
            if !self.is_kept_back.load(Ordering::Relaxed) && self.answer.is_some() {
                return self.answer.take();
            }
            let signal = self.cdp.next(wait)?;
            if matches!(&signal, CdpSignal::Answer { id, .. } if Some(*id) == self.first) {
                self.answer = Some(signal);
                return None;
            }
            Some(signal)
        }

        fn heard(&self) -> u64 {
            self.cdp.heard()
        }
    }

    struct LaunchesFirstSizeUnanswered(FakeBrowser, Arc<AtomicBool>);

    impl Launcher for LaunchesFirstSizeUnanswered {
        fn launch(&mut self, _browser: Option<&std::path::Path>) -> Result<Launched> {
            Ok(Launched {
                cdp: Box::new(FirstSizeUnanswered {
                    cdp: self.0.cdp.clone(),
                    is_kept_back: self.1.clone(),
                    first: None,
                    answer: None,
                }),
                process: Box::new(self.0.process.clone()),
                product: "FakeChrome/1.0".into(),
            })
        }
    }

    fn open_at(viewport: Viewport) -> Request {
        Request::Open {
            url: HOME.into(),
            viewport: Some(viewport),
        }
    }

    #[test]
    fn a_refused_size_counts_for_nothing_while_an_earlier_one_is_unanswered() {
        let (earlier, refused) = (Viewport::MOBILE, Viewport::TABLET);
        let resize = |viewport| Request::SetViewport { viewport };
        for (next, sent, ends_at) in [
            (
                open_at(refused),
                &[RESIZES, "Page.navigate"] as &[_],
                refused,
            ),
            (
                open_at(earlier),
                &[RESIZES, "Page.navigate"] as &[_],
                earlier,
            ),
            (resize(refused), &[RESIZES] as &[_], refused),
            (
                height(600),
                &[RESIZES] as &[_],
                Viewport::custom(390, 600).unwrap(),
            ),
            (
                width(500),
                &[RESIZES] as &[_],
                Viewport::custom(500, 844).unwrap(),
            ),
        ] {
            let case = format!("{next:?}");
            let browser = FakeBrowser::default();
            show_a_page(&browser);
            let is_kept_back = Arc::new(AtomicBool::new(false));
            let launcher = LaunchesFirstSizeUnanswered(browser.clone(), is_kept_back.clone());
            let stage = Stage::raise_with(Box::new(launcher), browser, Setting::default());
            stage.until(|view| view.phase == Phase::Ready);
            stage.open(HOME);
            stage.host.attach(Outbox::new());
            stage.wait_for_calls("Page.startScreencast", 1);

            is_kept_back.store(true, Ordering::Relaxed);
            let unanswered = stage.later(resize(earlier));
            stage.settle();
            refuse_the_next_viewport(&stage.browser);
            let reply = stage.ask(resize(refused));
            assert_eq!(code(reply), ErrorCode::Unavailable, "{case}");
            assert_eq!(stage.view().viewport, Viewport::DESKTOP, "{case}");

            let calls = stage.calls_during(|| {
                stage.ask(next).unwrap();
            });
            assert_eq!(methods(&calls), sent, "{case}");
            assert_eq!(calls[0].params["width"], ends_at.width, "{case}");
            assert_eq!(calls[0].params["height"], ends_at.height, "{case}");

            let calls = stage.calls_during(|| {
                is_kept_back.store(false, Ordering::Relaxed);
                wait_for(&unanswered).unwrap();
            });
            assert_eq!(stage.view().viewport, ends_at, "{case}");
            assert_eq!(methods(&calls), ["Page.startScreencast"], "{case}");
            assert_eq!(calls[0].params["maxWidth"], ends_at.width, "{case}");
        }
    }

    #[test]
    fn an_open_does_not_rely_on_a_size_the_browser_may_still_refuse() {
        let stage = Stage::opened();
        let viewport = Viewport::MOBILE;
        stage.browser.cdp.hold(RESIZES);
        refuse_the_next_viewport(&stage.browser);
        let refused = stage.later(Request::SetViewport { viewport });
        let opened = stage.later(open_at(viewport));
        stage.settle();
        stage.browser.cdp.release(RESIZES);
        assert_eq!(wait_for(&refused).unwrap_err().code, ErrorCode::Unavailable);
        wait_for(&opened).unwrap();
        stage.settle();
        assert_eq!(stage.view().viewport, viewport);
        assert_eq!(metrics(&stage.browser), [1280, 390, 390]);
    }

    #[test]
    fn a_size_changed_without_a_running_page_is_kept_for_the_next_start() {
        let stage = Stage::opened();
        stage.browser.process.exit("killed");
        stage.until(|view| matches!(view.phase, Phase::Crashed { .. }));
        assert_eq!(
            shown_size(stage.ask(width(500))),
            Viewport::custom(500, 800).unwrap()
        );
        let size = Viewport::custom(500, 600).unwrap();
        assert_eq!(shown_size(stage.ask(height(600))), size);
        let next = stage.launcher.add();
        show_a_page(&next);
        stage.ask(Request::Restart { browser: None }).unwrap();
        assert_eq!(metrics(&next), [500]);
        assert_eq!(next.cdp.calls_of(RESIZES)[0].params["height"], 600);
        assert_eq!(stage.view().viewport, size);
    }

    fn metrics(browser: &FakeBrowser) -> Vec<u64> {
        browser
            .cdp
            .calls_of("Emulation.setDeviceMetricsOverride")
            .iter()
            .map(|call| call.params["width"].as_u64().unwrap())
            .collect()
    }

    fn refuse_the_next_viewport(browser: &FakeBrowser) {
        browser.cdp.answer_once(
            "Emulation.setDeviceMetricsOverride",
            Err(Error::new(ErrorCode::Unavailable, "not supported")),
        );
    }

    #[test]
    fn a_viewport_the_browser_refuses_is_not_shown_and_is_asked_for_again() {
        let stage = Stage::opened();
        let viewport = Viewport::MOBILE;
        let open = |viewport| {
            stage.ask(Request::Open {
                url: HOME.into(),
                viewport,
            })
        };
        refuse_the_next_viewport(&stage.browser);
        assert_eq!(
            code(stage.ask(Request::SetViewport { viewport })),
            ErrorCode::Unavailable
        );
        assert_eq!(stage.view().viewport, Viewport::DESKTOP);

        refuse_the_next_viewport(&stage.browser);
        let Ok(Reply::Session(view)) = open(Some(viewport)) else {
            panic!("no session")
        };
        assert_eq!(view.viewport, Viewport::DESKTOP);
        assert!(stage.notices().iter().any(|n| n.contains("not supported")));

        open(Some(viewport)).unwrap();
        assert_eq!(stage.view().viewport, viewport);
        open(Some(viewport)).unwrap();
        open(None).unwrap();
        assert_eq!(metrics(&stage.browser), [1280, 390, 390, 390]);
    }

    #[test]
    fn a_viewport_is_shown_once_the_browser_has_taken_it() {
        let stage = Stage::opened();
        let method = "Emulation.setDeviceMetricsOverride";
        stage.browser.cdp.hold(method);
        let viewport = Viewport::MOBILE;
        let resized = stage.later(Request::SetViewport { viewport });
        stage.wait_for_calls(method, 2);
        stage.settle();
        assert_eq!(stage.view().viewport, Viewport::DESKTOP);
        assert!(resized.try_recv().is_err());
        stage.browser.cdp.release(method);
        wait_for(&resized).unwrap();
        assert_eq!(stage.view().viewport, viewport);
    }

    #[test]
    fn a_viewport_chosen_while_the_browser_starts_is_shown_only_if_it_is_taken() {
        for (is_taken, shown) in [(true, Viewport::TABLET), (false, Viewport::DESKTOP)] {
            let launcher = FakeLauncher::new();
            let browser = launcher.add();
            show_a_page(&browser);
            browser.cdp.hold("Target.getTargets");
            let stage = Stage::raise(launcher, browser, Setting::default());
            stage.wait_for_calls("Target.getTargets", 1);
            let viewport = Viewport::TABLET;
            stage.ask(Request::SetViewport { viewport }).unwrap();
            let answered = AtomicBool::new(false);
            stage
                .browser
                .cdp
                .answer_with("Emulation.setDeviceMetricsOverride", move |_| {
                    if answered.swap(true, Ordering::Relaxed) && !is_taken {
                        Err(Error::new(ErrorCode::Unavailable, "not supported"))
                    } else {
                        Ok(json!({}))
                    }
                });
            stage.browser.cdp.release("Target.getTargets");
            stage.until(|view| view.phase == Phase::Ready);
            stage.settle();
            assert_eq!(stage.view().viewport, shown);
            assert_eq!(metrics(&stage.browser), [1280, 820]);
        }
    }

    #[test]
    fn an_open_that_another_one_replaced_says_so_and_a_refused_one_does_not() {
        let open = |path: &str| Request::Open {
            url: format!("http://localhost:3000/{path}"),
            viewport: None,
        };
        for held in ["Target.getTargets", "Page.navigate"] {
            let launcher = FakeLauncher::new();
            let browser = launcher.add();
            show_a_page(&browser);
            browser.cdp.hold(held);
            let stage = Stage::raise(launcher, browser, Setting::default());
            if held == "Page.navigate" {
                stage.until(|view| view.phase == Phase::Ready);
            }
            let before = stage.view().target;
            let older = stage.later(open("older"));
            let newer = stage.later(open("newer"));
            let answer = wait_for(&older).unwrap_err();
            assert_eq!(answer, replaced_by_another_open(), "{held}");
            stage.browser.cdp.release(held);
            wait_for(&newer).unwrap();
            assert!(stage.view().target >= before + 2, "{held}");
        }

        let stage = Stage::opened();
        stage.freeze();
        let before = stage.view().target;
        let refused = stage.ask(open("refused")).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
        assert_ne!(refused, replaced_by_another_open());
        assert_eq!(stage.view().target, before);
    }

    #[test]
    fn the_address_shown_has_no_secret_and_stands_for_the_real_one_under_its_number() {
        let real = "http://me:pw-dummy@localhost:3000/?token=tok-dummy&page=2";
        let stage = Stage::opened();
        let outbox = Outbox::new();
        stage.host.attach(outbox.clone());
        let open = |url: &str| Request::Open {
            url: url.to_owned(),
            viewport: None,
        };
        let replied = match stage.ask(open(real)) {
            Ok(Reply::Session(view)) => *view,
            other => panic!("{other:?}"),
        };
        stage.commit(real);
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        let shown = stage.until(|view| view.load == Load::Loaded);
        let sent = std::iter::from_fn(|| outbox.next(Duration::ZERO));
        let mut views = vec![replied, shown.clone()];
        views.extend(sent.filter_map(|outgoing| match outgoing {
            Outgoing::Session(view) => Some(*view),
            _ => None,
        }));
        assert!(views.len() > 2);
        for view in &views {
            let json = serde_json::to_string(view).unwrap();
            assert!(!json.contains("dummy"), "{json}");
        }
        assert!(shown.url.contains("page=2"), "{}", shown.url);

        stage.ask(open(&shown.url).at(shown.target)).unwrap();
        let navigations = stage.browser.cdp.calls_of("Page.navigate");
        assert_eq!(navigations.last().unwrap().params["url"], real);

        let second = stage.launcher.add();
        show_a_page(&second);
        stage.ask(Request::Restart { browser: None }).unwrap();
        let navigations = second.cdp.wait_for_calls("Page.navigate", 1, SOON);
        assert_eq!(navigations[0].params["url"], real);
    }

    fn picture_of(width: u32, height: u32) -> Value {
        let picture = Rgba {
            width,
            height,
            pixels: vec![200; (width * height * 4) as usize],
        };
        json!({
            "data": STANDARD.encode(crate::jpeg::encode(&picture)),
            "sessionId": 1,
            "metadata": {"deviceWidth": width, "deviceHeight": height, "pageScaleFactor": 1.0},
        })
    }

    fn scrolled_by(mut picture: Value, y: f64) -> Value {
        picture["metadata"]["scrollOffsetY"] = json!(y);
        picture
    }

    fn film(stage: &Stage) {
        let viewport = Viewport::custom(320, 200).unwrap();
        stage.ask(Request::SetViewport { viewport }).unwrap();
        stage.settle();
        let casts = stage.browser.cdp.calls_of("Page.startScreencast").len();
        let started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.wait_for_calls("Page.startScreencast", casts + 1);
        stage.emit(PAGE, "Page.screencastFrame", picture_of(320, 200));
        assert_eq!(wait_for(&started).unwrap().reply, Reply::Done);
    }

    fn recorded(stage: &Stage, stills: u32) -> crate::model::Recording {
        match stage.ask_from_shell(Request::RecordStop {
            stills,
            annotated: true,
        }) {
            Ok(Reply::Recording(recording)) => recording,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_recording_begins_with_the_first_picture_and_casts_only_until_it_is_stopped() {
        use crate::model::{RecordingEnd, RecordingState};

        let stage = Stage::opened();
        assert_eq!(stage.view().recording, None);
        assert_eq!(
            code(stage.ask_from_shell(Request::RecordStop {
                stills: 0,
                annotated: false,
            })),
            ErrorCode::NotFound
        );
        film(&stage);
        assert_eq!(stage.view().recording, Some(RecordingState::Running));
        assert_eq!(
            code(stage.ask_from_shell(Request::RecordStart)),
            ErrorCode::Conflict
        );
        thread::sleep(Duration::from_millis(60));
        stage.emit(PAGE, "Page.screencastFrame", picture_of(320, 200));
        stage.wait_for_calls("Page.screencastFrameAck", 2);

        let recording = recorded(&stage, 2);
        assert_eq!((recording.width, recording.height), (320, 200));
        assert_eq!(recording.ended, RecordingEnd::Stopped);
        assert_eq!(recording.frames, 2);
        assert_eq!(recording.stills.len(), 2);
        let movie = crate::movie::Movie::open(&recording.path).unwrap();
        assert_eq!(movie.frames(), 2);
        assert_eq!(movie.end_ms(), recording.duration_ms);
        for still in &recording.stills {
            let jpeg = std::fs::read(&still.path).unwrap();
            assert_eq!(frame::jpeg_size(&jpeg).unwrap(), (320, 200));
        }
        stage.wait_for_calls("Page.stopScreencast", 1);
        assert_eq!(stage.view().recording, None);
    }

    #[test]
    fn a_recording_beside_a_window_begins_with_what_the_window_shows() {
        let stage = Stage::opened();
        let viewport = Viewport::custom(320, 200).unwrap();
        stage.ask(Request::SetViewport { viewport }).unwrap();
        let window = stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        stage.emit(PAGE, "Page.screencastFrame", picture_of(320, 200));
        stage.wait_for_calls("Page.screencastFrameAck", 1);
        stage.ask_from_shell(Request::RecordStart).unwrap();
        stage.host.detach(window);
        stage.settle();
        assert!(stage.browser.cdp.calls_of("Page.stopScreencast").is_empty());
        assert_eq!(recorded(&stage, 0).frames, 1);
        stage.wait_for_calls("Page.stopScreencast", 1);
    }

    #[test]
    fn a_recording_ends_where_the_size_changes_and_keeps_what_came_before() {
        use crate::model::{RecordingEnd, RecordingState};

        let stage = Stage::opened();
        film(&stage);
        stage.emit(PAGE, "Page.screencastFrame", picture_of(200, 320));
        stage.until(|view| view.recording == Some(RecordingState::Ended));
        stage.wait_for_calls("Page.stopScreencast", 1);
        let recording = recorded(&stage, 0);
        assert_eq!(recording.ended, RecordingEnd::Resized);
        assert_eq!((recording.width, recording.height), (320, 200));
    }

    #[test]
    fn a_session_that_ends_leaves_no_unfinished_recording() {
        let stage = Stage::opened();
        film(&stage);
        let recordings = stage.files.path().join("recordings");
        assert_eq!(std::fs::read_dir(&recordings).unwrap().count(), 1);
        stage.ask_from_shell(Request::Close).unwrap();
        assert_eq!(std::fs::read_dir(&recordings).unwrap().count(), 0);
    }

    #[test]
    fn a_recording_tells_when_notes_and_clicks_came_and_when_a_box_no_longer_fits() {
        let stage = Stage::opened();
        let note = |text: &str, selector: Option<&str>| Request::NoteAdd {
            text: text.into(),
            selector: selector.map(str::to_owned),
        };
        stage.ask_from_shell(note("開いた", None)).unwrap();
        film(&stage);
        let Ok(Reply::Notes(notes)) = stage.ask_from_shell(note("押す", Some("#save"))) else {
            panic!("the note was not added");
        };
        assert!(notes[0].rect.is_none() && notes[1].rect.is_some());
        stage
            .ask_from_shell(Request::Click {
                accept_dialog: None,
                target: Target::Point { x: 12.0, y: 34.0 },
                button: crate::wire::Button::Left,
                count: 1,
            })
            .unwrap();
        thread::sleep(Duration::from_millis(400));
        let scrolled = scrolled_by(picture_of(320, 200), 50.0);
        stage.emit(PAGE, "Page.screencastFrame", scrolled);
        stage.wait_for_calls("Page.screencastFrameAck", 2);
        stage.ask_from_shell(Request::NotesClear).unwrap();

        let recording = recorded(&stage, 0);
        let story = story_of(&recording);
        let scenes = story.scenes.iter().map(|scene| {
            let boxes = scene.notes.iter().filter(|note| note.rect.is_some());
            (scene.notes.len(), boxes.count())
        });
        assert_eq!(scenes.collect::<Vec<_>>(), [(1, 0), (2, 1), (2, 0), (0, 0)]);
        assert!(story.scenes.iter().all(|scene| scene.css_width == 320.0));
        let [click] = &story.clicks[..] else {
            panic!("{:?}", story.clicks);
        };
        assert_eq!((click.x, click.y), (12.0, 34.0));
    }

    #[test]
    fn another_document_takes_the_box_off_a_note_and_leaves_its_text() {
        let stage = Stage::opened();
        let add = Request::NoteAdd {
            text: "保存".into(),
            selector: Some("#save".into()),
        };
        stage.ask_from_shell(add).unwrap();
        stage.open("http://localhost:3000/next");
        let Ok(Reply::Notes(notes)) = stage.ask_from_shell(Request::Notes) else {
            panic!("no notes");
        };
        assert_eq!(
            notes,
            [Note {
                text: "保存".into(),
                selector: None,
                wants_a_box: true,
                rect: None
            }]
        );
    }

    fn note(text: &str, selector: Option<&str>) -> Request {
        Request::NoteAdd {
            text: text.into(),
            selector: selector.map(str::to_owned),
        }
    }

    fn story_of(recording: &crate::model::Recording) -> crate::model::Story {
        serde_json::from_slice(&std::fs::read(&recording.story).unwrap()).unwrap()
    }

    fn boxes_at_the_end(recording: &crate::model::Recording) -> usize {
        let story = story_of(recording);
        let last = story.scenes.last().unwrap();
        last.notes.iter().filter(|note| note.rect.is_some()).count()
    }

    fn picture_arrives(stage: &Stage, picture: Value) {
        let before = stage.browser.cdp.calls_of("Page.screencastFrameAck").len();
        stage.emit(PAGE, "Page.screencastFrame", picture);
        stage.wait_for_calls("Page.screencastFrameAck", before + 1);
        stage.settle();
    }

    #[test]
    fn a_box_that_a_scroll_took_away_does_not_return_with_the_next_note() {
        let stage = Stage::opened();
        film(&stage);
        stage.ask_from_shell(note("A", Some("#save"))).unwrap();
        thread::sleep(Duration::from_millis(400));
        picture_arrives(&stage, scrolled_by(picture_of(320, 200), 50.0));
        stage.ask_from_shell(note("B", None)).unwrap();
        assert_eq!(boxes_at_the_end(&recorded(&stage, 0)), 0);
    }

    #[test]
    fn a_scroll_between_a_note_and_the_recording_takes_the_box_away() {
        let stage = Stage::opened();
        let viewport = Viewport::custom(320, 200).unwrap();
        stage.ask(Request::SetViewport { viewport }).unwrap();
        stage.ask_from_shell(note("A", Some("#save"))).unwrap();
        let started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.wait_for_calls("Page.startScreencast", 1);
        picture_arrives(&stage, scrolled_by(picture_of(320, 200), 50.0));
        wait_for(&started).unwrap();
        assert_eq!(boxes_at_the_end(&recorded(&stage, 0)), 0);
    }

    #[test]
    fn a_scroll_right_after_a_note_takes_its_box_away() {
        let stage = Stage::opened();
        film(&stage);
        stage.ask_from_shell(note("A", Some("#save"))).unwrap();
        picture_arrives(&stage, scrolled_by(picture_of(320, 200), 50.0));
        assert_eq!(boxes_at_the_end(&recorded(&stage, 0)), 0);
    }

    #[test]
    fn a_first_picture_that_comes_late_keeps_the_box_of_an_earlier_note() {
        let stage = Stage::opened();
        let viewport = Viewport::custom(320, 200).unwrap();
        stage.ask(Request::SetViewport { viewport }).unwrap();
        stage.ask_from_shell(note("A", Some("#save"))).unwrap();
        let started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.wait_for_calls("Page.startScreencast", 1);
        thread::sleep(Duration::from_millis(400));
        picture_arrives(&stage, picture_of(320, 200));
        wait_for(&started).unwrap();
        assert_eq!(boxes_at_the_end(&recorded(&stage, 0)), 1);
    }

    #[test]
    fn stills_of_a_page_that_stands_still_show_each_note() {
        let stage = Stage::opened();
        film(&stage);
        thread::sleep(Duration::from_millis(100));
        stage.ask_from_shell(note("A", None)).unwrap();
        thread::sleep(Duration::from_millis(100));
        let recording = recorded(&stage, 5);
        let noted_at = story_of(&recording).scenes.last().unwrap().at_ms;
        assert!(recording.stills.iter().any(|still| still.at_ms < noted_at));
        assert!(recording.stills.iter().any(|still| still.at_ms >= noted_at));
    }

    #[test]
    fn a_recording_with_many_notes_can_still_be_handed_over() {
        let stage = Stage::opened();
        film(&stage);
        for _ in 0..135 {
            for _ in 0..MAX_NOTES {
                stage
                    .ask_from_shell(note(&"説".repeat(MAX_NOTE_CHARS), None))
                    .unwrap();
            }
            stage.ask_from_shell(Request::NotesClear).unwrap();
        }
        let reply = Reply::Recording(recorded(&stage, 0));
        assert!(serde_json::to_vec(&reply).unwrap().len() < MAX_HOST_JSON);
    }

    fn press(stage: &Stage) -> Request {
        stage.input(InputEvent::Press {
            x: 12.0,
            y: 34.0,
            button: crate::wire::Button::Left,
            count: 1,
            held: Vec::new(),
            mods: Default::default(),
        })
    }

    #[test]
    fn a_click_in_the_window_is_recorded() {
        let stage = Stage::opened();
        film(&stage);
        stage.ask(press(&stage)).unwrap();
        stage.settle();
        assert_eq!(story_of(&recorded(&stage, 0)).clicks.len(), 1);
    }

    #[test]
    fn a_click_right_before_the_stop_is_recorded() {
        let stage = Stage::opened();
        for _ in 0..20 {
            film(&stage);
            let press = press(&stage);
            let _pressed = stage.later(press);
            assert_eq!(story_of(&recorded(&stage, 0)).clicks.len(), 1);
            stage.settle();
        }
    }

    fn recordings_in(stage: &Stage) -> usize {
        let recordings = stage.files.path().join("recordings");
        std::fs::read_dir(recordings).unwrap().count()
    }

    #[test]
    fn a_stop_before_the_first_picture_leaves_no_directory() {
        let stage = Stage::opened();
        let _started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.wait_for_calls("Page.startScreencast", 1);
        let stopped = stage.ask_from_shell(Request::RecordStop {
            stills: 0,
            annotated: false,
        });
        assert_eq!(code(stopped), ErrorCode::Unavailable);
        assert_eq!(recordings_in(&stage), 0);
    }

    #[test]
    fn the_host_leaves_every_finished_recording_to_who_asked_for_the_last() {
        use crate::limits::MAX_RECORDINGS;

        let stage = Stage::opened();
        let finished = |_| {
            film(&stage);
            recorded(&stage, 0).path
        };
        let paths: Vec<PathBuf> = (0..=MAX_RECORDINGS).map(finished).collect();
        let _started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.settle();
        stage
            .ask_from_shell(Request::RecordStop {
                stills: 0,
                annotated: false,
            })
            .unwrap_err();
        assert!(paths.iter().all(|path| path.is_file()));
    }

    #[test]
    fn a_host_that_starts_removes_what_a_killed_one_left_unfinished() {
        let files = scratch();
        let recordings = files.path().join("recordings");
        let [unfinished, finished] = [1, 2].map(|id| recordings::directory_of(files.path(), id));
        for directory in [&recordings, &unfinished, &finished] {
            paths::private_dir(directory).unwrap();
        }
        std::fs::write(unfinished.join("unfinished.mov"), b"part").unwrap();
        std::fs::write(finished.join("recording.mov"), b"whole").unwrap();
        let _stage = Stage::set(Setting {
            files,
            ..Default::default()
        });
        assert!(!unfinished.exists());
        assert!(finished.exists());
    }

    fn shown_in_a_window(picture: Value) -> Stage {
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        picture_arrives(&stage, picture);
        stage
    }

    fn begins_only_with(stage: &Stage, picture: Value) {
        let started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.settle();
        assert!(started.try_recv().is_err(), "it began with an old picture");
        picture_arrives(stage, picture);
        wait_for(&started).unwrap();
    }

    #[test]
    fn a_recording_does_not_begin_with_the_picture_of_an_earlier_size() {
        let stage = shown_in_a_window(picture_of(1280, 800));
        let viewport = Viewport::custom(1600, 1000).unwrap();
        stage.ask(Request::SetViewport { viewport }).unwrap();
        begins_only_with(&stage, picture_of(1600, 1000));
        assert_eq!(recorded(&stage, 0).width, 1600);
    }

    #[test]
    fn a_recording_does_not_begin_with_the_picture_of_an_earlier_page() {
        let stage = shown_in_a_window(picture_of(1280, 800));
        stage.commit("http://localhost:3000/next");
        let casts = stage.browser.cdp.calls_of("Page.startScreencast").len();
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.wait_for_calls("Page.startScreencast", casts + 1);
        begins_only_with(&stage, picture_of(1280, 800));
    }

    #[test]
    fn a_resize_ends_a_recording_before_the_next_picture_comes() {
        let stage = Stage::opened();
        film(&stage);
        let viewport = Viewport::MOBILE;
        stage.ask(Request::SetViewport { viewport }).unwrap();
        let ended = recorded(&stage, 0).ended;
        assert_eq!(ended, crate::model::RecordingEnd::Resized);
    }

    #[test]
    fn a_large_viewport_is_recorded_in_full_also_beside_a_window() {
        let viewport = Viewport::custom(2600, 200).unwrap();
        let width_of_the_cast = |stage: &Stage| {
            let casts = stage.browser.cdp.calls_of("Page.startScreencast");
            casts.last().unwrap().params["maxWidth"].as_u64().unwrap()
        };
        let stage = Stage::opened();
        stage.host.attach(Outbox::new());
        stage.ask(Request::SetViewport { viewport }).unwrap();
        stage.settle();
        assert_eq!(width_of_the_cast(&stage), 2560);
        picture_arrives(&stage, picture_of(2560, 197));
        let started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.settle();
        assert_eq!(width_of_the_cast(&stage), 2600);
        picture_arrives(&stage, picture_of(2600, 200));
        wait_for(&started).unwrap();
        assert_eq!(recorded(&stage, 0).width, 2600);
        stage.settle();
        assert_eq!(width_of_the_cast(&stage), 2560);
    }

    #[test]
    fn another_viewport_ends_a_recording_also_when_its_pictures_have_the_same_size() {
        use crate::model::RecordingEnd;

        let stage = Stage::opened();
        let of = |width, height| Request::SetViewport {
            viewport: Viewport::custom(width, height).unwrap(),
        };
        film(&stage);
        stage.host.attach(Outbox::new());
        let casts = stage.browser.cdp.calls_of("Page.startScreencast").len();
        stage.ask(of(640, 400)).unwrap();
        stage.wait_for_calls("Page.startScreencast", casts + 1);
        picture_arrives(&stage, picture_of(320, 200));
        assert_eq!(recorded(&stage, 0).ended, RecordingEnd::Resized);
    }

    #[test]
    fn a_note_on_a_new_page_has_no_box_until_a_picture_of_that_page_comes() {
        let stage = Stage::opened();
        film(&stage);
        stage.commit("http://localhost:3000/next");
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.settle();
        stage.ask_from_shell(note("A", Some("#save"))).unwrap();
        thread::sleep(Duration::from_millis(50));
        picture_arrives(&stage, picture_of(320, 200));
        let story = story_of(&recorded(&stage, 0));
        let boxed: Vec<bool> = story
            .scenes
            .iter()
            .filter_map(|scene| scene.notes.first())
            .map(|note| note.rect.is_some())
            .collect();
        assert_eq!(boxed, [false, true]);
    }

    #[test]
    fn a_picture_that_was_made_smaller_for_the_window_begins_no_recording() {
        let stage = Stage::opened();
        let viewport = Viewport::custom(2561, 200).unwrap();
        stage.ask(Request::SetViewport { viewport }).unwrap();
        stage.host.attach(Outbox::new());
        stage.wait_for_calls("Page.startScreencast", 1);
        picture_arrives(&stage, picture_of(2560, 200));
        begins_only_with(&stage, picture_of(2561, 200));
    }

    fn answer_boxes_at(stage: &Stage, y: f64) {
        let border = [10.0, y, 110.0, y, 110.0, y + 40.0, 10.0, y + 40.0];
        let answer = Ok(json!({"model": {"border": border}}));
        stage.browser.cdp.answer("DOM.getBoxModel", answer);
    }

    /// Returns once the page was asked where the box is, so that a later answer is not taken for
    /// this picture.
    fn picture_is_looked_at(stage: &Stage, picture: Value) {
        let looks = stage.browser.cdp.calls_of("DOM.getBoxModel").len();
        stage.emit(PAGE, "Page.screencastFrame", picture);
        stage.wait_for_calls("DOM.getBoxModel", looks + 1);
    }

    #[test]
    fn a_box_is_shown_only_while_its_element_is_where_it_was() {
        let stage = filmed_with_a_box();
        for y in [20.0, 90.0, 20.0] {
            answer_boxes_at(&stage, y);
            picture_arrives(&stage, picture_of(320, 200));
            thread::sleep(Duration::from_millis(250));
        }
        assert_eq!(boxed_scenes(&stage), [true, false, true]);
    }

    fn filmed_with_a_box() -> Stage {
        let stage = Stage::opened();
        let described = json!({"node": {"nodeName": "BUTTON", "backendNodeId": 70}});
        stage.browser.cdp.answer("DOM.describeNode", Ok(described));
        film(&stage);
        stage.ask_from_shell(note("A", Some("#save"))).unwrap();
        stage
    }

    fn boxed_scenes(stage: &Stage) -> Vec<bool> {
        let story = story_of(&recorded(stage, 0));
        let noted = story.scenes.iter().filter_map(|scene| scene.notes.first());
        noted.map(|note| note.rect.is_some()).collect()
    }

    #[test]
    fn an_element_that_moved_right_before_the_stop_has_no_box_at_the_end() {
        let stage = filmed_with_a_box();
        picture_arrives(&stage, picture_of(320, 200));
        thread::sleep(Duration::from_millis(60));
        answer_boxes_at(&stage, 90.0);
        stage.browser.cdp.hold("DOM.getBoxModel");
        let looks = stage.browser.cdp.calls_of("DOM.getBoxModel").len();
        stage.emit(PAGE, "Page.screencastFrame", picture_of(320, 200));
        stage.wait_for_calls("DOM.getBoxModel", looks + 1);
        let stopped = stage.host.submit(
            Request::RecordStop {
                stills: 0,
                annotated: true,
            },
            Origin::Cli,
        );
        stage.settle();
        stage.browser.cdp.release("DOM.getBoxModel");
        let Reply::Recording(recording) = wait_for(&stopped).unwrap().reply else {
            panic!("no recording");
        };
        assert_eq!(boxes_at_the_end(&recording), 0);
    }

    #[test]
    fn a_stop_does_not_wait_long_for_a_page_that_does_not_answer() {
        let stage = filmed_with_a_box();
        stage.browser.cdp.hold("DOM.getBoxModel");
        picture_arrives(&stage, picture_of(320, 200));
        let started = Instant::now();
        assert_eq!(boxes_at_the_end(&recorded(&stage, 0)), 0);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_box_that_returns_is_not_drawn_on_the_pictures_before() {
        let stage = filmed_with_a_box();
        answer_boxes_at(&stage, 90.0);
        picture_arrives(&stage, picture_of(320, 200));
        thread::sleep(Duration::from_millis(80));
        answer_boxes_at(&stage, 20.0);
        picture_arrives(&stage, picture_of(320, 200));
        thread::sleep(Duration::from_millis(250));
        let recording = recorded(&stage, 0);
        let movie = crate::movie::Movie::open(&recording.path).unwrap();
        let showed_it_back = movie.starts().last().unwrap();
        let story = story_of(&recording);
        let gone = story
            .scenes
            .iter()
            .position(|scene| scene.notes.first().is_some_and(|note| note.rect.is_none()))
            .unwrap();
        let returned = &story.scenes[gone + 1];
        assert!(returned.notes[0].rect.is_some());
        assert!(returned.at_ms >= showed_it_back + 99, "{story:?}");
    }

    #[test]
    fn each_picture_is_checked_also_when_they_come_quickly() {
        let stage = filmed_with_a_box();
        let picture = picture_of(320, 200);
        for y in [20.0, 90.0, 20.0] {
            answer_boxes_at(&stage, y);
            picture_is_looked_at(&stage, picture.clone());
            thread::sleep(Duration::from_millis(12));
        }
        assert!(boxed_scenes(&stage).contains(&false));
    }

    #[test]
    fn what_happens_after_a_recording_ended_does_not_change_it() {
        let stage = filmed_with_a_box();
        stage.host.attach(Outbox::new());
        picture_arrives(&stage, picture_of(320, 200));
        let viewport = Viewport::custom(330, 200).unwrap();
        stage.ask(Request::SetViewport { viewport }).unwrap();
        thread::sleep(Duration::from_millis(600));
        answer_boxes_at(&stage, 90.0);
        picture_arrives(&stage, picture_of(330, 200));
        thread::sleep(Duration::from_millis(60));
        let recording = recorded(&stage, 0);
        assert!(recording.duration_ms < 500, "{recording:?}");
        assert_eq!(boxes_at_the_end(&recording), 1);
    }

    #[test]
    fn a_picture_that_replaces_another_loses_its_box_from_where_it_is_shown() {
        let stage = filmed_with_a_box();
        let picture = picture_of(320, 200);
        picture_arrives(&stage, picture.clone());
        thread::sleep(Duration::from_millis(100));
        for y in [20.0, 90.0] {
            answer_boxes_at(&stage, y);
            picture_is_looked_at(&stage, picture.clone());
            thread::sleep(Duration::from_millis(12));
        }
        let recording = recorded(&stage, 0);
        let story = story_of(&recording);
        let gone = story
            .scenes
            .iter()
            .find(|scene| scene.notes.first().is_some_and(|note| note.rect.is_none()));
        let movie = crate::movie::Movie::open(&recording.path).unwrap();
        let last = movie.starts().last().unwrap();
        assert_eq!(gone.unwrap().at_ms, last);
    }

    #[test]
    fn each_picture_has_a_look_of_its_own_however_slowly_the_page_answers() {
        for (places, is_boxed_throughout) in [([20.0; 3], true), ([20.0, 90.0, 20.0], false)] {
            let stage = filmed_with_a_box();
            let cdp = &stage.browser.cdp;
            let looks = cdp.calls_of("DOM.getBoxModel").len();
            cdp.hold("DOM.getBoxModel");
            for _ in places {
                stage.emit(PAGE, "Page.screencastFrame", picture_of(320, 200));
                thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(cdp.calls_of("DOM.getBoxModel").len(), looks + places.len());
            let mut answers = places.into_iter();
            cdp.answer_with("DOM.getBoxModel", move |_| {
                let y = answers.next().unwrap_or(20.0);
                let border = [10.0, y, 110.0, y, 110.0, y + 40.0, 10.0, y + 40.0];
                Ok(json!({"model": {"border": border}}))
            });
            cdp.release("DOM.getBoxModel");
            stage.settle();
            let boxed = boxed_scenes(&stage);
            assert_eq!(!boxed.contains(&false), is_boxed_throughout, "{boxed:?}");
        }
    }

    #[test]
    fn a_recording_uses_no_directory_that_is_there_already() {
        let stage = Stage::opened();
        let last: u64 = std::fs::read_to_string(stage.files.path().join(LAST_ID))
            .map_or(0, |last| last.trim().parse().unwrap());
        film(&stage);
        let first = recorded(&stage, 0).path;
        let used: u64 = first
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str()?.parse().ok())
            .unwrap();
        assert!(used > last);
        let taken = recordings::directory_of(stage.files.path(), used + 1);
        paths::private_dir(&taken).unwrap();
        std::fs::write(taken.join("notes.txt"), b"kept").unwrap();
        let _started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.settle();
        stage
            .ask_from_shell(Request::RecordStop {
                stills: 0,
                annotated: false,
            })
            .unwrap_err();
        assert!(taken.join("notes.txt").is_file());
    }

    #[test]
    fn an_element_that_stays_when_the_page_scrolls_keeps_its_box() {
        let stage = filmed_with_a_box();
        for y in [0.0, 50.0, 100.0] {
            picture_arrives(&stage, scrolled_by(picture_of(320, 200), y));
            thread::sleep(Duration::from_millis(60));
        }
        assert_eq!(boxed_scenes(&stage), [true]);
    }

    #[test]
    fn a_picture_of_another_size_does_not_begin_a_recording() {
        let stage = Stage::opened();
        let viewport = Viewport::MOBILE;
        stage.ask(Request::SetViewport { viewport }).unwrap();
        let started = stage.host.submit(Request::RecordStart, Origin::Cli);
        stage.wait_for_calls("Page.startScreencast", 1);
        picture_arrives(&stage, picture_of(390, 244));
        assert!(
            started.try_recv().is_err(),
            "it began with a smaller picture"
        );
        picture_arrives(&stage, picture_of(390, 844));
        wait_for(&started).unwrap();
        assert_eq!(recorded(&stage, 0).height, 844);
    }

    #[test]
    fn a_double_click_is_recorded_as_two_clicks() {
        let stage = Stage::opened();
        film(&stage);
        for count in [1, 2] {
            let event = InputEvent::Press {
                x: 12.0,
                y: 34.0,
                button: crate::wire::Button::Left,
                count,
                held: Vec::new(),
                mods: Default::default(),
            };
            stage.ask(stage.input(event)).unwrap();
        }
        stage.settle();
        assert_eq!(story_of(&recorded(&stage, 0)).clicks.len(), 2);
    }

    #[test]
    fn a_recording_that_ended_by_itself_outlives_the_session() {
        let stage = Stage::opened();
        film(&stage);
        let viewport = Viewport::MOBILE;
        stage.ask(Request::SetViewport { viewport }).unwrap();
        stage.ask_from_shell(Request::Close).unwrap();
        let recordings = recordings::directory(stage.files.path());
        let kept = std::fs::read_dir(recordings)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        crate::movie::Movie::open(&kept.path().join(recordings::FINISHED)).unwrap();
    }

    #[test]
    fn a_note_is_one_paragraph() {
        let stage = Stage::opened();
        let text = format!(" 一行目{}二行目 ", "\n\u{2028}\u{b}".repeat(40));
        let Ok(Reply::Notes(notes)) = stage.ask_from_shell(note(&text, None)) else {
            panic!("the note was not added");
        };
        assert_eq!(notes[0].text, "一行目 二行目");
        let blank = stage.ask_from_shell(note("\n\n", None));
        assert_eq!(code(blank), ErrorCode::InvalidRequest);
    }

    #[test]
    fn a_still_page_that_is_filmed_takes_input_again_when_a_window_turns_back_to_it() {
        let stage = Stage::opened();
        film(&stage);
        let window = Outbox::new();
        let id = stage.host.board.admit_a_window();
        stage.host.begin_a_turn();
        stage.host.watch(id, window.clone());
        stage.settle();
        let live = stage.view().live;
        let shown = std::iter::from_fn(|| window.next(Duration::ZERO));
        let frames = shown.filter_map(|news| match news {
            Outgoing::Frame(meta, _) => Some(meta.live),
            _ => None,
        });
        assert_eq!(frames.collect::<Vec<_>>(), [live]);
    }

    #[test]
    fn a_window_that_turns_back_learns_that_the_file_chooser_is_its_own() {
        let stage = Stage::opened();
        let window = stage.host.board.admit_a_window();
        stage.host.watch(window, Outbox::new());
        let press = InputEvent::Press {
            x: 1.0,
            y: 1.0,
            button: crate::wire::Button::Left,
            count: 1,
            held: Vec::new(),
            mods: Default::default(),
        };
        let pressed = stage
            .host
            .submit(stage.input(press), Origin::Widget(window));
        wait_for(&pressed).unwrap();
        stage.host.unwatch(window);
        let opened = json!({"frameId": "main", "mode": "selectSingle", "backendNodeId": 42});
        stage.emit(PAGE, "Page.fileChooserOpened", opened);
        stage.until(|view| view.file_chooser.is_some());
        let outbox = Outbox::new();
        stage.host.begin_a_turn();
        stage.host.watch(window, outbox.clone());
        stage.settle();
        let Some(Outgoing::Session(view)) = outbox.next(Duration::ZERO) else {
            panic!("no view");
        };
        assert!(view.file_chooser.unwrap().is_for_the_window);
    }

    #[test]
    fn pictures_of_several_tabs_are_tidied_side_by_side() {
        let files = scratch();
        let shots = Shots::open(files.path(), 1_000).unwrap();
        for _ in 0..MAX_SHOTS + 200 {
            let path = shots.path(shots.next_id().unwrap(), "shot");
            std::fs::write(path, b"old").unwrap();
        }
        let tidied = thread::scope(|scope| {
            let tabs = [(); 8].map(|()| scope.spawn(|| shots.keep_newest(&[])));
            tabs.map(|tab| tab.join().unwrap())
        });
        assert_eq!(tidied, [(); 8].map(Ok));
    }

    #[test]
    fn a_picture_of_the_document_before_takes_no_input_when_a_window_turns_back() {
        let stage = Stage::opened();
        film(&stage);
        let casts = stage.browser.cdp.calls_of("Page.startScreencast").len();
        stage.commit("http://localhost:3000/next");
        stage.settle();
        let window = Outbox::new();
        let id = stage.host.board.admit_a_window();
        stage.host.begin_a_turn();
        stage.host.watch(id, window.clone());
        stage.settle();
        let live = stage.view().live;
        while let Some(news) = window.next(Duration::ZERO) {
            assert!(!matches!(news, Outgoing::Frame(meta, _) if meta.live == live));
        }
        stage.emit(PAGE, "Page.loadEventFired", json!({}));
        stage.wait_for_calls("Page.startScreencast", casts + 1);
        stage.settle();
        stage.emit(PAGE, "Page.screencastFrame", picture_of(320, 200));
        let until = Instant::now() + SOON;
        loop {
            match window.next(Duration::from_millis(5)) {
                Some(Outgoing::Frame(meta, _)) if meta.live == live => break,
                _ => assert!(Instant::now() < until),
            }
        }
    }

    #[test]
    fn a_recording_is_kept_when_its_tab_goes() {
        let stage = Stage::opened();
        film(&stage);
        thread::sleep(Duration::from_millis(60));
        wait_for(&stage.host.leave()).unwrap();
        let kept = recordings::newest(stage.files.path()).unwrap();
        let movie = crate::movie::Movie::open(&kept.expect("the recording")).unwrap();
        assert_eq!(movie.frames(), 1);
    }

    #[test]
    fn recordings_of_tabs_that_go_are_kept_up_to_the_same_number() {
        let stage = Stage::opened();
        film(&stage);
        for id in 1..=crate::limits::MAX_RECORDINGS as u64 {
            let earlier = recordings::directory_of(stage.files.path(), id);
            std::fs::create_dir_all(&earlier).unwrap();
            std::fs::write(earlier.join(recordings::FINISHED), b"earlier").unwrap();
        }
        wait_for(&stage.host.leave()).unwrap();
        let left = std::fs::read_dir(recordings::directory(stage.files.path())).unwrap();
        assert_eq!(left.count(), crate::limits::MAX_RECORDINGS);
    }

    #[test]
    fn a_blank_popup_without_a_picture_says_so() {
        let mut state = state_of("/repo");
        (state.is_a_blank_popup, state.phase) = (true, Phase::Ready);
        assert_eq!(state.shown_load(), Load::Loaded);
        let reason = "no picture".to_owned();
        state.no_picture = Some(reason.clone());
        assert_eq!(state.shown_load(), Load::Failed { reason });
    }

    #[test]
    fn a_recording_is_kept_when_the_session_ends_while_its_tab_goes() {
        let stage = Stage::opened();
        film(&stage);
        stage.host.board.remove(stage.host.tab());
        stage.host.board.end("the end");
        stage.wait_for_end();
        let kept = recordings::newest(stage.files.path()).unwrap();
        assert!(kept.is_some());
    }

    #[test]
    fn the_click_that_closes_a_tab_is_recorded() {
        for _ in 0..10 {
            let stage = Stage::opened();
            film(&stage);
            let press = stage.input(InputEvent::Press {
                x: 12.0,
                y: 34.0,
                button: crate::wire::Button::Left,
                count: 1,
                held: Vec::new(),
                mods: Default::default(),
            });
            let _pressed = stage.later(press);
            wait_for(&stage.host.leave()).unwrap();
            let kept = recordings::newest(stage.files.path()).unwrap().unwrap();
            let told = std::fs::read(kept.with_file_name(recordings::STORY)).unwrap();
            let story: crate::model::Story = serde_json::from_slice(&told).unwrap();
            assert_eq!(story.clicks.len(), 1);
        }
    }
}
