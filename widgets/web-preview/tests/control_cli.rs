use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use web_preview::error::{Error, ErrorCode, Result};
use web_preview::limits::MAX_CLIENT_JSON;
use web_preview::model::{
    Acted, Annotation, Appearance, Colors, Connection, ConsoleEntry, ConsoleFilter, ConsoleSource,
    Cover, CssRect, Dialog, ElementInfo, Feedback, FrozenFrame, Hit, Level, Load, Mark, Moment,
    Motion, NetworkEntry, NetworkFilter, Observed, Phase, PromptDraft, ResponseBody, SessionView,
    Sight, Sought, Target, Viewport,
};
use web_preview::outbox::Outbox;
use web_preview::paths;
use web_preview::proposal::{Change, Choice, Comparison, Difference, Tried};
use web_preview::review::{After, Progress, Review, Said, Speaker};
use web_preview::service::Server;
use web_preview::session::{Answer, Origin, Session};
use web_preview::steps::{Deed, Replay, ReplayState, Replayed, Span, Step, StepOutcome, Steps};
use web_preview::wire::{self, Button, ClientMessage, Offered, Raised, Reply, Request, Shot};

const CONTROL: &str = env!("CARGO_BIN_EXE_web-preview-control");
const COMMANDS: [&str; 26] = [
    "appearance",
    "connection",
    "response",
    "open",
    "reload",
    "viewport",
    "status",
    "screenshot",
    "record",
    "note",
    "compare",
    "console",
    "network",
    "inspect",
    "outline",
    "click",
    "type",
    "press",
    "upload",
    "wait",
    "evaluate",
    "feedback",
    "steps",
    "tab",
    "close",
    "serve",
];
const BEFORE: Moment = Moment {
    console: 2,
    network: 3,
    documents: 1,
};
const PNG: &[u8] = b"a picture";
const WELL_BEFORE_THE_DEFAULT_LIMIT: Duration = Duration::from_secs(20);

fn skill() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/noa-web-preview")
}

fn view(load: Load) -> SessionView {
    SessionView {
        appearance: Default::default(),
        now: Some(BEFORE),
        load_since: None,
        connection: Default::default(),
        revision: 4,
        identity: "/repo".into(),
        phase: Phase::Ready,
        browser: Some("Chrome/159.0".into()),
        url: "http://localhost:3000/".into(),
        title: "Fixture".into(),
        load,
        can_go_back: false,
        can_go_forward: false,
        viewport: Viewport::DESKTOP,
        frozen: None,
        console_seq: 2,
        network_seq: 3,
        feedback_revision: 1,
        live: 1,
        target: 1,
        file_chooser: None,
        recording: None,
        tab: 0,
        turn: 0,
        tabs: Vec::new(),
        agent_waits: None,
        steps: None,
        trial: None,
    }
}

fn element() -> ElementInfo {
    ElementInfo {
        selector: "#save".into(),
        tag: "button".into(),
        text: "Save".into(),
        html: "<button id=\"save\">Save</button>".into(),
        rect: CssRect {
            x: 1.0,
            y: 2.0,
            width: 30.0,
            height: 40.0,
        },
        styles: vec![("color".into(), "red".into())],
    }
}

fn feedback() -> Feedback {
    Feedback {
        revision: 1,
        frames: vec![FrozenFrame {
            appearance: Default::default(),
            id: 5,
            url: "http://localhost:3000/".into(),
            title: "Fixture".into(),
            viewport: Viewport::DESKTOP,
            css_width: 1280.0,
            css_height: 800.0,
            path: "/shots/5.png".into(),
            scroll: None,
            trail: None,
        }],
        annotations: vec![Annotation {
            id: 7,
            frame: 5,
            mark: Mark::Element(Box::new(element())),
            comment: "余白を広げる".into(),
            review: Default::default(),
        }],
    }
}

type Respond = Box<dyn FnMut(&Request) -> Option<Result<Reply>> + Send>;

#[derive(Clone)]
struct Page(Arc<Mutex<PageState>>);

struct PageState {
    respond: Respond,
    requests: Vec<Request>,
    ended: Option<String>,
}

impl Session for Page {
    fn submit(&self, request: Request, origin: Origin) -> Receiver<Result<Answer>> {
        assert_eq!(origin, Origin::Cli);
        let mut state = self.0.lock().unwrap();
        let (answer, answered) = mpsc::channel();
        if let Some(result) = (state.respond)(&request) {
            let blob = Vec::new();
            answer
                .send(result.map(|reply| Answer { reply, blob }))
                .unwrap();
        }
        if request == Request::Close {
            state.ended = Some("closed".into());
        }
        state.requests.push(request);
        answered
    }

    fn attach(&self, _outbox: Arc<Outbox>) -> u64 {
        panic!("a command attached")
    }

    fn detach(&self, _watcher: u64) {}

    fn expect_a_window_to_come_back(&self) {}

    fn ended(&self) -> Option<String> {
        self.0.lock().unwrap().ended.clone()
    }
}

struct Place {
    directory: TempDir,
    repo: PathBuf,
}

struct Preview {
    place: Place,
    page: Page,
    _server: Server,
}

impl Place {
    fn new() -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let repo = directory.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        Self { directory, repo }
    }

    fn socket(&self) -> PathBuf {
        // SAFETY: geteuid has no arguments and accesses no caller memory.
        let user = unsafe { libc::geteuid() };
        let identity = paths::identity_of(&self.repo).unwrap();
        self.directory
            .path()
            .canonicalize()
            .unwrap()
            .join(format!("noa-web-preview-{user}"))
            .join(format!("{}.sock", paths::key_of(&identity)))
    }

    fn variables(&self) -> [(&'static str, PathBuf); 2] {
        let directory = self.directory.path();
        [
            ("NOA_WEB_PREVIEW_RUNTIME_DIR", directory.into()),
            ("NOA_WEB_PREVIEW_STATE_DIR", directory.join("state")),
        ]
    }

    fn command(&self, line: &[&str]) -> Command {
        let mut command = Command::new(CONTROL);
        command
            .args(line)
            .current_dir(&self.repo)
            .envs(self.variables())
            .stdin(Stdio::null());
        command
    }

    fn run(&self, line: &[&str]) -> Output {
        self.command(line).output().unwrap()
    }

    fn preview(
        self,
        respond: impl FnMut(&Request) -> Option<Result<Reply>> + Send + 'static,
    ) -> Preview {
        let page = Page(Arc::new(Mutex::new(PageState {
            respond: Box::new(respond),
            requests: Vec::new(),
            ended: None,
        })));
        let server = Server::start(Arc::new(page.clone()), &self.socket()).unwrap();
        Preview {
            place: self,
            page,
            _server: server,
        }
    }
}

impl Preview {
    fn replying(reply: Reply) -> Self {
        Place::new().preview(move |_| Some(Ok(reply.clone())))
    }

    fn refusing(code: ErrorCode) -> Self {
        Place::new().preview(move |_| Some(Err(Error::new(code, "理由"))))
    }

    fn succeeds(&self, line: &[&str]) -> (Value, Value) {
        succeeded(line, self.place.run(line))
    }

    fn last_request(&self) -> Request {
        self.page.0.lock().unwrap().requests.last().unwrap().clone()
    }
}

fn printed(line: &[&str], output: &Output) -> Value {
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{line:?}: {output:?}");
    let printed: Value = serde_json::from_str(stdout).unwrap();
    assert_eq!(printed["protocol_version"], 1, "{line:?}");
    printed
}

fn keys(object: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = object
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

fn succeeded(line: &[&str], output: Output) -> (Value, Value) {
    assert_eq!(output.status.code(), Some(0), "{line:?}: {output:?}");
    assert!(output.stderr.is_empty(), "{line:?}: {output:?}");
    let mut printed = printed(line, &output);
    assert_eq!(keys(&printed), ["ok", "page", "protocol_version", "result"]);
    assert_eq!(printed["ok"], true, "{line:?}");
    (printed["result"].take(), printed["page"].take())
}

fn failed(line: &[&str], output: Output, exit: i32) -> Value {
    assert_eq!(output.status.code(), Some(exit), "{line:?}: {output:?}");
    let mut printed = printed(line, &output);
    assert_eq!(keys(&printed), ["error", "ok", "protocol_version"]);
    assert_eq!(printed["ok"], false, "{line:?}");
    assert_eq!(keys(&printed["error"]), ["code", "message"]);
    printed["error"].take()
}

fn target() -> Target {
    Target::Selector("#save".into())
}

#[test]
fn help_lists_every_command_and_every_command_has_help() {
    let place = Place::new();
    let help = place.run(&["--help"]);
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout.clone()).unwrap();
    for command in COMMANDS {
        assert!(
            text.contains(&format!("  web-preview-control {command}")),
            "{command}"
        );
        let output = place.run(&[command, "--help"]);
        assert!(output.status.success(), "{command}: {output:?}");
        assert_eq!(output.stdout, help.stdout);
    }
    assert!(!text.contains("guard"));
}

#[test]
fn the_skill_names_every_command_and_no_other() {
    let text = std::fs::read_to_string(skill().join("SKILL.md")).unwrap();
    let named: BTreeSet<&str> = text
        .split("\"$wp\" ")
        .skip(1)
        .filter_map(|rest| rest.split(|c: char| !c.is_ascii_alphabetic()).next())
        .filter(|word| !word.is_empty())
        .collect();
    assert_eq!(named, BTreeSet::from(COMMANDS));
}

#[test]
fn the_skill_finds_the_binary_it_is_told_to_use() {
    let script = skill().join("scripts/web-preview.sh");
    let find = |binary: &str| {
        Command::new(&script)
            .arg("find-bin")
            .env("WEB_PREVIEW_CONTROL_BIN", binary)
            .output()
            .unwrap()
    };
    let found = find(CONTROL);
    assert!(found.status.success(), "{found:?}");
    assert_eq!(String::from_utf8(found.stdout).unwrap().trim_end(), CONTROL);
    let absent = find("/nonexistent/web-preview-control");
    assert_eq!(absent.status.code(), Some(1));
    assert!(absent.stdout.is_empty());
}

#[test]
fn invalid_arguments_are_told_in_the_output_and_on_stderr_with_exit_two() {
    let place = Place::new();
    for line in [
        [].as_slice(),
        &["unknown"],
        &["open"],
        &["open", "a", "--viewport", "watch"],
        &["status", "--limit", "1"],
        &["screenshot", "--out", "a.jpg"],
        &["console", "--level", "loud"],
        &["network", "--limit", "0"],
        &["inspect"],
        &["click", "--at", "here"],
        &["type"],
        &["evaluate"],
        &["feedback", "add"],
        &["steps"],
        &["steps", "replay", "--from", "x"],
        &["steps", "list", "--by", "robot"],
        &["close", "now"],
        &["serve", "--browser"],
    ] {
        let output = place.run(line);
        let told = String::from_utf8(output.stderr.clone()).unwrap();
        let error = failed(line, output, 2);
        assert_eq!(error["code"], "invalid_request", "{line:?}");
        assert!(told.contains("Usage:"), "{line:?}: {told}");
        assert!(
            told.starts_with(error["message"].as_str().unwrap()),
            "{line:?}: {told}"
        );
    }
}

#[test]
fn without_a_session_status_says_so_and_the_other_commands_are_refused() {
    let place = Place::new();
    let line = ["status"].as_slice();
    let (result, page) = succeeded(line, place.run(line));
    assert_eq!((result, page), (json!({"running": false}), Value::Null));
    for line in [
        ["screenshot"].as_slice(),
        &["console"],
        &["network"],
        &["inspect", "--selector", "#save"],
        &["click", "--selector", "#save"],
        &["type", "a"],
        &["evaluate", "1"],
        &["feedback", "list"],
        &["steps", "list"],
        &["steps", "replay"],
        &["close"],
    ] {
        let error = failed(line, place.run(line), 1);
        assert_eq!(error["code"], "unavailable", "{line:?}");
    }
    assert!(!place.socket().exists());
}

#[test]
fn a_directory_that_is_not_there_is_refused() {
    let place = Place::new();
    let line = ["status", "--repo", "/nonexistent"].as_slice();
    assert_eq!(failed(line, place.run(line), 1)["code"], "not_found");
}

#[test]
fn open_waits_for_the_load_and_prints_the_session() {
    let mut looks = 0;
    let preview = Place::new().preview(move |request| {
        Some(Ok(match request {
            Request::Status => {
                looks += 1;
                let load = match looks {
                    1 => Load::Blank,
                    2 => Load::Loading,
                    _ => Load::Loaded,
                };
                Reply::Session(Box::new(view(load)))
            }
            _ => Reply::Done,
        }))
    });
    let (result, page) = preview.succeeds(&["open", "localhost:3000", "--viewport", "820x1180"]);
    assert_eq!(result["running"], true);
    assert_eq!(result["load"], json!({"state": "loaded"}));
    assert_eq!(page["url"], "http://localhost:3000/");
    assert_eq!(page["title"], "Fixture");
    let requests = preview.page.0.lock().unwrap().requests.clone();
    assert_eq!(
        requests[0],
        Request::Open {
            url: "localhost:3000".into(),
            viewport: Some(Viewport::custom(820, 1180).unwrap()),
        }
    );
    assert_eq!(
        requests[1..],
        [Request::Status, Request::Status, Request::Status]
    );
}

#[test]
fn a_load_that_does_not_end_in_time_is_a_timeout() {
    let line = ["open", "http://h/", "--timeout-secs=1"].as_slice();
    for load in [Load::Loading, Load::Blank] {
        let preview = Place::new().preview(move |request| {
            Some(Ok(match request {
                Request::Status => Reply::Session(Box::new(view(load.clone()))),
                _ => Reply::Done,
            }))
        });
        let asked = Instant::now();
        let output = preview.place.run(line);
        let took = asked.elapsed();
        assert_eq!(failed(line, output, 1)["code"], "timeout");
        assert!(took < WELL_BEFORE_THE_DEFAULT_LIMIT, "{took:?}");
    }
}

#[test]
fn open_does_not_wait_past_its_time_limit_for_an_answer() {
    let line = ["open", "http://h/", "--timeout-secs=1"].as_slice();
    for is_late in [
        (|request| *request == Request::Status) as fn(&Request) -> bool,
        |request| *request != Request::Status,
    ] {
        let (command_ended, until_the_command_ends) = mpsc::channel::<()>();
        let preview = Place::new().preview(move |request| {
            if is_late(request) {
                let _ = until_the_command_ends.recv();
            }
            Some(Ok(match request {
                Request::Status => Reply::Session(Box::new(view(Load::Loaded))),
                _ => Reply::Done,
            }))
        });
        let asked = Instant::now();
        let output = preview.place.run(line);
        let took = asked.elapsed();
        drop(command_ended);
        assert_eq!(failed(line, output, 1)["code"], "timeout");
        assert!(took < WELL_BEFORE_THE_DEFAULT_LIMIT, "{took:?}");
    }
}

#[test]
fn an_address_whose_tab_is_closed_while_it_loads_may_have_been_opened() {
    for line in [
        ["open", "http://h/"].as_slice(),
        &["tab", "new", "http://h/"],
    ] {
        let preview = Place::new().preview(|request| {
            Some(match request.inside() {
                Request::Status => Err(Error::new(ErrorCode::NotFound, "タブ 4 はありません")),
                _ => {
                    let mut opened = view(Load::Loading);
                    opened.tab = 4;
                    Ok(Reply::Session(Box::new(opened)))
                }
            })
        });
        let error = failed(line, preview.place.run(line), 3);
        assert_eq!(error["code"], "outcome_unknown");
    }
}

#[test]
fn an_address_whose_answer_is_lost_may_not_have_been_opened() {
    let preview = Place::new().preview(|request| match request {
        Request::Status => Some(Ok(Reply::Session(Box::new(view(Load::Loaded))))),
        _ => None,
    });
    let line = ["open", "http://h/"].as_slice();
    let error = failed(line, preview.place.run(line), 3);
    assert_eq!(error["code"], "outcome_unknown");
}

#[test]
fn status_reads_the_session_of_the_named_worktree() {
    let mut frozen = view(Load::Loaded);
    frozen.frozen = feedback().frames.pop();
    let preview = Preview::replying(Reply::Session(Box::new(frozen)));
    let line = ["status", "--repo", preview.place.repo.to_str().unwrap()];
    let mut elsewhere = preview.place.command(&line);
    let (result, page) = succeeded(&line, elsewhere.current_dir("/").output().unwrap());
    assert_eq!(result["running"], true);
    assert_eq!(result["phase"], json!({"state": "ready"}));
    assert_eq!(result["frozen"]["id"], 5);
    assert_eq!(result["console_seq"], 2);
    assert_eq!(page["title"], "Fixture");
}

#[test]
fn status_names_the_size_and_whether_it_is_a_custom_one() {
    let custom = Viewport::custom(1280, 800).unwrap();
    for (viewport, mobile, is_custom) in [
        (Viewport::MOBILE, true, false),
        (Viewport::DESKTOP, false, false),
        (custom, false, true),
    ] {
        let mut shown = view(Load::Loaded);
        shown.viewport = viewport;
        let preview = Preview::replying(Reply::Session(Box::new(shown)));
        let (result, _) = preview.succeeds(&["status"]);
        assert_eq!(
            result["viewport"],
            json!({"width": viewport.width, "height": viewport.height,
                "mobile": mobile, "custom": is_custom})
        );
    }
}

#[test]
fn a_screenshot_is_a_path_and_never_replaces_a_file() {
    let place = Place::new();
    let shot = place.repo.join("shot.png");
    std::fs::write(&shot, PNG).unwrap();
    let preview = place.preview({
        let path = shot.clone();
        move |_| {
            Some(Ok(Reply::Shot(Shot {
                path: path.clone(),
                width: 780,
                height: 1688,
                trial: None,
            })))
        }
    });
    let (result, page) = preview.succeeds(&["screenshot", "--full-page"]);
    assert_eq!(result, json!({"path": shot, "width": 780, "height": 1688}));
    assert_eq!(page, Value::Null);
    assert_eq!(
        preview.last_request(),
        Request::Screenshot { full_page: true }
    );

    let copy = preview.place.repo.join("copy.png");
    let line = ["screenshot", "--out", "copy.png"].as_slice();
    let (result, _) = preview.succeeds(line);
    assert_eq!(result["path"], json!(copy));
    assert_eq!(std::fs::read(&copy).unwrap(), PNG);
    assert_eq!(
        preview.last_request(),
        Request::Screenshot { full_page: false }
    );

    let line = ["screenshot", "--out", "open umask.png"].as_slice();
    let mut without_a_mask = Command::new("sh");
    without_a_mask
        .args(["-c", "umask 0; exec \"$0\" \"$@\"", CONTROL])
        .args(line)
        .current_dir(&preview.place.repo)
        .envs(preview.place.variables());
    succeeded(line, without_a_mask.output().unwrap());
    let picture = std::fs::metadata(preview.place.repo.join("open umask.png")).unwrap();
    assert_eq!(picture.permissions().mode() & 0o777, 0o600);

    let line = ["screenshot", "--out", "copy.png"].as_slice();
    std::fs::write(&copy, b"kept").unwrap();
    let error = failed(line, preview.place.run(line), 1);
    assert_eq!(error["code"], "storage");
    assert_eq!(std::fs::read(&copy).unwrap(), b"kept");
}

fn listing(reply: Reply) -> Preview {
    Place::new().preview(move |request| {
        Some(Ok(match request {
            Request::Observe { .. } => Reply::Observed(Box::new(Observed {
                console_dropped_before: 7,
                network_dropped_before: 3,
                ..Default::default()
            })),
            _ => reply.clone(),
        }))
    })
}

#[test]
fn console_and_network_pass_their_filters_and_list_under_page() {
    let entry = ConsoleEntry {
        seq: 9,
        level: Level::Error,
        source: ConsoleSource::Exception,
        text: "boom".into(),
        url: Some("http://localhost:3000/app.js".into()),
        line: Some(3),
        column: Some(1),
        at_ms: 1,
    };
    let preview = listing(Reply::Console(vec![entry]));
    let (result, page) = preview.succeeds(&[
        "console",
        "--level=error",
        "--text=boom",
        "--after=8",
        "--limit=5",
    ]);
    let told = json!({"count": 1, "last_seq": 9, "dropped_before": 7});
    assert_eq!(result, told);
    assert_eq!(page["console"][0]["text"], "boom");
    assert_eq!(page["console"][0]["line"], 3);
    let filter = ConsoleFilter {
        after: Some(8),
        min_level: Some(Level::Error),
        text: Some("boom".into()),
        limit: Some(5),
    };
    assert_eq!(preview.asked()[0], Request::Console { filter });

    let entry = NetworkEntry {
        seq: 4,
        method: "GET".into(),
        url: "http://localhost:3000/api".into(),
        kind: "Fetch".into(),
        status: Some(500),
        mime: None,
        started_ms: 1,
        duration_ms: Some(2.5),
        size: Some(10),
        failure: None,
        request_headers: Vec::new(),
        response_headers: Vec::new(),
    };
    let preview = listing(Reply::Network(vec![entry]));
    let (result, page) = preview.succeeds(&["network", "--failed", "--text", "api"]);
    let told = json!({"count": 1, "last_seq": 4, "dropped_before": 3});
    assert_eq!(result, told);
    assert_eq!(page["network"][0]["status"], 500);
    let filter = NetworkFilter {
        failed_only: true,
        text: Some("api".into()),
        ..NetworkFilter::default()
    };
    assert_eq!(preview.asked()[0], Request::Network { filter });
}

#[test]
fn a_response_prints_its_body_under_page_and_what_is_known_of_it_under_result() {
    let body = ResponseBody {
        seq: 7,
        method: "GET".into(),
        url: "http://localhost:3000/api".into(),
        status: Some(500),
        mime: Some("application/json".into()),
        text: Some(r#"{"error":"在庫がありません"}"#.into()),
        bytes: 90_000,
        is_finished: true,
        is_cut: true,
        is_redacted: false,
    };
    let picture = ResponseBody {
        text: None,
        ..body.clone()
    };
    let preview = Preview::replying(Reply::ResponseBody(Box::new(body)));
    let (result, page) = preview.succeeds(&["response", "7", "--tab", "4"]);
    let known = json!({"seq": 7, "status": 500, "text": true, "bytes": 90_000, "finished": true, "cut": true,
        "redacted": false});
    assert_eq!(result, known);
    assert_eq!(page["body"], r#"{"error":"在庫がありません"}"#);
    assert_eq!(page["mime"], "application/json");
    let asked = Request::ResponseBody { seq: 7 };
    assert_eq!(preview.last_request(), asked.in_tab(4));

    let preview = Preview::replying(Reply::ResponseBody(Box::new(picture)));
    let (result, page) = preview.succeeds(&["response", "7"]);
    assert_eq!(
        (&result["text"], &page["body"]),
        (&json!(false), &Value::Null)
    );
}

#[test]
fn a_connection_is_set_and_told_with_the_session() {
    let preview = Preview::replying(Reply::Session(Box::new(SessionView {
        connection: Connection::Slow3g,
        ..view(Load::Loaded)
    })));
    let (result, _) = preview.succeeds(&["connection", "3g"]);
    assert_eq!(result["connection"], "3g");
    let connection = Connection::Slow3g;
    assert_eq!(
        preview.last_request(),
        Request::SetConnection { connection }
    );
}

#[test]
fn an_appearance_is_set_in_part_and_told_with_the_session() {
    let preview = Preview::replying(Reply::Session(Box::new(SessionView {
        appearance: Appearance {
            colors: Colors::Dark,
            motion: Motion::Reduced,
        },
        ..view(Load::Loaded)
    })));
    let (result, _) = preview.succeeds(&["appearance", "--colors", "dark"]);
    let both = json!({"colors": "dark", "motion": "reduced"});
    assert_eq!(result["appearance"], both);
    let of_the_colors = Request::SetAppearance {
        colors: Some(Colors::Dark),
        motion: None,
    };
    assert_eq!(preview.last_request(), of_the_colors);
    preview.succeeds(&["appearance", "--motion", "full", "--tab", "4"]);
    let of_the_motion = Request::SetAppearance {
        colors: None,
        motion: Some(Motion::Full),
    };
    assert_eq!(preview.last_request(), of_the_motion.in_tab(4));
}

#[test]
fn inspect_prints_the_element_under_page() {
    let preview = Preview::replying(Reply::Element(Box::new(element())));
    let (result, page) = preview.succeeds(&["inspect", "--at", "12,3.5"]);
    assert_eq!(result, Value::Null);
    assert_eq!(page["element"]["selector"], "#save");
    assert_eq!(page["element"]["styles"]["color"], "red");
    let target = Target::Point { x: 12.0, y: 3.5 };
    assert_eq!(preview.last_request(), Request::Inspect { target });
}

fn acted(request: &Request) -> Option<Result<Reply>> {
    Some(Ok(match request {
        Request::Status => Reply::Session(Box::new(SessionView {
            tab: 4,
            ..view(Load::Loaded)
        })),
        Request::InTab { request, .. } => return acted(request),
        Request::Observe { .. } => Reply::Observed(Box::new(Observed {
            errors: 1,
            pending_requests: 2,
            ..Default::default()
        })),
        Request::Probe { .. } => Reply::Sight(Sight::Hidden),
        _ => Reply::Acted(Acted {
            tab: 4,
            since: BEFORE,
            hit: Some(Hit::Target),
        }),
    }))
}

impl Preview {
    fn asked(&self) -> Vec<Request> {
        let state = self.page.0.lock().unwrap();
        state.requests.iter().map(|r| r.inside().clone()).collect()
    }

    fn acts_asked(&self) -> Vec<Request> {
        let looks = |request: &Request| {
            matches!(
                request,
                Request::Status | Request::Observe { .. } | Request::Probe { .. }
            )
        };
        self.asked().into_iter().filter(|r| !looks(r)).collect()
    }
}

fn click_on(target: Target) -> Request {
    Request::Click {
        target,
        button: Button::Left,
        count: 1,
        accept_dialog: None,
    }
}

#[test]
fn an_action_names_its_tab_and_what_was_seen_since() {
    let preview = Place::new().preview(acted);
    let line = ["click", "--selector=#save", "--button=right", "--count=2"];
    let (result, page) = preview.succeeds(&line);
    assert_eq!(result["action"], "acknowledged");
    assert_eq!(
        (&result["tab"], &result["hit"]),
        (&json!(4), &json!("target"))
    );
    assert_eq!(
        result["observed"],
        json!({
            "until": "acknowledged", "errors_so_far": 1, "failed_requests_so_far": 0,
            "aborted_requests": 0, "pending_requests": 2, "history_gap": false,
        })
    );
    assert_eq!(page, Value::Null);
    let state = preview.page.0.lock().unwrap();
    let is_in_the_tab = |r: &Request| matches!(r, Request::InTab { tab: 4, .. });
    assert!(state.requests[1..].iter().all(is_in_the_tab));
    drop(state);
    let since = BEFORE;
    let with_entries = false;
    assert_eq!(
        preview.asked()[1..],
        [
            Request::Click {
                accept_dialog: None,
                target: target(),
                button: Button::Right,
                count: 2,
            },
            Request::Observe {
                since,
                with_entries
            },
        ]
    );
    preview.succeeds(&[
        "type",
        "日本語",
        "--selector",
        "#save",
        "--submit",
        "--clear",
    ]);
    assert_eq!(
        preview.acts_asked()[1],
        Request::Type {
            clear: true,
            text: "日本語".into(),
            target: Some(target()),
            submit: true,
        }
    );
}

#[test]
fn a_report_shows_entries_and_dialogs_under_page() {
    let preview = Place::new().preview(|request| match request.inside() {
        Request::Observe { with_entries, .. } => {
            assert!(with_entries);
            Some(Ok(Reply::Observed(Box::new(Observed {
                errors: 1,
                dialogs: vec![Dialog {
                    kind: "confirm".into(),
                    message: "削除しますか?".into(),
                    accepted: false,
                }],
                ..Default::default()
            }))))
        }
        _ => acted(request),
    });
    let (_, page) = preview.succeeds(&["press", "Escape", "--report"]);
    assert_eq!(page["dialogs"][0]["message"], "削除しますか?");
    assert_eq!(
        (&page["console"], &page["network"]),
        (&json!([]), &json!([]))
    );
}

#[test]
fn a_covered_click_is_refused_with_what_lies_over_it() {
    let preview = Place::new().preview(|request| match request.inside() {
        Request::Click { .. } => Some(Ok(Reply::Covered(Cover {
            selector: ".backdrop".into(),
            tag: "div".into(),
            text: String::new(),
        }))),
        _ => acted(request),
    });
    let line = ["click", "--selector=#save"].as_slice();
    let output = preview.place.run(line);
    assert_eq!(output.status.code(), Some(1));
    let printed = printed(line, &output);
    assert_eq!(printed["error"]["code"], "covered");
    assert_eq!(printed["result"]["action"], "not_sent");
    assert_eq!(printed["page"]["hit_target"]["selector"], ".backdrop");
}

fn seen_after(looks_before: usize, sight: Sight) -> impl FnMut(&Request) -> Option<Result<Reply>> {
    let mut looks = 0;
    move |request| match request.inside() {
        Request::Probe { .. } => {
            looks += 1;
            let seen = if looks > looks_before {
                sight
            } else {
                Sight::Absent
            };
            Some(Ok(Reply::Sight(seen)))
        }
        _ => acted(request),
    }
}

#[test]
fn a_click_waits_in_its_tab_and_clicks_once() {
    let preview = Place::new().preview(seen_after(3, Sight::Visible));
    let (result, _) = preview.succeeds(&["click", "--selector=#save", "--until-selector=.toast"]);
    assert_eq!(result["wait"]["state"], "matched");
    assert_eq!(result["wait"]["met_before_action"], false);
    assert_eq!(result["observed"]["until"], "condition_met");
    assert_eq!(preview.acts_asked(), [click_on(target())]);
    let sought = Sought::Selector(".toast".into());
    assert_eq!(preview.asked()[1], Request::Probe { sought });
}

#[test]
fn an_action_whose_condition_does_not_come_exits_with_six_and_says_it_was_done() {
    let line = [
        "click",
        "--selector=#save",
        "--until-selector=.toast",
        "--timeout-secs=1",
    ];
    let mut looks = 0;
    let is_frozen_later = move |request: &Request| match request.inside() {
        Request::Probe { .. } => {
            looks += 1;
            Some(match looks {
                1 => Ok(Reply::Sight(Sight::Absent)),
                _ => Err(Error::new(ErrorCode::Conflict, "注釈")),
            })
        }
        _ => acted(request),
    };
    for (preview, state, reason) in [
        (Place::new().preview(acted), "timed_out", Value::Null),
        (
            Place::new().preview(is_frozen_later),
            "interrupted",
            json!("conflict"),
        ),
    ] {
        let output = preview.place.run(&line);
        assert_eq!(output.status.code(), Some(6), "{output:?}");
        let printed = printed(&line, &output);
        assert_eq!(printed["error"]["code"], "condition_unmet");
        assert_eq!(printed["result"]["action"], "acknowledged");
        assert_eq!(printed["result"]["wait"]["state"], state);
        assert_eq!(printed["result"]["wait"]["reason"], reason);
        assert_eq!(printed["result"]["observed"]["until"], state);
        assert_eq!(preview.acts_asked(), [click_on(target())]);
    }
}

#[test]
fn a_selector_that_cannot_be_read_stops_the_action_before_it_is_sent() {
    let preview = Place::new().preview(|request| match request.inside() {
        Request::Probe { .. } => Some(Err(Error::new(ErrorCode::InvalidRequest, "理由"))),
        _ => acted(request),
    });
    let line = ["click", "--selector=#save", "--until-selector=]"].as_slice();
    let output = preview.place.run(line);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(preview.acts_asked(), []);
}

#[test]
fn wait_alone_ends_with_a_timeout_that_keeps_what_was_seen() {
    let preview = Place::new().preview(acted);
    let line = ["wait", "--selector=.toast", "--timeout-secs=1"].as_slice();
    let output = preview.place.run(line);
    assert_eq!(output.status.code(), Some(1));
    let printed = printed(line, &output);
    assert_eq!(printed["error"]["code"], "timeout");
    assert_eq!(printed["result"]["wait"]["state"], "timed_out");
    assert_eq!(printed["result"]["observed"]["errors_so_far"], 1);
    let present = ["wait", "--selector=.toast", "--state=present"];
    let (result, _) = preview.succeeds(&present);
    assert_eq!(result["wait"]["state"], "matched");
}

#[test]
fn a_reload_waits_for_another_document() {
    let mut looks = 0;
    let preview = Place::new().preview(move |request| match request.inside() {
        Request::Status => {
            looks += 1;
            let documents = if looks > 3 { 2 } else { 1 };
            let now = Some(Moment {
                documents,
                ..BEFORE
            });
            let shown = SessionView {
                now,
                ..view(Load::Loaded)
            };
            Some(Ok(Reply::Session(Box::new(shown))))
        }
        _ => acted(request),
    });
    let (result, _) = preview.succeeds(&["reload"]);
    assert_eq!(result["observed"]["until"], "loaded");
    let is_status = |request: &&Request| **request == Request::Status;
    assert_eq!(preview.asked().iter().filter(is_status).count(), 4);
}

#[test]
fn an_older_service_is_told_apart_before_anything_is_sent() {
    let preview = Place::new().preview(|request| match request.inside() {
        Request::Status => {
            let old = SessionView {
                now: None,
                ..view(Load::Loaded)
            };
            Some(Ok(Reply::Session(Box::new(old))))
        }
        _ => acted(request),
    });
    let line = ["click", "--selector=#save"].as_slice();
    let error = failed(line, preview.place.run(line), 1);
    assert_eq!(error["code"], "unavailable");
    assert_eq!(preview.acts_asked(), []);
}

#[test]
fn type_and_evaluate_read_stdin() {
    let preview = Place::new().preview(|request| {
        Some(Ok(match request {
            Request::Evaluate { .. } => Reply::Value(json!({"items": [1, 2]})),
            _ => return acted(request),
        }))
    });
    let piped = |line: &[&str], text: &str| {
        let mut child = preview
            .place
            .command(line)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        drop(stdin);
        succeeded(line, child.wait_with_output().unwrap())
    };
    piped(&["type", "-"], "一行目\n二行目");
    assert_eq!(
        preview.acts_asked()[0],
        Request::Type {
            clear: false,
            text: "一行目\n二行目".into(),
            target: None,
            submit: false,
        }
    );
    let (result, page) = piped(&["evaluate", "-"], "window.items");
    assert_eq!(result, Value::Null);
    assert_eq!(page, json!({"value": {"items": [1, 2]}}));
    let expression = "window.items".into();
    assert_eq!(preview.last_request(), Request::Evaluate { expression });
}

#[test]
fn feedback_list_adds_the_prompt_only_when_asked_and_when_there_is_something_to_say() {
    let preview = Place::new().preview(|request| {
        Some(Ok(match request {
            Request::FeedbackPrompt => Reply::Prompt(PromptDraft {
                revision: 1,
                text: "本文".into(),
                screenshots: vec!["/shots/5-marked.png".into()],
                shortened: false,
            }),
            _ => Reply::Feedback(feedback()),
        }))
    });
    let (result, page) = preview.succeeds(&["feedback", "list"]);
    assert_eq!(result["annotations"][0]["comment"], "余白を広げる");
    assert_eq!(result["prompt"], Value::Null);
    assert_eq!(page["elements"][0]["element"]["selector"], "#save");
    assert_eq!(preview.last_request(), Request::FeedbackList);
    let (result, page) = preview.succeeds(&["feedback", "list", "--prompt"]);
    assert_eq!(
        result["prompt"],
        json!({"screenshots": ["/shots/5-marked.png"], "shortened": false})
    );
    assert_eq!(page["prompt"], "本文");

    let empty = Preview::replying(Reply::Feedback(Feedback::default()));
    let (result, _) = empty.succeeds(&["feedback", "list", "--prompt"]);
    assert_eq!(result["annotations"], json!([]));
    assert_eq!(empty.last_request(), Request::FeedbackList);
}

fn edited(revision: u64) -> Feedback {
    let mut edited = feedback();
    edited.revision = revision;
    edited.annotations[0].comment = format!("版 {revision}");
    edited
}

fn feedback_in(progress: Progress) -> Feedback {
    let mut feedback = feedback();
    feedback.annotations[0].review.progress = progress;
    feedback
}

#[test]
fn feedback_wait_answers_once_the_person_hands_an_annotation_over() {
    let mut looks = 0;
    let preview = Place::new().preview(move |request| {
        Some(Ok(match request {
            Request::FeedbackAwait => {
                looks += 1;
                Reply::Feedback(match looks {
                    1 => Feedback::default(),
                    2 => feedback_in(Progress::Written),
                    _ => feedback_in(Progress::Handed),
                })
            }
            Request::FeedbackPrompt => Reply::Prompt(PromptDraft {
                revision: 1,
                text: "本文".into(),
                screenshots: Vec::new(),
                shortened: false,
            }),
            _ => Reply::Feedback(feedback_in(Progress::Handed)),
        }))
    });
    let (result, page) = preview.succeeds(&["feedback", "wait"]);
    assert_eq!(result["why"], "handed");
    assert_eq!(result["annotations"][0]["state"], "handed");
    assert_eq!(page["prompt"], "本文");
    let asked = &preview.page.0.lock().unwrap().requests;
    let looks = asked.iter().filter(|r| **r == Request::FeedbackAwait);
    assert_eq!(looks.count(), 3);
}

#[test]
fn feedback_wait_that_brings_nothing_is_a_timeout_and_can_be_repeated() {
    let preview = Preview::replying(Reply::Feedback(feedback_in(Progress::Reported)));
    let line = ["feedback", "wait", "--timeout-secs", "1"].as_slice();
    let error = failed(line, preview.place.run(line), 1);
    assert_eq!(error["code"], "timeout");
}

#[test]
fn a_report_names_its_tab_and_gives_back_the_annotation_with_its_picture() {
    let mut reported = feedback_in(Progress::Reported);
    let mut annotation = reported.annotations.remove(0);
    annotation.review.talk = vec![Said {
        by: Speaker::Agent,
        text: "広げました".into(),
    }];
    annotation.review.after = Some(After {
        frame: reported.frames.remove(0),
        errors: 2,
        failed_requests: 1,
        comparison: None,
    });
    let preview = Preview::replying(Reply::Annotation(Box::new(annotation)));
    let line = ["feedback", "done", "8", "広げました", "--tab", "2"].as_slice();
    let (result, page) = preview.succeeds(line);
    let told = &result["annotation"];
    assert_eq!(told["state"], "reported");
    assert_eq!(told["talk"], json!([{"by": "agent", "text": "広げました"}]));
    assert_eq!(told["after"]["errors"], 2);
    assert_eq!(told["after"]["failed_requests"], 1);
    assert!(told["after"]["picture"]["path"].is_string());
    assert!(told["after"]["picture"]["url"].is_null());
    assert!(page["frames"][0]["url"].is_string());
    let report = Request::FeedbackReport {
        id: 8,
        text: "広げました".into(),
        picture: true,
    };
    assert_eq!(preview.last_request(), report.in_tab(2));
}

fn change(selector: &str) -> Change {
    Change {
        selector: selector.into(),
        pseudo: None,
        property: "width".into(),
        was: "1px".into(),
        then: "2px".into(),
    }
}

#[test]
fn proposals_are_read_from_a_file_and_what_they_change_is_told_as_of_the_page() {
    let annotation = feedback_in(Progress::Asked).annotations.remove(0);
    let tried = Tried {
        picture: "/shots/3-option.png".into(),
        changes: vec![change("#from-the-page")],
        only_in_states: 1,
        left_out: 0,
    };
    let preview = Preview::replying(Reply::Offered(Box::new(Offered {
        annotation,
        tried: vec![tried],
    })));
    let written = r##"[{"name": "広く", "css": "#a { width: 2px }"}]"##;
    let file = preview.place.repo.join("ways.json");
    std::fs::write(&file, written).unwrap();
    let option = format!("--options={}", file.display());
    let line = &["feedback", "ask", "8", "どちら", &option][..];
    let (result, page) = preview.succeeds(line);
    assert_eq!(result["annotation"]["state"], "asked");
    assert_eq!(
        result["options"],
        json!([{"option": 1, "name": "広く", "picture": "/shots/3-option.png", "changes": 1,
                "only_in_states": 1, "left_out": 0}])
    );
    assert!(!result.to_string().contains("from-the-page"));
    assert_eq!(
        page["options"][0]["changes"][0]["selector"],
        "#from-the-page"
    );
    let proposals = web_preview::proposal::read(written).unwrap();
    let asked = Request::FeedbackOffer {
        id: 8,
        text: "どちら".into(),
        proposals,
    };
    assert_eq!(preview.last_request(), asked);
}

#[test]
fn an_annotation_of_an_agent_is_told_with_its_picture_and_whose_it_is() {
    let mut feedback = feedback();
    let annotation = Annotation {
        review: Review::raised(),
        ..feedback.annotations.remove(0)
    };
    let frame = feedback.frames.remove(0);
    let picture = frame.path.clone();
    let preview = Preview::replying(Reply::Raised(Box::new(Raised {
        annotation,
        frame,
        is_shown: false,
        was_there: true,
    })));
    let line = &["feedback", "add", " 薄い ", "--selector", "#a"][..];
    let (result, _) = preview.succeeds(line);
    let told = &result["annotation"];
    assert_eq!(told["raised_by"], "agent");
    assert_eq!(
        (&told["state"], &told["decision"]),
        (&json!("asked"), &Value::Null)
    );
    assert_eq!(result["picture"]["path"], json!(picture));
    assert_eq!(result["window"], false);
    assert_eq!(result["was_there"], true);
    let asked = Request::FeedbackRaise {
        target: Target::Selector("#a".into()),
        comment: " 薄い ".into(),
    };
    assert_eq!(preview.last_request(), asked);

    let preview = Preview::replying(Reply::Done);
    let (result, _) = preview.succeeds(&["feedback", "withdraw", "8"]);
    assert_eq!(result, json!({"withdrawn": 8}));
    assert_eq!(preview.last_request(), Request::FeedbackWithdraw { id: 8 });
}

#[test]
fn proposals_that_cannot_be_read_ask_nothing() {
    let preview = Preview::replying(Reply::Done);
    let file = preview.place.repo.join("ways.json");
    let option = format!("--options={}", file.display());
    let line = &["feedback", "ask", "8", "どちら", &option][..];
    for (written, reason) in [
        (None, "ways.json を読めません"),
        (Some("{"), "JSON"),
        (Some("[]"), "1〜4 件"),
    ] {
        if let Some(written) = written {
            std::fs::write(&file, written).unwrap();
        }
        let error = failed(line, preview.place.run(line), 2);
        assert_eq!(error["code"], "invalid_request");
        assert!(
            error["message"].as_str().unwrap().contains(reason),
            "{error}"
        );
    }
    assert!(preview.page.0.lock().unwrap().requests.is_empty());
}

#[test]
fn a_choice_and_what_the_page_lacks_of_it_are_told() {
    let mut reported = feedback_in(Progress::Reported);
    let mut annotation = reported.annotations.remove(0);
    let frame = reported.frames.remove(0);
    annotation.review.choice = Some(Choice {
        option: Some(2),
        values: vec![24.0],
        css: "#a { width: 2px }".into(),
        changes: vec![change("#from-the-page"), change("#b")],
        left_out: 0,
        frame: Some(frame.clone()),
    });
    annotation.review.after = Some(After {
        frame,
        errors: 0,
        failed_requests: 0,
        comparison: Some(Comparison {
            same: 1,
            differing: vec![Difference {
                change: change("#from-the-page"),
                now: Some("3px".into()),
            }],
        }),
    });
    let preview = Preview::replying(Reply::Annotation(Box::new(annotation)));
    let (result, page) = preview.succeeds(&["feedback", "done", "8", "広げた"]);
    let told = &result["annotation"];
    assert_eq!(told["choice"]["option"], 2);
    assert_eq!(told["choice"]["values"], json!([24.0]));
    assert_eq!(told["choice"]["css"], "#a { width: 2px }");
    assert_eq!(
        told["after"]["comparison"],
        json!({"same": 1, "differing": 1})
    );
    assert!(!result.to_string().contains("from-the-page"));
    let differing = &page["differing"][0];
    assert_eq!(differing["annotation"], told["id"]);
    assert_eq!(differing["differing"][0]["then"], "2px");
    assert_eq!(differing["differing"][0]["now"], "3px");
}

#[test]
fn what_an_older_service_does_not_know_says_so() {
    let preview = Place::new().preview(|_| {
        let refused = "要求の形式が正しくありません: unknown variant `feedback_await`";
        Some(Err(Error::new(ErrorCode::InvalidRequest, refused)))
    });
    for line in [
        &["feedback", "wait"][..],
        &["feedback", "start", "8"],
        &["feedback", "add", "薄い", "--at", "1,2"],
        &["feedback", "withdraw", "8"],
        &["response", "1"],
        &["connection", "3g"],
        &["appearance", "--colors", "dark"],
    ] {
        let error = failed(line, preview.place.run(line), 1);
        assert_eq!(error["code"], "unavailable");
        assert!(error["message"].as_str().unwrap().contains("古い版"));
    }
}

fn feedback_edited_by_the_first(edits: u64) -> Preview {
    let mut revision = 1;
    Place::new().preview(move |request| {
        Some(Ok(match request {
            Request::FeedbackPrompt => {
                revision = (revision + 1).min(edits + 1);
                Reply::Prompt(PromptDraft {
                    revision,
                    text: format!("版 {revision}"),
                    screenshots: Vec::new(),
                    shortened: false,
                })
            }
            _ => Reply::Feedback(edited(revision)),
        }))
    })
}

#[test]
fn a_prompt_belongs_to_the_annotations_it_is_listed_with() {
    let line = ["feedback", "list", "--prompt"].as_slice();
    let (result, page) = feedback_edited_by_the_first(1).succeeds(line);
    assert_eq!(result["revision"], 2);
    assert_eq!(result["annotations"][0]["comment"], "版 2");
    assert_eq!(page["prompt"], "版 2");

    let never_still = feedback_edited_by_the_first(u64::MAX - 1);
    let error = failed(line, never_still.place.run(line), 1);
    assert_eq!(error["code"], "conflict");
}

#[test]
fn a_prompt_for_annotations_deleted_meanwhile_is_not_an_error() {
    let mut is_deleted = false;
    let preview = Place::new().preview(move |request| {
        Some(match request {
            Request::FeedbackPrompt => {
                is_deleted = true;
                Err(Error::new(ErrorCode::InvalidRequest, "注釈がありません"))
            }
            _ if is_deleted => Ok(Reply::Feedback(Feedback::default())),
            _ => Ok(Reply::Feedback(feedback())),
        })
    });
    let (result, _) = preview.succeeds(&["feedback", "list", "--prompt"]);
    assert_eq!(result["annotations"], json!([]));
    assert_eq!(result["prompt"], Value::Null);
}

#[test]
fn a_lost_connection_does_not_say_that_the_session_is_closed() {
    let place = Place::new();
    let socket = place.socket();
    paths::private_dir(socket.parent().unwrap()).unwrap();
    let host = UnixListener::bind(&socket).unwrap();
    let hangs_up = thread::spawn(move || {
        let (mut stream, _) = host.accept().unwrap();
        wire::read_message::<ClientMessage>(&mut stream, MAX_CLIENT_JSON).unwrap();
        host
    });
    let line = ["close"].as_slice();
    let error = failed(line, place.run(line), 3);
    assert_eq!(error["code"], "outcome_unknown");
    drop(hangs_up.join().unwrap());
}

#[test]
fn close_returns_once_the_session_is_gone() {
    let preview = Preview::replying(Reply::Done);
    let (result, page) = preview.succeeds(&["close"]);
    assert_eq!((result, page), (json!({"running": false}), Value::Null));
    assert_eq!(preview.last_request(), Request::Close);
    let (result, _) = preview.succeeds(&["status"]);
    assert_eq!(result, json!({"running": false}));
}

#[test]
fn a_second_host_yields_to_the_first() {
    let preview = Preview::replying(Reply::Done);
    let (result, page) = preview.succeeds(&["serve"]);
    assert_eq!(result["started"], false);
    assert_eq!(result["socket"], json!(preview.place.socket()));
    assert_eq!(page, Value::Null);
    preview.succeeds(&["record", "start"]);
}

#[test]
fn every_error_has_its_exit_code() {
    for (code, name, exit) in [
        (ErrorCode::Conflict, "conflict", 1),
        (ErrorCode::NavigationRefused, "navigation_refused", 1),
        (ErrorCode::NotFound, "not_found", 1),
        (ErrorCode::Unavailable, "unavailable", 1),
        (ErrorCode::Storage, "storage", 1),
        (ErrorCode::Timeout, "timeout", 1),
        (ErrorCode::TooLarge, "too_large", 1),
        (ErrorCode::InvalidRequest, "invalid_request", 2),
        (ErrorCode::OutcomeUnknown, "outcome_unknown", 3),
        (ErrorCode::NoBrowser, "no_browser", 4),
        (ErrorCode::BrowserCrashed, "browser_crashed", 5),
        (ErrorCode::LoadFailed, "load_failed", 5),
        (ErrorCode::EvaluationFailed, "evaluation_failed", 5),
    ] {
        let preview = Preview::refusing(code);
        let line = ["evaluate", "1"].as_slice();
        let output = preview.place.run(line);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("理由"),
            exit == 2,
            "{name}"
        );
        let error = failed(line, output, exit);
        assert_eq!(error, json!({"code": name, "message": "理由"}));
    }
}

#[test]
fn open_tells_a_failed_page_from_a_missing_browser() {
    let failure = Load::Failed {
        reason: "net::ERR_CONNECTION_REFUSED".into(),
    };
    let missing = Phase::NoBrowser {
        searched: vec!["/Applications/Google Chrome.app".into()],
    };
    for (load, phase, code, exit) in [
        (failure, Phase::Ready, "load_failed", 5),
        (Load::Loading, missing, "no_browser", 4),
    ] {
        let mut shown = view(load);
        shown.phase = phase;
        let preview = Place::new().preview(move |request| {
            Some(Ok(match request {
                Request::Status => Reply::Session(Box::new(shown.clone())),
                _ => Reply::Done,
            }))
        });
        let line = ["open", "http://localhost:1/"].as_slice();
        assert_eq!(failed(line, preview.place.run(line), exit)["code"], code);
    }
}

#[test]
fn an_action_whose_answer_is_lost_has_an_unknown_outcome() {
    let preview = Place::new().preview(|request| match request.inside() {
        Request::Status => acted(request),
        _ => None,
    });
    let line = ["click", "--at=1,1"].as_slice();
    let error = failed(line, preview.place.run(line), 3);
    assert_eq!(error["code"], "outcome_unknown");
    let line = ["console"].as_slice();
    let error = failed(line, preview.place.run(line), 1);
    assert_eq!(error["code"], "unavailable");
}

#[test]
fn a_directory_that_is_not_there_is_refused_before_the_recording_ends() {
    let preview = Preview::refusing(ErrorCode::NotFound);
    let line = ["record", "stop", "--out", "missing/a.mov"].as_slice();
    let error = failed(line, preview.place.run(line), 1);
    assert_eq!(error["code"], "storage");
    assert!(preview.page.0.lock().unwrap().requests.is_empty());
}

#[cfg(feature = "native")]
mod drawing {
    use web_preview::frame::{self, Rgba};
    use web_preview::jpeg;
    use web_preview::model::{ImageFormat, Note, Recording, RecordingEnd, Scene, Still, Story};
    use web_preview::movie::Movie;

    use super::*;

    fn flat(width: u32, height: u32) -> Rgba {
        Rgba {
            width,
            height,
            pixels: vec![255; (width * height * 4) as usize],
        }
    }

    #[test]
    fn a_recording_is_copied_beside_its_annotated_version_and_replaces_neither() {
        let place = Place::new();
        let mov = place.repo.join("recording.mov");
        let mut movie = Movie::create(&mov, (320, 200)).unwrap();
        movie.add(0, &jpeg::encode(&flat(320, 200))).unwrap();
        movie.finish(500).unwrap();
        let still = place.repo.join("still-01.jpg");
        std::fs::write(&still, jpeg::encode(&flat(320, 200))).unwrap();
        let story = Story {
            tab: 1,
            scenes: vec![Scene {
                at_ms: 0,
                css_width: 320.0,
                notes: vec![Note {
                    text: "保存を押す".into(),
                    selector: None,
                    wants_a_box: false,
                    rect: None,
                }],
            }],
            clicks: Vec::new(),
        };
        let told = place.repo.join("annotations.json");
        std::fs::write(&told, serde_json::to_vec(&story).unwrap()).unwrap();
        let preview = place.preview({
            let recording = Recording {
                path: mov.clone(),
                width: 320,
                height: 200,
                duration_ms: 500,
                frames: 1,
                ended: RecordingEnd::Stopped,
                stills: vec![Still {
                    path: still,
                    at_ms: 0,
                }],
                story: told,
            };
            move |_| Some(Ok(Reply::Recording(recording.clone())))
        });
        let line = ["record", "stop", "--annotated", "--out", "a.mov"].as_slice();
        let (result, _) = preview.succeeds(line);
        let repo = &preview.place.repo;
        assert_eq!(result["path"], json!(repo.join("a.mov")));
        assert_eq!(
            result["annotated_path"],
            json!(repo.join("a-annotated.mov"))
        );
        let open = |name: &str| Movie::open(&repo.join(name)).unwrap();
        assert_eq!(open("a.mov").size(), (320, 200));
        assert!(open("a-annotated.mov").size().1 > 200);
        let still = &result["stills"][0];
        assert!(Path::new(still["annotated_path"].as_str().unwrap()).is_file());

        std::fs::remove_file(repo.join("a.mov")).unwrap();
        let asked = preview.page.0.lock().unwrap().requests.len();
        let error = failed(line, preview.place.run(line), 1);
        assert_eq!(error["code"], "storage");
        assert_eq!(preview.page.0.lock().unwrap().requests.len(), asked);
    }

    fn a_burst_a_hold_and_one_more() -> Vec<u32> {
        (0..10).map(|number| 33 * number).chain([1_297]).collect()
    }

    fn seconds_of_mp4(path: &Path) -> f64 {
        let bytes = std::fs::read(path).unwrap();
        let at = bytes.windows(4).position(|kind| kind == b"mvhd").unwrap() + 4;
        let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(bytes[at], 0, "the version of the header");
        f64::from(number(at + 16)) / f64::from(number(at + 12))
    }

    #[test]
    fn an_mp4_lasts_as_long_as_the_recording_however_it_ends() {
        let place = Place::new();
        let jpeg = jpeg::encode(&flat(320, 200));
        let cases = [
            (vec![0], 40),
            (vec![0], 3_000),
            (vec![0, 40, 80], 2_500),
            (vec![0, 1_500], 1_540),
            (vec![0, 1_500], 1_590),
            (vec![0, 40, 1_500], 2_500),
            (a_burst_a_hold_and_one_more(), 1_302),
            (a_burst_a_hold_and_one_more(), 1_317),
        ];
        let check = &|number: usize, starts: &[u32], end_ms: u32| {
            let (mov, mp4) = (format!("{number}.mov"), format!("{number}.mp4"));
            let mut movie = Movie::create(&place.repo.join(&mov), (320, 200)).unwrap();
            for &at_ms in starts {
                movie.add(at_ms, &jpeg).unwrap();
            }
            movie.finish(end_ms).unwrap();
            let line = ["compare", &mov, &mov, "--out", &mp4];
            succeeded(&line, place.run(&line));
            let written = seconds_of_mp4(&place.repo.join(&mp4));
            let wanted = f64::from(end_ms) / 1_000.0;
            assert!(
                (written - wanted).abs() < 0.1,
                "{starts:?}: {written} of {wanted}"
            );
        };
        for cases in cases.iter().enumerate().collect::<Vec<_>>().chunks(4) {
            thread::scope(|scope| {
                for &(number, (starts, end_ms)) in cases {
                    scope.spawn(move || check(number, starts, *end_ms));
                }
            });
        }
    }

    #[test]
    fn compare_puts_two_pictures_beside_each_other_without_a_session() {
        let place = Place::new();
        for (name, width) in [("before.png", 200), ("after.png", 300)] {
            let png = frame::encode_png(&flat(width, 100)).unwrap();
            std::fs::write(place.repo.join(name), png).unwrap();
        }
        let line = ["compare", "before.png", "after.png", "--out", "both.png"].as_slice();
        let (result, _) = succeeded(line, place.run(line));
        let png = std::fs::read(place.repo.join("both.png")).unwrap();
        let both = frame::decode(ImageFormat::Png, &png).unwrap();
        assert_eq!(result["width"], json!(both.width));
        assert!(both.width >= 500 && both.height > 100);
        assert_eq!(failed(line, place.run(line), 1)["code"], "storage");
    }

    fn noted(selector: Option<&str>) -> Vec<Note> {
        vec![Note {
            text: "追加".into(),
            selector: selector.map(str::to_owned),
            wants_a_box: selector.is_some(),
            rect: None,
        }]
    }

    fn shows_a_noted_page(inspected: impl FnMut() -> Result<Reply> + Send + 'static) -> Preview {
        shows_a_page_with(|| noted(Some("#add")), inspected)
    }

    fn shows_a_page_with(
        notes: impl FnMut() -> Vec<Note> + Send + 'static,
        inspected: impl FnMut() -> Result<Reply> + Send + 'static,
    ) -> Preview {
        shows_a_page_of(|| 100.0, notes, inspected)
    }

    fn shows_a_page_of(
        mut width: impl FnMut() -> f64 + Send + 'static,
        mut notes: impl FnMut() -> Vec<Note> + Send + 'static,
        mut inspected: impl FnMut() -> Result<Reply> + Send + 'static,
    ) -> Preview {
        let place = Place::new();
        let shot = place.repo.join("shot.png");
        std::fs::write(&shot, frame::encode_png(&flat(200, 200)).unwrap()).unwrap();
        place.preview(move |request| {
            Some(match request {
                Request::Status => Ok(Reply::Session(Box::new(view(Load::Loaded)))),
                Request::Notes => Ok(Reply::Notes(notes())),
                Request::Screenshot { .. } => Ok(Reply::Shot(Shot {
                    path: shot.clone(),
                    width: 200,
                    height: 200,
                    trial: None,
                })),
                Request::PageWidth => Ok(Reply::Value(json!(width()))),
                Request::Inspect { .. } => inspected(),
                other => panic!("{other:?}"),
            })
        })
    }

    fn is_boxed(preview: &Preview) -> bool {
        let line = ["screenshot", "--annotated"].as_slice();
        let (result, _) = preview.succeeds(line);
        let png = std::fs::read(result["annotated_path"].as_str().unwrap()).unwrap();
        let image = frame::decode(ImageFormat::Png, &png).unwrap();
        image.pixels[..200 * 200 * 4]
            .iter()
            .any(|&value| value != 255)
    }

    #[test]
    fn a_note_whose_element_is_gone_keeps_its_text_in_the_picture() {
        let gone = shows_a_noted_page(|| Err(Error::new(ErrorCode::NotFound, "ありません")));
        assert!(!is_boxed(&gone));
    }

    #[test]
    fn an_element_is_boxed_only_when_it_stood_still_while_the_picture_was_taken() {
        let mut element = element();
        element.rect.x = 10.0;
        element.rect.y = 10.0;
        let still = element.clone();
        assert!(is_boxed(&shows_a_noted_page(move || {
            Ok(Reply::Element(Box::new(still.clone())))
        })));
        assert!(!is_boxed(&shows_a_noted_page(move || {
            element.rect.x += 20.0;
            Ok(Reply::Element(Box::new(element.clone())))
        })));
    }

    fn at(x: f64, y: f64) -> Result<Reply> {
        let mut element = element();
        (element.rect.x, element.rect.y) = (x, y);
        Ok(Reply::Element(Box::new(element)))
    }

    fn without_a_box(preview: &Preview) -> Value {
        let line = ["screenshot", "--annotated"].as_slice();
        preview.succeeds(line).0["notes_without_box"].clone()
    }

    #[test]
    fn a_note_is_without_a_box_when_it_wanted_one_and_none_is_drawn() {
        let below = shows_a_noted_page(|| at(10.0, 5_000.0));
        assert_eq!(without_a_box(&below), json!([1]));
        let shown = shows_a_noted_page(|| at(10.0, 10.0));
        assert_eq!(without_a_box(&shown), json!([]));
        let text_only = shows_a_page_with(|| noted(None), || panic!("nothing to look for"));
        assert_eq!(without_a_box(&text_only), json!([]));
    }

    #[test]
    fn a_page_that_opens_meanwhile_gets_no_box_of_the_one_before() {
        let mut selectors = [Some("#add"), None].into_iter();
        let preview =
            shows_a_page_with(move || noted(selectors.next().flatten()), || at(10.0, 10.0));
        assert_eq!(without_a_box(&preview), json!([1]));
    }

    const WITHOUT_THE_CONVERTER: &str =
        r#"(version 1)(allow default)(deny process-exec (literal "/usr/bin/avconvert"))"#;

    fn run_without_the_converter(place: &Place, line: &[&str]) -> Output {
        run_restricted(place, WITHOUT_THE_CONVERTER, line)
    }

    fn run_restricted(place: &Place, rules: &str, line: &[&str]) -> Output {
        Command::new("/usr/bin/sandbox-exec")
            .args(["-p", rules, CONTROL])
            .args(line)
            .current_dir(&place.repo)
            .envs(place.variables())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn write_movie(path: &Path, size: (u16, u16)) {
        let mut movie = Movie::create(path, size).unwrap();
        let picture = flat(size.0.into(), size.1.into());
        movie.add(0, &jpeg::encode(&picture)).unwrap();
        movie.finish(500).unwrap();
    }

    #[test]
    fn an_error_names_no_file_that_is_gone() {
        let place = Place::new();
        write_movie(&place.repo.join("a.mov"), (320, 200));
        let line = ["compare", "a.mov", "a.mov", "--out", "both.mp4"].as_slice();
        let error = failed(line, run_without_the_converter(&place, line), 1);
        let message = error["message"].as_str().unwrap();
        assert!(!message.contains("both.mov"), "{message}");
    }

    #[test]
    fn a_video_that_was_made_smaller_is_reported_as_it_is() {
        let place = Place::new();
        write_movie(&place.repo.join("a.mov"), (2_600, 400));
        let line = ["compare", "a.mov", "a.mov", "--out", "both.mp4"].as_slice();
        let (result, _) = succeeded(line, place.run(line));
        let bytes = std::fs::read(place.repo.join("both.mp4")).unwrap();
        let track = bytes.windows(4).position(|kind| kind == b"tkhd").unwrap() + 4;
        let side = |at: usize| u16::from_be_bytes(bytes[track + at..][..2].try_into().unwrap());
        assert_eq!(result["width"], json!(side(76)));
        assert_eq!(result["height"], json!(side(80)));
    }

    #[test]
    fn a_damaged_movie_is_refused_without_its_size_in_memory() {
        const LARGE: u64 = 2 << 30;
        const MOST_MEMORY: u64 = 300 << 20;

        let place = Place::new();
        let path = place.repo.join("a.mov");
        write_movie(&path, (320, 200));
        let movie = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        movie.set_len(LARGE).unwrap();
        let line = ["compare", "a.mov", "a.mov", "--out", "both.mov"].as_slice();
        let output = Command::new("/usr/bin/time")
            .args(["-l", CONTROL])
            .args(line)
            .current_dir(&place.repo)
            .envs(place.variables())
            .output()
            .unwrap();
        let told = String::from_utf8(output.stderr).unwrap();
        let most = told
            .lines()
            .find_map(|line| line.trim().strip_suffix("maximum resident set size"))
            .and_then(|bytes| bytes.trim().parse::<u64>().ok())
            .unwrap();
        assert!(most < MOST_MEMORY, "{most} bytes");
        assert!(!output.status.success());
    }

    fn stops_a_recording(told: &[u8]) -> Preview {
        let place = Place::new();
        let mov = place.repo.join("recording.mov");
        write_movie(&mov, (320, 200));
        let story = place.repo.join("annotations.json");
        std::fs::write(&story, told).unwrap();
        let recording = Recording {
            path: mov,
            width: 320,
            height: 200,
            duration_ms: 500,
            frames: 1,
            ended: RecordingEnd::Stopped,
            stills: Vec::new(),
            story,
        };
        place.preview(move |_| Some(Ok(Reply::Recording(recording.clone()))))
    }

    #[test]
    fn a_stop_that_fails_leaves_no_file_behind() {
        let preview = stops_a_recording(b"not a story");
        let line = ["record", "stop", "--annotated", "--out", "a.mov"].as_slice();
        failed(line, preview.place.run(line), 1);
        assert!(!preview.place.repo.join("a.mov").exists());
    }

    #[test]
    fn an_old_recording_goes_once_the_new_one_is_handed_over_and_not_before() {
        const KEPT: usize = web_preview::limits::MAX_RECORDINGS;

        let preview = stops_a_recording(br#"{"scenes":[],"clicks":[]}"#);
        let identity = paths::identity_of(&preview.place.repo).unwrap();
        let state = preview.place.directory.path().join("state");
        let recordings = state.join(paths::key_of(&identity)).join("recordings");
        for directory in [&state, recordings.parent().unwrap(), &recordings] {
            paths::private_dir(directory).unwrap();
        }
        let earlier: Vec<PathBuf> = (0..=KEPT)
            .map(|number| recordings.join(format!("{number:020}")))
            .collect();
        for directory in &earlier {
            std::fs::create_dir(directory).unwrap();
            std::fs::write(directory.join("recording.mov"), b"whole").unwrap();
        }
        let unfinished = recordings.join(format!("{:020}", KEPT + 1));
        std::fs::create_dir(&unfinished).unwrap();
        let line = ["record", "stop", "--annotated"].as_slice();
        failed(line, run_without_the_converter(&preview.place, line), 1);
        assert!(earlier.iter().all(|directory| directory.is_dir()));
        preview.succeeds(line);
        assert!(!earlier[0].exists());
        assert!(earlier[1..].iter().all(|directory| directory.is_dir()));
        assert!(unfinished.is_dir());
    }

    #[test]
    fn a_page_of_another_width_meanwhile_gets_no_box() {
        let mut widths = [100.0, 50.0].into_iter();
        let preview = shows_a_page_of(
            move || widths.next().unwrap_or(50.0),
            || noted(Some("#add")),
            || at(10.0, 10.0),
        );
        assert_eq!(without_a_box(&preview), json!([1]));
    }

    #[test]
    fn a_page_that_opens_while_an_element_is_looked_up_leaves_the_text() {
        let moved = || Err(Error::new(ErrorCode::Conflict, "移動しました"));
        let preview = shows_a_noted_page(moved);
        assert_eq!(without_a_box(&preview), json!([1]));
    }

    #[test]
    fn the_tallest_annotated_picture_can_be_compared() {
        let place = Place::new();
        let picture = frame::encode_png(&flat(400, 4_320 + 9_000)).unwrap();
        std::fs::write(place.repo.join("a.png"), picture).unwrap();
        let line = ["compare", "a.png", "a.png", "--out", "both.png"].as_slice();
        succeeded(line, place.run(line));
    }

    #[test]
    fn narrow_pictures_are_labelled_too() {
        let place = Place::new();
        let picture = frame::encode_png(&flat(20, 20)).unwrap();
        std::fs::write(place.repo.join("a.png"), picture).unwrap();
        let line = ["compare", "a.png", "a.png", "--out", "both.png"].as_slice();
        succeeded(line, place.run(line));
        let png = std::fs::read(place.repo.join("both.png")).unwrap();
        let both = frame::decode(ImageFormat::Png, &png).unwrap();
        let label = &both.pixels[..both.width as usize * 4 * (both.height as usize - 20)];
        let light = label.chunks(4).filter(|pixel| pixel[0] > 200).count();
        assert!(light > 100, "{light} light pixels in the labels");
    }

    #[test]
    fn a_comparison_that_was_handed_over_is_no_failure() {
        const KEEPS_DRAFTS: &str =
            r#"(version 1)(allow default)(deny file-write-unlink (regex #"/comparison-"))"#;

        let place = Place::new();
        write_movie(&place.repo.join("a.mov"), (320, 200));
        let line = ["compare", "a.mov", "a.mov", "--out", "both.mov"].as_slice();
        let output = run_restricted(&place, KEEPS_DRAFTS, line);
        assert!(output.status.success(), "{output:?}");
        assert!(!output.stderr.is_empty(), "what is left is told");
        assert!(place.repo.join("both.mov").is_file());
    }

    fn memory_of(place: &Place, line: &[&str]) -> (u64, Output) {
        let output = Command::new("/usr/bin/time")
            .args(["-l", CONTROL])
            .args(line)
            .current_dir(&place.repo)
            .envs(place.variables())
            .output()
            .unwrap();
        let told = String::from_utf8(output.stderr.clone()).unwrap();
        let most = told
            .lines()
            .find_map(|line| line.trim().strip_suffix("maximum resident set size"))
            .and_then(|bytes| bytes.trim().parse().ok());
        (most.unwrap(), output)
    }

    #[test]
    fn a_picture_that_is_larger_than_its_movie_says_is_not_decoded() {
        const MOST_MEMORY: u64 = 150 << 20;

        let place = Place::new();
        let mut large = jpeg::encode(&flat(320, 200));
        let sides = large
            .windows(2)
            .position(|marker| marker == [0xff, 0xc0])
            .unwrap()
            + 5;
        large[sides..sides + 4].copy_from_slice(&[0x20, 0, 0x20, 0]);
        let mut movie = Movie::create(&place.repo.join("a.mov"), (320, 200)).unwrap();
        movie.add(0, &large).unwrap();
        movie.finish(500).unwrap();
        let line = ["compare", "a.mov", "a.mov", "--out", "both.mov"].as_slice();
        let (most, output) = memory_of(&place, line);
        assert!(!output.status.success());
        assert!(most < MOST_MEMORY, "{most} bytes");
    }

    #[test]
    fn drafts_of_an_earlier_process_with_the_same_number_are_left_alone() {
        let place = Place::new();
        write_movie(&place.repo.join("a.mov"), (320, 200));
        let identity = paths::identity_of(&place.repo).unwrap();
        let state = place.directory.path().join("state");
        let of_this_worktree = state.join(paths::key_of(&identity));
        for directory in [&state, &of_this_worktree] {
            paths::private_dir(directory).unwrap();
        }
        let script = r#"d="$1/comparison-$$"; mkdir -m 700 "$d"; echo kept > "$d/notes"
            shift; exec "$@""#;
        let output = Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(&of_this_worktree)
            .args([CONTROL, "compare", "a.mov", "a.mov", "--out", "both.mov"])
            .current_dir(&place.repo)
            .envs(place.variables())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let left: Vec<PathBuf> = std::fs::read_dir(&of_this_worktree)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].join("notes").is_file());
    }

    #[test]
    fn stills_are_compared_like_pictures() {
        let place = Place::new();
        std::fs::write(place.repo.join("a.jpg"), jpeg::encode(&flat(320, 200))).unwrap();
        let line = ["compare", "a.jpg", "a.jpg", "--out", "both.png"].as_slice();
        let (result, _) = succeeded(line, place.run(line));
        assert_eq!(result["width"], json!(656));
    }

    #[test]
    fn a_stop_without_a_session_names_the_last_recording() {
        let place = Place::new();
        let identity = paths::identity_of(&place.repo).unwrap();
        let state = place.directory.path().join("state");
        let of_this_worktree = state.join(paths::key_of(&identity));
        let recording = web_preview::recordings::directory_of(&of_this_worktree, 7);
        std::fs::create_dir_all(&recording).unwrap();
        for directory in [&state, &of_this_worktree] {
            let private = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(directory, private).unwrap();
        }
        let movie = recording.join("recording.mov");
        std::fs::write(&movie, b"whole").unwrap();
        let line = ["record", "stop"].as_slice();
        let error = failed(line, place.run(line), 1);
        assert_eq!(error["code"], "unavailable");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(movie.to_str().unwrap()), "{message}");
    }

    fn recordings_of_tabs(place: &Place, tabs: &[u64]) -> Vec<PathBuf> {
        let identity = paths::identity_of(&place.repo).unwrap();
        let state = place.directory.path().join("state");
        let of_this_worktree = state.join(paths::key_of(&identity));
        let finish = |(id, tab): (u64, &u64)| {
            let recording = web_preview::recordings::directory_of(&of_this_worktree, id);
            std::fs::create_dir_all(&recording).unwrap();
            let story = json!({"tab": tab, "scenes": [], "clicks": []});
            std::fs::write(recording.join("annotations.json"), story.to_string()).unwrap();
            let movie = recording.join("recording.mov");
            std::fs::write(&movie, b"whole").unwrap();
            std::thread::sleep(Duration::from_millis(5));
            movie
        };
        let movies = (1..).zip(tabs).map(finish).collect();
        for directory in [&state, &of_this_worktree] {
            let private = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(directory, private).unwrap();
        }
        movies
    }

    #[test]
    fn a_stop_in_a_tab_that_is_gone_names_the_recording_of_that_tab_alone() {
        for code in [ErrorCode::NotFound, ErrorCode::Unavailable] {
            let place = Place::new();
            let movies = recordings_of_tabs(&place, &[4, 9]);
            let named: Vec<String> = movies.iter().map(|m| m.display().to_string()).collect();
            let preview = place.preview(move |_| Some(Err(Error::new(code, "理由"))));
            for (tab, expected) in [("4", Some(0)), ("9", Some(1)), ("7", None)] {
                let line = ["record", "stop", "--tab", tab];
                let error = failed(&line, preview.place.run(&line), 1);
                let message = error["message"].as_str().unwrap();
                for (place, movie) in named.iter().enumerate() {
                    let is_named = message.contains(movie);
                    assert_eq!(is_named, expected == Some(place), "{tab}: {message}");
                }
            }
        }
    }

    #[test]
    fn a_huge_picture_file_is_refused_without_its_size_in_memory() {
        let place = Place::new();
        let path = place.repo.join("a.png");
        std::fs::write(&path, frame::encode_png(&flat(20, 20)).unwrap()).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(2 << 30).unwrap();
        let line = ["compare", "a.png", "a.png", "--out", "both.png"].as_slice();
        let (most, output) = memory_of(&place, line);
        assert!(most < 300 << 20, "{most} bytes");
        assert!(!output.status.success());
    }

    #[test]
    fn a_picture_that_would_fill_the_memory_is_refused_by_its_header() {
        let place = Place::new();
        let mut header =
            b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x40\0\0\0\x40\0\x08\x06\0\0\0".to_vec();
        header.extend(0xa9c8_1084_u32.to_be_bytes());
        header.extend(b"\0\0\0\x05IDAT\x78\x9c\x03\0\0");
        std::fs::write(place.repo.join("a.png"), &header).unwrap();
        let line = ["compare", "a.png", "a.png", "--out", "both.png"].as_slice();
        let error = failed(line, place.run(line), 1);
        assert_eq!(error["code"], "too_large", "{error}");
    }

    #[test]
    fn a_blank_tab_waits_no_longer_than_its_time_limit() {
        let line = ["tab", "new", "--timeout-secs=1"].as_slice();
        let (command_ended, until_the_command_ends) = mpsc::channel::<()>();
        let preview = Place::new().preview(move |_| {
            let _ = until_the_command_ends.recv();
            Some(Ok(Reply::Done))
        });
        let asked = Instant::now();
        let output = preview.place.run(line);
        let took = asked.elapsed();
        drop(command_ended);
        assert_eq!(failed(line, output, 1)["code"], "timeout");
        assert!(took < WELL_BEFORE_THE_DEFAULT_LIMIT, "{took:?}");
    }

    #[test]
    fn an_annotated_screenshot_stays_in_the_tab_it_began_in() {
        let mut asked = 0;
        let preview = Place::new().preview(move |request| {
            asked += 1;
            let mut view = view(Load::Loaded);
            view.tab = if asked == 1 { 4 } else { 9 };
            Some(match request.inside() {
                Request::Status => Ok(Reply::Session(Box::new(view))),
                Request::Notes => Ok(Reply::Notes(vec![web_preview::model::Note {
                    text: "説明".into(),
                    selector: None,
                    wants_a_box: false,
                    rect: None,
                }])),
                Request::PageWidth => Ok(Reply::Value(json!(100.0))),
                _ => Err(Error::new(ErrorCode::NotFound, "ありません")),
            })
        });
        let line = ["screenshot", "--annotated"].as_slice();
        failed(line, preview.place.run(line), 1);
        let requests = preview.page.0.lock().unwrap().requests.clone();
        assert_eq!(requests[0], Request::Status);
        assert!(requests.len() > 3, "{requests:?}");
        for request in &requests[1..] {
            assert!(
                matches!(request, Request::InTab { tab: 4, .. }),
                "{request:?}"
            );
        }
    }

    #[test]
    fn a_blank_tab_is_there_only_once_its_browser_is() {
        use web_preview::model::Phase;

        let line = ["tab", "new"].as_slice();
        for (phase, exit) in [
            (
                Phase::NoBrowser {
                    searched: vec!["/Applications".into()],
                },
                4,
            ),
            (
                Phase::Crashed {
                    reason: "終了しました".into(),
                },
                5,
            ),
        ] {
            let preview = Place::new().preview(move |request| {
                let mut view = view(Load::Blank);
                view.phase = match request.inside() {
                    Request::Status => phase.clone(),
                    _ => Phase::Starting,
                };
                Some(Ok(Reply::Session(Box::new(view))))
            });
            failed(line, preview.place.run(line), exit);
        }
    }

    #[test]
    fn a_blank_tab_that_goes_on_starting_is_a_timeout() {
        use web_preview::model::Phase;

        let line = ["tab", "new", "--timeout-secs=1"].as_slice();
        let mut starting = view(Load::Blank);
        starting.phase = Phase::Starting;
        let preview = Preview::replying(Reply::Session(Box::new(starting)));
        let error = failed(line, preview.place.run(line), 1);
        assert_eq!(error["code"], "timeout");
    }
}

fn replayed(state: ReplayState) -> Steps {
    let step = Step {
        seq: 1,
        by: Speaker::Person,
        deed: Deed::Open,
        element: None,
        url: "http://localhost:3000/".into(),
        viewport: Viewport::DESKTOP,
        outcome: StepOutcome {
            errors: 2,
            ..StepOutcome::default()
        },
        obstacle: None,
    };
    let done = Replayed {
        seq: 1,
        before: step.outcome.clone(),
        now: StepOutcome::default(),
    };
    let span = Span { from: 1, to: 1 };
    Steps {
        steps: vec![step],
        run: Some(span),
        replay: Some(Replay {
            number: 4,
            by: Speaker::Agent,
            span,
            state,
            steps: vec![done],
        }),
    }
}

fn replaying(last: Option<ReplayState>) -> Preview {
    let steps = |state| Reply::Steps(Box::new(replayed(state)));
    Place::new().preview(move |request| {
        Some(Ok(match request {
            Request::Status => Reply::Session(Box::new(view(Load::Loaded))),
            Request::Steps => steps(last.clone().unwrap_or(ReplayState::Running)),
            Request::StepsStop => steps(ReplayState::Stopped {
                at: 1,
                go_on_from: Some(1),
                reason: Error::new(ErrorCode::Conflict, "止めました"),
            }),
            _ => steps(ReplayState::Running),
        }))
    })
}

#[test]
fn a_replay_waits_for_its_end_and_compares_the_failures() {
    let preview = replaying(Some(ReplayState::Done));
    let (result, _) = preview.succeeds(&["steps", "replay"]);
    assert_eq!(result["state"], "done");
    assert_eq!(result["before"], json!({"errors": 2, "failed_requests": 0}));
    assert_eq!(result["now"], json!({"errors": 0, "failed_requests": 0}));
}

#[test]
fn a_replay_that_takes_too_long_is_stopped_and_exits_with_six() {
    let preview = replaying(None);
    let line = ["steps", "replay", "--timeout-secs", "1"];
    let output = preview.place.run(&line);
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    let printed = printed(&line, &output);
    assert_eq!(printed["error"]["code"], "condition_unmet");
    assert_eq!(printed["result"]["go_on_from"], 1);
    assert_eq!(preview.last_request(), Request::StepsStop);
}

#[test]
fn the_mobile_preview_answers_in_json_to_words_that_are_no_text() {
    use std::os::unix::ffi::OsStrExt;
    let word = std::ffi::OsStr::from_bytes(b"\xff");
    let mut control = std::process::Command::new(env!("CARGO_BIN_EXE_mobile-preview-control"));
    let answered = control.arg("type").arg(word).output().unwrap();
    assert_eq!(answered.status.code(), Some(2));
    let answer: serde_json::Value = serde_json::from_slice(&answered.stdout).unwrap();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "invalid_request");
}

#[test]
fn an_app_that_is_not_on_the_emulator_cannot_be_ended() {
    let sdk = tempfile::tempdir().unwrap();
    let tool = |name: &str, script: &str| {
        use std::os::unix::fs::PermissionsExt;
        let path = sdk.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    tool("emulator/emulator", "echo Pixel_9");
    tool(
        "platform-tools/adb",
        r#"case "$*" in
  devices) printf 'List of devices attached\nemulator-5554\tdevice\n' ;;
  *"avd name") printf 'Pixel_9\nOK\n' ;;
  *boot_completed) echo 1 ;;
  *"pm list packages"*"com.example.app"*) echo 'package:com.example.app uid:10001' ;;
esac"#,
    );
    let terminate = |app: &str| {
        let mut control = std::process::Command::new(env!("CARGO_BIN_EXE_mobile-preview-control"));
        control.env("ANDROID_HOME", sdk.path());
        let words = ["--device", "Pixel_9", "terminate", app];
        control.args(words).output().unwrap()
    };
    let there = terminate("com.example.app");
    assert_eq!(there.status.code(), Some(0), "{there:?}");
    let missing = terminate("com.example.gone");
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    let answer: serde_json::Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(answer["error"]["code"], "not_found");
}

struct FakeSdk(tempfile::TempDir);

impl FakeSdk {
    fn with(adb: &str) -> FakeSdk {
        let sdk = FakeSdk(tempfile::tempdir().unwrap());
        sdk.tool("emulator/emulator", "echo Pixel_9");
        sdk.tool("platform-tools/adb", adb);
        sdk
    }

    fn tool(&self, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.0.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn control(&self) -> std::process::Command {
        let mut control = std::process::Command::new(env!("CARGO_BIN_EXE_mobile-preview-control"));
        control
            .env("ANDROID_HOME", self.0.path())
            .env("DEVELOPER_DIR", self.0.path().join("no Xcode"))
            .env("SEEN", self.0.path().join("seen"));
        control
    }

    fn seen(&self) -> bool {
        self.0.path().join("seen").exists()
    }
}

const ONE_EMULATOR: &str = r#"touch "$SEEN"
case "$*" in
  devices) printf 'List of devices attached\nemulator-5554\tdevice\n' ;;
  *"avd name") printf 'Pixel_9\nOK\n' ;;
  *boot_completed) echo 1 ;;
  *"pm list packages"*) echo 'package:com.example.app uid:10001' ;;
esac"#;

#[test]
fn an_sdk_is_never_looked_for_in_the_working_directory() {
    let planted = FakeSdk::with(ONE_EMULATOR);
    for nowhere in ["", "."] {
        let mut control = planted.control();
        control
            .current_dir(planted.0.path())
            .env("HOME", planted.0.path().join("home"))
            .env("ANDROID_HOME", nowhere)
            .env("ANDROID_SDK_ROOT", nowhere);
        control.arg("devices").output().unwrap();
        assert!(!planted.seen(), "{nowhere:?}");
    }
}

#[test]
fn text_from_stdin_is_read_before_a_device_is_chosen() {
    let sdk = FakeSdk::with(ONE_EMULATOR);
    let mut control = sdk.control();
    let mut typing = control
        .args(["type", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let was_seen = sdk.seen();
    drop(typing.stdin.take());
    typing.wait().unwrap();
    assert!(!was_seen);
    assert!(sdk.seen());
}

#[test]
fn the_only_emulator_is_taken_where_there_is_no_xcode() {
    let sdk = FakeSdk::with(ONE_EMULATOR);
    let ended = sdk
        .control()
        .args(["terminate", "com.example.app"])
        .output();
    let ended = ended.unwrap();
    assert_eq!(ended.status.code(), Some(0), "{ended:?}");
}

#[test]
fn an_emulator_replaced_since_it_was_listed_gets_no_input() {
    let sdk = FakeSdk::with(
        r#"case "$*" in
  devices) printf 'List of devices attached\nemulator-5554\tdevice\n' ;;
  *"avd name") [ -e "$SEEN.listed" ] && echo Tablet || echo Pixel_9 ;;
  *boot_completed) echo 1; touch "$SEEN.listed" ;;
  *"wm density"*) echo 'Physical density: 160' ;;
  *screencap*) printf '\1\0\0\0\1\0\0\0\1\0\0\0\1\0\0\0abcd' ;;
  *"input tap"*) touch "$SEEN" ;;
esac"#,
    );
    let tapped = sdk.control().args(["tap", "--at", "0,0"]).output().unwrap();
    let answer: serde_json::Value = serde_json::from_slice(&tapped.stdout).unwrap();
    assert!(!sdk.seen(), "{answer}");
    assert_eq!(answer["error"]["code"], "conflict");
}
