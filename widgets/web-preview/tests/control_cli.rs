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
    Annotation, ConsoleEntry, ConsoleFilter, ConsoleSource, CssRect, ElementInfo, Feedback,
    FrozenFrame, Level, Load, Mark, NetworkEntry, NetworkFilter, Phase, PromptDraft, SessionView,
    Target, Viewport,
};
use web_preview::outbox::Outbox;
use web_preview::paths;
use web_preview::service::Server;
use web_preview::session::{Answer, Origin, Session};
use web_preview::wire::{self, Button, ClientMessage, Reply, Request, Shot};

const CONTROL: &str = env!("CARGO_BIN_EXE_web-preview-control");
const COMMANDS: [&str; 13] = [
    "open",
    "status",
    "screenshot",
    "console",
    "network",
    "inspect",
    "click",
    "type",
    "upload",
    "evaluate",
    "feedback",
    "close",
    "serve",
];
const PNG: &[u8] = b"a picture";
const WELL_BEFORE_THE_DEFAULT_LIMIT: Duration = Duration::from_secs(20);

fn skill() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/noa-web-preview")
}

fn view(load: Load) -> SessionView {
    SessionView {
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
            id: 5,
            url: "http://localhost:3000/".into(),
            title: "Fixture".into(),
            viewport: Viewport::DESKTOP,
            css_width: 1280.0,
            css_height: 800.0,
            path: "/shots/5.png".into(),
        }],
        annotations: vec![Annotation {
            id: 7,
            frame: 5,
            mark: Mark::Element(Box::new(element())),
            comment: "余白を広げる".into(),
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
    let preview = Preview::replying(Reply::Console(vec![entry]));
    let (result, page) = preview.succeeds(&[
        "console",
        "--level=error",
        "--text=boom",
        "--after=8",
        "--limit=5",
    ]);
    assert_eq!(result, json!({"count": 1, "last_seq": 9}));
    assert_eq!(page["console"][0]["text"], "boom");
    assert_eq!(page["console"][0]["line"], 3);
    let filter = ConsoleFilter {
        after: Some(8),
        min_level: Some(Level::Error),
        text: Some("boom".into()),
        limit: Some(5),
    };
    assert_eq!(preview.last_request(), Request::Console { filter });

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
    let preview = Preview::replying(Reply::Network(vec![entry]));
    let (result, page) = preview.succeeds(&["network", "--failed", "--text", "api"]);
    assert_eq!(result, json!({"count": 1, "last_seq": 4}));
    assert_eq!(page["network"][0]["status"], 500);
    let filter = NetworkFilter {
        failed_only: true,
        text: Some("api".into()),
        ..NetworkFilter::default()
    };
    assert_eq!(preview.last_request(), Request::Network { filter });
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

#[test]
fn click_and_type_say_what_to_do_and_print_nothing_of_the_page() {
    let preview = Preview::replying(Reply::Done);
    let nothing = (Value::Null, Value::Null);
    let line = ["click", "--selector=#save", "--button=right", "--count=2"];
    assert_eq!(preview.succeeds(&line), nothing);
    assert_eq!(
        preview.last_request(),
        Request::Click {
            target: target(),
            button: Button::Right,
            count: 2,
        }
    );
    let line = ["type", "日本語", "--selector", "#save", "--submit"];
    assert_eq!(preview.succeeds(&line), nothing);
    assert_eq!(
        preview.last_request(),
        Request::Type {
            text: "日本語".into(),
            target: Some(target()),
            submit: true,
        }
    );
}

#[test]
fn type_and_evaluate_read_stdin() {
    let preview = Place::new().preview(|request| {
        Some(Ok(match request {
            Request::Evaluate { .. } => Reply::Value(json!({"items": [1, 2]})),
            _ => Reply::Done,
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
        preview.last_request(),
        Request::Type {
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
    preview.succeeds(&["click", "--selector=#save"]);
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
    let preview = Place::new().preview(|_| None);
    let line = ["click", "--at=1,1"].as_slice();
    let error = failed(line, preview.place.run(line), 3);
    assert_eq!(error["code"], "outcome_unknown");
    let line = ["console"].as_slice();
    let error = failed(line, preview.place.run(line), 1);
    assert_eq!(error["code"], "unavailable");
}
